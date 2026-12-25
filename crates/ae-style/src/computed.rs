//! Computed-style representation, custom properties, `var()` substitution, and inheritance.
//!
//! Spec: CSS Custom Properties Level 1 §2–§3 (var substitution, cycles, guaranteed-invalid),
//! CSS Cascade Level 4 §5–§6 (inherited/initial values), CSS Color Level 4 §5.

// Typed-value computation mirrors per-property spec definition tables; dense keyword
// matches and single-letter color channels follow spec notation directly.
#![allow(
    clippy::match_same_arms,
    clippy::wildcard_enum_match_arm,
    clippy::implicit_hasher,
    clippy::single_char_pattern
)]

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use ae_base::fast_hash::{FastHashMap, FastHashState};
use ae_css::color::{CssColor, Rgba, parse_color_from_values};
use ae_css::conditional::StyleQuery;
use ae_css::parser::{
    ComponentValue, RawDeclaration, serialize_component_values, trim_whitespace_slice,
};
use ae_css::tokenizer::Token;
use ae_css::values::{LengthPercentage, resolve_math_number_or_percentage};

use crate::generated_properties::{
    InvalidationClass, PROPERTY_SPECS, PropertyId, lookup_property_spec, property_spec_by_id,
};
use crate::properties::{canonical_display, ident_words};

/// Number of `u64` words required to hold one bit per generated [`PropertyId`].
const PROPERTY_BITSET_WORDS: usize = PROPERTY_SPECS.len().div_ceil(64);
/// Internal inherited custom property that carries an element's content language
/// (the `lang` attribute) from the cascade to shaping. It never reaches CSSOM.
pub const CONTENT_LANGUAGE_PROPERTY: &str = "--ae-content-language";

/// Cap on distinct hash buckets retained by the process-wide weak style-group interner.
const MAX_INTERNER_BUCKETS: usize = 65_536;
/// Bitmask with every [`StyleGroupKind`] marked canonical/interned.
const ALL_GROUPS_MASK: u8 = (1 << StyleGroupKind::COUNT) - 1;

/// Returns the canonical [`PropertyId`] for `name` (ASCII case-insensitive), if registered.
#[inline]
#[must_use]
pub fn property_id(name: &str) -> Option<PropertyId> {
    if let Some(spec) = lookup_property_spec(name) {
        return Some(spec.id);
    }
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        let lower = name.to_ascii_lowercase();
        return lookup_property_spec(&lower).map(|spec| spec.id);
    }
    None
}

/// Returns whether `id` inherits by default according to the generated property table.
#[inline]
#[must_use]
pub fn is_inherited_id(id: PropertyId) -> bool {
    property_spec_by_id(id).is_some_and(|spec| spec.inherited)
}

/// Shared property group partition used for `Arc`-interned [`PropertyMap`] storage.
///
/// Grouping inherited properties separately from layout, border/background, and effect
/// properties lets descendants share unchanged parent groups in `O(1)` via `Arc::clone`
/// and lets siblings with different per-element layout share common paint/font groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum StyleGroupKind {
    /// Inherited font and line-height metrics.
    InheritedFont = 0,
    /// Inherited color and color-scheme properties.
    InheritedColor = 1,
    /// Remaining inherited properties (text, list, visibility, direction, cursor).
    InheritedText = 2,
    /// Non-inherited layout properties.
    Layout = 3,
    /// Non-inherited background, border, and outline properties.
    BorderBackground = 4,
    /// Remaining non-inherited paint, compositor, and miscellaneous properties.
    Effects = 5,
}

impl StyleGroupKind {
    /// Total number of style groups.
    pub const COUNT: usize = 6;
    /// All style groups in index order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::InheritedFont,
        Self::InheritedColor,
        Self::InheritedText,
        Self::Layout,
        Self::BorderBackground,
        Self::Effects,
    ];
    /// Inherited style groups in index order.
    pub const INHERITED: [Self; 3] = [
        Self::InheritedFont,
        Self::InheritedColor,
        Self::InheritedText,
    ];

    /// Classifies `id` strictly from the generated [`PROPERTY_SPECS`] table.
    #[inline]
    #[must_use]
    pub fn of(id: PropertyId) -> Self {
        let Some(spec) = property_spec_by_id(id) else {
            return Self::Effects;
        };
        if spec.inherited {
            match spec.invalidation {
                InvalidationClass::Font => Self::InheritedFont,
                _ if is_color_property(spec.name)
                    || matches!(
                        spec.name,
                        "color-scheme" | "color-interpolation" | "color-interpolation-filters"
                    ) =>
                {
                    Self::InheritedColor
                }
                _ => Self::InheritedText,
            }
        } else {
            match spec.invalidation {
                InvalidationClass::Layout => Self::Layout,
                InvalidationClass::Paint
                    if spec.name.starts_with("background-")
                        || spec.name.starts_with("border-")
                        || spec.name.starts_with("outline-") =>
                {
                    Self::BorderBackground
                }
                _ => Self::Effects,
            }
        }
    }

    #[inline]
    const fn index(self) -> usize {
        self as usize
    }

    #[inline]
    const fn bit(self) -> u8 {
        1 << (self as u8)
    }
}

/// Immutable (copy-on-write) sorted storage for one [`StyleGroupKind`].
///
/// Keyed strictly by dense [`PropertyId`] with zero `String` keys.
#[derive(Debug, Clone)]
pub struct StyleGroup {
    entries: Vec<(PropertyId, PropertyValue)>,
}

impl PartialEq for StyleGroup {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl StyleGroup {
    fn new_empty() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    #[inline]
    fn find_index(&self, id: PropertyId) -> Result<usize, usize> {
        if self.entries.len() <= 8 {
            for (idx, (entry_id, _)) in self.entries.iter().enumerate() {
                match entry_id.cmp(&id) {
                    std::cmp::Ordering::Equal => return Ok(idx),
                    std::cmp::Ordering::Greater => return Err(idx),
                    std::cmp::Ordering::Less => {}
                }
            }
            Err(self.entries.len())
        } else {
            self.entries
                .binary_search_by_key(&id, |(entry_id, _)| *entry_id)
        }
    }

    #[inline]
    fn get(&self, id: PropertyId) -> Option<&PropertyValue> {
        self.find_index(id).ok().map(|idx| &self.entries[idx].1)
    }

    #[inline]
    fn get_mut(&mut self, id: PropertyId) -> Option<&mut PropertyValue> {
        self.find_index(id).ok().map(|idx| &mut self.entries[idx].1)
    }

    fn insert(&mut self, id: PropertyId, value: PropertyValue) -> Option<PropertyValue> {
        match self.find_index(id) {
            Ok(idx) => Some(std::mem::replace(&mut self.entries[idx].1, value)),
            Err(idx) => {
                self.entries.insert(idx, (id, value));
                None
            }
        }
    }

    fn remove(&mut self, id: PropertyId) -> Option<PropertyValue> {
        self.find_index(id)
            .ok()
            .map(|idx| self.entries.remove(idx).1)
    }

    fn merge_missing_from(&mut self, parent: &Self) {
        if parent.entries.is_empty() {
            return;
        }
        let mut merged = Vec::with_capacity(self.entries.len() + parent.entries.len());
        let mut ci = 0;
        let mut pi = 0;
        while ci < self.entries.len() && pi < parent.entries.len() {
            let (cid, _) = self.entries[ci];
            let (pid, _) = parent.entries[pi];
            match cid.cmp(&pid) {
                std::cmp::Ordering::Less => {
                    merged.push(self.entries[ci].clone());
                    ci += 1;
                }
                std::cmp::Ordering::Equal => {
                    merged.push(self.entries[ci].clone());
                    ci += 1;
                    pi += 1;
                }
                std::cmp::Ordering::Greater => {
                    merged.push(parent.entries[pi].clone());
                    pi += 1;
                }
            }
        }
        merged.extend_from_slice(&self.entries[ci..]);
        merged.extend_from_slice(&parent.entries[pi..]);
        self.entries = merged;
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<(PropertyId, PropertyValue)>()
            + self
                .entries
                .iter()
                .map(|(_, value)| match value {
                    PropertyValue::Keyword(kw) => kw.capacity(),
                    _ => 0,
                })
                .sum::<usize>()
    }
}

fn empty_group() -> Arc<StyleGroup> {
    static EMPTY: OnceLock<Arc<StyleGroup>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::new(StyleGroup::new_empty())))
}

#[inline]
fn canonical_f64_bits(value: f64) -> u64 {
    if value == 0.0 {
        0.0_f64.to_bits()
    } else {
        value.to_bits()
    }
}

#[inline]
fn canonical_f32_bits(value: f32) -> u32 {
    if value == 0.0 {
        0.0_f32.to_bits()
    } else {
        value.to_bits()
    }
}

fn hash_property_value(hasher: &mut impl Hasher, value: &PropertyValue) {
    match value {
        PropertyValue::Keyword(keyword) => {
            0_u8.hash(hasher);
            keyword.hash(hasher);
        }
        PropertyValue::Color(rgba) => {
            1_u8.hash(hasher);
            canonical_f32_bits(rgba.r).hash(hasher);
            canonical_f32_bits(rgba.g).hash(hasher);
            canonical_f32_bits(rgba.b).hash(hasher);
            canonical_f32_bits(rgba.a).hash(hasher);
        }
        PropertyValue::DynamicColor(color) => {
            2_u8.hash(hasher);
            format!("{color:?}").hash(hasher);
        }
        PropertyValue::LengthPercentage(lp) => {
            3_u8.hash(hasher);
            match lp {
                LengthPercentage::Length(number, unit) => {
                    0_u8.hash(hasher);
                    canonical_f64_bits(*number).hash(hasher);
                    std::mem::discriminant(unit).hash(hasher);
                }
                LengthPercentage::Percentage(number) => {
                    1_u8.hash(hasher);
                    canonical_f64_bits(*number).hash(hasher);
                }
                LengthPercentage::Calc(expr) => {
                    2_u8.hash(hasher);
                    format!("{expr:?}").hash(hasher);
                }
            }
        }
        PropertyValue::Number(number) => {
            4_u8.hash(hasher);
            canonical_f64_bits(*number).hash(hasher);
        }
        PropertyValue::Percentage(percent) => {
            5_u8.hash(hasher);
            canonical_f64_bits(*percent).hash(hasher);
        }
        PropertyValue::Tokens(tokens) => {
            6_u8.hash(hasher);
            tokens.len().hash(hasher);
            serialize_component_values(tokens).hash(hasher);
        }
    }
}

fn group_hash(group: &StyleGroup) -> u64 {
    let mut hasher = FastHashState::default().build_hasher();
    group.entries.len().hash(&mut hasher);
    for (id, value) in &group.entries {
        id.0.hash(&mut hasher);
        hash_property_value(&mut hasher, value);
    }
    hasher.finish()
}

fn interner() -> &'static Mutex<FastHashMap<u64, Vec<Weak<StyleGroup>>>> {
    static INTERNER: OnceLock<Mutex<FastHashMap<u64, Vec<Weak<StyleGroup>>>>> = OnceLock::new();
    INTERNER.get_or_init(|| Mutex::new(FastHashMap::default()))
}

fn intern_group_arc(mut group: Arc<StyleGroup>) -> Arc<StyleGroup> {
    if group.entries.is_empty() {
        return empty_group();
    }
    let key = group_hash(&group);
    let mut table = interner()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(bucket) = table.get_mut(&key) {
        let mut found = None;
        bucket.retain(|weak| {
            if let Some(strong) = weak.upgrade() {
                if found.is_none() && *strong == *group {
                    found = Some(strong);
                }
                true
            } else {
                false
            }
        });
        if let Some(existing) = found {
            return existing;
        }
    }
    if table.len() >= MAX_INTERNER_BUCKETS {
        table.retain(|_, bucket| {
            bucket.retain(|weak| weak.strong_count() > 0);
            !bucket.is_empty()
        });
    }
    if let Some(unique) = Arc::get_mut(&mut group) {
        unique.entries.shrink_to_fit();
    }
    table.entry(key).or_default().push(Arc::downgrade(&group));
    group
}

/// Typed, `PropertyId`-keyed longhand storage partitioned into `Arc`-interned
/// shared [`StyleGroup`]s.
///
/// Zero `String` keys are allocated or stored inside this structure. Cloning is
/// `O(1)` (six atomic refcount bumps). Mutations use copy-on-write via
/// `Arc::make_mut` and mark only the modified group dirty until [`Self::intern`]
/// deduplicates it in the process-wide weak interner.
#[derive(Debug, Clone)]
pub struct PropertyMap {
    groups: [Arc<StyleGroup>; StyleGroupKind::COUNT],
    interned_mask: u8,
}

impl Default for PropertyMap {
    fn default() -> Self {
        let empty = empty_group();
        Self {
            groups: [
                Arc::clone(&empty),
                Arc::clone(&empty),
                Arc::clone(&empty),
                Arc::clone(&empty),
                Arc::clone(&empty),
                empty,
            ],
            interned_mask: ALL_GROUPS_MASK,
        }
    }
}

impl PartialEq for PropertyMap {
    fn eq(&self, other: &Self) -> bool {
        self.groups
            .iter()
            .zip(&other.groups)
            .all(|(lhs, rhs)| Arc::ptr_eq(lhs, rhs) || *lhs == *rhs)
    }
}

impl PropertyMap {
    /// Looks up a computed longhand by canonical [`PropertyId`].
    #[inline]
    #[must_use]
    pub fn get_id(&self, id: PropertyId) -> Option<&PropertyValue> {
        self.groups[StyleGroupKind::of(id).index()].get(id)
    }

    /// Looks up a computed longhand by property name (resolving via [`property_id`]).
    #[inline]
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&PropertyValue> {
        self.get_id(property_id(name)?)
    }

    /// Returns a mutable reference to an existing longhand, cloning only its owning group on write.
    #[inline]
    pub fn get_mut_id(&mut self, id: PropertyId) -> Option<&mut PropertyValue> {
        let kind = StyleGroupKind::of(id);
        let group = &self.groups[kind.index()];
        let _ = group.find_index(id).ok()?;
        self.interned_mask &= !kind.bit();
        Arc::make_mut(&mut self.groups[kind.index()]).get_mut(id)
    }

    /// Returns a mutable reference to an existing longhand by property name.
    #[inline]
    pub fn get_mut(&mut self, name: &str) -> Option<&mut PropertyValue> {
        self.get_mut_id(property_id(name)?)
    }

    /// Returns whether `id` is stored in this style.
    #[inline]
    #[must_use]
    pub fn contains_id(&self, id: PropertyId) -> bool {
        self.get_id(id).is_some()
    }

    /// Returns whether `name` is stored in this style.
    #[inline]
    #[must_use]
    pub fn contains_key(&self, name: &str) -> bool {
        property_id(name).is_some_and(|id| self.contains_id(id))
    }

