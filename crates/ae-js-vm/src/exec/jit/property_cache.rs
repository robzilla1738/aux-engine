//! Own-property inline caches for guarded Tier 1 regions.
//!
//! Spec: SPEC.md §14 (Tier 1 baseline templates with exact Frame reconstruction
//! and bidirectional deopt).
//!
//! The guarded region's property guards are the only place a compiled entry
//! touches the object model. A load guard ([`super::Guard::OwnInt32Property`])
//! needs the value of one own data property; a store guard
//! ([`super::Guard::WritableOwnProperty`]) needs the slot the deferred write
//! will land in. Both used to search the receiver's own property list by name
//! on every entry, which is the whole own-property lookup minus the prototype
//! walk.
//!
//! This cache removes that search for a repeated receiver *layout*. The first
//! access at a site records the receiver's [`JsCell::layout_id`] and the slot
//! index the name resolved to; every later access whose receiver has a cached
//! layout reads that slot directly. The shape is the guard: a receiver with a
//! different layout is a different shape, and a shape the site has not recorded
//! is either cached (up to [`POLYMORPHIC_LIMIT`]) or reported megamorphic, at
//! which point the region deopts through the ordinary typed bailout path and
//! Tier 0 owns the site for the rest of the evaluation.
//!
//! # Why a hit can never read a wrong slot
//!
//! `layout_id` is a hash, so a cached shape match is not by itself proof that
//! the slot still holds the property the site asked for. Every hit therefore
//! revalidates the recorded slot against the name and the attribute it is about
//! to rely on (the accessor bit for a load, plus writability for a store). A
//! failed revalidation is a miss, not a value: the cache falls back to the full
//! own-property search. A prototype property is never considered at all — when
//! the name has no own slot, the guard bails and Tier 0 performs the real
//! `[[Get]]` / `[[Set]]`, so an inherited value or an accessor is never
//! substituted for the own property the compiled path expected.

use crate::cell::{JsCell, KIND_ARGUMENTS, KIND_ARRAY, KIND_FUNCTION, KIND_ORDINARY, Key};
use crate::exec::exec_run::canonical_index;

/// Receiver layouts one property site caches before it reports megamorphic.
///
/// Two shapes is the classic monomorphic-then-polymorphic budget: a site that
/// alternates between two object shapes still runs compiled, and a third shape
/// is the point where a linear scan is cheaper than the dispatch this cache
/// would need.
pub const POLYMORPHIC_LIMIT: usize = 2;

/// Which half of a property access a cache site serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertySiteKind {
    /// Own data property read that feeds a leaf integer argument.
    Load,
    /// Own data property write the region commits after its leaf returns.
    Store,
}

/// An own property a cache resolved, as the guard needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OwnSlot {
    /// Index in the receiver's own property list.
    pub(crate) index: u32,
    /// NaN-box bits of the property's value, valid when `edge` is zero.
    pub(crate) imm: u64,
    /// Raw compressed pointer of the value's object edge, or zero for an
    /// immediate value.
    pub(crate) edge: u32,
}

/// Which receiver kinds a property site may serve.
///
/// A compiled site reads `props[slot]` directly. That is the interpreter's
/// answer for an ordinary object, and for a callable as well: a function's
/// `[[GetOwnProperty]]` is the ordinary one over its property list, so nothing
/// (elements, a mapped parameter, a proxy trap) is consulted before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OwnReceiver {
    /// Ordinary objects only. Every site, including stores.
    Ordinary,
    /// Also arrays and `arguments` objects, for a *load* whose caller resolved
    /// `length` and every index name through the exotic own-property path
    /// first, so the property list is the interpreter's answer for whatever
    /// name is left.
    IndexedLoad,
}

