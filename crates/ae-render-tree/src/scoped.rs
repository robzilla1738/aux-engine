//! Shadow-aware cascade and slot assignment for the flattened rendering tree.
//!
//! Spec: WHATWG DOM §4.2.2.4 (finding slots and slottables), CSS Scoping §3.1
//! (shadow selectors) and §4 (flattened element tree).

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_css::stylesheet::Stylesheet;
use ae_dom::{Document, DomError, PartAssignments, SlotAssignments};
use ae_style::StyleResolver;
use ae_style::resolver::{PartStyle, SlotStyle};

use super::element::{DomElement, FactCache};
use super::{KeptStyles, RenderTree, StyleBuilder, StyleMap};

impl StyleMap {
    /// Assigned children in light-tree order. An empty slice means the
    /// slot's own fallback children participate in layout.
    #[must_use]
    pub fn assigned_nodes(&self, slot: NodeSlot) -> &[NodeSlot] {
        self.assignments.get(&slot).map_or(&[], Vec::as_slice)
    }
}

/// Options controlling scoped cascade passes (CSSOM `:visited` privacy,
/// two-pass `@container` size resolution, and the CSS animation clock).
#[derive(Debug, Clone, Default)]
pub struct ScopedBuildOptions {
    /// When `true` (`getComputedStyle` / `computedStyleMap`), `:visited` links
    /// evaluate as unvisited per CSS Selectors 4 §8.2 / CSS Color 4 §14.2.
    pub suppress_visited: bool,
    /// Measured query container content boxes keyed by originating [`NodeSlot`].
    pub container_boxes: HashMap<NodeSlot, ae_style::ContainerBox>,
    /// Document timeline time for CSS animations, in milliseconds since the
    /// time origin. Defaults to `0.0`, which samples every running animation at
    /// its first frame.
    ///
    /// Spec: CSS Animations 1 §4.9 — an animation advances on the document
    /// timeline of the document that owns it. A rendering host passes the clock
    /// its event loop advanced, so paint, hit-testing, and `getComputedStyle`
    /// observe the same animated value (CSS Transitions 2 §2.3 already
    /// samples this same timeline inside the cascade); callers that want a
    /// frozen origin leave the default.
    pub animation_time_ms: f64,
}

/// Resolvers one page's cascades hand on to the next.
///
/// A page cascades again after every mutation a script then measures, over
/// sheets that rarely change. A resolver kept here still holds the rule index of
/// each sheet and the styles it shared, so the next cascade repeats only the
/// matching and the styles whose inputs changed. Reuse never changes a result: a
/// scope whose sheets or media environment differ gets a new resolver.
#[derive(Debug, Default)]
pub struct CascadeCache {
    /// Resolver of the document (`None`) and of each shadow host's tree.
    scopes: HashMap<Option<NodeSlot>, StyleResolver>,
    /// What finishing the last cascade kept.
    finished: KeptStyles,
    /// Whether the last full cascade saw any shadow roots.
    has_shadow_roots: bool,
    /// Whether the last full cascade suppressed `:visited`.
    last_suppress_visited: bool,
}

impl CascadeCache {
    pub(crate) const fn has_shadow_roots(&self) -> bool {
        self.has_shadow_roots
    }

    pub(crate) const fn last_suppress_visited(&self) -> bool {
        self.last_suppress_visited
    }

    pub(crate) fn matches_doc_scope(
        &self,
        sheets: &[Arc<Stylesheet>],
        media: &MediaEnvironment,
        animation_time_ms: f64,
    ) -> bool {
        let clamped = if animation_time_ms.is_finite() {
            animation_time_ms.max(0.0)
        } else {
            return false;
        };
        self.scopes.get(&None).is_some_and(|resolver| {
            resolver.built_from(sheets, media)
                && resolver.animation_time_ms().total_cmp(&clamped).is_eq()
        })
    }

    pub(crate) fn take_matching(
        &mut self,
        host: Option<NodeSlot>,
        sheets: &[Arc<Stylesheet>],
        media: &MediaEnvironment,
    ) -> Option<StyleResolver> {
        let matches = self
            .scopes
            .get(&host)
            .is_some_and(|resolver| resolver.built_from(sheets, media));
        matches.then(|| self.scopes.remove(&host)).flatten()
    }

    pub(crate) fn restore(&mut self, host: Option<NodeSlot>, mut resolver: StyleResolver) {
        resolver.finish_pass();
        self.scopes.insert(host, resolver);
    }

    /// Takes the resolver kept for `host`, or builds one, for this cascade.
    fn take(
        &mut self,
        host: Option<NodeSlot>,
        sheets: &[Arc<Stylesheet>],
        media: &MediaEnvironment,
        animation_time_ms: f64,
    ) -> StyleResolver {
        let mut resolver = match self.scopes.remove(&host) {
            Some(kept) if kept.built_from(sheets, media) => kept,
            replaced => StyleResolver::with_reuse(sheets, media.clone(), replaced.as_ref()),
        };
        resolver.set_animation_time_ms(animation_time_ms);
        resolver
    }

    /// Keeps the resolvers of a finished cascade. Trees it did not visit are gone
    /// from the document, so theirs are dropped.
    fn keep(&mut self, mut scopes: HashMap<Option<NodeSlot>, StyleResolver>) {
        for resolver in scopes.values_mut() {
            resolver.finish_pass();
        }
        self.scopes = scopes;
    }
}