    /// Inserts or replaces a longhand value keyed by [`PropertyId`].
    pub fn insert_id(&mut self, id: PropertyId, value: PropertyValue) -> Option<PropertyValue> {
        let kind = StyleGroupKind::of(id);
        self.interned_mask &= !kind.bit();
        Arc::make_mut(&mut self.groups[kind.index()]).insert(id, value)
    }

    /// Inserts or replaces a longhand value for a registered property name.
    ///
    /// Unknown property names are ignored because `PropertyMap` stores only registered
    /// [`PropertyId`]s.
    pub fn insert(&mut self, name: impl AsRef<str>, value: PropertyValue) -> Option<PropertyValue> {
        let id = property_id(name.as_ref())?;
        self.insert_id(id, value)
    }

    /// Removes a longhand value keyed by [`PropertyId`].
    pub fn remove_id(&mut self, id: PropertyId) -> Option<PropertyValue> {
        let kind = StyleGroupKind::of(id);
        let _ = self.groups[kind.index()].find_index(id).ok()?;
        self.interned_mask &= !kind.bit();
        let group = Arc::make_mut(&mut self.groups[kind.index()]);
        let removed = group.remove(id);
        if group.entries.is_empty() {
            self.groups[kind.index()] = empty_group();
            self.interned_mask |= kind.bit();
        }
        removed
    }

    /// Removes a longhand value by property name.
    pub fn remove(&mut self, name: &str) -> Option<PropertyValue> {
        self.remove_id(property_id(name)?)
    }

    /// Returns the total number of stored longhand properties across all groups.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.groups.iter().map(|g| g.entries.len()).sum()
    }

    /// Returns `true` when no longhand properties are stored.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.groups.iter().all(|g| g.entries.is_empty())
    }

    /// Iterates over all `(PropertyId, &PropertyValue)` entries across groups.
    pub fn iter_ids(&self) -> impl Iterator<Item = (PropertyId, &PropertyValue)> {
        self.groups
            .iter()
            .flat_map(|group| group.entries.iter().map(|(id, value)| (*id, value)))
    }

    /// Iterates over all `(&'static str, &PropertyValue)` entries using static spec names.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &PropertyValue)> {
        self.iter_ids()
            .filter_map(|(id, value)| property_spec_by_id(id).map(|spec| (spec.name, value)))
    }

    /// Visits every stored entry mutably without allocating or copying empty groups.
    pub fn for_each_mut_id(&mut self, mut visit: impl FnMut(PropertyId, &mut PropertyValue)) {
        for kind in StyleGroupKind::ALL {
            let idx = kind.index();
            if self.groups[idx].entries.is_empty() {
                continue;
            }
            self.interned_mask &= !kind.bit();
            for (id, value) in &mut Arc::make_mut(&mut self.groups[idx]).entries {
                visit(*id, value);
            }
        }
    }

    /// Inherits missing inherited longhands from `parent`, sharing whole unchanged
    /// inherited groups in `O(1)` via `Arc::clone`.
    pub fn inherit_from(&mut self, parent: &Self) {
        for kind in StyleGroupKind::INHERITED {
            let idx = kind.index();
            let bit = kind.bit();
            if parent.groups[idx].entries.is_empty() {
                continue;
            }
            if self.groups[idx].entries.is_empty() {
                self.groups[idx] = Arc::clone(&parent.groups[idx]);
                if (parent.interned_mask & bit) != 0 {
                    self.interned_mask |= bit;
                } else {
                    self.interned_mask &= !bit;
                }
            } else {
                self.interned_mask &= !bit;
                Arc::make_mut(&mut self.groups[idx]).merge_missing_from(&parent.groups[idx]);
            }
        }
    }

    /// Returns a new map sharing only the inherited groups from `self` in `O(1)`.
    #[must_use]
    pub fn inherited_only(&self) -> Self {
        let mut out = Self::default();
        for kind in StyleGroupKind::INHERITED {
            let idx = kind.index();
            let bit = kind.bit();
            out.groups[idx] = Arc::clone(&self.groups[idx]);
            if (self.interned_mask & bit) == 0 {
                out.interned_mask &= !bit;
            }
        }
        out
    }

    /// Deduplicates any dirty style groups in the process-wide weak interner.
    pub fn intern(&mut self) {
        for kind in StyleGroupKind::ALL {
            let bit = kind.bit();
            if (self.interned_mask & bit) != 0 {
                continue;
            }
            let idx = kind.index();
            let next = intern_group_arc(Arc::clone(&self.groups[idx]));
            self.groups[idx] = next;
            self.interned_mask |= bit;
        }
    }

    /// Returns whether all inherited property groups match (using `O(1)` `Arc::ptr_eq` first).
    #[inline]
    #[must_use]
    pub fn inherited_groups_eq(&self, other: &Self) -> bool {
        StyleGroupKind::INHERITED.iter().all(|kind| {
            let idx = kind.index();
            let lhs = &self.groups[idx];
            let rhs = &other.groups[idx];
            Arc::ptr_eq(lhs, rhs) || *lhs == *rhs
        })
    }

    /// Raw `Arc` target addresses of each group (for sharing/deduplication telemetry).
    #[must_use]
    pub fn group_ptrs(&self) -> [usize; StyleGroupKind::COUNT] {
        std::array::from_fn(|idx| Arc::as_ptr(&self.groups[idx]).addr())
    }

    #[cfg(test)]
    fn accumulate_unique_heap_bytes(&self, seen_groups: &mut HashSet<usize>) -> usize {
        let mut bytes = 0_usize;
        for group in &self.groups {
            let ptr = Arc::as_ptr(group).addr();
            if seen_groups.insert(ptr) {
                bytes += std::mem::size_of::<StyleGroup>() + group.heap_bytes();
            }
        }
        bytes
    }
}

impl<'a> IntoIterator for &'a PropertyMap {
    type Item = (&'static str, &'a PropertyValue);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter().collect::<Vec<_>>().into_iter()
    }
}

/// Compact set of specified [`PropertyId`]s with zero heap allocation for up to 3 entries
/// and copy-on-write `Arc` bitset storage beyond that.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PropertyIdSet(PropertyIdSetRepr);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum PropertyIdSetRepr {
    #[default]
    Empty,
    Inline {
        len: u8,
        ids: [PropertyId; 3],
    },
    Bitset(Arc<[u64; PROPERTY_BITSET_WORDS]>),
}

impl PropertyIdSet {
    /// Returns `true` when no properties are recorded.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        matches!(self.0, PropertyIdSetRepr::Empty)
    }

    /// Returns whether `id` is present in the set.
    #[inline]
    #[must_use]
    pub fn contains_id(&self, id: PropertyId) -> bool {
        match &self.0 {
            PropertyIdSetRepr::Empty => false,
            PropertyIdSetRepr::Inline { len, ids } => ids[..usize::from(*len)].contains(&id),
            PropertyIdSetRepr::Bitset(words) => {
                let idx = usize::from(id.0);
                let word = idx / 64;
                let bit = idx % 64;
                word < words.len() && (words[word] & (1_u64 << bit)) != 0
            }
        }
    }

    /// Returns whether the registered property named `name` is present in the set.
    #[inline]
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        property_id(name).is_some_and(|id| self.contains_id(id))
    }

    /// Returns whether any property id in the set satisfies `predicate`.
    pub fn any_id(&self, mut predicate: impl FnMut(PropertyId) -> bool) -> bool {
        match &self.0 {
            PropertyIdSetRepr::Empty => false,
            PropertyIdSetRepr::Inline { len, ids } => {
                ids[..usize::from(*len)].iter().copied().any(&mut predicate)
            }
            PropertyIdSetRepr::Bitset(words) => {
                words.iter().enumerate().any(|(word_index, word)| {
                    let mut bits = *word;
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        let value = word_index * 64 + bit;
                        if let Ok(raw) = u16::try_from(value) {
                            if predicate(PropertyId(raw)) {
                                return true;
                            }
                        }
                        bits &= bits - 1;
                    }
                    false
                })
            }
        }
    }

    /// Inserts `id`, returning `true` if it was not already present.
    pub fn insert_id(&mut self, id: PropertyId) -> bool {
        let idx = usize::from(id.0);
        if idx / 64 >= PROPERTY_BITSET_WORDS {
            return false;
        }
        match &mut self.0 {
            PropertyIdSetRepr::Empty => {
                self.0 = PropertyIdSetRepr::Inline {
                    len: 1,
                    ids: [id, PropertyId(0), PropertyId(0)],
                };
                true
            }
            PropertyIdSetRepr::Inline { len, ids } => {
                let cur = usize::from(*len);
                if ids[..cur].contains(&id) {
                    return false;
                }
                if cur < ids.len() {
                    ids[cur] = id;
                    *len += 1;
                    ids[..=cur].sort_unstable();
                    return true;
                }
                let mut words = [0_u64; PROPERTY_BITSET_WORDS];
                for existing in ids.iter().copied() {
                    words[usize::from(existing.0) / 64] |= 1_u64 << (usize::from(existing.0) % 64);
                }
                words[idx / 64] |= 1_u64 << (idx % 64);
                self.0 = PropertyIdSetRepr::Bitset(Arc::new(words));
                true
            }
            PropertyIdSetRepr::Bitset(words) => {
                let word = idx / 64;
                let mask = 1_u64 << (idx % 64);
                if (words[word] & mask) != 0 {
                    return false;
                }
                Arc::make_mut(words)[word] |= mask;
                true
            }
        }
    }

    /// Inserts a registered property name, returning `true` if newly inserted.
    pub fn insert(&mut self, name: impl AsRef<str>) -> bool {
        property_id(name.as_ref()).is_some_and(|id| self.insert_id(id))
    }

    #[cfg(test)]
    fn accumulate_unique_heap_bytes(&self, seen_sets: &mut HashSet<usize>) -> usize {
        match &self.0 {
            PropertyIdSetRepr::Empty | PropertyIdSetRepr::Inline { .. } => 0,
            PropertyIdSetRepr::Bitset(words) => {
                let ptr = Arc::as_ptr(words).addr();
                if seen_sets.insert(ptr) {
                    std::mem::size_of::<[u64; PROPERTY_BITSET_WORDS]>()
                } else {
                    0
                }
            }
        }
    }
}

type ColorTokenEntries = Vec<(PropertyId, Vec<ComponentValue>)>;

/// Compact, `PropertyId`-keyed storage for post-`var()`-substitution color token streams
/// retained for CSS Color 4/5 CSSOM serialization.
#[derive(Debug, Clone, Default)]
pub struct CssomColorTokens {
    entries: Option<Arc<ColorTokenEntries>>,
}

impl PartialEq for CssomColorTokens {
    fn eq(&self, other: &Self) -> bool {
        match (&self.entries, &other.entries) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || *a == *b,
            _ => false,
        }
    }
}

impl CssomColorTokens {
    /// Returns `true` when no color token streams are stored.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.as_ref().is_none_or(|vec| vec.is_empty())
    }

    /// Looks up color tokens by [`PropertyId`].
    #[inline]
    #[must_use]
    pub fn get_id(&self, id: PropertyId) -> Option<&Vec<ComponentValue>> {
        let vec = self.entries.as_ref()?;
        vec.binary_search_by_key(&id, |(entry_id, _)| *entry_id)
            .ok()
            .map(|idx| &vec[idx].1)
    }

    /// Looks up color tokens by property name.
    #[inline]
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Vec<ComponentValue>> {
        self.get_id(property_id(name)?)
    }

    /// Inserts or replaces color tokens keyed by [`PropertyId`].
    pub fn insert_id(&mut self, id: PropertyId, tokens: Vec<ComponentValue>) {
        let arc = self.entries.get_or_insert_with(|| Arc::new(Vec::new()));
        let vec = Arc::make_mut(arc);
        match vec.binary_search_by_key(&id, |(entry_id, _)| *entry_id) {
            Ok(idx) => vec[idx].1 = tokens,
            Err(idx) => vec.insert(idx, (id, tokens)),
        }
    }

    /// Inserts or replaces color tokens for a registered property name.
    pub fn insert(&mut self, name: impl AsRef<str>, tokens: Vec<ComponentValue>) {
        if let Some(id) = property_id(name.as_ref()) {
            self.insert_id(id, tokens);
        }
    }

    /// Removes color tokens keyed by [`PropertyId`].
    pub fn remove_id(&mut self, id: PropertyId) {
        let Some(arc) = self.entries.as_ref() else {
            return;
        };
        if arc
            .binary_search_by_key(&id, |(entry_id, _)| *entry_id)
            .is_err()
        {
            return;
        }
        let Some(arc) = self.entries.as_mut() else {
            return;
        };
        let vec = Arc::make_mut(arc);
        if let Ok(idx) = vec.binary_search_by_key(&id, |(entry_id, _)| *entry_id) {
            vec.remove(idx);
        }
        if vec.is_empty() {
            self.entries = None;
        }
    }

    /// Removes color tokens by property name.
    pub fn remove(&mut self, name: &str) {
        if let Some(id) = property_id(name) {
            self.remove_id(id);
        }
    }

    /// Iterates over stored `(PropertyId, &Vec<ComponentValue>)` entries.
    pub fn iter_ids(&self) -> impl Iterator<Item = (PropertyId, &Vec<ComponentValue>)> {
        self.entries
            .iter()
            .flat_map(|vec| vec.iter().map(|(id, tokens)| (*id, tokens)))
    }

    #[cfg(test)]
    fn accumulate_unique_heap_bytes(&self, seen_tokens: &mut HashSet<usize>) -> usize {
        let Some(arc) = &self.entries else {
            return 0;
        };
        let ptr = Arc::as_ptr(arc).addr();
        if seen_tokens.insert(ptr) {
            std::mem::size_of::<Vec<(PropertyId, Vec<ComponentValue>)>>()
                + arc.capacity() * std::mem::size_of::<(PropertyId, Vec<ComponentValue>)>()
        } else {
            0
        }
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<StyleGroup>();
    assert_send_sync::<PropertyMap>();
    assert_send_sync::<PropertyIdSet>();
    assert_send_sync::<CssomColorTokens>();
    assert_send_sync::<ComputedStyle>();
};

/// Typed computed value for one property.
///
/// Complex values that require layout-time information (percentages in non-percentage-capable
/// contexts, `calc()` with mixed units, attr()-driven content) remain as canonical token
/// streams after full `var()` substitution — they are *computed* in the spec sense only when
/// the grammar allows; otherwise they are the fully-substituted specified form the layout
/// engine (N05) reduces during used-value computation.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyValue {
    /// Single keyword ident, ASCII lowercased.
    Keyword(String),
    /// Resolved color.
    Color(Rgba),
    /// Color that references `currentcolor` (directly or nested in `color-mix()`,
    /// `light-dark()`, `contrast-color()`, or relative syntax). The resolver's
    /// Pass 4 replaces it with `Color` once the element's computed `color`
    /// (or the inherited one for the `color` property itself) is known.
    DynamicColor(CssColor),
    /// Parsed `<length>`/`<length-percentage>` (calc expressions preserved inside).
    LengthPercentage(LengthPercentage),
    /// Single number.
    Number(f64),
    /// Single percentage.
    Percentage(f64),
    /// Fully `var()`-substituted canonical token stream for complex values.
    Tokens(Vec<ComponentValue>),
}

