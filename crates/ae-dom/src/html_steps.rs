//! HTML insertion, removing, and attribute-change steps, plus update the rendering.
//!
//! Spec: WHATWG HTML, insertion steps, removing steps, and attribute change
//! steps, and the event loop's update the rendering. This document is fully
//! active and is not being parsed, so every insertion is outside the parser's
//! stack of open elements.
//!
//! Per-element steps for dialogs, details, and form owners live in those
//! modules and already run. The steps here are the shared ones: cryptographic
//! nonce, render-blocking elements, the document target, assigned access keys,
//! and clearing focus when the focused node is removed.
//!
//! Update the rendering runs the steps that do not need a layout box: pending
//! top-layer removal, one coalesced scroll event, animation-frame callbacks,
//! and focus fixup. Resize observers, intersection observers, media queries,
//! CSS animations, and paint are not reported as done.

use std::collections::{HashMap, VecDeque};

use ae_base::NodeSlot;

use crate::document::Document;
use crate::error::DomError;
use crate::types::EventInit;

#[derive(Debug)]
struct FrameRequest {
    id: u32,
    cancelled: bool,
}

/// Result of one update-the-rendering pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderingUpdate {
    /// The document had no rendering opportunity because a render-blocking element remains.
    pub blocked: bool,
    /// Animation-frame callbacks that ran, in queue order.
    pub animation_frames: Vec<u32>,
    /// A coalesced `scroll` event was fired at the document.
    pub scroll_fired: bool,
    /// The focused element was not focusable, so focus returned to the viewport.
    pub focus_fixed_up: bool,
    /// Modal dialogs removed from the top layer during this pass.
    pub top_layer_removed: Vec<NodeSlot>,
}

/// Shared HTML element and rendering state.
#[derive(Debug, Default)]
pub(crate) struct HtmlHooks {
    nonces: HashMap<NodeSlot, String>,
    access_keys: HashMap<NodeSlot, char>,
    render_blocking: Vec<NodeSlot>,
    fragment: Option<String>,
    target: Option<NodeSlot>,
    frames: VecDeque<FrameRequest>,
    next_frame: u32,
    scroll: (i32, i32),
    scroll_pending: bool,
    element_scrolls: HashMap<NodeSlot, (f32, f32)>,
    suppress_nonce: bool,
}

impl Document {
    /// `[[CryptographicNonce]]`. An element that has never had a nonce is empty.
    ///
    /// # Errors
    /// [`DomError::InvalidNode`] when `element` is stale.
    pub fn cryptographic_nonce(&self, element: NodeSlot) -> Result<String, DomError> {
        self.must(element)?;
        Ok(self
            .html_hooks
            .nonces
            .get(&element)
            .cloned()
            .unwrap_or_default())
    }

    /// The assigned access key, or `None` when the attribute is missing or starts with a space.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] when `element` is not an element.
    /// [`DomError::InvalidNode`] when the slot is stale.
    pub fn assigned_access_key(&self, element: NodeSlot) -> Result<Option<char>, DomError> {
        self.require_element(element)?;
        Ok(self.html_hooks.access_keys.get(&element).copied())
    }

    /// Whether update the rendering must skip this document.
    #[must_use]
    pub fn rendering_blocked(&self) -> bool {
        self.html_hooks
            .render_blocking
            .iter()
            .any(|slot| self.is_connected(*slot).unwrap_or(false) && self.must(*slot).is_ok())
    }

    /// The element indicated by the document URL fragment, if one is connected.
    #[must_use]
    pub fn target_element(&self) -> Option<NodeSlot> {
        self.html_hooks.target
    }

    /// Sets the document URL fragment used by internal resource links.
    ///
    /// `None` and `Some("")` select no target. Otherwise the target is the first
    /// connected element with that `id`, or else the first `a` element with that
    /// `name`.
    ///
    /// # Errors
    /// [`DomError::InvalidNode`] when walking the tree hits a stale slot.
    pub fn set_url_fragment(&mut self, fragment: Option<&str>) -> Result<(), DomError> {
        self.html_hooks.fragment = match fragment {
            Some(value) if !value.is_empty() => Some(value.to_owned()),
            _ => None,
        };
        self.recompute_target()
    }