/// Why a property site's cache could not serve an entry.
///
/// Every variant is reported: the caller turns each one into a typed bailout
/// reason, so a cache that cannot serve a site is never silently skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheMiss {
    /// The receiver has no own property with the name. A prototype property is
    /// never substituted.
    Missing,
    /// The own property is an accessor. Its getter and setter are never run
    /// here; Tier 0 invokes the one the operation needs.
    Accessor,
    /// The own property is not writable, so a compiled store cannot write it.
    ReadOnly,
    /// A store target outside the compiled store subset: a name that resolves
    /// as an array index before the property list.
    StoreUnsupported,
    /// The receiver is not a plain object. A compiled site reads and writes
    /// `props[slot]` directly, which is the interpreter's answer only for a
    /// kind whose `[[Get]]` / `[[Set]]` consults nothing before the property
    /// list.
    NotPlainObject,
    /// A third receiver layout reached this site.
    Megamorphic,
}

/// How many receiver layouts a property site has cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyCacheState {
    /// No access has resolved through this site yet.
    Empty,
    /// One receiver layout is cached.
    Monomorphic,
    /// Two receiver layouts are cached.
    Polymorphic,
    /// A third layout was seen. The site stays out of the compiled region.
    Megamorphic,
}

/// What one property site's inline cache observed during an evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyCacheReport {
    /// Bytecode `pc` of the property op.
    pub pc: u32,
    /// Name the site resolved most recently, or the plan's constant name for a
    /// load site that never resolved one.
    pub key: Option<String>,
    /// Load or store site.
    pub kind: PropertySiteKind,
    /// Region entries served from a cached layout.
    pub hits: u64,
    /// Region entries that found no cached layout: a first or new shape, a
    /// revalidation failure, or an entry at a site that is already megamorphic.
    pub misses: u64,
    /// Cached receiver layouts: zero, one, or two.
    pub shapes: u32,
    /// State derived from the cached layouts and the megamorphic flag.
    pub state: PropertyCacheState,
}

/// One cached receiver layout and the slot the accessed name resolved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ShapeEntry {
    shape: u64,
    slot: u32,
}

/// One property site's inline cache.
#[derive(Debug, Clone)]
pub(crate) struct PropertyCache {
    entries: Vec<ShapeEntry>,
    hits: u64,
    misses: u64,
    megamorphic: bool,
    /// Slot the last successful resolution produced. A store site reads it to
    /// find the slot it validated before the leaf ran.
    resolved: Option<u32>,
    /// Name the last successful resolution used. A store site re-checks the
    /// slot against it when it commits the write, and the report names the site
    /// with it when the plan has no constant name.
    last_key: Option<String>,
}

