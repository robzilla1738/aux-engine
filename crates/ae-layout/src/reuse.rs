//! Layout results one page's layouts hand on to the next.
//!
//! A page lays out again after every mutation a script then measures, and most of
//! its boxes are the same boxes. Layout is a function of the box subtree, the
//! constraint and the fonts, so the tables here are keyed by exactly those: a box
//! is identified by the interned content of its subtree, not by an address that
//! only one pass can vouch for.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::hash::{BuildHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_base::fast_hash::{FastHashMap, FastHashState};
use ae_style::computed::ComputedStyle;
use ae_text::{
    BaseDirection, FontQuery, FontSet, FontTuning, PackedShape, ShapedText, UnicodeBidi,
    shape_text_with_settings,
};

use crate::block::LaidBox;
use crate::cache::{InheritedKey, IntrinsicKey, LayoutKey};
use crate::error::LayoutError;
use crate::tree::{ElementNode, Node};
use crate::used::UsedStyle;

/// Identifies the content of one box subtree. Numbers are never reused.
pub(crate) type BoxId = u64;

/// Identifies the value of one computed style. Numbers are never reused.
type StyleId = u64;

/// The element, `::first-line` and `::marker` styles of one box.
type BoxStyles = [Option<StyleId>; 3];

/// Entries of the running layout and of the one before it. An entry the running
/// layout asks for moves over; what neither asked for is dropped, so a table
/// holds about as much as two layouts used.
struct Generations<K, V> {
    current: FastHashMap<K, V>,
    previous: FastHashMap<K, V>,
}

impl<K, V> Default for Generations<K, V> {
    fn default() -> Self {
        Self {
            current: FastHashMap::default(),
            previous: FastHashMap::default(),
        }
    }
}

impl<K: Eq + Hash + Copy, V> Generations<K, V> {
    fn get(&mut self, key: &K) -> Option<&V> {
        if let Some(kept) = self.previous.remove(key) {
            self.current.insert(*key, kept);
        }
        self.current.get(key)
    }

    fn insert(&mut self, key: K, value: V) {
        self.current.insert(key, value);
    }

    fn advance(&mut self) {
        self.previous = std::mem::take(&mut self.current);
    }
}

struct ShapeEntry {
    families: Vec<String>,
    weight: u16,
    italic: bool,
    /// `font-style: oblique <angle>` degrees as bits; `None` bits for
    /// `normal`/`italic` (CSS Fonts 4 §2.4).
    oblique_bits: Option<u64>,
    /// CSS `font-optical-sizing` (`opsz` from the used size when `true`).
    optical_sizing: bool,
    /// Whether italic requests may fall back to oblique faces (CSS Fonts 4 §5.2).
    italic_oblique_fallback: bool,
    stretch_bits: u64,
    size_bits: u64,
    direction: u8,
    unicode_bidi: u8,
    lang: Option<String>,
    tuning: FontTuning,
    variations: Vec<(String, u32)>,
    features: Vec<([u8; 4], u32)>,
    /// Packed, because this is what a page holds between its layouts.
    shaped: PackedShape,
}