    /// Queues an animation-frame callback and returns its id.
    ///
    /// Callbacks are records. [`Document::update_rendering`] runs the ones that
    /// were not cancelled, in order. There is no JavaScript closure.
    pub fn request_animation_frame(&mut self) -> u32 {
        self.html_hooks.next_frame = self.html_hooks.next_frame.saturating_add(1);
        let id = self.html_hooks.next_frame;
        self.html_hooks.frames.push_back(FrameRequest {
            id,
            cancelled: false,
        });
        id
    }

    /// Cancels a queued animation-frame callback. An unknown id does nothing.
    pub fn cancel_animation_frame(&mut self, id: u32) {
        if let Some(frame) = self
            .html_hooks
            .frames
            .iter_mut()
            .find(|frame| frame.id == id)
        {
            frame.cancelled = true;
        }
    }

    /// Records the document scroll offset. Repeated changes before the next
    /// rendering update coalesce into one `scroll` event.
    pub fn set_scroll_offset(&mut self, x: i32, y: i32) {
        if self.html_hooks.scroll != (x, y) {
            self.html_hooks.scroll = (x, y);
            self.html_hooks.scroll_pending = true;
            self.touch_state();
        }
    }

    /// The scroll offset last stored by [`Document::set_scroll_offset`].
    #[must_use]
    pub fn scroll_offset(&self) -> (i32, i32) {
        self.html_hooks.scroll
    }

    /// Sets the CSS-pixel scroll offset `(scrollLeft, scrollTop)` for a nested
    /// scroll container element (`overflow: auto | scroll | hidden`).
    ///
    /// Non-finite values are ignored; negative values clamp to `0.0`. Setting
    /// `(0.0, 0.0)` clears the stored entry.
    ///
    /// Spec: CSSOM View §7 (`Element.scrollLeft`, `Element.scrollTop`);
    /// CSS Overflow 3 §3.
    pub fn set_element_scroll_offset(&mut self, element: NodeSlot, x: f32, y: f32) {
        let sx = if x.is_finite() { x.max(0.0) } else { 0.0 };
        let sy = if y.is_finite() { y.max(0.0) } else { 0.0 };
        let previous = if sx == 0.0 && sy == 0.0 {
            self.html_hooks.element_scrolls.remove(&element)
        } else {
            self.html_hooks.element_scrolls.insert(element, (sx, sy))
        };
        if previous != Some((sx, sy)) && !(sx == 0.0 && sy == 0.0 && previous.is_none()) {
            self.touch_state();
        }
    }

    /// Returns the stored CSS-pixel scroll offset `(scrollLeft, scrollTop)` for
    /// `element`, defaulting to `(0.0, 0.0)`.
    #[must_use]
    pub fn element_scroll_offset(&self, element: NodeSlot) -> (f32, f32) {
        self.html_hooks
            .element_scrolls
            .get(&element)
            .copied()
            .unwrap_or((0.0, 0.0))
    }

    /// Returns all non-zero nested element scroll offsets in CSS pixels.
    #[must_use]
    pub fn element_scroll_offsets(&self) -> &HashMap<NodeSlot, (f32, f32)> {
        &self.html_hooks.element_scrolls
    }