impl PropertyCache {
    /// An empty cache for one guard site.
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::new(),
            hits: 0,
            misses: 0,
            megamorphic: false,
            resolved: None,
            last_key: None,
        }
    }

    /// Resolves `key` on `object` for a site of `kind`, through the cache.
    ///
    /// `Ok` is an own data property the guard can use: a value for a load, a
    /// writable slot for a store. Every `Err` is a typed reason the caller must
    /// report as a bailout.
    pub(crate) fn resolve(
        &mut self,
        object: &JsCell,
        key: &str,
        kind: PropertySiteKind,
        receiver: OwnReceiver,
    ) -> Result<OwnSlot, CacheMiss> {
        // Both compiled accesses model the *ordinary* own-property algorithm:
        // they read `props[slot]` directly. Every other kind may consult
        // something before the property list — typed array elements, a String's
        // `length` or index, a RegExp `lastIndex`, an array `length`, a live DOM
        // collection's named properties, a proxy trap, a module namespace
        // export — and would disagree with the slot for exactly those names. A
        // compiled store additionally writes `props[slot].value` directly, which
        // is the ordinary `[[Set]]` outcome only for the same kinds, and an
        // array-index name is resolved before the property list even there.
        let servable = match receiver {
            OwnReceiver::Ordinary => object.kind == KIND_ORDINARY,
            OwnReceiver::IndexedLoad => matches!(
                object.kind,
                KIND_ORDINARY | KIND_FUNCTION | KIND_ARRAY | KIND_ARGUMENTS
            ),
        };
        if !servable {
            self.resolved = None;
            return Err(CacheMiss::NotPlainObject);
        }
        if kind == PropertySiteKind::Store && canonical_index(key).is_some() {
            self.resolved = None;
            return Err(CacheMiss::StoreUnsupported);
        }
        if self.megamorphic {
            // The site already gave up on this region. It keeps reporting the
            // miss so the counters stay "one per entry" and the cache never
            // grows again.
            self.misses = self.misses.saturating_add(1);
            self.resolved = None;
            return Err(CacheMiss::Megamorphic);
        }
        let shape = object.layout_id();
        let cached = self
            .entries
            .iter()
            .find(|entry| entry.shape == shape)
            .map(|entry| entry.slot);
        if let Some(slot) = cached
            && let Ok(Some(found)) = probe(object, slot, key, kind)
        {
            self.hits = self.hits.saturating_add(1);
            self.resolve_to(found.index, key);
            return Ok(found);
        }
        // Every remaining path is a miss: a layout the site has not seen, a
        // cached slot that failed revalidation, or an own property the guard
        // cannot serve.
        self.misses = self.misses.saturating_add(1);
        self.resolved = None;
        if cached.is_none() && self.entries.len() >= POLYMORPHIC_LIMIT {
            self.megamorphic = true;
            return Err(CacheMiss::Megamorphic);
        }
        let Some(slot) = lookup(object, key) else {
            return Err(CacheMiss::Missing);
        };
        let found = probe(object, slot, key, kind)?.ok_or(CacheMiss::Missing)?;
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.shape == shape) {
            entry.slot = found.index;
        } else {
            self.entries.push(ShapeEntry {
                shape,
                slot: found.index,
            });
        }
        self.resolve_to(found.index, key);
        Ok(found)
    }

    /// Records a successful resolution.
    fn resolve_to(&mut self, slot: u32, key: &str) {
        self.resolved = Some(slot);
        if self.last_key.as_deref() != Some(key) {
            self.last_key = Some(key.to_owned());
        }
    }

    /// The slot the last successful resolution produced, or `None` when the
    /// site has not resolved a property yet.
    pub(crate) fn resolved_slot(&self) -> Option<u32> {
        self.resolved
    }

    /// True when the name this site last resolved is `key`, so the slot it
    /// resolved is that property's slot and not a neighbour's.
    pub(crate) fn proves_key(&self, key: &Key) -> bool {
        match (self.last_key.as_deref(), key) {
            (Some(name), Key::Str(text)) => name == text,
            _ => false,
        }
    }

    /// What this site observed, for [`super::Tier1Execution::property_caches`].
    ///
    /// `name` is the plan's constant property name, when the plan has one.
    pub(crate) fn report(
        &self,
        pc: u32,
        kind: PropertySiteKind,
        name: Option<&str>,
    ) -> PropertyCacheReport {
        let shapes = u32::try_from(self.entries.len()).unwrap_or(u32::MAX);
        let state = if self.megamorphic {
            PropertyCacheState::Megamorphic
        } else {
            match self.entries.len() {
                0 => PropertyCacheState::Empty,
                1 => PropertyCacheState::Monomorphic,
                _ => PropertyCacheState::Polymorphic,
            }
        };
        PropertyCacheReport {
            pc,
            key: self.last_key.clone().or_else(|| name.map(str::to_owned)),
            kind,
            hits: self.hits,
            misses: self.misses,
            shapes,
            state,
        }
    }
}

/// The own property slot whose name is exactly `key`, in insertion order.
fn lookup(object: &JsCell, key: &str) -> Option<u32> {
    object
        .prop_pos_str(key)
        .and_then(|index| u32::try_from(index).ok())
}

