use crate::attrs::{AttrEntry, AttrList};
use std::sync::Arc;

use super::{
    ActiveCssAnimation, ActiveDisplayTransition, AnimationBounds, Document, DomError, DomNodeCell,
    ElementTransitions, GcConfig, GcHeap, HashSet, Namespace, NodeKind, NodeSlot,
    PendingAnimationEvent, PendingTransitionEnd, PendingTransitionLifecycle, QualifiedNameContext,
    Root, ShadowOptions, ShadowRootMode, TransitionMutationGuard, XML_NAMESPACE, XMLNS_NAMESPACE,
    ascii_lowercase, is_geometry_invariant_transition_property, valid_attribute_local_name,
    valid_element_local_name, valid_namespace_prefix,
};

impl Document {
    /// Spec: Web Animations 1 §5.4. Replace or clear the sampled display effect.
    ///
    /// # Errors
    /// Returns a DOM error for a stale or non-element target.
    pub fn set_animated_display(
        &mut self,
        node: NodeSlot,
        display: Option<String>,
    ) -> Result<(), DomError> {
        self.require_element(node)?;
        if let Some(display) = display {
            self.animated_displays.insert(node, display);
        } else {
            self.animated_displays.remove(&node);
        }
        Ok(())
    }

    /// Spec: CSS Transitions 2 §2. Shared access to the element's transition state.
    ///
    /// # Errors
    /// Returns a DOM error for a stale or non-element target.
    pub fn with_transitions<T>(
        &self,
        node: NodeSlot,
        read: impl FnOnce(&ElementTransitions) -> T,
    ) -> Result<T, DomError> {
        self.require_element(node)?;
        let states = self.transition_states.borrow();
        let fallback = ElementTransitions::default();
        let state = states.get(&node).unwrap_or(&fallback);
        Ok(read(state))
    }