    /// Runs update the rendering for this document.
    ///
    /// A render-blocking `style`, `script`, or stylesheet `link` that is still
    /// connected consumes the rendering opportunity. Nothing else in this pass
    /// runs, including animation frames and pending top-layer removal.
    ///
    /// # Errors
    /// [`DomError::InvalidNode`] when a queued scroll or focus target is stale.
    pub fn update_rendering(&mut self) -> Result<RenderingUpdate, DomError> {
        if self.rendering_blocked() {
            return Ok(RenderingUpdate {
                blocked: true,
                animation_frames: Vec::new(),
                scroll_fired: false,
                focus_fixed_up: false,
                top_layer_removed: Vec::new(),
            });
        }
        let top_layer_removed = self.process_top_layer_removals();
        let scroll_fired = if self.html_hooks.scroll_pending {
            self.html_hooks.scroll_pending = false;
            self.dispatch(
                self.root(),
                "scroll",
                EventInit {
                    bubbles: false,
                    cancelable: false,
                    composed: false,
                },
            )?;
            true
        } else {
            false
        };
        let queued: Vec<FrameRequest> = self.html_hooks.frames.drain(..).collect();
        let animation_frames = queued
            .into_iter()
            .filter(|frame| !frame.cancelled)
            .map(|frame| frame.id)
            .collect();
        let focus_fixed_up = self.fix_up_focus()?;
        Ok(RenderingUpdate {
            blocked: false,
            animation_frames,
            scroll_fired,
            focus_fixed_up,
            top_layer_removed,
        })
    }

    pub(crate) fn html_inserted(&mut self, node: NodeSlot) -> Result<(), DomError> {
        for current in self.preorder(node) {
            if !self.is_connected(current)? || self.html_local_name(current)?.is_none() {
                continue;
            }
            self.adopt_nonce(current)?;
            if self.potentially_render_blocking(current)?
                && !self.html_hooks.render_blocking.contains(&current)
            {
                self.html_hooks.render_blocking.push(current);
            }
        }
        self.recompute_target()
    }

    pub(crate) fn html_removed(&mut self, node: NodeSlot) -> Result<(), DomError> {
        if self
            .focused_element
            .is_some_and(|focused| self.node_inside(focused, node))
        {
            self.focused_element = None;
        }
        for current in self.preorder(node) {
            self.html_hooks
                .render_blocking
                .retain(|slot| *slot != current);
            self.html_hooks.nonces.remove(&current);
            self.html_hooks.access_keys.remove(&current);
            self.html_hooks.element_scrolls.remove(&current);
        }
        if self
            .html_hooks
            .target
            .is_some_and(|target| self.node_inside(target, node))
        {
            self.recompute_target()?;
        }
        Ok(())
    }

    pub(crate) fn html_attribute_changed(
        &mut self,
        element: NodeSlot,
        name: &str,
        _old_value: Option<&str>,
        new_value: Option<&str>,
    ) -> Result<(), DomError> {
        if self.html_local_name(element)?.is_none() {
            return Ok(());
        }
        if name == "nonce" && !self.html_hooks.suppress_nonce {
            match new_value {
                Some(value) if !value.is_empty() => {
                    self.html_hooks.nonces.insert(element, value.to_owned());
                }
                _ => {
                    self.html_hooks.nonces.remove(&element);
                }
            }
        }
        if name == "accesskey" {
            self.update_access_key(element)?;
        }
        if name == "blocking" || name == "rel" {
            self.unblock_render_blocking_if_needed(element)?;
        }
        if name == "id" || (name == "name" && self.html_local_name(element)? == Some("a")) {
            self.recompute_target()?;
        }
        Ok(())
    }

    fn adopt_nonce(&mut self, element: NodeSlot) -> Result<(), DomError> {
        let Some(value) = self.attribute(element, "nonce")? else {
            return Ok(());
        };
        if value.is_empty() {
            self.html_hooks.nonces.remove(&element);
            return Ok(());
        }
        self.html_hooks.nonces.insert(element, value.to_owned());
        self.html_hooks.suppress_nonce = true;
        let result = self.set_attribute(element, "nonce", "");
        self.html_hooks.suppress_nonce = false;
        result
    }