impl PropertyValue {
    /// Serializes the value back to a canonical-ish CSS string (debugging/CSSOM glue).
    #[must_use]
    pub fn serialize(&self) -> String {
        match self {
            Self::Keyword(k) => k.clone(),
            // Spec: CSS Color 4 §16.1.1 — a byte alpha uses the shortest
            // two- or three-digit fraction that maps back to the same byte.
            Self::Color(c) => ae_css::color::serialize_cssom_rgba(*c),
            Self::DynamicColor(color) => {
                if matches!(color, ae_css::color::CssColor::CurrentColor) {
                    return "currentcolor".to_owned();
                }
                // Debugging serialization resolves against opaque black; layout
                // and paint always see the Pass-4-resolved `Color` instead.
                ae_css::color::serialize_cssom_rgba(
                    color.resolve(Rgba::from_u8(0, 0, 0, 255), false),
                )
            }
            Self::Number(n) => format!("{n}"),
            Self::Percentage(p) => format!("{p}%"),
            Self::LengthPercentage(lp) => format!("{lp:?}"),
            Self::Tokens(values) => ae_css::parser::serialize_component_values(values),
        }
    }
}

/// Text of a `::before` or `::after` whose `content` is one or more strings.
///
/// CSS Generated Content 3 generates the box only when the computed value is not
/// `none`. `normal` on these pseudos computes to `none`. `attr()` is resolved into
/// string tokens during style resolution against the originating element; unsupported
/// components return `None` so the caller does not invent a box. An empty string
/// still generates a box.
#[must_use]
pub fn generated_string_content(style: &ComputedStyle) -> Option<String> {
    let PropertyValue::Tokens(tokens) = style.get("content")? else {
        return None;
    };
    let mut text = String::new();
    let mut saw_string = false;
    for token in tokens {
        match token {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::String(value)) => {
                text.push_str(value);
                saw_string = true;
            }
            _ => return None,
        }
    }
    saw_string.then_some(text)
}

/// Whether a `::before` or `::after` `content` value consists solely of
/// textual components this engine can evaluate.
///
/// Strings, `counter()`/`counters()`, and the four quote keywords can produce
/// text in document order. Images, `attr()`, and other object or unsupported
/// components must not cause the caller to invent a partially correct text
/// box. This predicate is deliberately syntax-only; evaluating counters and
/// quote depth requires the layout tree's document-order walk.
#[must_use]
pub fn generated_textual_content_syntax(style: &ComputedStyle) -> bool {
    let Some(PropertyValue::Tokens(tokens)) = style.get("content") else {
        return false;
    };
    let mut saw_text = false;
    for token in tokens {
        match token {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::String(_)) => saw_text = true,
            ComponentValue::PreservedToken(Token::Ident(ident))
                if matches!(
                    ident.as_str(),
                    "open-quote" | "close-quote" | "no-open-quote" | "no-close-quote"
                ) =>
            {
                saw_text = true;
            }
            ComponentValue::Function { name, .. }
                if name.eq_ignore_ascii_case("counter")
                    || name.eq_ignore_ascii_case("counters") =>
            {
                saw_text = true;
            }
            _ => return false,
        }
    }
    saw_text
}

/// Resolves a parsed color to its computed value: colors that reference
/// `currentcolor` or `light-dark()` stay dynamic so the resolver can supply
/// the element's own computed `color` and `color-scheme` in Pass 4; every
/// other color resolves immediately.
fn finish_color(color: CssColor) -> PropertyValue {
    if color.uses_currentcolor() || color.uses_light_dark() {
        PropertyValue::DynamicColor(color)
    } else {
        PropertyValue::Color(color.resolve(Rgba::from_u8(0, 0, 0, 255), false))
    }
}

/// Whether a property inherits by default.
///
/// Delegates to the single generated property registry in [`crate::properties`].
///
/// Spec: CSS Cascading and Inheritance Level 5 / W3C `webref` property tables.
#[must_use]
pub fn is_inherited_property(name: &str) -> bool {
    crate::properties::is_inherited_property(name)
}

/// Small initial-value table for the most layout-critical properties; all others use the
/// universal defaults documented per spec (non-inherited properties have no universal
/// initial token, so they are simply absent and layout applies its own definitions).
///
/// Spec: CSS Cascade Level 4 §6.2.
#[must_use]
pub fn initial_value(name: &str) -> Option<PropertyValue> {
    if matches!(name, "reading-order" | "math-depth") {
        return Some(PropertyValue::Number(0.0));
    }
    let keyword = match name {
        "display" => "inline",
        "display-visibility" | "reading-flow" => "normal",
        "position" => "static",
        "float" => "none",
        "clear" => "none",
        "overflow-x" | "overflow-y" => "visible",
        "visibility" => "visible",
        "vertical-align" => "baseline",
        "z-index" => "auto",
        "font-style" | "font-stretch" => "normal",
        "font-weight" => "normal",
        "math-style" => "normal",
        "line-height" => "normal",
        "text-align" => "start",
        "text-transform" => "none",
        "white-space" => "normal",
        "word-spacing" | "letter-spacing" => "normal",
        "list-style-image" => "none",
        "shape-outside" => "none",
        "list-style-position" => "outside",
        "list-style-type" => "disc",
        "box-sizing" => "content-box",
        "contain" => "none",
        "flex-direction" => "row",
        "flex-wrap" => "nowrap",
        "flex-grow" => return Some(PropertyValue::Number(0.0)),
        "flex-shrink" => return Some(PropertyValue::Number(1.0)),
        "flex-basis" => "auto",
        "justify-content" | "align-content" | "align-items" | "justify-items" | "align-self"
        | "justify-self" => "normal",
        "background-color" => return Some(PropertyValue::Color(Rgba::from_u8(0, 0, 0, 0))),
        "color" => return Some(PropertyValue::Color(Rgba::from_u8(0, 0, 0, 255))),
        // Border/outline/text-emphasis colors have `currentcolor` as their initial value
        // (CSS Backgrounds 3 §3.2, CSS UI 4 §4.1). The keyword is resolved against the
        // element's computed color after the cascade pass.
        "border-top-color"
        | "border-right-color"
        | "border-bottom-color"
        | "border-left-color"
        | "outline-color"
        | "text-emphasis-color"
        | "-webkit-text-fill-color"
        | "caret-color"
        | "column-rule-color" => {
            return Some(PropertyValue::Keyword("currentcolor".to_owned()));
        }
        "direction" => "ltr",
        "unicode-bidi" => "normal",
        "table-layout" => "auto",
        "border-collapse" => "separate",
        "shape-margin" => {
            return Some(PropertyValue::LengthPercentage(LengthPercentage::Length(
                0.0,
                ae_css::values::LengthUnit::Px,
            )));
        }
        "border-spacing" => {
            return Some(PropertyValue::LengthPercentage(LengthPercentage::Length(
                0.0,
                ae_css::values::LengthUnit::Px,
            )));
        }
        "empty-cells" => "show",
        "caption-side" => "top",
        "pointer-events" => "auto",
        "resize" => "none",
        "user-select" => "auto",
        "transform" | "translate" | "rotate" | "scale" => "none",
        "content" => "normal",
        "cursor" => "auto",
        "isolation" => "auto",
        "image-orientation" => "from-image",
        "top" | "right" | "bottom" | "left" => "auto",
        "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height"
        | "inline-size" | "block-size" | "min-inline-size" | "min-block-size"
        | "max-inline-size" | "max-block-size" => "auto",
        "opacity" => return Some(PropertyValue::Number(1.0)),
        "shape-image-threshold" => return Some(PropertyValue::Number(0.0)),
        "font-size" => return Some(PropertyValue::Keyword("medium".to_owned())),
        _ => return None,
    };
    Some(PropertyValue::Keyword(keyword.to_owned()))
}

/// Tree-abiding pseudo boxes keep the originating DOM identity. Carry the
/// distinction through line splitting so paint can recover the correct style.
/// Spec: CSS Pseudo-Elements 4 §4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoxPseudo {
    /// `::before`
    Before,
    /// `::after`
    After,
    /// `::first-letter`
    FirstLetter,
    /// `::marker`
    Marker,
    /// `::details-content`
    DetailsContent,
    /// `::placeholder`
    Placeholder,
    /// `::file-selector-button`
    FileSelectorButton,
}

/// A counter style bound in the tree where the reference originated.
/// Spec: CSS Shadow 1, "Shadow DOM and CSS Names".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MarkerBinding(pub(crate) Option<crate::marker_counter::MarkerCounter>);

/// Computed values of single `<color>` registrations for style queries.
/// Keep XYZ-D65 and alpha to avoid comparing quantized, gamut-clipped pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct RegisteredColors {
    dark: bool,
    entries: HashMap<String, ColorEntry>,
}

type AbsoluteColor = ([f64; 3], f64);

#[derive(Debug, Clone, PartialEq)]
struct ColorEntry {
    actual: AbsoluteColor,
    initial: AbsoluteColor,
}

impl RegisteredColors {
    /// Spec: CSS Properties and Values API 1 §2.4 and CSS Color 5 §6.
    /// Resolve dynamic color functions in the container's own context.
    pub(crate) fn compute(
        style: &ComputedStyle,
        registry: &HashMap<String, crate::resolver::RegisteredProperty>,
        dark: bool,
    ) -> Option<Arc<Self>> {
        let color = |tokens: &[ComponentValue]| {
            parse_color_from_values(tokens)
                .ok()
                .map(|value| value.to_xyz_d65(style.current_color(), dark))
        };
        let entries: HashMap<_, _> = registry
            .iter()
            .filter_map(|(name, registration)| {
                if registration.syntax.trim() != "<color>" {
                    return None;
                }
                let initial = color(registration.initial_value.as_deref()?)?;
                let actual = color(style.custom(name)?)?;
                Some((name.clone(), ColorEntry { actual, initial }))
            })
            .collect();
        (!entries.is_empty()).then(|| Arc::new(Self { dark, entries }))
    }
}

/// Origin of a text run's inline formatting box.
///
/// Spec: CSS Display 3 §2.5 and CSS Inline 3 §3 — text inherited through a
/// boxless `display: contents` ancestor carries inherited properties without
/// generating an inline box or stretching the enclosing line box.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TextBoxOrigin {
    /// Ordinary principal or generated box.
    #[default]
    Principal,
    /// Inherited through a boxless `display: contents` ancestor or pseudo-element.
    BoxlessContents,
}

/// Computed style for one element (or pseudo-element).
///
/// Spec: CSS Cascade Level 4 §5 — computed values are absolute-keyword/length reduced as far
/// as possible without layout. Custom properties compute to their substituted token stream.
#[derive(Debug, Clone, Default, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ComputedStyle {
    /// Origin of a tree-abiding pseudo box, if any.
    pub box_pseudo: Option<BoxPseudo>,
    /// Whether this text run was projected through a boxless `display: contents` ancestor.
    pub text_box: TextBoxOrigin,
    /// Longhand properties stored in typed, `PropertyId`-keyed, `Arc`-interned groups.
    pub properties: PropertyMap,
    /// Display value before CSS Display 3 §2.7 blockification rewrote the
    /// computed value. Layout needs this counterfactual because an absolutely
    /// positioned box's static position asks what would have happened with
    /// `position: static`; the value is not serialized or exposed as a second
    /// computed `display`.
    pub pre_blockified_display: Option<String>,
    /// Custom properties after substitution (inherited or registered-initial values included).
    pub custom_properties: CustomProperties,
    /// Post-`var()`-substitution color token streams retained for CSS Color 4/5 CSSOM serialization.
    pub cssom_color_tokens: CssomColorTokens,
    /// Effective dark `color-scheme` resolved on this element (CSS Color Adjustment 1 §3.1).
    pub dark_color_scheme: bool,
    /// Typed color comparisons coexist with the substitution token streams.
    pub registered_colors: Option<Arc<RegisteredColors>>,
    /// Whether any `var()` reference was invalid at computed-value time for at least one
    /// property. Exposed for diagnostics; the affected properties already fell back per spec.
    pub had_invalid_var: bool,
    /// Longhands set by a winning cascade declaration on this element.
    ///
    /// Properties copied from the parent because nothing was declared are absent.
    /// Styles built outside the cascade (anonymous boxes, tests) leave this empty.
    pub specified: PropertyIdSet,
    /// Non-inherited longhands whose computed value was taken from the parent
    /// with the CSS-wide `inherit` keyword. Incremental style updates recascade
    /// descendants whose style depends on one of these when the parent changes.
    pub parent_dependent: PropertyIdSet,
    /// The winning `color` declaration was `inherit`, `unset`, or `currentcolor`.
    ///
    /// `color: currentcolor` computes as `inherit` (CSS Color 4 §4.4). A concrete
    /// specified color stays false so a later pass can tell it from an inherited one.
    pub color_from_inherit: bool,
    /// Resolved list marker inherited along with the list style type.
    pub marker_binding: MarkerBinding,
    /// HTML ordered list start or explicit list item value.
    pub list_ordinal: Option<i32>,
    /// Whether this ordered list counts down.
    pub reversed_list: bool,
    /// Resolved tree-scoped `@keyframes` animation names active on this box.
    pub active_animations: Vec<String>,
    /// Pre-animation snapshot attached only when every active `@keyframes` rule
    /// on this box animates non-layout, non-inherited paint properties.
    pub fast_animations: Option<Arc<crate::PaintOnlyAnimationState>>,
    /// Root element's computed `font-size` in CSS pixels, propagated down the tree
    /// for `rem` and `rlh` resolution (CSS Values 4 §6.1.1).
    pub root_font_size_px: Option<f64>,
    /// Root line height for resolving `rlh` in descendant font sizes (CSS Values 4 §6.1.1).
    pub root_line_height_px: Option<f64>,
    /// Shared measured root font metric ratios for `rex`, `rcap`, `rch`, and
    /// `ric` resolved outside the cascade (used/layout/paint values), or
    /// `None` when the metrics were not measured (initial fallback ratios
    /// apply). Stored inline as an `Arc` so every computed style shares one
    /// allocation and the style struct stays within its size budget.
    ///
    /// Spec: CSS Values 4 §6.1.1.
    pub root_metrics: Option<Arc<ae_css::values::RootFontMetrics>>,
    /// Layout viewport width in CSS pixels from the resolving `MediaEnvironment`
    /// (CSS Values 4 §5.1.2). `None` on detached or synthetic styles.
    pub viewport_width: Option<f64>,
    /// Layout viewport height in CSS pixels from the resolving `MediaEnvironment`
    /// (CSS Values 4 §5.1.2). `None` on detached or synthetic styles.
    pub viewport_height: Option<f64>,
}