    /// Suppresses writes to [`Self::transition_states`] until the returned
    /// guard drops, so partial stylesheet-less style passes (e.g. `OfflineView`
    /// when external `<link rel="stylesheet">` sheets are inert) cannot start
    /// spurious transitions or cancel real external-CSS animations.
    #[must_use]
    pub fn suppress_transition_state_updates(&self) -> TransitionMutationGuard<'_> {
        let previous = self.suppress_transition_mutations.replace(true);
        TransitionMutationGuard {
            doc: self,
            previous,
        }
    }

    /// Spec: CSS Transitions 2 §2. Mutable access to the element's transition state.
    ///
    /// # Errors
    /// Returns a DOM error for a stale or non-element target.
    pub fn with_transitions_mut<T>(
        &self,
        node: NodeSlot,
        write: impl FnOnce(&mut ElementTransitions) -> T,
    ) -> Result<T, DomError> {
        self.require_element(node)?;
        if self.suppress_transition_mutations.get() {
            let mut scratch = self
                .transition_states
                .borrow()
                .get(&node)
                .cloned()
                .unwrap_or_default();
            return Ok(write(&mut scratch));
        }
        let mut states = self.transition_states.borrow_mut();
        let state = states.entry(node).or_default();
        Ok(write(state))
    }

    /// Whether any element currently has tracked CSS `@keyframes` animations.
    #[must_use]
    pub fn has_any_tracked_animations(&self) -> bool {
        self.transition_states
            .borrow()
            .values()
            .any(|state| !state.active_animations.is_empty())
    }

    /// Updates the rendered viewport dimensions and document-space layout
    /// bounding boxes `(x0, y0, x1, y1)` for tracked CSS `@keyframes`
    /// animations so offscreen infinite animations do not wake the event loop.
    ///
    /// Spec: Web Animations 1 §4.8 (offscreen animation throttling). Elements
    /// mapped to `None` (e.g. `position: fixed`/`sticky`) are never throttled.
    pub fn sync_animation_layout_bounds<S: std::hash::BuildHasher>(
        &self,
        viewport_width: f64,
        viewport_height: f64,
        bounds: &std::collections::HashMap<NodeSlot, Option<AnimationBounds>, S>,
    ) {
        if viewport_width.is_finite()
            && viewport_height.is_finite()
            && viewport_width > 0.0
            && viewport_height > 0.0
        {
            self.animation_viewport
                .set(Some((viewport_width, viewport_height)));
        }
        let mut states = self.transition_states.borrow_mut();
        for (slot, state) in states.iter_mut() {
            if state.active_animations.is_empty() {
                continue;
            }
            if let Some(&rect) = bounds.get(slot) {
                state.layout_bounds = rect;
            } else if self.element_namespace(*slot).ok() == Some(Namespace::Svg) {
                // SVG descendants inherit the `<svg>` container's layout box.
                let mut cur = self.parent(*slot).ok().flatten();
                let mut found = Some((
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ));
                while let Some(ancestor) = cur {
                    if let Some(&rect) = bounds.get(&ancestor) {
                        found = rect;
                        break;
                    }
                    cur = self.parent(ancestor).ok().flatten();
                }
                state.layout_bounds = found;
            } else {
                // Tracked HTML element with no rendered fragment box (e.g. collapsed/hidden).
                state.layout_bounds = Some((
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ));
            }
        }
    }

    /// Whether an infinite CSS `@keyframes` animation on `state` is strictly
    /// outside the current scrolled viewport (Web Animations 1 §4.8).
    ///
    /// Finite animations are never throttled so `animationend` always fires on
    /// time. Fixed/sticky elements and documents without recorded layout bounds
    /// (`layout_bounds == None`) are never throttled.
    fn is_offscreen_infinite_animation(
        &self,
        state: &ElementTransitions,
        anim: &ActiveCssAnimation,
    ) -> bool {
        anim.iterations.is_infinite() && self.is_bounds_offscreen(state.layout_bounds)
    }

    /// Spec: CSS Transitions 2 §2. Drop transition state for nodes no longer present,
    /// and report every slot currently tracked.
    #[must_use]
    pub fn transition_tracked_nodes(&self) -> Vec<NodeSlot> {
        self.transition_states.borrow().keys().copied().collect()
    }

    /// Sets the host-driven transition clock in milliseconds.
    ///
    /// Spec: CSS Transitions 2 §2.3 — transitions run on the document timeline,
    /// which the host advances at each rendering opportunity. Non-finite values
    /// are ignored; negative values clamp to the timeline origin. Hosts that
    /// never set the clock get milliseconds since document creation.
    pub fn set_transition_time_ms(&self, ms: f64) {
        if ms.is_finite() {
            self.transition_clock_ms.set(Some(ms.max(0.0)));
        }
    }

    /// Advances the host-driven transition clock forward to `ms` when unset or
    /// currently behind `ms`, without ever rewinding an explicitly advanced clock.
    pub fn advance_transition_time_ms(&self, ms: f64) {
        if !ms.is_finite() {
            return;
        }
        let target = ms.max(0.0);
        match self.transition_clock_ms.get() {
            Some(current) if current >= target => {}
            _ => self.transition_clock_ms.set(Some(target)),
        }
    }

    /// The current transition-clock time in milliseconds.
    ///
    /// Returns the host-set value when a host drives the clock, otherwise
    /// milliseconds elapsed since document creation.
    #[must_use]
    pub fn transition_time_ms(&self) -> f64 {
        match self.transition_clock_ms.get() {
            Some(ms) => ms,
            None => self.transition_epoch.elapsed().as_secs_f64() * 1000.0,
        }
    }

    /// Seeks the SMIL timeline (`SVGSVGElement.setCurrentTime`, SVG 2
    /// `SVGSVGElement` interface) to `ms` on the document timeline. The
    /// timeline keeps advancing from `ms` with the shared document clock (or
    /// stays frozen at `ms` while `pauseAnimations` is active).
    pub fn set_smil_time_ms(&self, ms: f64) {
        if ms.is_finite() {
            let ms = ms.max(0.0);
            if self.smil_paused.get() {
                self.smil_paused_clock_ms.set(Some(ms));
            } else {
                self.smil_offset_ms.set(ms - self.transition_time_ms());
            }
            self.smil_overridden.set(true);
            self.bump_smil_revision();
        }
    }

    /// The SMIL timeline time: the frozen instant while `pauseAnimations` is
    /// active, else the shared document (transition) clock shifted by the
    /// accumulated pause duration and any `setCurrentTime` seek.
    #[must_use]
    pub fn smil_time_ms(&self) -> f64 {
        if self.smil_paused.get() {
            self.smil_paused_clock_ms
                .get()
                .unwrap_or_else(|| self.transition_time_ms() + self.smil_offset_ms.get())
        } else {
            self.transition_time_ms() + self.smil_offset_ms.get()
        }
    }

    /// Whether a `setCurrentTime` seek or pause has shifted the SMIL timeline
    /// away from the plain document clock.
    #[must_use]
    pub fn smil_time_overridden(&self) -> bool {
        self.smil_overridden.get()
    }

    /// Monotonic revision bumped whenever scripted SMIL timeline control
    /// changes the timeline mapping.
    #[must_use]
    pub fn smil_revision(&self) -> u64 {
        self.smil_revision.get()
    }

    fn bump_smil_revision(&self) {
        self.smil_revision
            .set(self.smil_revision.get().wrapping_add(1));
    }

    /// Records a `beginElementAt` instance time for one animation element
    /// (SMIL Animation §3.7.1), in document-timeline milliseconds.
    pub fn add_smil_begin_instant(&self, node: NodeSlot, ms: f64) {
        if ms.is_finite() {
            self.smil_instances
                .borrow_mut()
                .entry(node)
                .or_default()
                .0
                .push(ms);
            self.bump_smil_revision();
        }
    }

    /// Records an `endElementAt` instance time for one animation element.
    pub fn add_smil_end_instant(&self, node: NodeSlot, ms: f64) {
        if ms.is_finite() {
            self.smil_instances
                .borrow_mut()
                .entry(node)
                .or_default()
                .1
                .push(ms);
            self.bump_smil_revision();
        }
    }

    /// Pauses or resumes the SMIL timeline (`SVGSVGElement.pauseAnimations`).
    /// Pausing freezes the timeline at its current instant; resuming converts
    /// that frozen instant into an offset against the shared document clock,
    /// so the timeline continues from where it stopped instead of jumping over
    /// the paused interval.
    pub fn set_smil_paused(&self, paused: bool) {
        let was_paused = self.smil_paused.get();
        if paused {
            if !was_paused {
                let frozen = self.smil_time_ms();
                self.smil_paused_clock_ms.set(Some(frozen));
                self.smil_paused.set(true);
                self.smil_overridden.set(true);
                self.bump_smil_revision();
            }
        } else if was_paused {
            let frozen = self
                .smil_paused_clock_ms
                .get()
                .unwrap_or_else(|| self.smil_time_ms());
            self.smil_offset_ms.set(frozen - self.transition_time_ms());
            self.smil_paused_clock_ms.set(None);
            self.smil_paused.set(false);
            self.bump_smil_revision();
        }
    }

    /// Whether the SMIL timeline is paused.
    #[must_use]
    pub fn smil_paused(&self) -> bool {
        self.smil_paused.get()
    }

    /// The `(begin, end)` instance times recorded for one animation element.
    #[must_use]
    pub fn smil_instants(&self, node: NodeSlot) -> (Vec<f64>, Vec<f64>) {
        self.smil_instances
            .borrow()
            .get(&node)
            .cloned()
            .unwrap_or_default()
    }

    /// Drains every queued `transitionend` completion, oldest slot first.
    ///
    /// Spec: CSS Transitions 2 §4. Completions are queued as tasks by the style
    /// engine and dispatched by the host after style computation finishes, so
    /// each completion is returned exactly once.
    #[must_use]
    pub fn drain_pending_transition_events(&self) -> Vec<(NodeSlot, PendingTransitionEnd)> {
        let mut states = self.transition_states.borrow_mut();
        let mut drained: Vec<(NodeSlot, PendingTransitionEnd)> = Vec::new();
        for (node, state) in states.iter_mut() {
            for event in state.pending_events.drain(..) {
                drained.push((*node, event));
            }
        }
        drained.sort_by_key(|(node, _)| (node.raw_index(), node.generation()));
        drained
    }

    /// Drains every queued `transitionrun` / `transitionstart` / `transitioncancel` event.
    #[must_use]
    pub fn drain_pending_transition_lifecycle_events(
        &self,
    ) -> Vec<(NodeSlot, PendingTransitionLifecycle)> {
        let mut states = self.transition_states.borrow_mut();
        let mut drained: Vec<(NodeSlot, PendingTransitionLifecycle)> = Vec::new();
        for (node, state) in states.iter_mut() {
            for event in state.pending_transition_lifecycle.drain(..) {
                drained.push((*node, event));
            }
        }
        drained.sort_by_key(|(node, _)| (node.raw_index(), node.generation()));
        drained
    }

    /// Whether any transition or CSS animation events are queued awaiting host dispatch.
    #[must_use]
    pub fn has_pending_transition_or_animation_events(&self) -> bool {
        let states = self.transition_states.borrow();
        states.values().any(|s| {
            !s.pending_events.is_empty()
                || !s.pending_transition_lifecycle.is_empty()
                || !s.pending_animation_events.is_empty()
        })
    }

    /// Drains every queued CSS `@keyframes` animation event, oldest slot first.
    #[must_use]
    pub fn drain_pending_animation_events(&self) -> Vec<(NodeSlot, PendingAnimationEvent)> {
        let now = self.transition_time_ms();
        let mut states = self.transition_states.borrow_mut();
        let mut drained: Vec<(NodeSlot, PendingAnimationEvent)> = Vec::new();
        for (node, state) in states.iter_mut() {
            let layout_bounds = state.layout_bounds;
            for (name, animation) in &mut state.active_animations {
                if animation.iterations.is_infinite() && self.is_bounds_offscreen(layout_bounds) {
                    continue;
                }
                animation.sample(now, name, &mut state.pending_animation_events);
            }
            for event in state.pending_animation_events.drain(..) {
                drained.push((*node, event));
            }
        }
        drained.sort_by_key(|(node, _)| (node.raw_index(), node.generation()));
        drained
    }

    fn is_bounds_offscreen(&self, layout_bounds: Option<(f64, f64, f64, f64)>) -> bool {
        let (Some((vw, vh)), Some((x0, y0, x1, y1))) =
            (self.animation_viewport.get(), layout_bounds)
        else {
            return false;
        };
        if x0.is_nan() || y0.is_nan() || x1.is_nan() || y1.is_nan() {
            return false;
        }
        if !x0.is_finite() && x0.is_sign_negative() {
            return true;
        }
        let (scroll_x, scroll_y) = self.scroll_offset();
        let sx = f64::from(scroll_x);
        let sy = f64::from(scroll_y);
        if x1 > x0 && y1 > y0 {
            x1 <= sx || x0 >= sx + vw || y1 <= sy || y0 >= sy + vh
        } else {
            x1 < sx || x0 > sx + vw || y1 < sy || y0 > sy + vh
        }
    }

    /// Whether any connected element has a running CSS transition whose active
    /// phase has not yet elapsed at [`Self::transition_time_ms`].
    ///
    /// Spec: CSS Transitions 2 §2.3–§2.4.
    #[must_use]
    pub fn has_active_transitions(&self) -> bool {
        let now = self.transition_time_ms();
        let states = self.transition_states.borrow();
        states.iter().any(|(slot, state)| {
            (state
                .active
                .as_ref()
                .is_some_and(ActiveDisplayTransition::is_running)
                || state
                    .active_opacity
                    .as_ref()
                    .is_some_and(|t| t.is_running_at(now))
                || state
                    .active_properties
                    .values()
                    .any(|t| t.is_running_at(now)))
                && self.is_connected(*slot).unwrap_or(false)
        })
    }

    /// Whether any connected element has a running CSS transition on a property
    /// that can affect layout or visual bounding geometry (excluding strictly
    /// geometry-invariant paint properties such as `opacity`, colors, shadows,
    /// filters, `clip-path`, and `mask-*`) at [`Self::transition_time_ms`].
    ///
    /// Spec: CSS Transitions 1 §3 / CSSOM View §5 / Intersection Observer §2.4.
    #[must_use]
    pub fn has_geometry_affecting_transitions(&self) -> bool {
        let now = self.transition_time_ms();
        let states = self.transition_states.borrow();
        states.iter().any(|(slot, state)| {
            (state
                .active
                .as_ref()
                .is_some_and(ActiveDisplayTransition::is_running)
                || state.active_properties.iter().any(|(prop, t)| {
                    !is_geometry_invariant_transition_property(prop) && t.is_running_at(now)
                }))
                && self.is_connected(*slot).unwrap_or(false)
        })
    }

    /// Earliest host timestamp (in milliseconds) at which any connected
    /// element's CSS `@keyframes` animation next produces a lifecycle event
    /// (`animationstart`, `animationiteration`, `animationend`), or `None` when
    /// no unfinished, unpaused animations remain.
    ///
    /// Spec: CSS Animations 1 §4.2.
    #[must_use]
    pub fn next_animation_event_deadline_ms(&self) -> Option<i64> {
        let states = self.transition_states.borrow();
        let mut earliest: Option<f64> = None;
        for (slot, state) in states.iter() {
            if state.active_animations.is_empty() || !self.is_connected(*slot).unwrap_or(false) {
                continue;
            }
            for anim in state.active_animations.values() {
                if self.is_offscreen_infinite_animation(state, anim) {
                    continue;
                }
                if let Some(deadline) = anim.next_event_deadline_ms() {
                    earliest = Some(match earliest {
                        Some(cur) => cur.min(deadline),
                        None => deadline,
                    });
                }
            }
        }
        earliest.map(|ms| {
            let clamped = ms.ceil().clamp(0.0, 9_007_199_254_740_992.0);
            #[allow(clippy::cast_possible_truncation)]
            {
                clamped as i64
            }
        })
    }

    /// Whether any connected element with an unfinished CSS `@keyframes`
    /// animation (or one of its DOM ancestors) carries an inline `onanimation*`
    /// content-attribute event handler.
    ///
    /// Spec: WHATWG HTML §8.1.7.1 / CSS Animations 1 §4.2.
    #[must_use]
    pub fn has_inline_animation_event_handlers(&self) -> bool {
        const ATTRS: &[&str] = &[
            "onanimationstart",
            "onanimationiteration",
            "onanimationend",
            "onanimationcancel",
            "onwebkitanimationstart",
            "onwebkitanimationiteration",
            "onwebkitanimationend",
        ];
        let states = self.transition_states.borrow();
        for (slot, state) in states.iter() {
            let has_unfinished = state
                .active_animations
                .values()
                .any(|anim| !anim.finished && anim.paused_at_ms.is_none());
            if !has_unfinished || !self.is_connected(*slot).unwrap_or(false) {
                continue;
            }
            let mut cur = Some(*slot);
            while let Some(node) = cur {
                if ATTRS
                    .iter()
                    .any(|attr| self.attribute(node, attr).ok().flatten().is_some())
                {
                    return true;
                }
                cur = self.parent(node).ok().flatten();
            }
        }
        false
    }

    /// Whether any connected element has an active CSS `@keyframes` animation
    /// lifecycle at [`Self::transition_time_ms`] (not finished, not paused, and
    /// not yet past its finite active duration).
    ///
    /// Spec: CSS Animations 1 §4.2 / Web Animations 1 §3.5.3.
    #[must_use]
    pub fn has_active_css_animations(&self) -> bool {
        let now = self.transition_time_ms();
        let states = self.transition_states.borrow();
        states.iter().any(|(slot, state)| {
            state
                .active_animations
                .values()
                .any(|anim| anim.is_running_at(now))
                && self.is_connected(*slot).unwrap_or(false)
        })
    }

    /// CSSOM §6.2.1. Reads the style sheet's disabled flag.
    ///
    /// # Errors
    /// Returns a DOM error for a stale or non-element owner.
    pub fn style_sheet_disabled(&self, owner: NodeSlot) -> Result<bool, DomError> {
        self.require_element(owner)?;
        Ok(self.disabled_sheets.contains(&owner))
    }

    /// CSSOM §6.2.1. Set the flag without changing the element's attributes.
    ///
    /// # Errors
    /// Returns a DOM error for a stale or non-element owner.
    pub fn set_style_sheet_disabled(
        &mut self,
        owner: NodeSlot,
        disabled: bool,
    ) -> Result<(), DomError> {
        self.require_element(owner)?;
        if disabled {
            self.disabled_sheets.insert(owner);
        } else {
            self.disabled_sheets.remove(&owner);
        }
        Ok(())
    }

    /// Whether `node` is closed-shadow-hidden from `against`, WHATWG DOM §4.8.
    /// An open root nested inside a closed one still inherits its boundary.
    ///
    /// # Errors
    /// A node or one of its shadow hosts is invalid.
    pub fn closed_shadow_hidden(
        &self,
        node: NodeSlot,
        against: NodeSlot,
    ) -> Result<bool, DomError> {
        self.must(against)?;
        let mut root = self.tree_root(node)?;
        while let Some(host) = self.shadow_host(root)? {
            if self.shadow_chain_contains(root, against)? {
                break;
            }
            if self.shadow_options(root)?.mode == ShadowRootMode::Closed {
                return Ok(true);
            }
            root = self.tree_root(host)?;
        }
        Ok(false)
    }

    /// Returns the attached root for engine traversal, including closed roots.
    /// Script-facing code must use [`Self::shadow_root`] instead.
    ///
    /// Spec: WHATWG DOM §4.8 (shadow tree).
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] for a non-element.
    pub fn shadow_root_for_rendering(&self, host: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let index = self.require_element(host)?;
        Ok(self.attached_shadow(index))
    }

    /// Host of a shadow root, or `None` for every other node.
    ///
    /// Spec: WHATWG DOM §4.8 (shadow tree).
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale node.
    pub fn shadow_host(&self, node: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        Ok(self.columns.host[self.must(node)?])
    }

    /// Visits elements in shadow-including tree order. The second argument is
    /// the host of the current tree, or `None` in the document tree. Closed
    /// trees are included for engine use. Template contents remain inert.
    ///
    /// Spec: WHATWG DOM §4.8, shadow-including tree order.
    ///
    /// # Errors
    /// Propagates stale tree links and visitor errors.
    pub fn visit_shadow_including_elements(
        &self,
        visit: impl FnMut(NodeSlot, Option<NodeSlot>) -> Result<(), DomError>,
    ) -> Result<(), DomError> {
        self.visit_shadow_tree(self.root(), visit)
    }

    pub(crate) fn visit_shadow_tree(
        &self,
        root: NodeSlot,
        mut visit: impl FnMut(NodeSlot, Option<NodeSlot>) -> Result<(), DomError>,
    ) -> Result<(), DomError> {
        let mut pending = vec![(root, None)];
        while let Some((node, host)) = pending.pop() {
            if let Some(next) = self.next_sibling(node)? {
                pending.push((next, host));
            }
            if let Some(child) = self.first_child(node)? {
                pending.push((child, host));
            }
            let index = self.must(node)?;
            if self.columns.kind[index] == NodeKind::Element {
                visit(node, host)?;
                if let Some(shadow) = &self.columns.shadow[index] {
                    pending.push((shadow.root, Some(node)));
                }
            }
        }
        Ok(())
    }

    /// Options stored for a shadow root, including a closed root.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `root` is not a shadow root.
    pub fn shadow_options(&self, root: NodeSlot) -> Result<ShadowOptions, DomError> {
        let index = self.must(root)?;
        if self.columns.kind[index] != NodeKind::ShadowRoot {
            return Err(DomError::TypeMismatch);
        }
        let host = self.columns.host[index].ok_or(DomError::InvalidNode)?;
        let host_index = self.must(host)?;
        let data = self.columns.shadow[host_index]
            .as_ref()
            .ok_or(DomError::InvalidNode)?;
        if data.root != root {
            return Err(DomError::InvalidNode);
        }
        Ok(ShadowOptions {
            mode: data.mode,
            delegates_focus: data.delegates_focus,
            slot_assignment: data.slot_assignment,
            clonable: data.clonable,
            serializable: data.serializable,
        })
    }

    /// Clones the one JavaScript wrapper rooted for `node`.
    ///
    /// The wrapper lives on this document's heap, not in an `ae-js-vm` realm. The realm
    /// heap is private, so DOM cells are not JavaScript objects inside the VM.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] or a `GC` root error.
    pub fn js_object(&self, node: NodeSlot) -> Result<Root<DomNodeCell<()>>, DomError> {
        let index = self.must(node)?;
        self.wrappers
            .get(index)
            .and_then(Option::as_ref)
            .ok_or(DomError::InvalidNode)?
            .try_clone()
            .map_err(DomError::from)
    }

    /// Live `GC` cells. One live node accounts for one cell.
    #[must_use]
    pub fn js_object_count(&self) -> usize {
        self.heap.stats().live_cells
    }

    /// Minor collection. Roots stay valid; compressed addresses may move.
    ///
    /// # Errors
    /// Returns a `GC` error from the collector.
    pub fn collect_minor(&mut self) -> Result<(), DomError> {
        self.heap
            .collect_minor()
            .map(|_| ())
            .map_err(DomError::from)
    }

    pub(crate) fn must(&self, slot: NodeSlot) -> Result<usize, DomError> {
        self.columns.must(slot)
    }

    pub(crate) fn children(&self, parent: NodeSlot) -> Vec<NodeSlot> {
        let Ok(index) = self.must(parent) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut cursor = self.columns.first_child[index];
        let limit = self.columns.kind.len();
        while let Some(child) = cursor {
            if out.len() >= limit {
                break;
            }
            let Ok(child_index) = self.must(child) else {
                break;
            };
            out.push(child);
            cursor = self.columns.next[child_index];
        }
        out
    }

    /// Spec: WHATWG DOM §4.2. A node is connected when its shadow-including
    /// root is a document.
    ///
    /// # Errors
    /// Returns a DOM error on an invalid node or ancestor.
    pub fn is_connected(&self, mut node: NodeSlot) -> Result<bool, DomError> {
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let index = self.must(node)?;
            // Marked on insertion, so a node of the document's own tree is
            // answered without walking to its root.
            if self.indexes.is_in_doc_tree(index) {
                return Ok(true);
            }
            if let Some(parent) = self.columns.parent[index] {
                node = parent;
            } else if self.columns.kind[index] == NodeKind::ShadowRoot
                && let Some(host) = self.columns.host[index]
            {
                node = host;
            } else {
                return Ok(self.columns.kind[index] == NodeKind::Document);
            }
        }
        Err(DomError::InvalidNode)
    }

    pub(crate) fn attached_shadow(&self, index: usize) -> Option<NodeSlot> {
        self.columns
            .shadow
            .get(index)
            .and_then(|shadow| shadow.as_ref().map(|data| data.root))
    }

    pub(crate) fn inclusive_shadow(&self, start: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        self.must(start)?;
        let mut ordered = Vec::new();
        let mut stack = vec![start];
        let mut seen = HashSet::new();
        let limit = self.columns.kind.len().saturating_add(1);
        while let Some(node) = stack.pop() {
            if ordered.len() > limit || !seen.insert(node) {
                continue;
            }
            let Ok(index) = self.must(node) else {
                continue;
            };
            ordered.push(node);
            let mut child_nodes = self.children(node);
            child_nodes.reverse();
            stack.extend(child_nodes);
            if let Some(shadow) = self.attached_shadow(index) {
                stack.push(shadow);
            }
        }
        Ok(ordered)
    }

    pub(crate) fn shadow_descendants(&self, start: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        let mut nodes = self.inclusive_shadow(start)?;
        if nodes.first() == Some(&start) {
            nodes.remove(0);
        }
        Ok(nodes)
    }

    pub(crate) fn tree_root(&self, mut node: NodeSlot) -> Result<NodeSlot, DomError> {
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let index = self.must(node)?;
            if let Some(parent) = self.columns.parent[index] {
                node = parent;
                continue;
            }
            return Ok(node);
        }
        Err(DomError::InvalidNode)
    }

    pub(crate) fn shadow_chain_contains(
        &self,
        ancestor: NodeSlot,
        mut node: NodeSlot,
    ) -> Result<bool, DomError> {
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            if node == ancestor {
                return Ok(true);
            }
            let index = self.must(node)?;
            if let Some(parent) = self.columns.parent[index] {
                node = parent;
                continue;
            }
            if self.columns.kind[index] == NodeKind::ShadowRoot
                && let Some(host) = self.columns.host[index]
            {
                node = host;
                continue;
            }
            return Ok(false);
        }
        Err(DomError::InvalidNode)
    }

    pub(super) fn create_node(&mut self, kind: NodeKind) -> Result<NodeSlot, DomError> {
        let slot = {
            let mut allocator = self.slots.lock().map_err(|_| DomError::Poisoned)?;
            allocator.allocate()?
        };
        if let Err(error) = self.finish_node(slot, kind) {
            let _ = self.heap.collect_minor();
            if let Ok(mut allocator) = self.slots.lock()
                && allocator.is_live(slot)
            {
                allocator.release(slot);
            }
            return Err(error);
        }
        Ok(slot)
    }

    fn finish_node(&mut self, slot: NodeSlot, kind: NodeKind) -> Result<(), DomError> {
        let index = slot.index();
        self.columns.grow(index)?;
        self.indexes.grow(index);
        self.grow_side_tables(index)?;
        let root = self.heap.mutate(|mut scope| {
            let cell = GcHeap::alloc_dom_node(&mut scope, slot, ())?;
            scope.root(cell)
        })?;
        self.columns.generation[index] = slot.generation();
        self.columns.kind[index] = kind;
        self.wrappers[index] = Some(root);
        Ok(())
    }

    fn grow_side_tables(&mut self, index: usize) -> Result<(), DomError> {
        let Some(len) = index.checked_add(1) else {
            return Err(DomError::Capacity);
        };
        if self.listeners.len() < len {
            self.listeners.resize_with(len, Vec::new);
        }
        if self.registrations.len() < len {
            self.registrations.resize_with(len, Vec::new);
        }
        if self.wrappers.len() < len {
            self.wrappers.resize_with(len, || None);
        }
        Ok(())
    }

    pub(super) fn pre_insert(
        &mut self,
        parent: NodeSlot,
        node: NodeSlot,
        child: Option<NodeSlot>,
    ) -> Result<NodeSlot, DomError> {
        self.ensure_pre_insert(parent, node, child)?;
        let reference = if child == Some(node) {
            let index = self.must(node)?;
            self.columns.next[index]
        } else {
            child
        };
        self.insert_node(node, parent, reference, false)?;
        Ok(node)
    }

    /// Spec: WHATWG DOM §4.2.3, ensure pre-insert validity, with an empty
    /// `childrenToExclude` list because pre-insert passes « ».
    pub(crate) fn ensure_pre_insert(
        &self,
        parent: NodeSlot,
        node: NodeSlot,
        child: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        let parent_index = self.must(parent)?;
        let node_index = self.must(node)?;
        if !is_parent_kind(self.columns.kind[parent_index]) {
            return Err(DomError::HierarchyRequest);
        }
        if self.shadow_chain_contains(node, parent)? {
            return Err(DomError::HierarchyRequest);
        }
        let node_kind = self.columns.kind[node_index];
        let fragment_child_kinds = if node_kind == NodeKind::DocumentFragment {
            self.child_kinds(node)
        } else {
            Vec::new()
        };
        self.ensure_pre_insert_kinds(parent, child, node_kind, &fragment_child_kinds)
    }

    /// Ensure pre-insertion validity (WHATWG DOM §4.2.3) of a node of `source`
    /// into `parent` before `child` in this document, without adopting it
    /// first.
    ///
    /// The §5.6 "insert node into range" and `surroundContents` steps validate
    /// before the adopt that pre-insert itself performs, so a node that fails
    /// validation must still be in its original document afterwards. A node of
    /// another document is never a host-including inclusive ancestor of
    /// `parent`, so that check needs no cross-document walk.
    ///
    /// # Errors
    /// The same [`DomError::HierarchyRequest`] / [`DomError::NotFound`]
    /// outcomes as the same-document check.
    pub fn ensure_pre_insert_from(
        &self,
        parent: NodeSlot,
        child: Option<NodeSlot>,
        source: &Document,
        node: NodeSlot,
    ) -> Result<(), DomError> {
        let parent_index = self.must(parent)?;
        let node_index = source.must(node)?;
        if !is_parent_kind(self.columns.kind[parent_index]) {
            return Err(DomError::HierarchyRequest);
        }
        let node_kind = source.columns.kind[node_index];
        let fragment_child_kinds = if node_kind == NodeKind::DocumentFragment {
            source.child_kinds(node)
        } else {
            Vec::new()
        };
        self.ensure_pre_insert_kinds(parent, child, node_kind, &fragment_child_kinds)
    }

    /// The kinds of `node`'s children, in tree order.
    fn child_kinds(&self, node: NodeSlot) -> Vec<NodeKind> {
        self.children(node)
            .into_iter()
            .filter_map(|child| self.must(child).ok().map(|index| self.columns.kind[index]))
            .collect()
    }

    /// The kind-driven tail of ensure pre-insert validity, shared by the
    /// same-document and cross-document entry points: the reference-child
    /// check, the allowed node kinds, and the Document-parent constraints.
    fn ensure_pre_insert_kinds(
        &self,
        parent: NodeSlot,
        child: Option<NodeSlot>,
        node_kind: NodeKind,
        fragment_child_kinds: &[NodeKind],
    ) -> Result<(), DomError> {
        if let Some(child) = child {
            let child_index = self.must(child)?;
            if self.columns.parent[child_index] != Some(parent) {
                return Err(DomError::NotFound);
            }
        }
        if !matches!(
            node_kind,
            NodeKind::DocumentFragment
                | NodeKind::DocumentType
                | NodeKind::Element
                | NodeKind::Text
                | NodeKind::ProcessingInstruction
                | NodeKind::Comment
        ) {
            return Err(DomError::HierarchyRequest);
        }
        let parent_kind = self.columns.kind[self.must(parent)?];
        if parent_kind != NodeKind::Document {
            if node_kind == NodeKind::DocumentType {
                return Err(DomError::HierarchyRequest);
            }
            return Ok(());
        }
        match node_kind {
            NodeKind::Text => Err(DomError::HierarchyRequest),
            // "If node is a CharacterData node, then return." A comment or PI is allowed
            // anywhere under the document, including before the doctype, between the
            // doctype and the root, and after the root.
            NodeKind::ProcessingInstruction | NodeKind::Comment => Ok(()),
            NodeKind::DocumentType => self.ensure_doctype_document(parent, child),
            NodeKind::DocumentFragment => {
                self.ensure_fragment_document_kinds(parent, fragment_child_kinds, child)
            }
            NodeKind::Element => {
                if self.has_element_child(parent) {
                    return Err(DomError::HierarchyRequest);
                }
                self.reference_precedes_doctype(child)
            }
            NodeKind::Document | NodeKind::ShadowRoot | NodeKind::Vacant => {
                Err(DomError::HierarchyRequest)
            }
        }
    }

    /// The doctype branch of ensure pre-insert validity: one doctype, before the root.
    ///
    /// Spec: WHATWG DOM §4.2.3. A second doctype child, an insertion point after the
    /// root element, or an append when a root element exists is a hierarchy failure.
    fn ensure_doctype_document(
        &self,
        parent: NodeSlot,
        child: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        if self.has_doctype_child(parent) {
            return Err(DomError::HierarchyRequest);
        }
        match child {
            Some(child) => {
                if self.has_preceding_element(child)? {
                    return Err(DomError::HierarchyRequest);
                }
            }
            None => {
                if self.has_element_child(parent) {
                    return Err(DomError::HierarchyRequest);
                }
            }
        }
        Ok(())
    }

    /// The document-fragment branch of ensure pre-insert validity.
    ///
    /// Spec: WHATWG DOM §4.2.3. A fragment may acquire a doctype child only through
    /// this API, and this branch rejects that, so the fragment child counts here are
    /// elements and text. The fragment's child kinds arrive as values so a
    /// fragment of another document validates against this document's tree.
    fn ensure_fragment_document_kinds(
        &self,
        parent: NodeSlot,
        fragment_child_kinds: &[NodeKind],
        child: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        let mut elements = 0;
        for kind in fragment_child_kinds {
            match kind {
                NodeKind::Element => elements += 1,
                NodeKind::Text => return Err(DomError::HierarchyRequest),
                NodeKind::ProcessingInstruction
                | NodeKind::Comment
                | NodeKind::Document
                | NodeKind::DocumentType
                | NodeKind::DocumentFragment
                | NodeKind::ShadowRoot
                | NodeKind::Vacant => {}
            }
        }
        if elements > 1 {
            return Err(DomError::HierarchyRequest);
        }
        if elements == 0 {
            return Ok(());
        }
        if self.has_element_child(parent) {
            return Err(DomError::HierarchyRequest);
        }
        self.reference_precedes_doctype(child)
    }

    /// Whether inserting before `child` would place an element before a doctype.
    ///
    /// Spec: WHATWG DOM §4.2.3: "child is non-null and a doctype is following child"
    /// or "child is a doctype".
    fn reference_precedes_doctype(&self, child: Option<NodeSlot>) -> Result<(), DomError> {
        let Some(child) = child else {
            return Ok(());
        };
        let child_index = self.must(child)?;
        if self.columns.kind[child_index] == NodeKind::DocumentType {
            return Err(DomError::HierarchyRequest);
        }
        if self.has_following_doctype(child)? {
            return Err(DomError::HierarchyRequest);
        }
        Ok(())
    }

    fn has_element_child(&self, parent: NodeSlot) -> bool {
        self.children(parent).into_iter().any(|child| {
            self.must(child)
                .is_ok_and(|index| self.columns.kind[index] == NodeKind::Element)
        })
    }

    fn has_doctype_child(&self, parent: NodeSlot) -> bool {
        self.children(parent).into_iter().any(|child| {
            self.must(child)
                .is_ok_and(|index| self.columns.kind[index] == NodeKind::DocumentType)
        })
    }

    /// Whether any element sibling precedes `child`.
    fn has_preceding_element(&self, child: NodeSlot) -> Result<bool, DomError> {
        let mut cursor = self.previous_sibling(child)?;
        while let Some(node) = cursor {
            let index = self.must(node)?;
            if self.columns.kind[index] == NodeKind::Element {
                return Ok(true);
            }
            cursor = self.columns.previous[index];
        }
        Ok(false)
    }

    /// Whether any doctype sibling follows `child`.
    fn has_following_doctype(&self, child: NodeSlot) -> Result<bool, DomError> {
        let mut cursor = self.next_sibling(child)?;
        while let Some(node) = cursor {
            let index = self.must(node)?;
            if self.columns.kind[index] == NodeKind::DocumentType {
                return Ok(true);
            }
            cursor = self.columns.next[index];
        }
        Ok(false)
    }

    /// Spec: WHATWG DOM §4.2.3, insert. Slot assignment is absent.
    pub(super) fn insert_node(
        &mut self,
        node: NodeSlot,
        parent: NodeSlot,
        child: Option<NodeSlot>,
        suppress: bool,
    ) -> Result<(), DomError> {
        let nodes = if self
            .must(node)
            .is_ok_and(|index| self.columns.kind[index] == NodeKind::DocumentFragment)
        {
            self.children(node)
        } else {
            vec![node]
        };
        if nodes.is_empty() {
            return Ok(());
        }
        let fragment = self
            .must(node)
            .is_ok_and(|index| self.columns.kind[index] == NodeKind::DocumentFragment);
        if fragment {
            for child_node in &nodes {
                self.remove_node(*child_node, true)?;
            }
            self.queue_child_list(node, &[], &nodes, None, None);
        }
        self.live_range_pre_insert(parent, child, nodes.len())?;
        let previous = if let Some(reference) = child {
            let index = self.must(reference)?;
            self.columns.previous[index]
        } else {
            let index = self.must(parent)?;
            self.columns.last_child[index]
        };
        for inserted in nodes.clone() {
            let inserted_index = self.must(inserted)?;
            if self.columns.parent[inserted_index].is_some() {
                // Spec: WHATWG DOM §4.2.4 (adopt) — moving a node runs `remove`
                // *without* the suppress flag, so the old parent still queues its
                // removal record. Only a fragment's own children are suppressed
                // (step 4 of `insert`).
                self.remove_node(inserted, false)?;
            }
            self.link(parent, inserted, child)?;
            self.on_inserted(inserted)?;
            self.forms_inserted(inserted)?;
        }
        if !suppress {
            self.queue_child_list(parent, &nodes, &[], previous, child);
        }
        Ok(())
    }

    /// Spec: WHATWG DOM §4.2.3, remove.
    pub(crate) fn remove_node(&mut self, node: NodeSlot, suppress: bool) -> Result<(), DomError> {
        let index = self.must(node)?;
        let parent = self.columns.parent[index].ok_or(DomError::NotFound)?;
        let previous = self.columns.previous[index];
        let next = self.columns.next[index];
        let parent_connected = self.is_connected(parent)?;
        self.live_range_pre_remove(node)?;
        self.unlink(node)?;
        self.on_removed(node, parent_connected)?;
        self.forms_removed(node, parent)?;
        if !suppress {
            self.queue_child_list(parent, &[], &[node], previous, next);
        }
        Ok(())
    }

    pub(super) fn link(
        &mut self,
        parent: NodeSlot,
        node: NodeSlot,
        child: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        let parent_index = self.must(parent)?;
        let node_index = self.must(node)?;
        self.touch_tree();
        self.columns.parent[node_index] = Some(parent);
        if let Some(child) = child {
            let child_index = self.must(child)?;
            let previous = self.columns.previous[child_index];
            self.columns.next[node_index] = Some(child);
            self.columns.previous[node_index] = previous;
            self.columns.previous[child_index] = Some(node);
            if let Some(previous) = previous {
                let previous_index = self.must(previous)?;
                self.columns.next[previous_index] = Some(node);
            } else {
                self.columns.first_child[parent_index] = Some(node);
            }
        } else {
            let last = self.columns.last_child[parent_index];
            self.columns.next[node_index] = None;
            self.columns.previous[node_index] = last;
            if let Some(last) = last {
                let last_index = self.must(last)?;
                self.columns.next[last_index] = Some(node);
            } else {
                self.columns.first_child[parent_index] = Some(node);
            }
            self.columns.last_child[parent_index] = Some(node);
        }
        if self.indexes.is_in_doc_tree(parent_index)
            && self.columns.kind[node_index] != NodeKind::ShadowRoot
        {
            self.index_subtree_added(node);
        }
        self.record_delta(crate::DomDelta::ChildInserted {
            parent,
            node,
            before: child,
        });
        Ok(())
    }

    fn unlink(&mut self, node: NodeSlot) -> Result<(), DomError> {
        let index = self.must(node)?;
        self.touch_tree();
        if self.indexes.is_in_doc_tree(index) {
            self.index_subtree_removed(node);
        }
        let parent = self.columns.parent[index].take();
        let previous = self.columns.previous[index].take();
        let next = self.columns.next[index].take();
        if let Some(previous) = previous {
            let previous_index = self.must(previous)?;
            self.columns.next[previous_index] = next;
        } else if let Some(parent) = parent {
            let parent_index = self.must(parent)?;
            self.columns.first_child[parent_index] = next;
        }
        if let Some(next) = next {
            let next_index = self.must(next)?;
            self.columns.previous[next_index] = previous;
        } else if let Some(parent) = parent {
            let parent_index = self.must(parent)?;
            self.columns.last_child[parent_index] = previous;
        }
        if let Some(parent) = parent {
            self.record_delta(crate::DomDelta::ChildRemoved {
                parent,
                node,
                next_sibling: next,
            });
        }
        Ok(())
    }

    pub(crate) fn shadow_including_root(&self, mut node: NodeSlot) -> Result<NodeSlot, DomError> {
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let index = self.must(node)?;
            if let Some(parent) = self.columns.parent[index] {
                node = parent;
                continue;
            }
            if self.columns.kind[index] == NodeKind::ShadowRoot
                && let Some(host) = self.columns.host[index]
            {
                node = host;
                continue;
            }
            return Ok(node);
        }
        Err(DomError::InvalidNode)
    }

    /// Local name of an HTML element, or `None` for any other node.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when `node` is not a live node.
    pub fn html_local_name(&self, node: NodeSlot) -> Result<Option<&str>, DomError> {
        let index = self.must(node)?;
        if self.columns.kind[index] != NodeKind::Element
            || self.columns.namespace[index] != Some(Namespace::Html)
        {
            return Ok(None);
        }
        Ok(self.columns.local_name[index].as_deref())
    }

    pub(crate) fn node_slot(&self, index: usize) -> Option<NodeSlot> {
        let generation = *self.columns.generation.get(index)?;
        let index = u32::try_from(index).ok()?;
        Some(NodeSlot::new(index, generation))
    }

    pub(crate) fn require_element(&self, element: NodeSlot) -> Result<usize, DomError> {
        let index = self.must(element)?;
        if self.columns.kind[index] != NodeKind::Element {
            return Err(DomError::TypeMismatch);
        }
        Ok(index)
    }

    pub(super) fn attribute_name(&self, index: usize, name: &str) -> Result<String, DomError> {
        let stored = if self.columns.namespace[index] == Some(Namespace::Html) {
            ascii_lowercase(name)
        } else {
            name.to_owned()
        };
        if !valid_attribute_local_name(&stored) {
            return Err(DomError::InvalidCharacter);
        }
        Ok(stored)
    }

    fn index_subtree_added(&mut self, root: NodeSlot) {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            let Ok(index) = self.must(node) else {
                continue;
            };
            if self.columns.kind[index] == NodeKind::ShadowRoot
                || self.indexes.is_in_doc_tree(index)
            {
                continue;
            }
            self.indexes.set_in_doc_tree(index, true);
            if self.columns.kind[index] == NodeKind::Element {
                if let Some(tag_lower) = &self.columns.local_name_lower_atom[index] {
                    self.indexes.insert_tag(tag_lower, node);
                }
                if let Some(list) = &self.columns.attrs[index] {
                    if let Some(id) = &list.id {
                        self.indexes.insert_id(id, node);
                    }
                    for class in list.classes.iter() {
                        self.indexes.insert_class(class, node);
                    }
                }
            }
            let mut child = self.columns.first_child[index];
            while let Some(next_child) = child {
                stack.push(next_child);
                child = self
                    .must(next_child)
                    .ok()
                    .and_then(|ci| self.columns.next[ci]);
            }
        }
    }

    fn index_subtree_removed(&mut self, root: NodeSlot) {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            let Ok(index) = self.must(node) else {
                continue;
            };
            if !self.indexes.is_in_doc_tree(index) {
                continue;
            }
            self.indexes.set_in_doc_tree(index, false);
            if self.columns.kind[index] == NodeKind::Element {
                if let Some(tag_lower) = &self.columns.local_name_lower_atom[index] {
                    self.indexes.remove_tag(tag_lower, node);
                }
                if let Some(list) = &self.columns.attrs[index] {
                    if let Some(id) = &list.id {
                        self.indexes.remove_id(id, node);
                    }
                    for class in list.classes.iter() {
                        self.indexes.remove_class(class, node);
                    }
                }
            }
            let mut child = self.columns.first_child[index];
            while let Some(next_child) = child {
                stack.push(next_child);
                child = self
                    .must(next_child)
                    .ok()
                    .and_then(|ci| self.columns.next[ci]);
            }
        }
    }

    pub(super) fn replace_element_attrs(
        &mut self,
        element: NodeSlot,
        index: usize,
        entries: Vec<AttrEntry>,
    ) {
        self.touch_tree();
        let old = self.columns.attrs[index].take();
        let new = self.attr_store.intern(&mut self.atoms, entries);
        if self.indexes.is_in_doc_tree(index) {
            let old_id = old.as_deref().and_then(|list| list.id.as_ref());
            let new_id = new.as_deref().and_then(|list| list.id.as_ref());
            if old_id != new_id {
                if let Some(prev) = old_id {
                    self.indexes.remove_id(prev, element);
                }
                if let Some(next) = new_id {
                    self.indexes.insert_id(next, element);
                }
            }
            let old_classes = old.as_deref().map(|list| list.classes.as_ref());
            let new_classes = new.as_deref().map(|list| list.classes.as_ref());
            if old_classes != new_classes {
                if let Some(prev) = old_classes {
                    for class in prev {
                        self.indexes.remove_class(class, element);
                    }
                }
                if let Some(next) = new_classes {
                    for class in next {
                        self.indexes.insert_class(class, element);
                    }
                }
            }
        }
        self.columns.attrs[index] = new;
    }

    pub(super) fn node_slot_at(&self, index: usize) -> Option<NodeSlot> {
        let generation = *self.columns.generation.get(index)?;
        Some(NodeSlot::new(u32::try_from(index).ok()?, generation))
    }

    pub(crate) fn attribute_at(&self, index: usize, name: &str) -> Option<&str> {
        self.columns
            .attrs
            .get(index)?
            .as_deref()?
            .value_by_qualified_name(&self.atoms, name)
    }

    /// Attribute value by `(namespace, local name)` identity.
    pub(crate) fn attribute_ns_at(
        &self,
        index: usize,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Option<&str> {
        self.columns
            .attrs
            .get(index)?
            .as_deref()?
            .value_by_ns_local(&self.atoms, namespace, local_name)
    }

    pub(crate) fn attribute_local_at(&self, index: usize, local_name: &str) -> Option<&str> {
        self.columns
            .attrs
            .get(index)?
            .as_deref()?
            .value_by_local_name(&self.atoms, local_name)
    }

    pub(super) fn write_attribute(
        &mut self,
        index: usize,
        name: &str,
        value: &str,
    ) -> Result<(), DomError> {
        self.write_attribute_ns(index, None, None, name, value)
    }

    /// Position, current value, and local name of the first attribute whose
    /// qualified name is `name`.
    pub(super) fn locate_attribute_by_qualified_name(
        &self,
        index: usize,
        name: &str,
    ) -> Option<(usize, String, String)> {
        let list = self.columns.attrs.get(index)?.as_deref()?;
        list.entries
            .iter()
            .position(|attr| attr.name.eq_str(&self.atoms, name))
            .map(|offset| {
                let entry = &list.entries[offset];
                (
                    offset,
                    entry.value.to_string(),
                    entry.local_name.as_str(&self.atoms).to_owned(),
                )
            })
    }

    pub(super) fn update_attribute_at_offset(
        &mut self,
        element: NodeSlot,
        index: usize,
        offset: usize,
        value: &str,
    ) {
        let Some(existing) = self.columns.attrs[index].as_deref() else {
            return;
        };
        if existing
            .entries
            .get(offset)
            .is_some_and(|entry| entry.value.as_ref() == value)
        {
            return;
        }
        let mut entries = existing.entries.as_ref().to_vec();
        if let Some(entry) = entries.get_mut(offset) {
            entry.value = Arc::from(value);
        }
        self.replace_element_attrs(element, index, entries);
    }

    /// Writes one attribute by `(namespace, local name)` identity.
    ///
    /// Spec: WHATWG DOM §4.9, set an attribute value: an existing attribute
    /// keeps its position and prefix; otherwise a new one is appended.
    pub(super) fn write_attribute_ns(
        &mut self,
        index: usize,
        namespace: Option<&str>,
        prefix: Option<&str>,
        local_name: &str,
        value: &str,
    ) -> Result<(), DomError> {
        let element = self.node_slot_at(index).ok_or(DomError::InvalidNode)?;
        let mut entries = self.columns.attrs[index]
            .as_deref()
            .map(|list| list.entries.as_ref().to_vec())
            .unwrap_or_default();
        if let Some(existing) = entries.iter_mut().find(|attr| {
            attr.namespace.as_ref().map(|ns| ns.as_str(&self.atoms)) == namespace
                && attr.local_name.eq_str(&self.atoms, local_name)
        }) {
            if existing.value.as_ref() == value {
                return Ok(());
            }
            existing.value = Arc::from(value);
            self.replace_element_attrs(element, index, entries);
            return Ok(());
        }
        let entry = AttrEntry::new(&mut self.atoms, namespace, prefix, local_name, value);
        entries.push(entry);
        self.replace_element_attrs(element, index, entries);
        Ok(())
    }

    /// Copies the attribute list of one element onto another without records.
    /// Shares the immutable [`Arc<AttrList>`] directly when `to` has no attributes.
    pub(super) fn copy_attributes(&mut self, from: usize, to: usize) -> Result<(), DomError> {
        let Some(src) = self.columns.attrs[from].clone() else {
            return Ok(());
        };
        if self.columns.attrs[to].is_none() {
            let element = self.node_slot_at(to).ok_or(DomError::InvalidNode)?;
            if self.indexes.is_in_doc_tree(to) {
                if let Some(id) = &src.id {
                    self.indexes.insert_id(id, element);
                }
                for class in src.classes.iter() {
                    self.indexes.insert_class(class, element);
                }
            }
            self.columns.attrs[to] = Some(src);
            self.touch_tree();
            return Ok(());
        }
        let element = self.node_slot_at(to).ok_or(DomError::InvalidNode)?;
        let mut entries = self.columns.attrs[to]
            .as_deref()
            .map(|list| list.entries.as_ref().to_vec())
            .unwrap_or_default();
        for attr in src.entries.iter() {
            if let Some(existing) = entries
                .iter_mut()
                .find(|cur| cur.namespace == attr.namespace && cur.local_name == attr.local_name)
            {
                existing.value = Arc::clone(&attr.value);
            } else {
                entries.push(attr.clone());
            }
        }
        self.replace_element_attrs(element, to, entries);
        Ok(())
    }

    pub(super) fn take_attribute(
        &mut self,
        index: usize,
        name: &str,
    ) -> Result<Option<String>, DomError> {
        self.take_attribute_where(index, |atoms, attr| attr.name.eq_str(atoms, name))
    }

    pub(super) fn take_attribute_ns(
        &mut self,
        index: usize,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<Option<String>, DomError> {
        self.take_attribute_where(index, |atoms, attr| {
            attr.namespace.as_ref().map(|ns| ns.as_str(atoms)) == namespace
                && attr.local_name.eq_str(atoms, local_name)
        })
    }

    fn take_attribute_where(
        &mut self,
        index: usize,
        matches: impl Fn(&crate::storage::AtomInterner, &AttrEntry) -> bool,
    ) -> Result<Option<String>, DomError> {
        let Some(existing) = self.columns.attrs[index].as_deref() else {
            return Ok(None);
        };
        let Some(position) = existing
            .entries
            .iter()
            .position(|attr| matches(&self.atoms, attr))
        else {
            return Ok(None);
        };
        let old = existing.entries[position].value.to_string();
        let kept: Vec<AttrEntry> = existing
            .entries
            .iter()
            .enumerate()
            .filter(|(offset, _)| *offset != position)
            .map(|(_, attr)| attr.clone())
            .collect();
        let element = self.node_slot_at(index).ok_or(DomError::InvalidNode)?;
        self.replace_element_attrs(element, index, kept);
        Ok(Some(old))
    }

    #[allow(dead_code)]
    fn _assert_attr_list_send_sync() {
        fn check<T: Send + Sync>() {}
        check::<AttrList>();
    }

    pub(super) fn definition_disables_shadow(&self, name: &str) -> Result<bool, DomError> {
        let Some(&identifier) = self.definitions_by_name.get(name) else {
            return Ok(false);
        };
        let index = usize::try_from(identifier).map_err(|_| DomError::Capacity)?;
        Ok(self
            .definitions
            .get(index)
            .is_some_and(|definition| definition.disable_shadow))
    }
}

/// Maps an empty namespace URI to the null namespace.
///
/// Spec: WHATWG DOM §1.4 (`getAttributeNS`, `setAttributeNS`, and the namespace
/// equality rules).
pub(super) fn normalize_namespace(uri: Option<&str>) -> Option<&str> {
    uri.filter(|value| !value.is_empty())
}

/// Splits and validates a namespace and qualified name.
///
/// Spec: WHATWG DOM §1.4, validate and extract: an empty namespace is null, the
/// prefix is everything before the first U+003A COLON, the prefix must be a
/// valid namespace prefix, and the local name must satisfy the context
/// production. The namespace constraint checks then reject a prefix without a
/// namespace, the reserved `xml` prefix outside the XML namespace, and `xmlns`
/// outside (or alone inside) the XMLNS namespace.
pub(super) fn validate_qualified_name(
    uri: Option<&str>,
    qualified_name: &str,
    context: QualifiedNameContext,
) -> Result<(Option<String>, Option<String>, String), DomError> {
    let namespace = normalize_namespace(uri).map(str::to_owned);
    let (prefix, local_name) = match qualified_name.find(':') {
        Some(position) => {
            let prefix = &qualified_name[..position];
            if !valid_namespace_prefix(prefix) {
                return Err(DomError::InvalidCharacter);
            }
            (Some(prefix.to_owned()), &qualified_name[position + 1..])
        }
        None => (None, qualified_name),
    };
    let valid_local = match context {
        QualifiedNameContext::Element => valid_element_local_name(local_name),
        QualifiedNameContext::Attribute => valid_attribute_local_name(local_name),
    };
    if !valid_local {
        return Err(DomError::InvalidCharacter);
    }
    if prefix.is_some() && namespace.is_none() {
        return Err(DomError::Namespace);
    }
    if prefix.as_deref() == Some("xml") && namespace.as_deref() != Some(XML_NAMESPACE) {
        return Err(DomError::Namespace);
    }
    if (qualified_name == "xmlns" || prefix.as_deref() == Some("xmlns"))
        && namespace.as_deref() != Some(XMLNS_NAMESPACE)
    {
        return Err(DomError::Namespace);
    }
    if namespace.as_deref() == Some(XMLNS_NAMESPACE)
        && qualified_name != "xmlns"
        && prefix.as_deref() != Some("xmlns")
    {
        return Err(DomError::Namespace);
    }
    Ok((namespace, prefix, local_name.to_owned()))
}

fn is_parent_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Document | NodeKind::DocumentFragment | NodeKind::Element | NodeKind::ShadowRoot
    )
}

pub(super) fn embedder_cage() -> GcConfig {
    GcConfig {
        reserved_bytes: 64 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}