impl ShapeEntry {
    fn new(query: &FontQuery, features: &BTreeMap<[u8; 4], u32>, shaped: PackedShape) -> Self {
        Self {
            families: query.families.clone(),
            weight: query.weight,
            italic: query.italic,
            oblique_bits: query.oblique_deg.map(f64::to_bits),
            optical_sizing: query.optical_sizing,
            italic_oblique_fallback: query.italic_oblique_fallback,
            stretch_bits: query.stretch.to_bits(),
            size_bits: query.size_px.to_bits(),
            direction: direction_tag(query.direction),
            unicode_bidi: bidi_tag(query.unicode_bidi),
            lang: query.lang.clone(),
            tuning: query.tuning.clone(),
            variations: query
                .variations
                .iter()
                .map(|(axis, val)| (axis.clone(), val.to_bits()))
                .collect(),
            features: features.iter().map(|(tag, val)| (*tag, *val)).collect(),
            shaped,
        }
    }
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
    let mut hasher = FastHashState::default().build_hasher();
    text.hash(&mut hasher);
    query.families.len().hash(&mut hasher);
    for family in &query.families {
        family.hash(&mut hasher);
    }
    query.weight.hash(&mut hasher);
    query.italic.hash(&mut hasher);
    query.oblique_deg.map(f64::to_bits).hash(&mut hasher);
    query.optical_sizing.hash(&mut hasher);
    query.italic_oblique_fallback.hash(&mut hasher);
    query.stretch.to_bits().hash(&mut hasher);
    query.size_px.to_bits().hash(&mut hasher);
    direction_tag(query.direction).hash(&mut hasher);
    bidi_tag(query.unicode_bidi).hash(&mut hasher);
    query.lang.hash(&mut hasher);
    query.tuning.hash(&mut hasher);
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
    entry.shaped.text() == text
        && entry.weight == query.weight
        && entry.italic == query.italic
        && entry.oblique_bits == query.oblique_deg.map(f64::to_bits)
        && entry.optical_sizing == query.optical_sizing
        && entry.italic_oblique_fallback == query.italic_oblique_fallback
        && entry.stretch_bits == query.stretch.to_bits()
        && entry.size_bits == query.size_px.to_bits()
        && entry.direction == direction_tag(query.direction)
        && entry.unicode_bidi == bidi_tag(query.unicode_bidi)
        && entry.lang == query.lang
        && entry.tuning == query.tuning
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

/// Content of one element box whose descendants are interned already.
struct BoxEntry {
    name: String,
    node: Option<NodeSlot>,
    styles: BoxStyles,
    children: Vec<ChildEntry>,
    id: BoxId,
}

enum ChildEntry {
    Text(String),
    Element(BoxId),
}

fn box_hash(element: &ElementNode<'_>, styles: &BoxStyles, children: &[BoxId]) -> u64 {
    let mut hasher = FastHashState::default().build_hasher();
    element.name.hash(&mut hasher);
    element.node.hash(&mut hasher);
    styles.hash(&mut hasher);
    let mut ids = children.iter();
    for child in &element.children {
        match child {
            Node::Text(text) => text.hash(&mut hasher),
            Node::Element(_) => ids.next().hash(&mut hasher),
        }
    }
    hasher.finish()
}

impl BoxEntry {
    fn matches(&self, element: &ElementNode<'_>, styles: &BoxStyles, children: &[BoxId]) -> bool {
        let mut ids = children.iter();
        self.styles == *styles
            && self.node == element.node
            && self.name == element.name
            && self.children.len() == element.children.len()
            && self
                .children
                .iter()
                .zip(&element.children)
                .all(|(kept, child)| match (kept, child) {
                    (ChildEntry::Text(kept), Node::Text(text)) => kept == text,
                    (ChildEntry::Element(kept), Node::Element(_)) => ids.next() == Some(kept),
                    _ => false,
                })
    }