/// Reads `slot` and checks that it is still the property the site expects.
///
/// `Ok(None)` means the slot no longer names `key`, so the cache must search
/// again. `Err` is an own property that exists but that this guard may not use.
fn probe(
    object: &JsCell,
    slot: u32,
    key: &str,
    kind: PropertySiteKind,
) -> Result<Option<OwnSlot>, CacheMiss> {
    let Some(prop) = usize::try_from(slot)
        .ok()
        .and_then(|index| object.props.get(index))
    else {
        return Ok(None);
    };
    if !matches!(&prop.key, Key::Str(text) if text == key) {
        return Ok(None);
    }
    if prop.accessor {
        return Err(CacheMiss::Accessor);
    }
    if kind == PropertySiteKind::Store && !prop.writable {
        return Err(CacheMiss::ReadOnly);
    }
    Ok(Some(OwnSlot {
        index: slot,
        imm: prop.value.imm,
        edge: prop.value.edge.raw().raw(),
    }))
}

#[cfg(test)]
mod tests {
    use super::{
        CacheMiss, OwnReceiver, POLYMORPHIC_LIMIT, PropertyCache, PropertyCacheState,
        PropertySiteKind,
    };
    use crate::cell::{JsCell, Key, Prop};
    use crate::value;

    fn object(props: &[(&str, f64)]) -> JsCell {
        let mut cell = JsCell::ordinary();
        for (name, value) in props {
            cell.push_prop(Prop::data(
                Key::Str((*name).to_owned()),
                value::float_bits(*value),
            ));
        }
        cell
    }

    fn value_of(slot: super::OwnSlot) -> f64 {
        f64::from_bits(slot.imm)
    }

    #[test]
    fn first_access_records_and_later_hits_reuse_the_slot() {
        let mut cache = PropertyCache::new();
        let first = object(&[("y", 7.0), ("x", 1.0)]);
        let resolved = cache.resolve(&first, "x", PropertySiteKind::Load, OwnReceiver::Ordinary);
        assert_eq!(resolved.map(value_of), Ok(1.0));
        assert_eq!(resolved.map(|slot| slot.index), Ok(1));
        for _ in 0..4 {
            let second = object(&[("y", 7.0), ("x", 2.0)]);
            let hit = cache.resolve(&second, "x", PropertySiteKind::Load, OwnReceiver::Ordinary);
            assert_eq!(hit.map(value_of), Ok(2.0));
        }
        let report = cache.report(0, PropertySiteKind::Load, Some("x"));
        assert_eq!(report.hits, 4);
        assert_eq!(report.misses, 1);
        assert_eq!(report.shapes, 1);
        assert_eq!(report.state, PropertyCacheState::Monomorphic);
    }

    #[test]
    fn a_second_shape_is_polymorphic() {
        let mut cache = PropertyCache::new();
        let narrow = object(&[("x", 1.0)]);
        let wide = object(&[("a", 0.0), ("x", 2.0)]);
        assert_eq!(
            cache
                .resolve(&narrow, "x", PropertySiteKind::Load, OwnReceiver::Ordinary)
                .map(value_of),
            Ok(1.0)
        );
        assert_eq!(
            cache
                .resolve(&wide, "x", PropertySiteKind::Load, OwnReceiver::Ordinary)
                .map(value_of),
            Ok(2.0)
        );
        // Both layouts are cached: the second visit to either one is a hit.
        assert_eq!(
            cache
                .resolve(&narrow, "x", PropertySiteKind::Load, OwnReceiver::Ordinary)
                .map(value_of),
            Ok(1.0)
        );
        assert_eq!(
            cache
                .resolve(&wide, "x", PropertySiteKind::Load, OwnReceiver::Ordinary)
                .map(value_of),
            Ok(2.0)
        );
        let report = cache.report(0, PropertySiteKind::Load, Some("x"));
        assert_eq!(report.hits, 2, "{report:?}");
        assert_eq!(report.misses, 2, "{report:?}");
        assert_eq!(report.shapes, 2);
        assert_eq!(report.state, PropertyCacheState::Polymorphic);
    }