impl RenderTree {
    /// Builds styles for every tree scope. Keys in `shadow_sheets` are host
    /// elements. Each root has its own rule index, layer order and sharing
    /// cache. Parent styles cross the boundary for inheritance only.
    ///
    /// Spec: CSS Scoping §3.1–3.2, §4 and CSS Cascade 5 §6.1, §7.2.
    ///
    /// # Errors
    /// Returns a DOM error if the tree contains a stale or inconsistent link.
    pub fn build_scoped(
        document: &Document,
        sheets: &[Arc<Stylesheet>],
        shadow_sheets: &HashMap<NodeSlot, Vec<Arc<Stylesheet>>>,
        media: &MediaEnvironment,
    ) -> Result<StyleMap, DomError> {
        Self::build_scoped_with_options(
            document,
            sheets,
            shadow_sheets,
            media,
            ScopedBuildOptions::default(),
        )
    }

    /// Builds styles for every tree scope with explicit [`ScopedBuildOptions`].
    ///
    /// # Errors
    /// Returns a DOM error if the tree contains a stale or inconsistent link.
    pub fn build_scoped_with_options(
        document: &Document,
        sheets: &[Arc<Stylesheet>],
        shadow_sheets: &HashMap<NodeSlot, Vec<Arc<Stylesheet>>>,
        media: &MediaEnvironment,
        options: ScopedBuildOptions,
    ) -> Result<StyleMap, DomError> {
        Self::build_scoped_reusing(
            document,
            sheets,
            shadow_sheets,
            media,
            options,
            &mut CascadeCache::default(),
        )
    }

    /// [`RenderTree::build_scoped_with_options`] with the resolvers `reuse` kept
    /// from the previous cascade of the same page. The styles are the same as
    /// those of a cascade that starts from nothing.
    ///
    /// # Errors
    /// Returns a DOM error if the tree contains a stale or inconsistent link.
    pub fn build_scoped_reusing(
        document: &Document,
        sheets: &[Arc<Stylesheet>],
        shadow_sheets: &HashMap<NodeSlot, Vec<Arc<Stylesheet>>>,
        media: &MediaEnvironment,
        options: ScopedBuildOptions,
        reuse: &mut CascadeCache,
    ) -> Result<StyleMap, DomError> {
        let ScopedBuildOptions {
            suppress_visited,
            container_boxes,
            animation_time_ms,
        } = options;
        let cache = FactCache::with_options(
            SlotAssignments::collect(document, document.root())?,
            suppress_visited,
            container_boxes,
        );
        let part_assignments = PartAssignments::collect(document, document.root())?;
        let element = |node| DomElement::new(document, &cache, node);
        let mut builder = StyleBuilder::default();
        let mut scopes =
            HashMap::from([(None, reuse.take(None, sheets, media, animation_time_ms))]);
        document.visit_shadow_including_elements(|node, host| {
            let slot = cache.assignments.assigned_slot(node);
            // Keep the current resolver mutable while consulting the
            // separate rule index of each tree exposing this element.
            let mut outer = scopes.remove(&host).ok_or(DomError::InvalidNode)?;
            let mut assignments = Vec::new();
            for (exposing, owner) in cache.assignments.exposing_slots(node) {
                assignments.push(SlotStyle {
                    slot: element(exposing),
                    host: element(owner),
                    resolver: scopes.get(&Some(owner)).ok_or(DomError::InvalidNode)?,
                });
            }
            let mut parts = Vec::new();
            for exposure in part_assignments.exposures(node) {
                parts.push(PartStyle {
                    originating_host: element(exposure.host),
                    boundary_host: exposure.tree_host.map(element),
                    names: exposure.names.as_slice(),
                    resolver: scopes
                        .get(&exposure.tree_host)
                        .ok_or(DomError::InvalidNode)?,
                    depth: exposure.depth,
                    requires_host_selector: false,
                });
                // Spec: CSS Shadow 1 §5.4 & CSS Cascade 5 §6.1 — when a nested part
                // is forwarded via `exportparts` onto an ancestor shadow host, that
                // ancestor host's own shadow tree may also style the forwarded part
                // through `:host::part(...)` at that ancestor shadow tree's context depth.
                if Some(exposure.host) != host
                    && let Some(host_resolver) = scopes.get(&Some(exposure.host))
                {
                    parts.push(PartStyle {
                        originating_host: element(exposure.host),
                        boundary_host: Some(element(exposure.host)),
                        names: exposure.names.as_slice(),
                        resolver: host_resolver,
                        depth: exposure.depth.saturating_sub(1),
                        requires_host_selector: true,
                    });
                }
            }
            let inner = document.shadow_root_for_rendering(node)?.map(|_| {
                let sheets: &[_] = shadow_sheets.get(&node).map_or(&[], Vec::as_slice);
                let mut tree = reuse.take(Some(node), sheets, media, animation_time_ms);
                tree.set_font_scope(format!("__ae_ff_{}_", node.index()));
                tree.inherit_names_from(&outer);
                tree
            });
            // Shadow-including order resolves each slot before its assigned
            // light children. Selector combinators still see their DOM parents.
            let inherited = builder.inherited(document, node, slot, host)?;
            let resolved = outer.resolve_with_ancestors(
                &element(node),
                inherited,
                host.map(element).as_ref(),
                inner.as_ref(),
                &assignments,
                &parts,
                &|ancestor| builder.map.style(ancestor.slot).cloned(),
            );
            scopes.insert(host, outer);
            builder.insert(document, node, resolved)?;
            if let Some(tree) = inner {
                scopes.insert(Some(node), tree);
            }
            Ok(())
        })?;
        let has_shadow_roots = !shadow_sheets.is_empty() || scopes.len() > 1;
        reuse.keep(scopes);
        reuse.has_shadow_roots = has_shadow_roots;
        reuse.last_suppress_visited = suppress_visited;
        builder.map.assignments = cache.assignments.into_assigned_nodes();
        Ok(builder.finish(document, &mut reuse.finished))
    }
}