    fn new(element: &ElementNode<'_>, styles: BoxStyles, children: &[BoxId], id: BoxId) -> Self {
        let mut ids = children.iter().copied();
        Self {
            name: element.name.to_owned(),
            node: element.node,
            styles,
            children: element
                .children
                .iter()
                .filter_map(|child| match child {
                    Node::Text(text) => Some(ChildEntry::Text((*text).to_owned())),
                    Node::Element(_) => ids.next().map(ChildEntry::Element),
                })
                .collect(),
            id,
        }
    }
}

/// Returns the entry `matches` accepts from the bucket of `hash`, moving it out of
/// the previous generation when only that one has it.
fn find_in_buckets<E>(
    generations: &mut Generations<u64, Vec<E>>,
    hash: u64,
    matches: impl Fn(&E) -> bool,
) -> Option<&E> {
    let found = generations
        .current
        .get(&hash)
        .and_then(|bucket| bucket.iter().position(&matches));
    let index = if let Some(index) = found {
        index
    } else {
        let bucket = generations.previous.get_mut(&hash)?;
        let kept = bucket.iter().position(&matches)?;
        let entry = bucket.swap_remove(kept);
        let current = generations.current.entry(hash).or_default();
        current.push(entry);
        current.len() - 1
    };
    generations.current.get(&hash)?.get(index)
}

/// A style the running layout borrows. Holding it keeps its address, by which it
/// is looked up, from being reused.
struct PinnedStyle {
    style: Arc<ComputedStyle>,
    /// Set once a box that has the style is interned.
    id: Option<StyleId>,
}

/// Whether used values were resolved with the page's font metrics (`ch`).
type UsedKey = (usize, InheritedKey, bool);

#[derive(Default)]
struct ReuseStore {
    /// The font set everything here was laid out with. Holding it keeps its
    /// address, by which it is recognized, from being reused.
    fonts: Option<Arc<FontSet>>,
    /// Whether the last layout read `shape-outside` images, which no key names.
    shape_images: bool,
    /// Styles whose addresses the keys may use, by address.
    pinned: Generations<usize, PinnedStyle>,
    /// The styles each element had, in the order of [`BoxStyles`]. A cascade that
    /// rewrites a style for one element makes a new copy every time; it keeps its
    /// number while the value is the same.
    element_styles: Generations<(NodeSlot, u8), (Arc<ComputedStyle>, StyleId)>,
    next_style: StyleId,
    shapes: Generations<u64, Vec<ShapeEntry>>,
    boxes: Generations<u64, Vec<BoxEntry>>,
    next_box: BoxId,
    used: Generations<UsedKey, Arc<UsedStyle>>,
    intrinsic: Generations<IntrinsicKey, (f64, f64)>,
    laid: Generations<LayoutKey, LaidBox>,
}

impl ReuseStore {
    /// The number of `style`, the `role`-th style of the box of `node`, or `None`
    /// when nothing pins its address.
    fn style_id(
        &mut self,
        node: Option<NodeSlot>,
        role: u8,
        style: &ComputedStyle,
    ) -> Option<StyleId> {
        let pinned = self
            .pinned
            .current
            .get_mut(&std::ptr::from_ref(style).addr())?;
        let key = node.map(|node| (node, role));
        let id = pinned.id.unwrap_or_else(|| {
            key.and_then(|key| self.element_styles.previous.get(&key))
                .filter(|(kept, _)| **kept == *style)
                .map_or_else(
                    || {
                        self.next_style = self.next_style.saturating_add(1);
                        self.next_style
                    },
                    |(_, id)| *id,
                )
        });
        pinned.id = Some(id);
        if let Some(key) = key {
            self.element_styles
                .insert(key, (Arc::clone(&pinned.style), id));
        }
        Some(id)
    }

    /// The numbers of the styles of `element`, or `None` when one is not pinned.
    fn box_styles(&mut self, element: &ElementNode<'_>) -> Option<BoxStyles> {
        let mut ids = [None; 3];
        let styles = [Some(element.style), element.first_line, element.marker];
        for ((role, id), style) in (0_u8..).zip(&mut ids).zip(styles) {
            if let Some(style) = style {
                *id = Some(self.style_id(element.node, role, style)?);
            }
        }
        Some(ids)
    }
}

/// Text, used values and item layouts one page's layouts hand on to the next.
///
/// Reuse never changes a result. Shaping depends on the text, the font query and
/// the font set; used values on the style and the inherited font; the layout of a
/// flex, grid, table or out-of-flow item on its box subtree and its constraint.
/// Each of those is a key here, and a different font set starts over. What two
/// layouts in a row did not use is dropped.
#[derive(Clone, Default)]
pub struct LayoutReuse {
    shared: Rc<RefCell<ReuseStore>>,
}

impl std::fmt::Debug for LayoutReuse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let store = self.shared.borrow();
        formatter
            .debug_struct("LayoutReuse")
            .field("shapes", &store.shapes.current.len())
            .field("shape_bytes", &self.retained_shape_bytes())
            .field("boxes", &store.boxes.current.len())
            .field("laid", &store.laid.current.len())
            .finish()
    }
}

