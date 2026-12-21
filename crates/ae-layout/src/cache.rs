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
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::sync::Arc;

use ae_style::computed::ComputedStyle;
use ae_text::{
    BaseDirection, FontQuery, FontSet, ShapedText, UnicodeBidi, shape_text_with_settings,
};

use crate::block::{BoxEnv, ItemLayout, LaidBox};
use crate::error::LayoutError;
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
    is_root: bool,
    rtl: bool,
}

impl From<&Inherited> for InheritedKey {
    fn from(inherited: &Inherited) -> Self {
        Self {
            font_size_bits: inherited.font_size.to_bits(),
            font_weight: inherited.font_weight,
            root_font_size_bits: inherited.root_font_size.to_bits(),
            is_root: inherited.is_root,
            rtl: inherited.direction == ae_text::BaseDirection::Rtl,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct IntrinsicKey {
    node_id: u32,
    kind: u8,
    inherited: InheritedKey,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct LayoutKey {
    node_id: u32,
    role: u8,
    available_inline_bits: u64,
    available_block_bits: Option<u64>,
    pct_inline_bits: u64,
    pct_block_bits: Option<u64>,
    forced_width_bits: Option<u64>,
    forced_height_bits: Option<u64>,
    inherited: InheritedKey,
}

struct ShapeEntry {
    text: String,
    families: Vec<String>,
    weight: u16,
    italic: bool,
    stretch_bits: u64,
    size_bits: u64,
    direction: u8,
    unicode_bidi: u8,
    lang: Option<String>,
    variations: Vec<(String, u32)>,
    features: Vec<([u8; 4], u32)>,
    shaped: Arc<ShapedText>,
}

const fn direction_tag(direction: BaseDirection) -> u8 {
    match direction {
        BaseDirection::Ltr => 0,
        BaseDirection::Rtl => 1,
    }
}

const fn bidi_tag(bidi: UnicodeBidi) -> u8 {
    match bidi {
        UnicodeBidi::Normal => 0,
        UnicodeBidi::Embed => 1,
        UnicodeBidi::Isolate => 2,
        UnicodeBidi::Override => 3,
        UnicodeBidi::IsolateOverride => 4,
        UnicodeBidi::Plaintext => 5,
    }
}

fn shape_hash(text: &str, query: &FontQuery, features: &BTreeMap<[u8; 4], u32>) -> u64 {
    let mut hasher = FxHasher::default();
    text.hash(&mut hasher);
    query.families.len().hash(&mut hasher);
    for family in &query.families {
        family.hash(&mut hasher);
    }
    query.weight.hash(&mut hasher);
    query.italic.hash(&mut hasher);
    query.stretch.to_bits().hash(&mut hasher);
    query.size_px.to_bits().hash(&mut hasher);
    direction_tag(query.direction).hash(&mut hasher);
    bidi_tag(query.unicode_bidi).hash(&mut hasher);
    query.lang.hash(&mut hasher);
    query.variations.len().hash(&mut hasher);
    for (axis, val) in &query.variations {
        axis.hash(&mut hasher);
        val.to_bits().hash(&mut hasher);
    }
    features.len().hash(&mut hasher);
    for (tag, val) in features {
        tag.hash(&mut hasher);
        val.hash(&mut hasher);
    }
    hasher.finish()
}

fn entry_matches(
    entry: &ShapeEntry,
    text: &str,
    query: &FontQuery,
    features: &BTreeMap<[u8; 4], u32>,
) -> bool {
    entry.text == text
        && entry.weight == query.weight
        && entry.italic == query.italic
        && entry.stretch_bits == query.stretch.to_bits()
        && entry.size_bits == query.size_px.to_bits()
        && entry.direction == direction_tag(query.direction)
        && entry.unicode_bidi == bidi_tag(query.unicode_bidi)
        && entry.lang == query.lang
        && entry.families == query.families
        && entry.variations.len() == query.variations.len()
        && entry
            .variations
            .iter()
            .zip(&query.variations)
            .all(|((ea, ev), (qa, qv))| ea == qa && *ev == qv.to_bits())
        && entry.features.len() == features.len()
        && entry
            .features
            .iter()
            .zip(features)
            .all(|((et, ev), (qt, qv))| et == qt && ev == qv)
}

/// Pass-local memoization tables shared across one [`crate::layout_with_break`] call.
#[derive(Default)]
pub(crate) struct LayoutCache {
    persistent_nodes: FxHashMap<usize, u32>,
    persistent_styles: FxHashSet<usize>,
    fonts: Option<FontSet>,
    used_memo: RefCell<FxHashMap<(usize, InheritedKey), Arc<UsedStyle>>>,
    intrinsic_memo: RefCell<FxHashMap<IntrinsicKey, (f64, f64)>>,
    layout_memo: RefCell<FxHashMap<LayoutKey, LaidBox>>,
    shape_memo: RefCell<FxHashMap<u64, Vec<ShapeEntry>>>,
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
        )
    }

    /// Indexes the tree and retains the page's decoded shape-image resources.
    pub(crate) fn for_tree_with_resources(
        root: &ElementNode<'_>,
        fonts: Option<&FontSet>,
        shape_images: Arc<crate::shape_image::ShapeImageMap>,
    ) -> Self {
        let mut persistent_nodes = FxHashMap::default();
        let mut persistent_styles = FxHashSet::default();
        let mut next_id = 0_u32;
        index_tree(
            root,
            &mut persistent_nodes,
            &mut persistent_styles,
            &mut next_id,
        );
        Self {
            persistent_nodes,
            persistent_styles,
            fonts: fonts.cloned(),
            used_memo: RefCell::new(FxHashMap::default()),
            intrinsic_memo: RefCell::new(FxHashMap::default()),
            layout_memo: RefCell::new(FxHashMap::default()),
            shape_memo: RefCell::new(FxHashMap::default()),
            shape_images,
        }
    }

    pub(crate) fn shape_image(
        &self,
        node: Option<ae_base::NodeSlot>,
    ) -> Option<&crate::shape_image::ShapeImage> {
        self.shape_images.get(&node?)
    }

    pub(crate) fn resolve_used(
        &self,
        style: &ComputedStyle,
        inherited: &Inherited,
    ) -> Result<Arc<UsedStyle>, LayoutError> {
        let style_addr = std::ptr::from_ref(style).addr();
        if !self.persistent_styles.contains(&style_addr) {
            return Ok(Arc::new(resolve_with_fonts(
                style,
                inherited,
                self.fonts.as_ref(),
            )?));
        }
        let key = (style_addr, InheritedKey::from(inherited));
        if let Some(hit) = self.used_memo.borrow().get(&key) {
            return Ok(Arc::clone(hit));
        }
        let used = Arc::new(resolve_with_fonts(style, inherited, self.fonts.as_ref())?);
        self.used_memo.borrow_mut().insert(key, Arc::clone(&used));
        Ok(used)
    }

    pub(crate) fn node_id(&self, element: &ElementNode<'_>) -> Option<u32> {
        let addr = std::ptr::from_ref(element).addr();
        self.persistent_nodes.get(&addr).copied()
    }

    pub(crate) fn get_intrinsic(
        &self,
        element: &ElementNode<'_>,
        kind: u8,
        inherited: &Inherited,
    ) -> Option<(u32, (f64, f64))> {
        let node_id = self.node_id(element)?;
        let key = IntrinsicKey {
            node_id,
            kind,
            inherited: InheritedKey::from(inherited),
        };
        self.intrinsic_memo
            .borrow()
            .get(&key)
            .copied()
            .map(|size| (node_id, size))
    }

    pub(crate) fn insert_intrinsic(
        &self,
        node_id: u32,
        kind: u8,
        inherited: &Inherited,
        size: (f64, f64),
    ) {
        let key = IntrinsicKey {
            node_id,
            kind,
            inherited: InheritedKey::from(inherited),
        };
        self.intrinsic_memo.borrow_mut().insert(key, size);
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
        self.layout_memo.borrow().get(key).cloned()
    }

    pub(crate) fn insert_layout(&self, key: LayoutKey, laid: LaidBox) {
        self.layout_memo.borrow_mut().insert(key, laid);
    }

    pub(crate) fn shape_text(
        &self,
        text: &str,
        query: &FontQuery,
        fonts: &FontSet,
        features: &BTreeMap<[u8; 4], u32>,
    ) -> Result<Arc<ShapedText>, LayoutError> {
        let hash = shape_hash(text, query, features);
        if let Some(hit) = self.shape_memo.borrow().get(&hash).and_then(|bucket| {
            bucket
                .iter()
                .find(|entry| entry_matches(entry, text, query, features))
                .map(|entry| Arc::clone(&entry.shaped))
        }) {
            return Ok(hit);
        }
        let shaped = Arc::new(shape_text_with_settings(text, query, fonts, features)?);
        let entry = ShapeEntry {
            text: text.to_owned(),
            families: query.families.clone(),
            weight: query.weight,
            italic: query.italic,
            stretch_bits: query.stretch.to_bits(),
            size_bits: query.size_px.to_bits(),
            direction: direction_tag(query.direction),
            unicode_bidi: bidi_tag(query.unicode_bidi),
            lang: query.lang.clone(),
            variations: query
                .variations
                .iter()
                .map(|(axis, val)| (axis.clone(), val.to_bits()))
                .collect(),
            features: features.iter().map(|(tag, val)| (*tag, *val)).collect(),
            shaped: Arc::clone(&shaped),
        };
        self.shape_memo
            .borrow_mut()
            .entry(hash)
            .or_default()
            .push(entry);
        Ok(shaped)
    }
}

fn index_tree(
    element: &ElementNode<'_>,
    map: &mut FxHashMap<usize, u32>,
    styles: &mut FxHashSet<usize>,
    next_id: &mut u32,
) {
    let addr = std::ptr::from_ref(element).addr();
    map.insert(addr, *next_id);
    styles.insert(std::ptr::from_ref(element.style).addr());
    *next_id = next_id.saturating_add(1);
    for child in &element.children {
        if let Node::Element(nested) = child {
            index_tree(nested, map, styles, next_id);
        }
    }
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