/// Absolute `font-size` keywords as this engine sizes them, so paint and
/// `ae-layout` agree on the shaped size.
///
/// Spec: CSS Fonts 4 §5.2 (absolute-size mapping is UA-defined).
fn absolute_font_size(keyword: &str) -> Option<f64> {
    Some(match keyword.to_ascii_lowercase().as_str() {
        "xx-small" => 9.6,
        "x-small" => 12.0,
        "small" => 16.0 * 8.0 / 9.0,
        "medium" => 16.0,
        "large" => 19.2,
        "x-large" => 24.0,
        "xx-large" => 32.0,
        "xxx-large" => 48.0,
        _ => return None,
    })
}

impl ComputedStyle {
    /// Measured root font metric ratios shared by this style, if any.
    #[must_use]
    pub fn root_metrics(&self) -> Option<ae_css::values::RootFontMetrics> {
        self.root_metrics.as_deref().copied()
    }

    /// Resolves the used `font-size` in CSS pixels.
    ///
    /// Spec: CSS Values 4 §6.1.1 (`rem`, `rlh`) and CSS Fonts 4 §5.2. Root-relative
    /// `font-size` units resolve against `ComputedStyle::root_font_size_px` (initial
    /// `medium` = 16px when unspecified). Parent-relative `font-size` values (`em`,
    /// `%`, `larger`, `smaller`) are resolved during style computation; any remaining
    /// relative value in a hand-built style is reported instead of guessed.
    #[must_use]
    pub fn font_size_px(&self) -> Option<f64> {
        use ae_css::values::LengthUnit;
        match self.get("font-size") {
            None => Some(16.0),
            Some(PropertyValue::Keyword(keyword)) => absolute_font_size(keyword),
            Some(PropertyValue::LengthPercentage(LengthPercentage::Length(value, unit))) => {
                let root = self.root_font_size_px.unwrap_or(16.0);
                let metrics = self.root_metrics().unwrap_or_default();
                match unit {
                    LengthUnit::Rem => Some(value * root),
                    LengthUnit::Rlh => Some(value * self.root_line_height_px.unwrap_or(19.2)),
                    LengthUnit::Rex => Some(value * root * metrics.x_height.unwrap_or(0.5)),
                    LengthUnit::Rch => Some(value * root * metrics.ch_advance.unwrap_or(0.5)),
                    LengthUnit::Rcap => Some(value * root * metrics.cap_height.unwrap_or(0.7)),
                    LengthUnit::Ric => Some(value * root * metrics.ic_advance.unwrap_or(1.0)),
                    unit => unit.to_px_absolute(*value),
                }
            }
            Some(PropertyValue::Number(number)) if number.abs() <= f64::EPSILON => Some(0.0),
            Some(_) => None,
        }
    }

    /// Spec: CSS Content 3 §1. A single image replaces the entire element.
    /// A URL in a list of generated content is not a replacement image.
    #[must_use]
    pub fn replacement_url(&self) -> Option<&str> {
        let PropertyValue::Tokens(tokens) = self.get("content")? else {
            return None;
        };
        match trim_whitespace_slice(tokens) {
            [ComponentValue::PreservedToken(Token::Url(url))] => Some(url),
            [ComponentValue::Function { name, value }] if name.eq_ignore_ascii_case("url") => {
                match trim_whitespace_slice(value) {
                    [ComponentValue::PreservedToken(Token::String(url))] => Some(url),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Marker text after applying a cascaded `::marker` pseudo-element style.
    ///
    /// Spec: CSS Lists 3 §3.1 and CSS Pseudo-Elements 4 §4.2. `content: normal`
    /// (and the absent initial value) uses the list counter marker, a string
    /// replaces it, and `content: none` or `display: none` suppresses the marker.
    #[must_use]
    pub fn marker_text_with_pseudo(
        item_style: &ComputedStyle,
        marker_style: Option<&ComputedStyle>,
        ordinal: i32,
    ) -> Option<String> {
        let Some(marker) = marker_style else {
            return item_style.marker_text(ordinal);
        };
        if matches!(marker.get("display"), Some(PropertyValue::Keyword(value)) if value == "none")
            || matches!(marker.get("content"), Some(PropertyValue::Keyword(value)) if value == "none")
        {
            return None;
        }
        if matches!(marker.get("content"), Some(PropertyValue::Tokens(_))) {
            return generated_string_content(marker);
        }
        item_style.marker_text(ordinal)
    }

    /// Spec: CSS Lists 3 §§3.2, 3.4. Text including the prefix and suffix.
    /// Image and geometric markers are handled independently by paint.
    #[must_use]
    pub fn marker_text(&self, ordinal: i32) -> Option<String> {
        if let Some(PropertyValue::Tokens(tokens)) = self.get("list-style-type")
            && let [ComponentValue::PreservedToken(Token::String(value))] = tokens.as_slice()
        {
            return Some(value.clone());
        }
        self.marker_binding
            .0
            .as_ref()
            .map(|counter| counter.text(ordinal))
    }

    /// Looks up a computed longhand value by [`PropertyId`].
    #[inline]
    #[must_use]
    pub fn get_id(&self, id: PropertyId) -> Option<&PropertyValue> {
        self.properties.get_id(id)
    }

    /// Looks up a computed longhand value.
    #[inline]
    #[must_use]
    pub fn get(&self, property: &str) -> Option<&PropertyValue> {
        self.properties.get(property)
    }

    /// Interns any modified property groups into the process-wide weak interner.
    pub fn intern(&mut self) {
        self.properties.intern();
    }

    /// Looks up a custom property's substituted token stream.
    #[must_use]
    pub fn custom(&self, name: &str) -> Option<&Vec<ComponentValue>> {
        self.custom_properties.get(name)
    }

    /// Computed `color` as RGBA (used for `currentcolor` resolution).
    #[must_use]
    pub fn current_color(&self) -> Rgba {
        match self.properties.get("color") {
            Some(PropertyValue::Color(c)) => *c,
            _ => Rgba::from_u8(0, 0, 0, 255),
        }
    }

    /// Spec: CSS Images 4 §§2.3, 3. A color-only image or single-stop
    /// gradient fills its entire concrete image size with the same color.
    #[must_use]
    pub fn solid_list_image(&self) -> Option<(&str, Rgba)> {
        let PropertyValue::Tokens(values) = self.get("list-style-image")? else {
            return None;
        };
        let [ComponentValue::Function { name, value }] = values.as_slice() else {
            return None;
        };
        if !name.eq_ignore_ascii_case("image") && !name.eq_ignore_ascii_case("linear-gradient") {
            return None;
        }
        let color = parse_color_from_values(value).ok()?;
        Some((name, color.resolve(self.current_color(), false)))
    }

    /// Spec: CSSOM §7.2, CSS Color 4 §15, CSS Color 5 §7.
    #[must_use]
    pub fn list_image_css_text(&self) -> String {
        if let Some((name, color)) = self.solid_list_image() {
            let [r, g, b, a] = color.to_u8_rgba();
            return if a == 255 {
                format!("{name}(rgb({r}, {g}, {b}))")
            } else {
                format!("{name}(rgba({r}, {g}, {b}, {}))", color.a)
            };
        }
        self.get("list-style-image")
            .map_or_else(|| "none".to_owned(), PropertyValue::serialize)
    }

    /// Whether this element specified a concrete `color`, not `inherit` / `currentcolor`.
    ///
    /// An inherited color compares equal to the parent's, so equality cannot answer
    /// this. `::first-line` replaces only colors that were not specified here.
    #[must_use]
    pub fn specifies_concrete_color(&self) -> bool {
        self.specified.contains("color") && !self.color_from_inherit
    }
}

/// Error during `var()` substitution.
///
/// Spec: CSS Custom Properties Level 1 §3.1 — cyclic dependencies and unresolved references
/// without fallback make the property "invalid at computed-value time".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarError {
    /// A custom property reference cycle was detected.
    Cyclic,
    /// A referenced custom property does not exist and no fallback was provided.
    Invalid,
}

impl std::fmt::Display for VarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cyclic => f.write_str("cyclic custom property dependency"),
            Self::Invalid => f.write_str("invalid at computed-value time"),
        }
    }
}

impl std::error::Error for VarError {}

/// Maximum `var()` nesting. Each [`substitute_inner`] frame counts once, so a plain chain
/// of a few hundred custom properties still resolves. CSS Custom Properties Level 1 §3.3.
const MAX_SUBSTITUTION_DEPTH: u32 = 512;

/// Maximum substituted component values for one `var()` walk. Stops exponential expansion
/// without rejecting ordinary declarations. CSS Custom Properties Level 1 §3.3.
const MAX_SUBSTITUTION_TOKENS: u32 = 65_536;

/// Returns `true` when `values` references a tree-counting CSS function (`sibling-index()` or
/// `sibling-count()`).
#[must_use]
pub(crate) fn tokens_contain_tree_counting(values: &[ComponentValue]) -> bool {
    values.iter().any(|cv| match cv {
        ComponentValue::Function { name, value } => {
            name.eq_ignore_ascii_case("sibling-index")
                || name.eq_ignore_ascii_case("sibling-count")
                || tokens_contain_tree_counting(value)
        }
        ComponentValue::SimpleBlock { value, .. } => tokens_contain_tree_counting(value),
        ComponentValue::PreservedToken(_) => false,
    })
}

/// Lookup abstraction implemented by [`CustomProperties`], flat `HashMap`s, and temporary
/// substitution overlays without cloning inherited entries.
pub trait CustomPropertyLookup {
    /// Returns the substituted token stream for `name`, if present.
    fn get_custom_property(&self, name: &str) -> Option<&Vec<ComponentValue>>;
}

impl<S: std::hash::BuildHasher> CustomPropertyLookup for HashMap<String, Vec<ComponentValue>, S> {
    fn get_custom_property(&self, name: &str) -> Option<&Vec<ComponentValue>> {
        self.get(name)
    }
}

#[derive(Debug, Clone)]
struct CustomInner {
    base: Option<Arc<CustomInner>>,
    own: HashMap<String, Option<Vec<ComponentValue>>>,
    depth: u8,
    has_tree_counting: bool,
}

fn empty_custom_inner() -> Arc<CustomInner> {
    static EMPTY: OnceLock<Arc<CustomInner>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| {
        Arc::new(CustomInner {
            base: None,
            own: HashMap::new(),
            depth: 0,
            has_tree_counting: false,
        })
    }))
}

fn collect_effective<'a>(
    inner: &'a CustomInner,
    seen: &mut HashSet<&'a str>,
    out: &mut Vec<(&'a String, &'a Vec<ComponentValue>)>,
) {
    for (k, v) in &inner.own {
        if seen.insert(k.as_str())
            && let Some(tokens) = v
        {
            out.push((k, tokens));
        }
    }
    if let Some(base) = &inner.base {
        collect_effective(base, seen, out);
    }
}

fn collect_effective_owned(inner: &CustomInner, out: &mut HashMap<String, Vec<ComponentValue>>) {
    if let Some(base) = &inner.base {
        collect_effective_owned(base, out);
    }
    for (k, v) in &inner.own {
        match v {
            Some(tokens) => {
                out.insert(k.clone(), tokens.clone());
            }
            None => {
                out.remove(k);
            }
        }
    }
}

/// Copy-on-write custom-property map with `O(1)` parent inheritance sharing.
///
/// Spec: CSS Custom Properties Level 1 §2 — custom properties inherit across every
/// element. Sharing unchanged inherited entries via [`Arc`] avoids deep-cloning
/// large root variable palettes onto every descendant element.
#[derive(Debug, Clone)]
pub struct CustomProperties {
    inner: Arc<CustomInner>,
}

impl Default for CustomProperties {
    fn default() -> Self {
        Self::new()
    }
}

impl CustomPropertyLookup for CustomProperties {
    fn get_custom_property(&self, name: &str) -> Option<&Vec<ComponentValue>> {
        self.get(name)
    }
}

impl PartialEq for CustomProperties {
    fn eq(&self, other: &Self) -> bool {
        if Arc::ptr_eq(&self.inner, &other.inner) {
            return true;
        }
        if self.inner.base.is_none() && other.inner.base.is_none() {
            let mut a_count = 0usize;
            for (k, v) in &self.inner.own {
                if let Some(tokens) = v {
                    a_count += 1;
                    if other.get(k) != Some(tokens) {
                        return false;
                    }
                }
            }
            let b_count = other.inner.own.values().filter(|v| v.is_some()).count();
            return a_count == b_count;
        }
        let a: Vec<_> = self.iter().collect();
        let b_len = other.iter().count();
        if a.len() != b_len {
            return false;
        }
        a.into_iter().all(|(k, v)| other.get(k) == Some(v))
    }
}

impl Eq for CustomProperties {}

impl From<HashMap<String, Vec<ComponentValue>>> for CustomProperties {
    fn from(map: HashMap<String, Vec<ComponentValue>>) -> Self {
        if map.is_empty() {
            return Self::new();
        }
        let has_tree_counting = map.values().any(|v| tokens_contain_tree_counting(v));
        let own = map.into_iter().map(|(k, v)| (k, Some(v))).collect();
        Self {
            inner: Arc::new(CustomInner {
                base: None,
                own,
                depth: 0,
                has_tree_counting,
            }),
        }
    }
}

impl FromIterator<(String, Vec<ComponentValue>)> for CustomProperties {
    fn from_iter<T: IntoIterator<Item = (String, Vec<ComponentValue>)>>(iter: T) -> Self {
        let map: HashMap<String, Vec<ComponentValue>> = iter.into_iter().collect();
        Self::from(map)
    }
}