impl LayoutReuse {
    /// Heap bytes of the shaping results kept for the next layout.
    #[must_use]
    pub fn retained_shape_bytes(&self) -> usize {
        let store = self.shared.borrow();
        [&store.shapes.current, &store.shapes.previous]
            .iter()
            .flat_map(|table| table.values().flatten())
            .map(|entry| entry.shaped.heap_bytes())
            .sum()
    }

    /// Starts one layout over `fonts` of a tree that borrows `styles`.
    ///
    /// A box with a style outside `styles` is laid out afresh: nothing would keep
    /// that style's address from naming another style in the next layout.
    pub(crate) fn begin(
        &self,
        fonts: &Arc<FontSet>,
        styles: impl IntoIterator<Item = Arc<ComputedStyle>>,
        shape_images: bool,
    ) {
        let mut store = self.shared.borrow_mut();
        let same_fonts = store
            .fonts
            .as_ref()
            .is_some_and(|kept| Arc::ptr_eq(kept, fonts));
        if !same_fonts {
            *store = ReuseStore {
                fonts: Some(Arc::clone(fonts)),
                next_box: store.next_box,
                next_style: store.next_style,
                ..ReuseStore::default()
            };
        }
        if shape_images || store.shape_images {
            store.intrinsic = Generations::default();
            store.laid = Generations::default();
        }
        store.shape_images = shape_images;
        store.shapes.advance();
        store.boxes.advance();
        store.used.advance();
        store.intrinsic.advance();
        store.laid.advance();
        store.element_styles.advance();
        store.pinned.advance();
        for style in styles {
            let address = Arc::as_ptr(&style).addr();
            if store.pinned.get(&address).is_none() {
                store
                    .pinned
                    .insert(address, PinnedStyle { style, id: None });
            }
        }
    }

    /// The number of the box subtree at `element`, whose child elements have the
    /// numbers `children`. Equal content gets an equal number, in this layout and
    /// the next.
    pub(crate) fn intern_box(&self, element: &ElementNode<'_>, children: &[BoxId]) -> BoxId {
        let mut store = self.shared.borrow_mut();
        let store = &mut *store;
        let id = store.next_box;
        let Some(styles) = store.box_styles(element) else {
            store.next_box = store.next_box.saturating_add(1);
            return id;
        };
        let hash = box_hash(element, &styles, children);
        if let Some(entry) = find_in_buckets(&mut store.boxes, hash, |entry: &BoxEntry| {
            entry.matches(element, &styles, children)
        }) {
            return entry.id;
        }
        store.next_box = store.next_box.saturating_add(1);
        let entry = BoxEntry::new(element, styles, children, id);
        store.boxes.current.entry(hash).or_default().push(entry);
        id
    }

    /// Whether the used values of `style` may be kept past this layout.
    pub(crate) fn pins(&self, style: usize) -> bool {
        self.shared.borrow().pinned.current.contains_key(&style)
    }

    pub(crate) fn used(
        &self,
        style: usize,
        inherited: InheritedKey,
        with_fonts: bool,
    ) -> Option<Arc<UsedStyle>> {
        let mut store = self.shared.borrow_mut();
        store.used.get(&(style, inherited, with_fonts)).cloned()
    }

    pub(crate) fn keep_used(
        &self,
        style: usize,
        inherited: InheritedKey,
        with_fonts: bool,
        used: Arc<UsedStyle>,
    ) {
        let mut store = self.shared.borrow_mut();
        store.used.insert((style, inherited, with_fonts), used);
    }

    pub(crate) fn intrinsic(&self, key: &IntrinsicKey) -> Option<(f64, f64)> {
        self.shared.borrow_mut().intrinsic.get(key).copied()
    }

    pub(crate) fn keep_intrinsic(&self, key: IntrinsicKey, size: (f64, f64)) {
        self.shared.borrow_mut().intrinsic.insert(key, size);
    }

    /// Reads the layout kept under `key`.
    pub(crate) fn laid<R>(&self, key: &LayoutKey, read: impl FnOnce(&LaidBox) -> R) -> Option<R> {
        self.shared.borrow_mut().laid.get(key).map(read)
    }