    fn update_access_key(&mut self, element: NodeSlot) -> Result<(), DomError> {
        let assigned = self.attribute(element, "accesskey")?.and_then(|value| {
            let key = value.chars().next()?;
            (key != ' ').then_some(key)
        });
        match assigned {
            Some(key) => {
                self.html_hooks.access_keys.insert(element, key);
            }
            None => {
                self.html_hooks.access_keys.remove(&element);
            }
        }
        Ok(())
    }

    fn unblock_render_blocking_if_needed(&mut self, element: NodeSlot) -> Result<(), DomError> {
        if self.html_hooks.render_blocking.contains(&element)
            && !self.potentially_render_blocking(element)?
        {
            self.html_hooks
                .render_blocking
                .retain(|slot| *slot != element);
        }
        Ok(())
    }

    fn potentially_render_blocking(&self, element: NodeSlot) -> Result<bool, DomError> {
        let Some(name) = self.html_local_name(element)? else {
            return Ok(false);
        };
        let candidate = match name {
            "style" | "script" => true,
            "link" => self.tokens_include(element, "rel", "stylesheet")?,
            _ => false,
        };
        if !candidate {
            return Ok(false);
        }
        self.tokens_include(element, "blocking", "render")
    }

    fn tokens_include(&self, element: NodeSlot, name: &str, token: &str) -> Result<bool, DomError> {
        let Some(value) = self.attribute(element, name)? else {
            return Ok(false);
        };
        Ok(value
            .split_ascii_whitespace()
            .any(|part| part.eq_ignore_ascii_case(token)))
    }

    fn recompute_target(&mut self) -> Result<(), DomError> {
        let Some(fragment) = self.html_hooks.fragment.clone() else {
            self.html_hooks.target = None;
            return Ok(());
        };
        let mut named = None;
        for node in self.preorder(self.root()) {
            if !self.is_connected(node)? || self.html_local_name(node)?.is_none() {
                continue;
            }
            if self.attribute(node, "id")? == Some(fragment.as_str()) {
                self.html_hooks.target = Some(node);
                return Ok(());
            }
            if named.is_none()
                && self.html_local_name(node)? == Some("a")
                && self.attribute(node, "name")? == Some(fragment.as_str())
            {
                named = Some(node);
            }
        }
        self.html_hooks.target = named;
        Ok(())
    }

    fn fix_up_focus(&mut self) -> Result<bool, DomError> {
        let Some(focused) = self.focused_element else {
            return Ok(false);
        };
        if self.must(focused).is_err()
            || !self.is_connected(focused)?
            || !self.is_focusable(focused)?
        {
            self.focused_element = None;
            return Ok(true);
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_scroll_offset_clamps_clears_zero_and_cleans_up_on_removal()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut doc = Document::new()?;
        let root = doc.root();
        let html = doc.create_element("html")?;
        let body = doc.create_element("body")?;
        let scroller = doc.create_element("div")?;
        doc.append_child(root, html)?;
        doc.append_child(html, body)?;
        doc.append_child(body, scroller)?;

        assert_eq!(doc.element_scroll_offset(scroller), (0.0, 0.0));
        assert!(doc.element_scroll_offsets().is_empty());

        // Negative and non-finite inputs clamp to 0.0.
        doc.set_element_scroll_offset(scroller, 12.5, 48.0);
        assert_eq!(doc.element_scroll_offset(scroller), (12.5, 48.0));

        doc.set_element_scroll_offset(scroller, -10.0, f32::NAN);
        assert_eq!(doc.element_scroll_offset(scroller), (0.0, 0.0));
        assert!(doc.element_scroll_offsets().is_empty());

        // Removing a scrolled element drops its stored scroll offset.
        doc.set_element_scroll_offset(scroller, 0.0, 90.0);
        assert_eq!(doc.element_scroll_offsets().len(), 1);
        doc.remove_child(body, scroller)?;
        assert_eq!(doc.element_scroll_offset(scroller), (0.0, 0.0));
        assert!(doc.element_scroll_offsets().is_empty());
        Ok(())
    }
}