impl CustomProperties {
    /// Creates an empty custom-property map without allocating.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: empty_custom_inner(),
        }
    }

    /// Creates a child map overlaying `changes` (`Some` overrides, `None` shadows)
    /// onto `base` without cloning unchanged inherited entries.
    #[must_use]
    pub fn from_overlay(
        base: &Self,
        mut changes: HashMap<String, Option<Vec<ComponentValue>>>,
    ) -> Self {
        const MAX_OVERLAY_DEPTH: u8 = 8;
        changes.retain(|k, v| match v {
            Some(tokens) => base.get(k) != Some(tokens),
            None => base.contains_key(k),
        });
        if changes.is_empty() {
            return base.clone();
        }
        if base.inner.depth >= MAX_OVERLAY_DEPTH {
            let mut flat = HashMap::new();
            collect_effective_owned(&base.inner, &mut flat);
            for (k, v) in changes {
                match v {
                    Some(tokens) => {
                        flat.insert(k, tokens);
                    }
                    None => {
                        flat.remove(&k);
                    }
                }
            }
            return Self::from(flat);
        }
        let added_tree_counting = changes
            .values()
            .any(|v| v.as_ref().is_some_and(|t| tokens_contain_tree_counting(t)));
        let has_tree_counting = base.inner.has_tree_counting || added_tree_counting;
        let base_ref = if base.inner.base.is_none() && base.inner.own.is_empty() {
            None
        } else {
            Some(Arc::clone(&base.inner))
        };
        let depth = base_ref.as_ref().map_or(0, |b| b.depth + 1);
        let mut own = changes;
        if base_ref.is_none() {
            own.retain(|_, v| v.is_some());
        }
        Self {
            inner: Arc::new(CustomInner {
                base: base_ref,
                own,
                depth,
                has_tree_counting,
            }),
        }
    }

    /// Returns `true` if any active or ancestor custom property in this chain uses
    /// `sibling-index()` or `sibling-count()`.
    #[must_use]
    pub fn has_tree_counting(&self) -> bool {
        self.inner.has_tree_counting
    }

    /// Looks up a custom property's token stream.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Vec<ComponentValue>> {
        let mut cur: Option<&CustomInner> = Some(&self.inner);
        while let Some(node) = cur {
            if let Some(entry) = node.own.get(name) {
                return entry.as_ref();
            }
            cur = node.base.as_deref();
        }
        None
    }

    /// Returns `true` if `name` is present in this map.
    #[must_use]
    pub fn contains_key(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Returns `true` if no custom properties are present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        if self.inner.base.is_none() {
            return self.inner.own.values().all(Option::is_none);
        }
        self.iter().next().is_none()
    }

    /// Returns the number of effective custom properties.
    #[must_use]
    pub fn len(&self) -> usize {
        if self.inner.base.is_none() {
            return self.inner.own.values().filter(|v| v.is_some()).count();
        }
        self.iter().count()
    }

    /// Inserts or updates one custom property.
    pub fn insert(
        &mut self,
        name: String,
        value: Vec<ComponentValue>,
    ) -> Option<Vec<ComponentValue>> {
        let added_tc = tokens_contain_tree_counting(&value);
        let prev = self.get(&name).cloned();
        let inner = self.unique_inner();
        inner.has_tree_counting |= added_tc;
        inner.own.insert(name, Some(value));
        prev
    }

    /// Removes (or shadows) one custom property.
    pub fn remove(&mut self, name: &str) -> Option<Vec<ComponentValue>> {
        let prev = self.get(name).cloned()?;
        let inner = self.unique_inner();
        if inner.base.is_some() {
            inner.own.insert(name.to_owned(), None);
        } else {
            inner.own.remove(name);
        }
        Some(prev)
    }

    /// Iterates over all effective `(name, tokens)` entries.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Vec<ComponentValue>)> {
        let items: Vec<(&String, &Vec<ComponentValue>)> = if self.inner.base.is_none() {
            self.inner
                .own
                .iter()
                .filter_map(|(k, v)| v.as_ref().map(|t| (k, t)))
                .collect()
        } else {
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            collect_effective(&self.inner, &mut seen, &mut out);
            out
        };
        items.into_iter()
    }

    /// Iterates over all effective custom-property names.
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.iter().map(|(k, _)| k)
    }

    /// Iterates over all effective token streams.
    pub fn values(&self) -> impl Iterator<Item = &Vec<ComponentValue>> {
        self.iter().map(|(_, v)| v)
    }

    fn unique_inner(&mut self) -> &mut CustomInner {
        Arc::make_mut(&mut self.inner)
    }
}

struct SubstState<'a> {
    custom: &'a dyn CustomPropertyLookup,
    visiting: HashSet<String>,
    memo: HashMap<String, Vec<ComponentValue>>,
    depth: u32,
    tokens: u32,
}

/// Custom properties that participate in a dependency cycle, including cycles that exist
/// only through a fallback.
///
/// Spec: CSS Custom Properties Level 1 §2.3 — every well-formed `var()` reference is an
/// edge. A back edge marks only the properties on the cycle, not properties that merely
/// depend on a cyclic one. Those cyclic properties stay invalid for the whole substitution.
#[must_use]
pub fn cyclic_custom_properties(own: &HashMap<String, Vec<ComponentValue>>) -> HashSet<String> {
    let mut edges: HashMap<&str, Vec<&str>> = HashMap::new();
    for (name, tokens) in own {
        let mut refs = Vec::new();
        collect_var_edges(tokens, own, &mut refs);
        edges.insert(name.as_str(), refs);
    }
    let mut color: HashMap<&str, u8> = HashMap::new();
    let mut stack = Vec::new();
    let mut cyclic = HashSet::new();
    for name in own.keys() {
        if color.get(name.as_str()).copied().unwrap_or(0) == 0 {
            walk_custom_cycles(name.as_str(), &edges, &mut color, &mut stack, &mut cyclic);
        }
    }
    cyclic
}

fn collect_var_edges<'a>(
    values: &'a [ComponentValue],
    own: &'a HashMap<String, Vec<ComponentValue>>,
    edges: &mut Vec<&'a str>,
) {
    for value in values {
        match value {
            ComponentValue::Function { name, value: args } if name.eq_ignore_ascii_case("var") => {
                if let Ok((prop, _)) = split_var_invocation(args)
                    && own.contains_key(prop)
                {
                    edges.push(prop);
                }
                collect_var_edges(args, own, edges);
            }
            ComponentValue::Function { value: args, .. }
            | ComponentValue::SimpleBlock { value: args, .. } => {
                collect_var_edges(args, own, edges);
            }
            ComponentValue::PreservedToken(_) => {}
        }
    }
}

fn walk_custom_cycles<'a>(
    name: &'a str,
    edges: &HashMap<&'a str, Vec<&'a str>>,
    color: &mut HashMap<&'a str, u8>,
    stack: &mut Vec<&'a str>,
    cyclic: &mut HashSet<String>,
) {
    color.insert(name, 1);
    stack.push(name);
    if let Some(nexts) = edges.get(name) {
        for next in nexts {
            match color.get(next).copied().unwrap_or(0) {
                1 => mark_cycle_from(next, stack, cyclic),
                0 => walk_custom_cycles(next, edges, color, stack, cyclic),
                _ => {}
            }
        }
    }
    stack.pop();
    color.insert(name, 2);
}

fn mark_cycle_from(target: &str, stack: &[&str], cyclic: &mut HashSet<String>) {
    let Some(start) = stack.iter().position(|item| *item == target) else {
        return;
    };
    for item in &stack[start..] {
        cyclic.insert((*item).to_owned());
    }
}

/// Whether every `var()` in `values` has a single custom-property name and an optional
/// fallback. An ill-formed `var()` does not resolve its name.
///
/// Spec: CSS Custom Properties Level 1 §3.
#[must_use]
pub fn var_functions_are_well_formed(values: &[ComponentValue]) -> bool {
    values.iter().all(value_vars_well_formed)
}

fn value_vars_well_formed(value: &ComponentValue) -> bool {
    match value {
        ComponentValue::Function { name, value: args } if name.eq_ignore_ascii_case("var") => {
            split_var_invocation(args).is_ok() && args.iter().all(value_vars_well_formed)
        }
        ComponentValue::Function { name, value: args } if name.eq_ignore_ascii_case("env") => {
            split_env_invocation(args).is_ok() && args.iter().all(value_vars_well_formed)
        }
        ComponentValue::Function { value: args, .. }
        | ComponentValue::SimpleBlock { value: args, .. } => {
            args.iter().all(value_vars_well_formed)
        }
        ComponentValue::PreservedToken(_) => true,
    }
}

/// Splits `env()` arguments into the `<custom-ident>` name and optional fallback.
///
/// Spec: CSS Environment Variables Module Level 1 §2 (`env( <custom-ident> , <declaration-value>? )`).
fn split_env_invocation(
    args: &[ComponentValue],
) -> Result<(&str, Option<&[ComponentValue]>), VarError> {
    let mut name: Option<&str> = None;
    for (index, value) in args.iter().enumerate() {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Comma) => {
                let ident = name.ok_or(VarError::Invalid)?;
                return Ok((ident, Some(&args[index + 1..])));
            }
            ComponentValue::PreservedToken(Token::Ident(ident)) if name.is_none() => {
                if is_forbidden_env_ident(ident) {
                    return Err(VarError::Invalid);
                }
                name = Some(ident.as_str());
            }
            _ => return Err(VarError::Invalid),
        }
    }
    name.map(|ident| (ident, None)).ok_or(VarError::Invalid)
}

fn is_forbidden_env_ident(ident: &str) -> bool {
    matches!(
        ident.to_ascii_lowercase().as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "revert-rule" | "default"
    )
}

/// Splits `var()` arguments into the custom name and the fallback after the first comma.
///
/// The first argument must be exactly one `<custom-property-name>`. Whitespace is allowed.
/// The fallback may be an empty token stream (`var(--missing,)`).
fn split_var_invocation(
    args: &[ComponentValue],
) -> Result<(&str, Option<&[ComponentValue]>), VarError> {
    let mut name: Option<&str> = None;
    for (index, value) in args.iter().enumerate() {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Comma) => {
                let name = name.ok_or(VarError::Invalid)?;
                if !name.starts_with("--") {
                    return Err(VarError::Invalid);
                }
                return Ok((name, Some(&args[index + 1..])));
            }
            ComponentValue::PreservedToken(Token::Ident(ident)) if name.is_none() => {
                name = Some(ident.as_str());
            }
            _ => return Err(VarError::Invalid),
        }
    }
    let name = name.ok_or(VarError::Invalid)?;
    if name.starts_with("--") {
        Ok((name, None))
    } else {
        Err(VarError::Invalid)
    }
}

/// Substitutes `var()` references in a token stream against the element's computed custom
/// properties, detecting cycles.
///
/// Spec: CSS Custom Properties Level 1 §3.1 — substitution is recursive; fallback is used
/// when the referenced property is invalid or missing; any cycle invalidates every
/// participating property. Each existing custom property is substituted once. Output longer
/// than [`MAX_SUBSTITUTION_TOKENS`] or deeper than [`MAX_SUBSTITUTION_DEPTH`] is invalid at
/// computed-value time (§3.3) so fallbacks apply.
///
/// # Errors
/// Returns [`VarError::Cyclic`] for dependency cycles and [`VarError::Invalid`] when a
/// referenced property is absent with no fallback, or when the walk exceeds its bounds.
pub fn substitute_var<L: CustomPropertyLookup>(
    values: &[ComponentValue],
    custom_properties: &L,
) -> Result<Vec<ComponentValue>, VarError> {
    let mut state = SubstState {
        custom: custom_properties,
        visiting: HashSet::new(),
        memo: HashMap::new(),
        depth: 0,
        tokens: 0,
    };
    let (out, _) = substitute_inner(values, &mut state)?;
    Ok(out)
}

fn substitute_inner(
    values: &[ComponentValue],
    state: &mut SubstState<'_>,
) -> Result<(Vec<ComponentValue>, bool), VarError> {
    if state.depth >= MAX_SUBSTITUTION_DEPTH {
        return Err(VarError::Invalid);
    }
    state.depth += 1;
    let result = substitute_walk(values, state);
    state.depth -= 1;
    result
}

fn substitute_walk(
    values: &[ComponentValue],
    state: &mut SubstState<'_>,
) -> Result<(Vec<ComponentValue>, bool), VarError> {
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        match value {
            ComponentValue::Function { name, value: args } if name.eq_ignore_ascii_case("var") => {
                let (substituted, already_counted) = resolve_var(args, state)?;
                if !already_counted {
                    charge(state, component_count(&substituted))?;
                }
                out.extend(substituted);
            }
            ComponentValue::Function { name, value: args } if name.eq_ignore_ascii_case("env") => {
                let (substituted, already_counted) = resolve_env(args, state)?;
                if !already_counted {
                    charge(state, component_count(&substituted))?;
                }
                out.extend(substituted);
            }
            ComponentValue::Function { name, value: inner } => {
                let (inner, already_counted) = substitute_inner(inner, state)?;
                if !already_counted {
                    charge(state, component_count(&inner))?;
                }
                charge(state, 1)?;
                out.push(ComponentValue::Function {
                    name: name.clone(),
                    value: inner,
                });
            }
            ComponentValue::SimpleBlock { kind, value: inner } => {
                let (inner, already_counted) = substitute_inner(inner, state)?;
                if !already_counted {
                    charge(state, component_count(&inner))?;
                }
                charge(state, 1)?;
                out.push(ComponentValue::SimpleBlock {
                    kind: *kind,
                    value: inner,
                });
            }
            ComponentValue::PreservedToken(_) => {
                charge(state, 1)?;
                out.push(value.clone());
            }
        }
    }
    Ok((out, true))
}

fn charge(state: &mut SubstState<'_>, count: u32) -> Result<(), VarError> {
    state.tokens = state.tokens.saturating_add(count);
    if state.tokens > MAX_SUBSTITUTION_TOKENS {
        Err(VarError::Invalid)
    } else {
        Ok(())
    }
}

fn component_count(values: &[ComponentValue]) -> u32 {
    let mut count = 0_u32;
    for value in values {
        count = count.saturating_add(1);
        if let ComponentValue::Function { value: inner, .. }
        | ComponentValue::SimpleBlock { value: inner, .. } = value
        {
            count = count.saturating_add(component_count(inner));
        }
    }
    count
}

fn resolve_var(
    args: &[ComponentValue],
    state: &mut SubstState<'_>,
) -> Result<(Vec<ComponentValue>, bool), VarError> {
    let (name, fallback) = split_var_invocation(args)?;
    if let Some(cached) = state.memo.get(name) {
        return Ok((cached.clone(), false));
    }
    let Some(tokens) = state.custom.get_custom_property(name).cloned() else {
        return substitute_fallback(fallback, state);
    };
    if !state.visiting.insert(name.to_owned()) {
        return Err(VarError::Cyclic);
    }
    let saved_tokens = state.tokens;
    let expanded = substitute_inner(&tokens, state);
    state.visiting.remove(name);
    match expanded {
        Ok((value, _)) => {
            state.memo.insert(name.to_owned(), value.clone());
            Ok((value, true))
        }
        Err(VarError::Invalid) => {
            state.tokens = saved_tokens;
            substitute_fallback(fallback, state)
        }
        Err(error) => Err(error),
    }
}

/// Resolves a CSS `env()` reference (CSS Environment Variables Module Level 1 §2).
///
/// Desktop / rectangular viewports report `0px` for standard safe-area, titlebar-area,
/// and virtual-keyboard inset variables; unrecognized names fall back to their optional
/// fallback value or invalidate the declaration at computed-value time.
fn resolve_env(
    args: &[ComponentValue],
    state: &mut SubstState<'_>,
) -> Result<(Vec<ComponentValue>, bool), VarError> {
    let (name, fallback) = split_env_invocation(args)?;
    let is_zero_px = matches!(
        name,
        "safe-area-inset-top"
            | "safe-area-inset-right"
            | "safe-area-inset-bottom"
            | "safe-area-inset-left"
            | "titlebar-area-x"
            | "titlebar-area-y"
            | "titlebar-area-width"
            | "titlebar-area-height"
            | "keyboard-inset-top"
            | "keyboard-inset-right"
            | "keyboard-inset-bottom"
            | "keyboard-inset-left"
            | "keyboard-inset-width"
            | "keyboard-inset-height"
    );
    if is_zero_px {
        return Ok((
            vec![ComponentValue::PreservedToken(Token::Dimension {
                value: 0.0,
                int_value: Some(0),
                has_sign: false,
                unit: "px".to_owned(),
            })],
            false,
        ));
    }
    substitute_fallback(fallback, state)
}