    pub(crate) fn keep_laid(&self, key: LayoutKey, laid: LaidBox) {
        self.shared.borrow_mut().laid.insert(key, laid);
    }

    pub(crate) fn shape(
        &self,
        text: &str,
        query: &FontQuery,
        fonts: &FontSet,
        features: &BTreeMap<[u8; 4], u32>,
    ) -> Result<Arc<ShapedText>, LayoutError> {
        let hash = shape_hash(text, query, features);
        let mut store = self.shared.borrow_mut();
        if let Some(entry) = find_in_buckets(&mut store.shapes, hash, |entry: &ShapeEntry| {
            entry_matches(entry, text, query, features)
        }) {
            return Ok(Arc::new(entry.shaped.unpack()));
        }
        let shaped = shape_text_with_settings(text, query, fonts, features)?;
        let entry = ShapeEntry::new(query, features, PackedShape::pack(&shaped));
        store.shapes.current.entry(hash).or_default().push(entry);
        Ok(Arc::new(shaped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(display: &str) -> Arc<ComputedStyle> {
        let mut properties = ae_style::PropertyMap::default();
        properties.insert(
            "display",
            ae_style::computed::PropertyValue::Keyword(display.to_owned()),
        );
        Arc::new(ComputedStyle {
            properties,
            ..ComputedStyle::default()
        })
    }

    fn fonts() -> Arc<FontSet> {
        Arc::new(FontSet::new(Vec::new()))
    }

    fn element<'a>(style: &'a ComputedStyle, text: &'a str) -> ElementNode<'a> {
        ElementNode {
            name: "p",
            style,
            node: Some(NodeSlot::new(7, 1)),
            first_line: None,
            marker: None,
            children: vec![Node::Text(text)],
        }
    }

    #[test]
    fn a_box_keeps_its_number_while_its_content_is_equal() {
        let (reuse, fonts) = (LayoutReuse::default(), fonts());
        let first = style("block");
        reuse.begin(&fonts, [Arc::clone(&first)], false);
        let id = reuse.intern_box(&element(&first, "text"), &[]);

        // A cascade may hand over an equal style at another address.
        let copy = style("block");
        reuse.begin(&fonts, [Arc::clone(&copy)], false);
        assert_eq!(reuse.intern_box(&element(&copy, "text"), &[]), id);

        let other = style("flex");
        reuse.begin(&fonts, [Arc::clone(&other), Arc::clone(&copy)], false);
        assert_ne!(reuse.intern_box(&element(&copy, "other"), &[]), id);
        assert_ne!(reuse.intern_box(&element(&other, "text"), &[]), id);
    }

    #[test]
    fn a_style_the_caller_does_not_hold_never_names_a_box() {
        let reuse = LayoutReuse::default();
        let style = style("block");
        reuse.begin(&fonts(), [], false);
        let node = element(&style, "text");
        assert_ne!(reuse.intern_box(&node, &[]), reuse.intern_box(&node, &[]));
        assert!(!reuse.pins(Arc::as_ptr(&style).addr()));
    }

    #[test]
    fn what_two_layouts_did_not_use_is_released() {
        let (reuse, fonts) = (LayoutReuse::default(), fonts());
        let dropped = style("block");
        reuse.begin(&fonts, [Arc::clone(&dropped)], false);
        let id = reuse.intern_box(&element(&dropped, "text"), &[]);
        for _ in 0..2 {
            reuse.begin(&fonts, [], false);
        }
        assert_eq!(Arc::strong_count(&dropped), 1);
        reuse.begin(&fonts, [Arc::clone(&dropped)], false);
        assert_ne!(reuse.intern_box(&element(&dropped, "text"), &[]), id);
    }

    #[test]
    fn another_font_set_starts_over() {
        let reuse = LayoutReuse::default();
        let style = style("block");
        reuse.begin(&fonts(), [Arc::clone(&style)], false);
        let id = reuse.intern_box(&element(&style, "text"), &[]);
        reuse.begin(&fonts(), [Arc::clone(&style)], false);
        assert_ne!(reuse.intern_box(&element(&style, "text"), &[]), id);
    }
}