    #[test]
    fn a_third_shape_is_megamorphic() {
        let mut cache = PropertyCache::new();
        for width in 0..POLYMORPHIC_LIMIT {
            let mut cell = JsCell::ordinary();
            for index in 0..width {
                cell.push_prop(Prop::data(
                    Key::Str(format!("p{index}")),
                    value::float_bits(0.0),
                ));
            }
            cell.push_prop(Prop::data(Key::Str("x".to_owned()), value::float_bits(1.0)));
            assert!(
                cache
                    .resolve(&cell, "x", PropertySiteKind::Load, OwnReceiver::Ordinary)
                    .is_ok()
            );
        }
        let third = object(&[("q", 0.0), ("x", 3.0)]);
        assert_eq!(
            cache.resolve(&third, "x", PropertySiteKind::Load, OwnReceiver::Ordinary),
            Err(CacheMiss::Megamorphic)
        );
        // A site that gave up stays given up, even for a cached layout.
        assert_eq!(
            cache.resolve(&third, "x", PropertySiteKind::Load, OwnReceiver::Ordinary),
            Err(CacheMiss::Megamorphic)
        );
        let report = cache.report(0, PropertySiteKind::Load, Some("x"));
        assert_eq!(report.state, PropertyCacheState::Megamorphic);
        assert_eq!(report.shapes, 2);
        assert_eq!(report.hits, 0);
        // Three layouts and one retry at a site that had already given up.
        assert_eq!(report.misses, 4);
    }

    #[test]
    fn an_accessor_is_a_typed_miss_and_is_not_run() {
        let mut cache = PropertyCache::new();
        let mut cell = object(&[("x", 1.0)]);
        // The crate's accessor shape: no getter or setter function is needed
        // for the cache to refuse it.
        cell.props[0].accessor = true;
        assert_eq!(
            cache.resolve(&cell, "x", PropertySiteKind::Load, OwnReceiver::Ordinary),
            Err(CacheMiss::Accessor)
        );
        assert!(cache.entries.is_empty(), "an accessor is never cached");
    }

    #[test]
    fn a_read_only_property_refuses_a_store_but_serves_a_load() {
        let mut cache = PropertyCache::new();
        let mut cell = object(&[("x", 1.0)]);
        cell.props[0].writable = false;
        assert_eq!(
            cache.resolve(&cell, "x", PropertySiteKind::Store, OwnReceiver::Ordinary),
            Err(CacheMiss::ReadOnly)
        );
        assert!(
            cache
                .resolve(&cell, "x", PropertySiteKind::Load, OwnReceiver::Ordinary)
                .is_ok()
        );
    }

    #[test]
    fn an_exotic_receiver_or_index_name_refuses_a_store() {
        let mut cache = PropertyCache::new();
        let mut array = JsCell::blank(crate::cell::KIND_ARRAY);
        array
            .props
            .push(Prop::data(Key::Str("x".to_owned()), value::float_bits(1.0)));
        assert_eq!(
            cache.resolve(&array, "x", PropertySiteKind::Store, OwnReceiver::Ordinary),
            Err(CacheMiss::NotPlainObject)
        );
        // The same receiver cannot serve a load either: an array's `[[Get]]`
        // consults its elements before the property list.
        assert_eq!(
            cache.resolve(&array, "x", PropertySiteKind::Load, OwnReceiver::Ordinary),
            Err(CacheMiss::NotPlainObject)
        );
        // `0` is an array index, so `[[Set]]` resolves it before the property
        // list; the guard must not write the property list slot.
        let indexed = object(&[("0", 1.0)]);
        assert_eq!(
            cache.resolve(
                &indexed,
                "0",
                PropertySiteKind::Store,
                OwnReceiver::Ordinary
            ),
            Err(CacheMiss::StoreUnsupported)
        );
        assert!(
            cache
                .resolve(&indexed, "0", PropertySiteKind::Load, OwnReceiver::Ordinary)
                .is_ok()
        );
    }

    #[test]
    fn a_missing_own_property_is_not_a_prototype_read() {
        let mut cache = PropertyCache::new();
        let cell = object(&[("y", 1.0)]);
        assert_eq!(
            cache.resolve(&cell, "x", PropertySiteKind::Load, OwnReceiver::Ordinary),
            Err(CacheMiss::Missing)
        );
        assert_eq!(
            cache.report(0, PropertySiteKind::Load, Some("x")).state,
            PropertyCacheState::Empty
        );
    }
}