fn substitute_fallback(
    fallback: Option<&[ComponentValue]>,
    state: &mut SubstState<'_>,
) -> Result<(Vec<ComponentValue>, bool), VarError> {
    let Some(fallback) = fallback else {
        return Err(VarError::Invalid);
    };
    let (value, _) = substitute_inner(fallback, state)?;
    Ok((value, true))
}

/// Clamps an evaluated `opacity` scalar to `[0, 1]`, normalizing `-0.0` to `0.0`.
///
/// Spec: CSS Color Level 3 §3.2 (opacity values are clamped to `[0, 1]` at
/// computed-value time) and CSS Color Level 4 §15 (the specified value keeps
/// its unclamped form; only the computed value is clamped).
fn clamp_opacity_value(value: f64) -> f64 {
    if value.is_nan() {
        return 0.0;
    }
    let clamped = value.clamp(0.0, 1.0);
    if clamped == 0.0 { 0.0 } else { clamped }
}

/// Evaluates CSS Values 4 §10 math functions for integer, opacity, and
/// `<number>` properties, applying spec rounding or range clamping at
/// computed-value time.
fn compute_math_numeric_value(name: &str, trimmed: &[ComponentValue]) -> Option<PropertyValue> {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        // Spec: CSS Values 4 §10.7 & CSS Display 4 §3.2 — round half toward +∞.
        "reading-order" | "z-index" | "order" | "orphans" | "widows" => match trimmed {
            [ComponentValue::PreservedToken(Token::Number { value, .. })] => {
                Some(PropertyValue::Number((*value + 0.5).floor()))
            }
            [ComponentValue::Function { name: fname, value }]
                if matches!(
                    fname.to_ascii_lowercase().as_str(),
                    "calc" | "min" | "max" | "clamp" | "abs" | "sign" | "round"
                ) =>
            {
                let number = ae_css::values::CalcExpr::parse_function(fname, value)
                    .ok()
                    .and_then(|expr| expr.resolve_number())?;
                Some(PropertyValue::Number((number + 0.5).floor()))
            }
            _ => None,
        },
        // Spec: CSS Color 3 §3.2, CSS Color 4 §15, SVG 2 §13.3 — evaluate and clamp `[0, 1]`.
        "opacity"
        | "shape-image-threshold"
        | "fill-opacity"
        | "stroke-opacity"
        | "flood-opacity"
        | "stop-opacity" => {
            match trimmed {
                [ComponentValue::PreservedToken(Token::Number { value, .. })] => {
                    return Some(PropertyValue::Number(clamp_opacity_value(*value)));
                }
                [ComponentValue::PreservedToken(Token::Percentage { value, .. })] => {
                    return Some(PropertyValue::Number(clamp_opacity_value(*value / 100.0)));
                }
                _ => {}
            }
            let (value, is_percentage) = resolve_math_number_or_percentage(trimmed)?;
            let scalar = if is_percentage { value / 100.0 } else { value };
            Some(PropertyValue::Number(clamp_opacity_value(scalar)))
        }
        // Spec: CSS Values 4 §10.7 & §10.9 — `<number>` math functions (such as
        // Tailwind v4 `line-height: calc(2.5 / 2.25)`, `flex-grow`, `flex-shrink`,
        // `font-weight`) evaluate to a scalar number and clamp to valid range.
        // Spec: CSS Fonts 5 §2.6 — `[ <metric> ]? [ from-font | <number> ]`,
        // where the number may be a math function, clamped at zero.
        "font-size-adjust" => compute_font_size_adjust(trimmed),
        "line-height" | "flex-grow" | "flex-shrink" | "font-weight" => {
            let (value, is_percentage) = resolve_math_number_or_percentage(trimmed)?;
            if !is_percentage {
                let clamped = if lower == "font-weight" {
                    value.clamp(1.0, 1000.0)
                } else {
                    value.max(0.0)
                };
                return Some(PropertyValue::Number(clamped));
            }
            (lower == "line-height").then(|| PropertyValue::Percentage(value.max(0.0)))
        }
        _ => None,
    }
}

