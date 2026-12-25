//! Per-layout-pass memoization for intrinsic sizing, text shaping, and nested box layout.
//!
//! Nested Flexbox, CSS Grid, and table formatting frequently query the same subtree's
//! intrinsic widths and block dimensions multiple times per pass. Because the input
//! [`ElementNode`] tree is immutable for the duration of a [`crate::layout_with_break`]
//! call, every real input element address is pre-indexed once at pass entry and keyed
//! strictly by exact layout constraints so temporary wrapper boxes (anonymous blocks,
//! multicol slices) can never alias cached entries.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

use ae_style::computed::ComputedStyle;
use ae_text::{FontQuery, FontSet, ShapedText};

use crate::block::{BoxEnv, ItemLayout, LaidBox};
use crate::error::LayoutError;
use crate::reuse::{BoxId, LayoutReuse};
use crate::tree::{ElementNode, Node};
use crate::used::{Inherited, UsedStyle, resolve_with_fonts};

/// Fast non-cryptographic hasher for per-pass layout lookup keys.
#[derive(Default)]
pub(crate) struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn mix(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rem) = bytes.as_chunks::<8>();
        for arr in chunks {
            self.mix(u64::from_le_bytes(*arr));
        }
        if !rem.is_empty() {
            let mut tail = [0_u8; 8];
            tail[..rem.len()].copy_from_slice(rem);
            self.mix(u64::from_le_bytes(tail));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.mix(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.mix(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.mix(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.mix(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.mix(i as u64);
    }
}

pub(crate) type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
pub(crate) type FxHashSet<T> = HashSet<T, BuildHasherDefault<FxHasher>>;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct InheritedKey {
    font_size_bits: u64,
    font_weight: u16,
    root_font_size_bits: u64,
    root_metrics_bits: [u64; 4],
    is_root: bool,
    rtl: bool,
}

impl From<&Inherited> for InheritedKey {
    fn from(inherited: &Inherited) -> Self {
        Self {
            font_size_bits: inherited.font_size.to_bits(),
            font_weight: inherited.font_weight,
            root_font_size_bits: inherited.root_font_size.to_bits(),
            root_metrics_bits: inherited
                .root_metrics
                .map_or([0; 4], crate::used::RootMetrics::bits),
            is_root: inherited.is_root,
            rtl: inherited.direction == ae_text::BaseDirection::Rtl,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct IntrinsicKey {
    node_id: BoxId,
    kind: u8,
    inherited: InheritedKey,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct LayoutKey {
    node_id: BoxId,
    role: u8,
    /// Axis mapping of `shape-outside` images, which a vertical ancestor sets.
    shape_axes: crate::shape_image::ShapeAxes,
    available_inline_bits: u64,
    available_block_bits: Option<u64>,
    pct_inline_bits: u64,
    pct_block_bits: Option<u64>,
    forced_width_bits: Option<u64>,
    forced_height_bits: Option<u64>,
    inherited: InheritedKey,
}

type UsedMemo = FxHashMap<(usize, InheritedKey), Arc<UsedStyle>>;

/// Pass-local memoization tables shared across one [`crate::layout_with_break`] call.
#[derive(Default)]
pub(crate) struct LayoutCache {
    persistent_nodes: FxHashMap<usize, BoxId>,
    persistent_styles: FxHashSet<usize>,
    fonts: Option<FontSet>,
    /// Used values of styles that `reuse` cannot keep, resolved with the page's
    /// font metrics and without.
    used_memo: RefCell<UsedMemo>,
    fontless_memo: RefCell<UsedMemo>,
    reuse: LayoutReuse,
    shape_images: Arc<crate::shape_image::ShapeImageMap>,
}

impl LayoutCache {
    /// Indexes every persistent [`ElementNode`] address in `root` once before
    /// layout starts, retaining `fonts` for font-metric length resolution (`ch`).
    #[cfg(test)]
    pub(crate) fn for_tree_with_fonts(root: &ElementNode<'_>, fonts: Option<&FontSet>) -> Self {
        Self::for_tree_with_resources(
            root,
            fonts,
            Arc::new(crate::shape_image::ShapeImageMap::new()),
            LayoutReuse::default(),
        )
    }

    /// Indexes the tree and retains the page's decoded shape-image resources and
    /// what `reuse` holds from the page's last layout.
    pub(crate) fn for_tree_with_resources(
        root: &ElementNode<'_>,
        fonts: Option<&FontSet>,
        shape_images: Arc<crate::shape_image::ShapeImageMap>,
        reuse: LayoutReuse,
    ) -> Self {
        let mut persistent_nodes = FxHashMap::default();
        let mut persistent_styles = FxHashSet::default();
        index_tree(root, &mut persistent_nodes, &mut persistent_styles, &reuse);
        Self {
            persistent_nodes,
            persistent_styles,
            fonts: fonts.cloned(),
            used_memo: RefCell::default(),
            fontless_memo: RefCell::default(),
            reuse,
            shape_images,
        }
    }

    pub(crate) fn shape_image(
        &self,
        node: Option<ae_base::NodeSlot>,
    ) -> Option<&crate::shape_image::ShapeImage> {
        self.shape_images.get(&node?)
    }

    /// Resolves `style` with the page's font metrics (`ch`), once per style and
    /// inherited input.
    pub(crate) fn resolve_used(
        &self,
        style: &ComputedStyle,
        inherited: &Inherited,
    ) -> Result<Arc<UsedStyle>, LayoutError> {
        self.resolve_in(&self.used_memo, style, inherited, self.fonts.as_ref())
    }

    /// [`crate::used::resolve`], once per style and inherited input.
    pub(crate) fn resolve_fontless(
        &self,
        style: &ComputedStyle,
        inherited: &Inherited,
    ) -> Result<Arc<UsedStyle>, LayoutError> {
        self.resolve_in(&self.fontless_memo, style, inherited, None)
    }

    fn resolve_in(
        &self,
        memo: &RefCell<UsedMemo>,
        style: &ComputedStyle,
        inherited: &Inherited,
        fonts: Option<&FontSet>,
    ) -> Result<Arc<UsedStyle>, LayoutError> {
        let style_addr = std::ptr::from_ref(style).addr();
        if !self.persistent_styles.contains(&style_addr) {
            return Ok(Arc::new(resolve_with_fonts(style, inherited, fonts)?));
        }
        let inherited_key = InheritedKey::from(inherited);
        if self.reuse.pins(style_addr) {
            let with_fonts = fonts.is_some();
            if let Some(kept) = self.reuse.used(style_addr, inherited_key, with_fonts) {
                return Ok(kept);
            }
            let used = Arc::new(resolve_with_fonts(style, inherited, fonts)?);
            self.reuse
                .keep_used(style_addr, inherited_key, with_fonts, Arc::clone(&used));
            return Ok(used);
        }
        let key = (style_addr, inherited_key);
        if let Some(hit) = memo.borrow().get(&key) {
            return Ok(Arc::clone(hit));
        }
        let used = Arc::new(resolve_with_fonts(style, inherited, fonts)?);
        memo.borrow_mut().insert(key, Arc::clone(&used));
        Ok(used)
    }

    pub(crate) fn node_id(&self, element: &ElementNode<'_>) -> Option<BoxId> {
        let addr = std::ptr::from_ref(element).addr();
        self.persistent_nodes.get(&addr).copied()
    }

    pub(crate) fn get_intrinsic(
        &self,
        element: &ElementNode<'_>,
        kind: u8,
        inherited: &Inherited,
    ) -> Option<(BoxId, (f64, f64))> {
        let node_id = self.node_id(element)?;
        let key = IntrinsicKey {
            node_id,
            kind,
            inherited: InheritedKey::from(inherited),
        };
        self.reuse.intrinsic(&key).map(|size| (node_id, size))
    }

    pub(crate) fn insert_intrinsic(
        &self,
        node_id: BoxId,
        kind: u8,
        inherited: &Inherited,
        size: (f64, f64),
    ) {
        let key = IntrinsicKey {
            node_id,
            kind,
            inherited: InheritedKey::from(inherited),
        };
        self.reuse.keep_intrinsic(key, size);
    }

    pub(crate) fn layout_key(
        &self,
        element: &ElementNode<'_>,
        env: &BoxEnv<'_>,
        inherited: &Inherited,
        request: &ItemLayout,
    ) -> Option<LayoutKey> {
        if request.adopted.is_some() {
            return None;
        }
        let node_id = self.node_id(element)?;
        let block_basis = env.child_height_basis();
        Some(LayoutKey {
            node_id,
            role: request.role as u8,
            shape_axes: env.ctx.shape_axes,
            available_inline_bits: env.metrics.solved.content.to_bits(),
            available_block_bits: env.metrics.content_height.map(f64::to_bits),
            pct_inline_bits: request.percentage_inline_basis.to_bits(),
            pct_block_bits: block_basis.map(f64::to_bits),
            forced_width_bits: request.width.map(f64::to_bits),
            forced_height_bits: request.height.map(f64::to_bits),
            inherited: InheritedKey::from(inherited),
        })
    }

    pub(crate) fn get_layout(&self, key: &LayoutKey) -> Option<LaidBox> {
        self.reuse.laid(key, LaidBox::clone)
    }

    pub(crate) fn insert_layout(&self, key: LayoutKey, laid: LaidBox) {
        self.reuse.keep_laid(key, laid);
    }

    pub(crate) fn shape_text(
        &self,
        text: &str,
        query: &FontQuery,
        fonts: &FontSet,
        features: &BTreeMap<[u8; 4], u32>,
    ) -> Result<Arc<ShapedText>, LayoutError> {
        self.reuse.shape(text, query, fonts, features)
    }
}

fn index_tree(
    root: &ElementNode<'_>,
    map: &mut FxHashMap<usize, BoxId>,
    styles: &mut FxHashSet<usize>,
    reuse: &LayoutReuse,
) -> BoxId {
    enum Task<'a> {
        Enter(&'a ElementNode<'a>),
        Exit {
            element: &'a ElementNode<'a>,
            child_start: usize,
        },
    }

    let mut stack = vec![Task::Enter(root)];
    let mut results: Vec<BoxId> = Vec::new();
    while let Some(task) = stack.pop() {
        match task {
            Task::Enter(element) => {
                styles.insert(std::ptr::from_ref(element.style).addr());
                let child_start = results.len();
                stack.push(Task::Exit {
                    element,
                    child_start,
                });
                for child in element.children.iter().rev() {
                    if let Node::Element(nested) = child {
                        stack.push(Task::Enter(nested));
                    }
                }
            }
            Task::Exit {
                element,
                child_start,
            } => {
                let children = results.split_off(child_start);
                let id = reuse.intern_box(element, &children);
                map.insert(std::ptr::from_ref(element).addr(), id);
                results.push(id);
            }
        }
    }
    results.pop().unwrap_or_else(|| reuse.intern_box(root, &[]))
}

#[cfg(test)]
mod tests {
    use ae_style::computed::ComputedStyle;

    use super::*;

    fn elem<'a>(
        name: &'a str,
        style: &'a ComputedStyle,
        children: Vec<Node<'a>>,
    ) -> ElementNode<'a> {
        ElementNode {
            name,
            style,
            node: None,
            first_line: None,
            marker: None,
            children,
        }
    }

    #[test]
    fn layout_cache_isolates_non_persistent_nodes_and_reuses_persistent_styles()
    -> Result<(), LayoutError> {
        let persistent_style = ComputedStyle::default();
        let temp_style = ComputedStyle::default();
        let child = elem("span", &persistent_style, Vec::new());
        let root = elem("div", &persistent_style, vec![Node::Element(child)]);
        let cache = LayoutCache::for_tree_with_fonts(&root, None);
        let temp_node = elem("div", &temp_style, Vec::new());
        assert!(cache.node_id(&root).is_some());
        assert!(cache.node_id(&temp_node).is_none());

        let inherited = Inherited::root();
        let a = cache.resolve_used(root.style, &inherited)?;
        let b = match &root.children[0] {
            Node::Element(el) => cache.resolve_used(el.style, &inherited)?,
            Node::Text(_) => return Ok(()),
        };
        assert!(Arc::ptr_eq(&a, &b));
        let _ = cache.resolve_used(&temp_style, &inherited)?;
        assert_eq!(cache.used_memo.borrow().len(), 1);
        Ok(())
    }
}