/// `font-size-adjust` with every math function replaced by its number, or
/// `None` when the value holds no math function.
fn compute_font_size_adjust(trimmed: &[ComponentValue]) -> Option<PropertyValue> {
    let is_math = |value: &ComponentValue| matches!(value, ComponentValue::Function { .. });
    if !trimmed.iter().any(is_math) {
        return None;
    }
    let tokens = trimmed
        .iter()
        .map(|value| {
            if !is_math(value) {
                return Some(value.clone());
            }
            let (number, false) = resolve_math_number_or_percentage(std::slice::from_ref(value))?
            else {
                return None;
            };
            Some(ComponentValue::PreservedToken(Token::Number {
                value: number.max(0.0),
                int_value: None,
                has_sign: false,
            }))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(match tokens.as_slice() {
        [ComponentValue::PreservedToken(Token::Number { value, .. })] => {
            PropertyValue::Number(*value)
        }
        _ => PropertyValue::Tokens(tokens),
    })
}

/// Resolves the `<integer>` argument of `math-depth`'s `add()` or a numeric
/// math function to a whole number. A plain fraction is invalid; a `calc()`
/// result rounds to the nearest integer, ties toward positive infinity.
///
/// Spec: `MathML` Core §2.1.1 and CSS Values 4 §10.7.
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn math_depth_integer_argument(values: &[ComponentValue]) -> Option<i32> {
    let trimmed = trim_whitespace_slice(values);
    match trimmed {
        [
            ComponentValue::PreservedToken(Token::Number {
                int_value: Some(_),
                value,
                ..
            }),
        ] => {
            if value.is_finite()
                && value.fract() == 0.0
                && *value >= f64::from(i32::MIN)
                && *value <= f64::from(i32::MAX)
            {
                Some(*value as i32)
            } else {
                None
            }
        }
        [ComponentValue::Function { .. }] => {
            let (number, is_percentage) = resolve_math_number_or_percentage(trimmed)?;
            if is_percentage || !number.is_finite() {
                return None;
            }
            let rounded = (number + 0.5).floor();
            (rounded >= f64::from(i32::MIN) && rounded <= f64::from(i32::MAX))
                .then_some(rounded as i32)
        }
        _ => None,
    }
}

/// Computes `math-depth` to its specified form: `auto-add`, an integer, or
/// `add(<integer>)` kept as canonical tokens for the resolver to add to the
/// parent's computed depth.
fn compute_math_depth_value(trimmed: &[ComponentValue]) -> PropertyValue {
    match trimmed {
        [ComponentValue::PreservedToken(Token::Ident(ident))]
            if ident.eq_ignore_ascii_case("auto-add") =>
        {
            PropertyValue::Keyword("auto-add".to_owned())
        }
        [
            ComponentValue::PreservedToken(Token::Number {
                int_value: Some(_), ..
            }),
        ] => match math_depth_integer_argument(trimmed) {
            Some(value) => PropertyValue::Number(f64::from(value)),
            None => PropertyValue::Tokens(trimmed.to_vec()),
        },
        [ComponentValue::Function { name, value }] if name.eq_ignore_ascii_case("add") => {
            match math_depth_integer_argument(value) {
                Some(integer) => PropertyValue::Tokens(vec![ComponentValue::Function {
                    name: "add".to_owned(),
                    value: vec![ComponentValue::PreservedToken(Token::Number {
                        value: f64::from(integer),
                        int_value: Some(i64::from(integer)),
                        has_sign: integer < 0,
                    })],
                }]),
                None => PropertyValue::Tokens(trimmed.to_vec()),
            }
        }
        _ => match math_depth_integer_argument(trimmed) {
            Some(integer) => PropertyValue::Number(f64::from(integer)),
            None => PropertyValue::Tokens(trimmed.to_vec()),
        },
    }
}

/// Resolves a single post-substitution token stream into a typed computed value.
///
/// Spec: CSS Cascade Level 4 §5 and individual property grammars.
#[must_use]
pub fn compute_value(name: &str, values: &[ComponentValue]) -> PropertyValue {
    let trimmed = trim_whitespace_slice(values);
    // Spec: CSS Display 3 §2 — the two-value syntax computes to one keyword.
    if name == "display"
        && let Some(keyword) = ident_words(trimmed).and_then(|words| canonical_display(&words))
    {
        return PropertyValue::Keyword(keyword.to_owned());
    }
    // CSS Animations 1 §3 and CSS Counter Styles 3 §2.1.
    // A name is a custom identifier, preserving case except for predefined styles.
    if matches!(name, "animation" | "animation-name") {
        return PropertyValue::Tokens(trimmed.to_vec());
    }
    if name == "list-style-type"
        && let [ComponentValue::PreservedToken(Token::Ident(ident))] = trimmed
    {
        return PropertyValue::Keyword(crate::marker_counter::canonical_name(ident));
    }
    if name == "math-depth" {
        return compute_math_depth_value(trimmed);
    }
    if let Some(value) = compute_math_numeric_value(name, trimmed) {
        return value;
    }
    // Spec: CSS Display 3 §2 and MathML Core §2.2. Multi-keyword display values
    // (`block math`, `inline flow-root`) compute to one canonical keyword string
    // so the cascade stores a single comparable value.
    if name.eq_ignore_ascii_case("display")
        && let Some(keyword) = display_keyword(trimmed)
    {
        return PropertyValue::Keyword(keyword);
    }
    if trimmed.len() == 1 {
        match &trimmed[0] {
            ComponentValue::PreservedToken(Token::Ident(ident)) => {
                // CSS Conditional 5 §5.2. Only the keyword none folds case.
                if name == "container-name" && !ident.eq_ignore_ascii_case("none") {
                    return PropertyValue::Keyword(ident.clone());
                }
                // Spec: CSS Color Level 4 §4.4 — preserve `currentcolor` so the resolver
                // treats `color: currentcolor` as `inherit` and resolves other properties
                // against the element's final computed `color` in Pass 4.
                if ident.eq_ignore_ascii_case("currentcolor") {
                    return PropertyValue::Keyword("currentcolor".to_owned());
                }
                // Spec: CSS Values 4 §4.3 — a `<dashed-ident>` is a
                // case-sensitive author-defined name (`font-palette`,
                // `anchor-name`, ...); never case-fold it.
                if ident.starts_with("--") {
                    return PropertyValue::Keyword(ident.clone());
                }
                if is_color_property(name)
                    && let Ok(color) = parse_color_from_values(trimmed)
                {
                    return finish_color(color);
                }
                return PropertyValue::Keyword(ident.to_ascii_lowercase());
            }
            ComponentValue::PreservedToken(Token::Number { value, .. }) => {
                // Spec: CSS Values 4 §5.1 — a zero length may omit its unit.
                // A longhand whose grammar has no `<number>` form accepts a
                // bare `0` as `0px`, so layout never sees a bare number where
                // it requires a length.
                if value.abs() <= f64::EPSILON && is_unitless_zero_length(name) {
                    return PropertyValue::LengthPercentage(LengthPercentage::Length(
                        0.0,
                        ae_css::values::LengthUnit::Px,
                    ));
                }
                return PropertyValue::Number(*value);
            }
            ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
                return PropertyValue::Percentage(*value);
            }
            _ => {}
        }
    }
    if is_color_property(name)
        && let Ok(color) = parse_color_from_values(trimmed)
    {
        return finish_color(color);
    }
    if is_length_property(name)
        && let Ok(lp) = LengthPercentage::parse(trimmed)
    {
        return PropertyValue::LengthPercentage(lp);
    }
    PropertyValue::Tokens(trimmed.to_vec())
}

/// Canonical keyword form of a `display` value made only of idents.
///
/// Spec: CSS Display 3 §2 and `MathML` Core §2.2. Returns `None` for a value that
/// contains a non-ident token, leaving the typed-value path to handle it.
fn display_keyword(values: &[ComponentValue]) -> Option<String> {
    ae_css::canonical_display_value(values)
}

pub(crate) fn is_color_property(name: &str) -> bool {
    matches!(
        name,
        "color"
            | "background-color"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "outline-color"
            | "text-decoration-color"
            | "text-emphasis-color"
            | "-webkit-text-fill-color"
            | "caret-color"
            | "fill"
            | "stroke"
            | "column-rule-color"
            | "flood-color"
            | "lighting-color"
            | "stop-color"
    )
}

/// Whether a bare `0` is a zero length for this longhand.
///
/// Spec: CSS Values 4 §5.1. Every longhand that only accepts `<length>` or
/// `<length-percentage>` also accepts the unitless zero. `line-height` and
/// `stroke-width` include a `<number>` form, so their unitless zero keeps the
/// numeric computed value (CSS Fonts 4 §2.2, SVG 2 §13.6).
fn is_unitless_zero_length(name: &str) -> bool {
    is_length_property(name) && !matches!(name, "line-height" | "stroke-width")
}

fn is_length_property(name: &str) -> bool {
    matches!(
        name,
        "width"
            | "height"
            | "min-width"
            | "min-height"
            | "max-width"
            | "max-height"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-block-start"
            | "margin-block-end"
            | "margin-inline-start"
            | "margin-inline-end"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-block-start"
            | "padding-block-end"
            | "padding-inline-start"
            | "padding-inline-end"
            | "inset-block-start"
            | "inset-block-end"
            | "inset-inline-start"
            | "inset-inline-end"
            | "inline-size"
            | "block-size"
            | "min-inline-size"
            | "min-block-size"
            | "max-inline-size"
            | "max-block-size"
            | "top"
            | "right"
            | "bottom"
            | "left"
            | "border-top-width"
            | "border-right-width"
            | "border-bottom-width"
            | "border-left-width"
            | "font-size"
            | "line-height"
            | "letter-spacing"
            | "word-spacing"
            | "text-indent"
            | "row-gap"
            | "column-gap"
            | "perspective"
            | "outline-width"
            | "column-rule-width"
            | "border-spacing"
            | "flex-basis"
            | "stroke-width"
            | "shape-margin"
    )
}

/// Evaluates a container style query against a query container's computed style.
///
/// Spec: W3C CSS Conditional Rules Level 5 §6.2 — a container style query is a boolean
/// combination of style features, each compared against the computed values of the query
/// container. `@supports`-style boolean logic applies; `<general-enclosed>` is not a match.
#[must_use]
pub fn style_query_matches(style: &ComputedStyle, query: &StyleQuery) -> bool {
    match query {
        StyleQuery::Not(inner) => !style_query_matches(style, inner),
        StyleQuery::And(parts) => parts.iter().all(|part| style_query_matches(style, part)),
        StyleQuery::Or(parts) => parts.iter().any(|part| style_query_matches(style, part)),
        StyleQuery::Feature(declaration) => style_feature_matches(style, declaration),
        StyleQuery::GeneralEnclosed => false,
    }
}

/// Evaluates one `<style-feature>` against a computed style.
///
/// Spec: W3C CSS Conditional Rules Level 5 §6.2. The feature value is computed with respect
/// to the query container, so `var()` references resolve against the container's own custom
/// properties and the result is compared as a computed value. Shorthands match only when
/// every expanded longhand matches.
fn style_feature_matches(style: &ComputedStyle, declaration: &RawDeclaration) -> bool {
    // Spec: CSS Conditional Rules Level 5 §6.2 — cascade-dependent keywords are invalid in a
    // style feature and make the container style query false.
    if matches!(
        single_keyword(&declaration.value).as_deref(),
        Some("revert" | "revert-layer")
    ) {
        return false;
    }
    let Ok(value) = substitute_var(&declaration.value, &style.custom_properties) else {
        return false;
    };

    if declaration.name.starts_with("--") {
        return custom_property_feature_matches(style, &declaration.name, &value);
    }

    let name = declaration.name.to_ascii_lowercase();
    if !crate::properties::validate_declaration_value(&name, &value) {
        return false;
    }
    let expanded = crate::cascade::expand_shorthands(&[RawDeclaration {
        name,
        value,
        important: false,
    }]);
    !expanded.is_empty()
        && expanded.iter().all(|longhand| {
            let longhand_name = longhand.name.to_ascii_lowercase();
            let Some(expected) = expected_computed_value(&longhand_name, &longhand.value) else {
                return false;
            };
            let actual = style
                .properties
                .get(&longhand_name)
                .cloned()
                .or_else(|| initial_value(&longhand_name));
            actual.is_some_and(|actual| actual == expected)
        })
}

/// Compares a custom-property style feature with the container's computed custom property.
///
/// Spec: CSS Conditional Rules Level 5 §6.2 and CSS Custom Properties Level 1 §3 — for an
/// unregistered custom property the computed value is the substituted token stream, so the
/// comparison is token-sequence equality (case-sensitive).
fn custom_property_feature_matches(
    style: &ComputedStyle,
    name: &str,
    value: &[ComponentValue],
) -> bool {
    if let Some(colors) = &style.registered_colors
        && let Some(entry) = colors.entries.get(name)
    {
        if single_keyword(value).as_deref() == Some("initial") {
            return entry.actual == entry.initial;
        }
        return parse_color_from_values(value).is_ok_and(|expected| {
            expected.to_xyz_d65(style.current_color(), colors.dark) == entry.actual
        });
    }
    match single_keyword(value).as_deref() {
        // `initial` computes to the guaranteed-invalid value, which the resolver represents
        // by leaving the custom property absent (or explicitly empty).
        Some("initial") => style.custom_properties.get(name).is_none_or(Vec::is_empty),
        // `inherit`/`unset` resolve against the container's parent, which `ComputedStyle`
        // does not retain; they cannot be decided from the container alone.
        Some("inherit" | "unset") => false,
        _ => style.custom_properties.get(name).is_some_and(|computed| {
            trim_whitespace_slice(computed) == trim_whitespace_slice(value)
        }),
    }
}

/// Computes a style-feature value with respect to the query container.
///
/// Spec: CSS Conditional Rules Level 5 §6.2 — non-cascade-dependent CSS-wide keywords are
/// computed against the container. `initial` and non-inherited `unset` reduce to the initial
/// value; `inherit` (and `unset` on an inherited property) need the container's parent style
/// and are undecidable here, returning `None`.
fn expected_computed_value(name: &str, value: &[ComponentValue]) -> Option<PropertyValue> {
    if let Some(keyword) = single_keyword(value) {
        match keyword.as_str() {
            "initial" => return initial_value(name),
            "unset" if !is_inherited_property(name) => return initial_value(name),
            "inherit" | "unset" | "revert" | "revert-layer" => return None,
            _ => {}
        }
    }
    Some(compute_value(name, value))
}

/// Lowercase keyword when `values` is exactly one identifier.
fn single_keyword(values: &[ComponentValue]) -> Option<String> {
    match trim_whitespace_slice(values) {
        [ComponentValue::PreservedToken(Token::Ident(ident))] => Some(ident.to_ascii_lowercase()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_css::parser::parse_component_values_str;

    #[test]
    fn byte_alpha_serializes_as_the_shortest_fraction_that_round_trips() {
        // Spec: CSS Color 4 §16.1.1.
        for (alpha, text) in [
            (0, "rgba(1, 2, 3, 0)"),
            (1, "rgba(1, 2, 3, 0.004)"),
            (51, "rgba(1, 2, 3, 0.2)"),
            (127, "rgba(1, 2, 3, 0.498)"),
            (128, "rgba(1, 2, 3, 0.5)"),
            (254, "rgba(1, 2, 3, 0.996)"),
            (255, "rgb(1, 2, 3)"),
        ] {
            let color = PropertyValue::Color(Rgba::from_u8(1, 2, 3, alpha));
            assert_eq!(color.serialize(), text);
        }
    }

    #[test]
    fn var_substitution_is_recursive_with_fallback() {
        let mut props = HashMap::new();
        props.insert("--a".to_owned(), parse_component_values_str("var(--b)"));
        props.insert("--b".to_owned(), parse_component_values_str("red"));
        let out = substitute_var(&parse_component_values_str("var(--a)"), &props);
        assert!(out.is_ok());
        if let Ok(out) = out {
            assert!(out.iter().any(
                |v| matches!(v, ComponentValue::PreservedToken(Token::Ident(i)) if i == "red")
            ));
        }
        let missing = substitute_var(&parse_component_values_str("var(--missing, 12px)"), &props);
        assert!(missing.is_ok());
        let invalid = substitute_var(&parse_component_values_str("var(--missing)"), &props);
        assert_eq!(invalid, Err(VarError::Invalid));
    }

    #[test]
    fn var_cycles_are_detected() {
        let mut props = HashMap::new();
        props.insert("--x".to_owned(), parse_component_values_str("var(--y)"));
        props.insert("--y".to_owned(), parse_component_values_str("var(--x)"));
        assert_eq!(
            substitute_var(&parse_component_values_str("var(--x)"), &props),
            Err(VarError::Cyclic)
        );
    }

    #[test]
    fn substitution_bounds_stop_exponential_expansion() {
        // CSS Custom Properties §3.3: each dependency is expanded once, and the output
        // budget rejects a doubling chain without rejecting an ordinary reference.
        let mut props = HashMap::new();
        props.insert("--0".to_owned(), parse_component_values_str("x"));
        for index in 1..=20 {
            let previous = index - 1;
            props.insert(
                format!("--{index}"),
                parse_component_values_str(&format!("var(--{previous}) var(--{previous})")),
            );
        }
        assert_eq!(
            substitute_var(&parse_component_values_str("var(--20)"), &props),
            Err(VarError::Invalid)
        );
        assert!(substitute_var(&parse_component_values_str("var(--0)"), &props).is_ok());

        let mut chain = HashMap::new();
        chain.insert("--0".to_owned(), parse_component_values_str("ok"));
        for index in 1..=20 {
            let previous = index - 1;
            chain.insert(
                format!("--{index}"),
                parse_component_values_str(&format!("var(--{previous})")),
            );
        }
        assert!(substitute_var(&parse_component_values_str("var(--20)"), &chain).is_ok());
    }

    #[test]
    fn empty_var_fallback_is_valid_and_junk_does_not_resolve() {
        let mut props = HashMap::new();
        props.insert("--x".to_owned(), parse_component_values_str("red"));
        assert_eq!(
            substitute_var(&parse_component_values_str("var(--missing,)"), &props),
            Ok(Vec::new())
        );
        assert_eq!(
            substitute_var(&parse_component_values_str("var(--x junk)"), &props),
            Err(VarError::Invalid)
        );
        let mut own = HashMap::new();
        own.insert(
            "--a".to_owned(),
            parse_component_values_str("var(--a, red)"),
        );
        own.insert(
            "--c".to_owned(),
            parse_component_values_str("var(--a, green)"),
        );
        let cyclic = cyclic_custom_properties(&own);
        assert!(cyclic.contains("--a"));
        assert!(!cyclic.contains("--c"));
    }

    #[test]
    fn unitless_zero_computes_to_a_zero_length() {
        // Spec: CSS Values 4 §5.1 — a zero length may omit its unit. None of
        // these longhands has a `<number>` form, so `0` is `0px` and layout
        // must see a length rather than a bare number.
        for name in [
            "border-right-width",
            "border-top-width",
            "margin-left",
            "padding-top",
            "width",
            "height",
            "left",
            "inset-inline-start",
            "letter-spacing",
            "row-gap",
            "outline-width",
            "column-rule-width",
            "flex-basis",
        ] {
            assert_eq!(
                compute_value(name, &parse_component_values_str("0")),
                PropertyValue::LengthPercentage(LengthPercentage::Length(
                    0.0,
                    ae_css::values::LengthUnit::Px
                )),
                "{name}: 0"
            );
        }
        // `line-height` and `tab-size` accept `<number>`, so a unitless zero
        // keeps its numeric computed value (CSS Fonts 4 §2.2, CSS Text 3 §7.3).
        assert_eq!(
            compute_value("line-height", &parse_component_values_str("0")),
            PropertyValue::Number(0.0)
        );
        assert_eq!(
            compute_value("tab-size", &parse_component_values_str("0")),
            PropertyValue::Number(0.0)
        );
    }

    #[test]
    fn color_and_length_properties_typed() {
        let color = compute_value("color", &parse_component_values_str("oklch(0.5 0.1 200)"));
        assert!(matches!(color, PropertyValue::Color(_)));
        let len = compute_value("margin-top", &parse_component_values_str("12px"));
        assert!(matches!(len, PropertyValue::LengthPercentage(_)));
        let kw = compute_value("display", &parse_component_values_str("GRID"));
        assert_eq!(kw, PropertyValue::Keyword("grid".to_owned()));
        let math = compute_value("display", &parse_component_values_str("block math"));
        assert_eq!(math, PropertyValue::Keyword("block math".to_owned()));
        let inline_math = compute_value("display", &parse_component_values_str("INLINE MATH"));
        assert_eq!(
            inline_math,
            PropertyValue::Keyword("inline math".to_owned())
        );
    }

    #[test]
    fn logical_box_longhands_compute_typed_lengths() {
        // CSS Logical Properties Level 1 §4.1–§4.4: logical box longhands share the grammar
        // of their physical counterparts, so they reduce to typed lengths like `margin-top`.
        for name in [
            "margin-block-start",
            "margin-inline-end",
            "padding-block-end",
            "padding-inline-start",
            "inset-block-start",
            "inset-inline-end",
            "inline-size",
            "block-size",
            "min-inline-size",
            "max-block-size",
        ] {
            assert!(
                matches!(
                    compute_value(name, &parse_component_values_str("12px")),
                    PropertyValue::LengthPercentage(_)
                ),
                "{name} computes as a length"
            );
        }
        assert_eq!(
            initial_value("inline-size"),
            Some(PropertyValue::Keyword("auto".to_owned()))
        );
    }

    #[test]
    fn style_query_matches_computed_values_and_boolean_logic() {
        let mut properties = PropertyMap::default();
        for (name, value) in [
            ("color", "red"),
            ("display", "grid"),
            ("margin-top", "4px"),
            ("margin-right", "4px"),
            ("margin-bottom", "4px"),
            ("margin-left", "4px"),
        ] {
            properties.insert(
                name,
                compute_value(name, &parse_component_values_str(value)),
            );
        }
        let mut custom = HashMap::new();
        custom.insert("--theme".to_owned(), parse_component_values_str("dark"));
        custom.insert("--alias".to_owned(), parse_component_values_str("dark"));
        let style = ComputedStyle {
            properties,
            custom_properties: custom.into(),
            had_invalid_var: false,
            ..ComputedStyle::default()
        };

        let query = |text: &str| ae_css::parse_style_query(&parse_component_values_str(text)).ok();
        assert_eq!(
            query("color: red").map(|query| style_query_matches(&style, &query)),
            Some(true)
        );
        assert_eq!(
            query("(color: red) and (display: grid)")
                .map(|query| style_query_matches(&style, &query)),
            Some(true)
        );
        assert_eq!(
            query("not (color: blue)").map(|query| style_query_matches(&style, &query)),
            Some(true)
        );
        assert_eq!(
            query("(color: blue) or (display: block)")
                .map(|query| style_query_matches(&style, &query)),
            Some(false)
        );

        // Shorthands expand and must match every longhand.
        assert_eq!(
            query("margin: 4px").map(|query| style_query_matches(&style, &query)),
            Some(true)
        );
        assert_eq!(
            query("margin: 5px").map(|query| style_query_matches(&style, &query)),
            Some(false)
        );

        // Custom properties compare substituted token streams.
        assert_eq!(
            query("--theme: dark").map(|query| style_query_matches(&style, &query)),
            Some(true)
        );
        assert_eq!(
            query("--theme: var(--alias)").map(|query| style_query_matches(&style, &query)),
            Some(true)
        );
        assert_eq!(
            query("--theme: light").map(|query| style_query_matches(&style, &query)),
            Some(false)
        );
        assert_eq!(
            query("--theme: var(--missing)").map(|query| style_query_matches(&style, &query)),
            Some(false)
        );
        assert_eq!(
            query("--theme: inherit").map(|query| style_query_matches(&style, &query)),
            Some(false)
        );

        // Invalid and unknown properties, and cascade-dependent keywords, never match.
        assert_eq!(
            query("color: notacolor").map(|query| style_query_matches(&style, &query)),
            Some(false)
        );
        assert_eq!(
            query("unknown-property: 1").map(|query| style_query_matches(&style, &query)),
            Some(false)
        );
        assert_eq!(
            query("color: revert").map(|query| style_query_matches(&style, &query)),
            Some(false)
        );
        assert_eq!(
            query("color: revert-layer").map(|query| style_query_matches(&style, &query)),
            Some(false)
        );
    }

    #[test]
    fn style_query_computes_css_wide_keywords_against_the_container() {
        let empty = ComputedStyle::default();
        let query = |text: &str| ae_css::parse_style_query(&parse_component_values_str(text)).ok();
        // `initial` and non-inherited `unset` reduce to the initial value; absent properties
        // fall back to their initial value just like a computed style would expose.
        assert_eq!(
            query("color: initial").map(|query| style_query_matches(&empty, &query)),
            Some(true)
        );
        assert_eq!(
            query("display: unset").map(|query| style_query_matches(&empty, &query)),
            Some(true)
        );
        assert_eq!(
            query("display: initial").map(|query| style_query_matches(&empty, &query)),
            Some(true)
        );
        assert_eq!(
            query("--absent: initial").map(|query| style_query_matches(&empty, &query)),
            Some(true)
        );
        // `inherit` needs the container's parent style, which is not retained here.
        assert_eq!(
            query("color: inherit").map(|query| style_query_matches(&empty, &query)),
            Some(false)
        );
    }

    #[test]
    fn opacity_computed_values_clamp_to_unit_range() {
        // CSS Color 3 §3.2 / CSS Color 4 §15: the computed value is the evaluated
        // scalar (percentages divided by 100) clamped to [0, 1].
        for (specified, expected) in [
            ("1", 1.0),
            ("0.5", 0.5),
            ("0", 0.0),
            ("-2", 0.0),
            ("3", 1.0),
            ("-0.1", 0.0),
            ("-7439.79", 0.0),
            ("-100%", 0.0),
            ("50%", 0.5),
            ("300%", 1.0),
            ("calc(-50% - 50%)", 0.0),
            ("calc(25% * 2)", 0.5),
            ("calc(100% + 100%)", 1.0),
            ("calc(-0.5 - 0.5)", 0.0),
            ("calc(0.25 * 2)", 0.5),
            ("calc(1 + 1)", 1.0),
            ("clamp(50%, 0%, 70%)", 0.5),
            ("clamp(50%, 80%, 70%)", 0.7),
            ("clamp(50%, 60%, 70%)", 0.6),
            ("min(50%, 0%)", 0.0),
            ("min(0%, 50%)", 0.0),
            ("max(50%, 0%)", 0.5),
            ("max(0%, 50%)", 0.5),
            ("min(-40%, 50%)", 0.0),
            ("clamp(0.5, 0, 0.7)", 0.5),
            ("clamp(0.5, 0.8, 0.7)", 0.7),
            ("clamp(0.5, 0.6, 0.7)", 0.6),
            ("min(0.5, 0)", 0.0),
            ("min(0, 0.5)", 0.0),
            ("max(0.5, 0)", 0.5),
            ("max(0, 0.5)", 0.5),
            ("min(-0.4, 0.5)", 0.0),
            ("2.5e-1", 0.25),
            ("2.5e1%", 0.25),
            ("100.25%", 1.0),
        ] {
            assert_eq!(
                compute_value("opacity", &parse_component_values_str(specified)),
                PropertyValue::Number(expected),
                "opacity: {specified}"
            );
        }
        // `-0.0` computes to positive zero, never `-0`.
        let computed = compute_value("opacity", &parse_component_values_str("-0.0"));
        assert_eq!(computed, PropertyValue::Number(0.0));
        if let PropertyValue::Number(negative_zero) = computed {
            assert!(!negative_zero.is_sign_negative());
        }
    }

    #[test]
    fn shape_image_threshold_computes_and_clamps_like_opacity() {
        // Spec: CSS Shapes 1 §6.2 — the computed value is a number in [0, 1].
        assert_eq!(
            initial_value("shape-image-threshold"),
            Some(PropertyValue::Number(0.0))
        );
        for (specified, expected) in [
            ("0.5", 0.5),
            ("50%", 0.5),
            ("-1", 0.0),
            ("2", 1.0),
            ("calc(25% * 2)", 0.5),
        ] {
            assert_eq!(
                compute_value(
                    "shape-image-threshold",
                    &parse_component_values_str(specified)
                ),
                PropertyValue::Number(expected),
                "shape-image-threshold: {specified}"
            );
        }
    }

    #[test]
    fn custom_properties_overlay_shadowing_flattening_and_tree_counting() {
        let mut root_map = HashMap::new();
        root_map.insert("--a".to_owned(), parse_component_values_str("1px"));
        root_map.insert("--b".to_owned(), parse_component_values_str("2px"));
        root_map.insert(
            "--idx".to_owned(),
            parse_component_values_str("sibling-index()"),
        );
        let root = CustomProperties::from(root_map);
        assert!(root.has_tree_counting());

        // Child shadows `--idx` with None and overrides `--a`; `iter()` must omit shadowed keys.
        let mut child_changes = HashMap::new();
        child_changes.insert("--a".to_owned(), Some(parse_component_values_str("10px")));
        child_changes.insert("--idx".to_owned(), None);
        let child = CustomProperties::from_overlay(&root, child_changes);
        assert_eq!(child.get("--a"), Some(&parse_component_values_str("10px")));
        assert_eq!(child.get("--b"), Some(&parse_component_values_str("2px")));
        assert_eq!(child.get("--idx"), None);
        assert_eq!(child.iter().count(), 2);

        // Deep chain (> MAX_OVERLAY_DEPTH = 8) flattens cleanly and preserves shadowed removal.
        let mut cur = child;
        for step in 0..10 {
            let mut next = HashMap::new();
            next.insert(
                "--step".to_owned(),
                Some(parse_component_values_str(&format!("{step}"))),
            );
            cur = CustomProperties::from_overlay(&cur, next);
        }
        assert!(!cur.has_tree_counting());
        assert_eq!(cur.get("--idx"), None);
        assert_eq!(cur.get("--a"), Some(&parse_component_values_str("10px")));
        assert_eq!(cur.get("--b"), Some(&parse_component_values_str("2px")));
        assert_eq!(cur.get("--step"), Some(&parse_component_values_str("9")));

        // Semantic equality holds across overlay vs flat representation.
        let flat: CustomProperties = cur.iter().map(|(k, v)| (k.to_owned(), v.clone())).collect();
        assert_eq!(cur, flat);
    }

    #[test]
    fn currentcolor_serializes_as_keyword_for_svg_inheritance() {
        let value = PropertyValue::DynamicColor(ae_css::color::CssColor::CurrentColor);
        assert_eq!(value.serialize(), "currentcolor");
    }

    #[test]
    fn integer_properties_validate_and_compute_calc_expressions() {
        // Spec: CSS Values 4 §10.7 — integer properties accept math functions
        // resolving to `<number>` and round half toward +∞.
        assert!(crate::properties::validate_declaration_value(
            "z-index",
            &parse_component_values_str("calc(-10)")
        ));
        assert!(crate::properties::validate_declaration_value(
            "order",
            &parse_component_values_str("calc(2 + 3)")
        ));
        assert_eq!(
            compute_value("z-index", &parse_component_values_str("calc(-10)")),
            PropertyValue::Number(-10.0)
        );
        assert_eq!(
            compute_value("z-index", &parse_component_values_str("calc(-1.5)")),
            PropertyValue::Number(-1.0)
        );
        assert_eq!(
            compute_value("order", &parse_component_values_str("calc(1.5)")),
            PropertyValue::Number(2.0)
        );
    }

    #[test]
    fn number_math_functions_validate_and_compute_for_line_height_flex_and_weight() {
        // Spec: CSS Values 4 §10.7 & §10.9 — `<number>` math functions (such as
        // Tailwind v4 `line-height: calc(2.5 / 2.25)`) validate and clamp to the
        // property's valid range at computed-value time.
        for (prop, raw) in [
            ("line-height", "calc(2.5 / 2.25)"),
            ("line-height", "calc(-1)"),
            ("flex-grow", "calc(1 + 2)"),
            ("flex-shrink", "calc(3 / 2)"),
            ("font-weight", "calc(300 + 400)"),
            ("fill-opacity", "calc(1 / 4)"),
            ("stop-opacity", "calc(50% / 2)"),
        ] {
            assert!(
                crate::properties::validate_declaration_value(
                    prop,
                    &parse_component_values_str(raw)
                ),
                "{prop}: {raw} must be valid"
            );
        }
        assert!(!crate::properties::validate_declaration_value(
            "line-height",
            &parse_component_values_str("calc(10px + 2)")
        ));

        assert!(matches!(
            compute_value(
                "line-height",
                &parse_component_values_str("calc(2.5 / 2.25)"),
            ),
            PropertyValue::Number(lh) if (lh - (2.5 / 2.25)).abs() < 1e-9
        ));
        assert_eq!(
            compute_value("line-height", &parse_component_values_str("calc(-1)")),
            PropertyValue::Number(0.0)
        );
        assert_eq!(
            compute_value("flex-grow", &parse_component_values_str("calc(1 + 2)")),
            PropertyValue::Number(3.0)
        );
        assert_eq!(
            compute_value("font-weight", &parse_component_values_str("calc(2000)")),
            PropertyValue::Number(1000.0)
        );
        assert_eq!(
            compute_value("fill-opacity", &parse_component_values_str("calc(1 / 4)")),
            PropertyValue::Number(0.25)
        );
        assert_eq!(
            compute_value("stop-opacity", &parse_component_values_str("calc(50% / 2)")),
            PropertyValue::Number(0.25)
        );
    }

    fn measure_styles(list: &[Arc<ComputedStyle>]) -> (usize, usize, usize, usize) {
        let mut seen_arcs = HashSet::new();
        let mut seen_groups = HashSet::new();
        let mut seen_sets = HashSet::new();
        let mut seen_tokens = HashSet::new();
        let mut bytes = 0_usize;
        for arc in list {
            if !seen_arcs.insert(Arc::as_ptr(arc).addr()) {
                continue;
            }
            bytes += std::mem::size_of::<ComputedStyle>();
            bytes += arc
                .properties
                .accumulate_unique_heap_bytes(&mut seen_groups);
            bytes += arc.specified.accumulate_unique_heap_bytes(&mut seen_sets);
            bytes += arc
                .cssom_color_tokens
                .accumulate_unique_heap_bytes(&mut seen_tokens);
        }
        (
            seen_arcs.len(),
            seen_groups.len(),
            bytes,
            bytes / list.len(),
        )
    }

    #[test]
    fn computed_style_is_typed_interned_and_smaller_than_baseline() {
        use crate::element::TestTree;
        use crate::resolver::StyleResolver;
        use ae_css::Stylesheet;
        use ae_css::media::MediaEnvironment;
        use std::rc::Rc;

        // Baseline captured before R04b (commit aefe0f09f, FastHashMap<String, PropertyValue>):
        //   ComputedStyle=304 PropertyMap=40
        //   shared (1002 elems, 14 unique Arc): 65198 total bytes (65 B/elem)
        //   distinct (1000 elems, 1000 unique Arc): 2230000 total bytes (2230 B/elem)
        const BASELINE_STYLE_SIZE: usize = 304;
        const BASELINE_SHARED_BYTES: usize = 65_198;
        const BASELINE_DISTINCT_BYTES_PER_ELEM: usize = 2_230;

        let sheet = Stylesheet::parse(
            r"
            html { font-family: sans-serif; font-size: 16px; line-height: 1.5; color: #111; }
            body { margin: 0; padding: 16px; background-color: #fff; }
            .card { display: block; margin-top: 8px; padding: 12px; border-top-width: 1px; border-top-style: solid; border-top-color: #ddd; background-color: #fafafa; }
            .card-0 { color: #222; }
            .card-1 { color: #333; }
            .card-2 { color: #444; }
            .card-3 { color: #555; }
            .item { display: inline-block; margin-right: 4px; font-weight: 600; text-align: left; white-space: nowrap; }
            .badge { opacity: 0.9; visibility: visible; cursor: pointer; }
            ",
        );
        let media = MediaEnvironment {
            width: 1280.0,
            height: 720.0,
            ..MediaEnvironment::default()
        };
        let mut resolver = StyleResolver::new(&[sheet], media.clone());
        let tree = Rc::new(TestTree::new());
        let html = tree.add("html", None);
        let body = tree.add("body", Some(html));
        let mut styles = vec![
            resolver.resolve(&tree.element(html)),
            resolver.resolve(&tree.element(body)),
        ];
        for i in 0..250 {
            let card = tree.add("div", Some(body));
            let ce = tree.element(card);
            ce.add_class("card");
            ce.add_class(&format!("card-{}", i % 4));
            styles.push(resolver.resolve(&ce));
            for j in 0..3 {
                let item = tree.add("span", Some(card));
                let ie = tree.element(item);
                ie.add_class("item");
                if j == 2 {
                    ie.add_class("badge");
                }
                styles.push(resolver.resolve(&ie));
            }
        }
        let mut resolver_u = StyleResolver::new(
            &[Stylesheet::parse(
                "html { font-family: sans-serif; font-size: 16px; line-height: 1.5; color: #111; }",
            )],
            media,
        );
        let tree_u = Rc::new(TestTree::new());
        let root_u = tree_u.add("html", None);
        let unique_styles: Vec<Arc<ComputedStyle>> = (0..1000)
            .map(|i| {
                let el = tree_u.element(tree_u.add("div", Some(root_u)));
                el.set_attr(
                    "style",
                    &format!(
                        "width: {}px; margin-top: {}px; color: rgb({}, {}, {});",
                        100 + i,
                        i % 32,
                        i % 256,
                        (i * 3) % 256,
                        (i * 7) % 256
                    ),
                );
                resolver_u.resolve(&el)
            })
            .collect();

        let (u1, g1, b1, _per1) = measure_styles(&styles);
        let (_u2, g2, _b2, per2) = measure_styles(&unique_styles);
        assert!(std::mem::size_of::<ComputedStyle>() < BASELINE_STYLE_SIZE);
        assert!(b1 < BASELINE_SHARED_BYTES);
        assert!(per2 < BASELINE_DISTINCT_BYTES_PER_ELEM);
        assert!(g1 < u1 * StyleGroupKind::COUNT);
        assert!(g2 < unique_styles.len() * 2);
        let first_ptrs = unique_styles[0].properties.group_ptrs();
        assert_eq!(
            first_ptrs[StyleGroupKind::InheritedFont.index()],
            unique_styles[999].properties.group_ptrs()[StyleGroupKind::InheritedFont.index()]
        );
    }

    #[test]
    fn interner_deduplicates_preserves_cow_and_handles_sets() {
        let mut a = PropertyMap::default();
        let mut b = PropertyMap::default();
        a.insert("color", PropertyValue::Color(Rgba::from_u8(1, 2, 3, 255)));
        b.insert("color", PropertyValue::Color(Rgba::from_u8(1, 2, 3, 255)));
        a.intern();
        b.intern();
        assert_eq!(a, b);
        assert_eq!(
            a.group_ptrs()[StyleGroupKind::InheritedColor.index()],
            b.group_ptrs()[StyleGroupKind::InheritedColor.index()]
        );
        // Copy-on-write mutation never mutates the previously interned sibling map.
        a.insert("color", PropertyValue::Color(Rgba::from_u8(9, 8, 7, 255)));
        assert_eq!(
            b.get("color"),
            Some(&PropertyValue::Color(Rgba::from_u8(1, 2, 3, 255)))
        );
        // Canonical -0.0 == 0.0 hash consistency inside interner.
        let mut z1 = PropertyMap::default();
        let mut z2 = PropertyMap::default();
        z1.insert("opacity", PropertyValue::Number(-0.0));
        z2.insert("opacity", PropertyValue::Number(0.0));
        z1.intern();
        z2.intern();
        assert_eq!(z1, z2);
        assert_eq!(
            z1.group_ptrs()[StyleGroupKind::Effects.index()],
            z2.group_ptrs()[StyleGroupKind::Effects.index()]
        );
        // PropertyIdSet inline -> bitset promotion preserves membership.
        let mut set = PropertyIdSet::default();
        for prop in ["display", "position", "width", "color", "opacity"] {
            assert!(set.insert(prop));
            assert!(!set.insert(prop));
        }
        for prop in ["display", "position", "width", "color", "opacity"] {
            assert!(set.contains(prop));
        }
        assert!(!set.contains("height"));
        assert!(property_id("display-visibility").is_some());
    }
}
