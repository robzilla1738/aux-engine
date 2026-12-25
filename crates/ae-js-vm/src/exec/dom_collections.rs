//! Web IDL legacy platform object semantics for the live DOM collections.
//!
//! Spec: WHATWG Web IDL §3.9. `HTMLCollection` (WHATWG DOM §4.9),
//! `NamedNodeMap` (WHATWG DOM §4.9), and `DOMStringMap` (WHATWG HTML §3.2.6.5)
//! are legacy platform objects: their indexed and named properties are not
//! real own properties, but [[GetOwnProperty]] exposes them, and [[Set]],
//! [[DefineOwnProperty]], [[Delete]], and [[OwnPropertyKeys]] decide what a
//! script may do with them.
//!
//! A named property is never materialized. Every read re-runs the host query
//! (`id`/`name` over the collection's members, an attribute lookup, or a
//! `data-*` lookup), so a tree or attribute mutation is visible through
//! `collection.foo`, `Object.getOwnPropertyNames`, and `for...in` immediately.
//! `NodeList` has an indexed getter but no named getter, so it is served here
//! for its indices only; a `querySelectorAll` snapshot keeps its fixed own
//! index properties.
//!
//! The named shapes are:
//!
//! * [`LegacyShape::Collection`] — `HTMLCollection`: supported indices
//!   `0..length` plus names from each member's `id` (any namespace) and `name`
//!   (HTML namespace only), each non-empty, in tree order and de-duplicated.
//!   Named properties are non-writable and non-enumerable
//!   (`[LegacyUnenumerableNamedProperties]`).
//! * [`LegacyShape::AttributeMap`] — `NamedNodeMap`: supported indices
//!   `0..length` plus the attribute qualified names, in insertion order.
//! * [`LegacyShape::StringMap`] — `DOMStringMap`: `data-*` supported names with
//!   a named getter, setter, and deleter; named properties are writable and
//!   enumerable, and `[LegacyOverrideBuiltIns]` lets them win over a same-named
//!   prototype member.
//! * [`LegacyShape::Style`] — `CSSStyleDeclaration`: declared inline properties
//!   in IDL form, plus a dashed or `float` raw name. Named properties are
//!   writable and enumerable. Interface members stay on the prototype because
//!   the interface does not set `[LegacyOverrideBuiltIns]`.

use ae_gc::Gc;

use super::exec_run::{fail_gc, parse_key};
use super::{Fail, Interp, OwnProperty, PKey, PropertyDesc, Val, host};
use crate::cell::{
    JsCell, KIND_CSS_RULE_LIST, KIND_DOM_ATTR_MAP, KIND_DOM_COLLECTION, KIND_DOM_STRING_MAP,
    KIND_DOM_STYLE, KIND_DOM_TOKEN_LIST,
};
use crate::native::{DOM_CACHE_ROOT, DOM_STRING_MAP_PROTO_ROOT};

/// The `primitive_id` of a live `HTMLCollection` cell (WHATWG DOM §4.9).
const SHAPE_HTML_COLLECTION: u32 = 1;

/// The Web IDL legacy platform object shapes this module serves.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LegacyShape {
    /// `HTMLCollection`: indexed properties plus `id`/`name` named properties.
    Collection,
    /// `NamedNodeMap`: indexed properties plus attribute-name named properties.
    AttributeMap,
    /// `DOMStringMap`: `data-*` named properties with a setter and deleter.
    StringMap,
    /// `CSSStyleDeclaration`: mutable inline/rule declarations with a named setter and deleter.
    Style,
    /// Read-only computed `CSSStyleDeclaration` (`Window.getComputedStyle`).
    ComputedStyle,
}

impl LegacyShape {
    /// Whether the object has a named property setter (Web IDL §3.9.2).
    const fn named_properties_writable(self) -> bool {
        matches!(self, Self::StringMap | Self::Style)
    }

    /// Whether the object implements `[LegacyUnenumerableNamedProperties]`.
    const fn named_properties_enumerable(self) -> bool {
        matches!(self, Self::StringMap | Self::Style | Self::ComputedStyle)
    }

    /// Whether the object implements `[LegacyOverrideBuiltIns]`, which makes a
    /// supported name win over a same-named prototype member. `DOMStringMap`
    /// declares it; `HTMLCollection` and `NamedNodeMap` do not.
    const fn overrides_built_ins(self) -> bool {
        matches!(self, Self::StringMap)
    }
}

/// The first five characters of a `data-*` attribute name.
const DATA_PREFIX: &str = "data-";

/// Splits a `data-*` attribute name into its supported property name.
///
/// Spec: WHATWG HTML §3.2.6.5. The suffix drops the `data-` prefix, and every
/// `-` followed by an ASCII lower alpha is removed while that letter is
/// uppercased (`data-date-of-birth` is `dateOfBirth`); a `-` that ends the
/// name stays (`data-id-` is `id-`), and `data-` is the empty name.
fn dom_string_map_name(attribute: &str) -> Option<String> {
    let suffix = attribute.strip_prefix(DATA_PREFIX)?;
    let mut name = String::with_capacity(suffix.len());
    let mut units = suffix.chars().peekable();
    while let Some(unit) = units.next() {
        if unit == '-' && units.peek().is_some_and(|next| next.is_ascii_lowercase()) {
            if let Some(next) = units.next() {
                name.push(next.to_ascii_uppercase());
            }
        } else {
            name.push(unit);
        }
    }
    Some(name)
}

/// The `data-*` attribute name a supported property name reflects.
///
/// Spec: WHATWG HTML §3.2.6.5. Every uppercase ASCII letter becomes `-` plus
/// its lowercase form (`middleName` is `data-middle-name`).
fn dom_string_map_attribute(name: &str) -> String {
    let mut attribute = String::with_capacity(DATA_PREFIX.len().saturating_add(name.len()));
    attribute.push_str(DATA_PREFIX);
    for unit in name.chars() {
        if unit.is_ascii_uppercase() {
            attribute.push('-');
            attribute.push(unit.to_ascii_lowercase());
        } else {
            attribute.push(unit);
        }
    }
    attribute
}

impl<'gc> Interp<'gc> {
    /// The Web IDL legacy platform object shape of `cell`, if it is one.
    pub(crate) fn dom_legacy_shape(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Option<LegacyShape>, Fail<'gc>> {
        match self.kind(cell)? {
            KIND_DOM_COLLECTION => {
                if !self.dom_collection_is_live(cell)? {
                    return Ok(None);
                }
                let shape = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
                Ok((shape == SHAPE_HTML_COLLECTION).then_some(LegacyShape::Collection))
            }
            KIND_DOM_ATTR_MAP => Ok(Some(LegacyShape::AttributeMap)),
            KIND_DOM_STRING_MAP => Ok(Some(LegacyShape::StringMap)),
            KIND_DOM_STYLE => {
                if self.style_mode(cell)? == super::css_style::STYLE_COMPUTED {
                    Ok(Some(LegacyShape::ComputedStyle))
                } else {
                    Ok(Some(LegacyShape::Style))
                }
            }
            _ => Ok(None),
        }
    }

    /// The element a `DOMStringMap` belongs to.
    fn dom_string_map_element(&mut self, cell: Gc<'gc, JsCell>) -> Result<u64, Fail<'gc>> {
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        text.parse::<u64>()
            .map_err(|_| host("DOMStringMap holds a corrupt element handle"))
    }

    /// The number of attributes in a live `NamedNodeMap`.
    fn dom_attribute_map_count(&mut self, cell: Gc<'gc, JsCell>) -> Result<usize, Fail<'gc>> {
        let (_, element) = self.dom_attribute_map_element(Val::from_cell(cell))?;
        Ok(self
            .dom_host_call(|host| host.attribute_names_ns(element))?
            .len())
    }

    /// Whether `cell` exposes indexed properties through Web IDL §3.9.
    fn dom_has_indexed_properties(&mut self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        match self.kind(cell)? {
            KIND_DOM_COLLECTION => self.dom_collection_is_live(cell),
            KIND_DOM_ATTR_MAP | KIND_DOM_TOKEN_LIST | KIND_DOM_STYLE | KIND_CSS_RULE_LIST => {
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Whether `index` is a supported property index (Web IDL §3.9.1).
    fn dom_legacy_index_supported(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<bool, Fail<'gc>> {
        match self.kind(cell)? {
            KIND_DOM_COLLECTION => self.dom_collection_has_index(cell, index),
            KIND_DOM_ATTR_MAP => Ok((index as usize) < self.dom_attribute_map_count(cell)?),
            KIND_DOM_TOKEN_LIST => {
                let element = self.dom_cell_handle(cell)?;
                let attr = self.dom_token_list_attr_cell(cell)?;
                let tokens = self.dom_live_token_set(element, attr)?;
                Ok(usize::try_from(index).is_ok_and(|i| i < tokens.len()))
            }
            KIND_DOM_STYLE => {
                let len = self.style_len(cell)?;
                Ok(usize::try_from(index).is_ok_and(|i| i < len))
            }
            KIND_CSS_RULE_LIST => {
                let len = self.css_rule_list_len(cell)?;
                Ok(index < len)
            }
            _ => Ok(false),
        }
    }

    /// The supported property names of the object, in specification order.
    ///
    /// Spec: WHATWG DOM §4.9 (`HTMLCollection`, `NamedNodeMap`) and WHATWG HTML
    /// §3.2.6.5 (`DOMStringMap`). Duplicates keep their first position.
    pub(crate) fn dom_legacy_supported_names(
        &mut self,
        cell: Gc<'gc, JsCell>,
        shape: LegacyShape,
    ) -> Result<Vec<String>, Fail<'gc>> {
        let mut names: Vec<String> = Vec::new();
        match shape {
            LegacyShape::Collection => {
                names.clone_from(&self.dom_collection_names(cell)?.ordered);
            }
            LegacyShape::AttributeMap => {
                let (_, element) = self.dom_attribute_map_element(Val::from_cell(cell))?;
                let html_element = self.dom_attr_is_html_element(element)?;
                for attribute in self.dom_host_call(|host| host.attribute_names_ns(element))? {
                    // Spec: WHATWG DOM §4.9. An HTML element's supported names
                    // are ASCII-lowercase only.
                    if html_element && attribute.name.to_ascii_lowercase() != attribute.name {
                        continue;
                    }
                    if !names.iter().any(|name| name == &attribute.name) {
                        names.push(attribute.name);
                    }
                }
            }
            LegacyShape::StringMap => {
                let element = self.dom_string_map_element(cell)?;
                for attribute in self.dom_host_call(|host| host.attribute_names_ns(element))? {
                    if attribute.namespace.is_some() {
                        continue;
                    }
                    // Spec: WHATWG HTML §3.2.6.5. A `data-*` name whose suffix
                    // contains an ASCII upper alpha has no name-value pair.
                    let Some(suffix) = attribute.name.strip_prefix(DATA_PREFIX) else {
                        continue;
                    };
                    if suffix.chars().any(|unit| unit.is_ascii_uppercase()) {
                        continue;
                    }
                    let Some(name) = dom_string_map_name(&attribute.name) else {
                        continue;
                    };
                    if !names.iter().any(|existing| existing == &name) {
                        names.push(name);
                    }
                }
            }
            LegacyShape::Style | LegacyShape::ComputedStyle => {
                names.extend(self.style_supported_names(cell)?);
            }
        }
        Ok(names)
    }

    /// Web IDL §3.9.7 steps 2–5: checks that `name` is not shadowed by an
    /// indexed property, own property, or (without `[LegacyOverrideBuiltIns]`)
    /// a prototype-chain property.
    fn dom_legacy_named_not_shadowed(
        &mut self,
        cell: Gc<'gc, JsCell>,
        shape: LegacyShape,
        name: &str,
    ) -> Result<bool, Fail<'gc>> {
        let key = parse_key(name);
        if let PKey::Index(index) = key
            && self.dom_legacy_index_supported(cell, index)?
        {
            return Ok(false);
        }
        if self.prop_at(cell, &key)?.is_some() {
            return Ok(false);
        }
        if shape.overrides_built_ins() {
            return Ok(true);
        }
        let mut current = self.proto_of(cell)?;
        while let Some(prototype) = current {
            if self.prop_at(prototype, &key)?.is_some() {
                return Ok(false);
            }
            current = self.proto_of(prototype)?;
        }
        Ok(true)
    }

    /// Whether `name` is a visible named property of `cell`.
    pub(crate) fn dom_legacy_named_visible(
        &mut self,
        cell: Gc<'gc, JsCell>,
        shape: LegacyShape,
        name: &str,
    ) -> Result<bool, Fail<'gc>> {
        if matches!(shape, LegacyShape::Style) {
            if !self.style_inline_has_named(cell, name)? {
                return Ok(false);
            }
            return self.dom_legacy_named_not_shadowed(cell, shape, name);
        }
        if matches!(shape, LegacyShape::ComputedStyle) {
            if !self.dom_legacy_named_not_shadowed(cell, shape, name)? {
                return Ok(false);
            }
            if let Some(has) = self.style_computed_has_named_fast(cell, name)? {
                return Ok(has);
            }
            let names = self.dom_legacy_supported_names(cell, shape)?;
            return Ok(names.iter().any(|candidate| candidate == name));
        }
        if matches!(shape, LegacyShape::Collection) {
            // A name a property already shadows (`length`, `item`) is answered
            // without reading the members.
            return Ok(self.dom_legacy_named_not_shadowed(cell, shape, name)?
                && self.dom_collection_names(cell)?.get(name).is_some());
        }
        let names = self.dom_legacy_supported_names(cell, shape)?;
        Ok(names.iter().any(|candidate| candidate == name)
            && self.dom_legacy_named_not_shadowed(cell, shape, name)?)
    }

    /// Web IDL §3.9.2: `[[Set]]` reads its own descriptor with
    /// `ignoreNamedProps` true, so a visible named property with no named setter
    /// is skipped during the prototype walk instead of rejecting the write
    /// there. `DOMStringMap` implements a named setter, so it never skips.
    pub(crate) fn dom_legacy_named_ignored_for_set(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<bool, Fail<'gc>> {
        let PKey::Str(name) = key else {
            return Ok(false);
        };
        let Some(shape) = self.dom_legacy_shape(cell)? else {
            return Ok(false);
        };
        if matches!(
            shape,
            LegacyShape::StringMap | LegacyShape::Style | LegacyShape::ComputedStyle
        ) {
            return Ok(false);
        }
        self.dom_legacy_named_visible(cell, shape, name)
    }

    /// The value of a visible named property, without wrapping the descriptor.
    fn dom_legacy_named_value(
        &mut self,
        cell: Gc<'gc, JsCell>,
        shape: LegacyShape,
        name: &str,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        match shape {
            LegacyShape::Collection => match self.dom_collection_named_member(cell, name)? {
                Some(handle) => Ok(Some(self.dom_wrap(handle)?)),
                None => Ok(None),
            },
            LegacyShape::AttributeMap => {
                let (_, element) = self.dom_attribute_map_element(Val::from_cell(cell))?;
                let names = self.dom_host_call(|host| host.attribute_names_ns(element))?;
                let Some(attribute) = names.iter().find(|attribute| attribute.name == name) else {
                    return Ok(None);
                };
                let attribute = attribute.clone();
                Ok(Some(self.dom_wrap_attribute(element, &attribute)?))
            }
            LegacyShape::StringMap => {
                let element = self.dom_string_map_element(cell)?;
                let attribute = dom_string_map_attribute(name);
                match self.dom_host_call(|host| host.get_attribute_ns(element, None, &attribute))? {
                    Some(value) => Ok(Some(self.new_string(&value)?)),
                    None => Ok(None),
                }
            }
            LegacyShape::Style | LegacyShape::ComputedStyle => {
                let Some(value) = self.style_named_value(cell, name)? else {
                    return Ok(None);
                };
                Ok(Some(self.new_string(&value)?))
            }
        }
    }

    /// The own indexed member of a live collection, for the `[[Get]]` walk.
    fn dom_legacy_index_value(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        match self.kind(cell)? {
            KIND_DOM_COLLECTION => self.dom_collection_index(cell, index),
            KIND_DOM_STYLE => {
                let Some(name) = self.style_item_name(cell, index)? else {
                    return Ok(None);
                };
                Ok(Some(self.new_string(&name)?))
            }
            KIND_CSS_RULE_LIST => self.css_rule_list_index(cell, index),
            _ => Ok(None),
        }
    }

    /// Web IDL §3.9.1: the indexed or named own value a `[[Get]]` walk returns
    /// for a legacy platform object.
    pub(crate) fn dom_legacy_own_get(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if let PKey::Index(index) = key
            && self.dom_has_indexed_properties(cell)?
        {
            // A `NamedNodeMap` keeps its index properties materialized, so a
            // real property answers before the exotic getter; a live collection
            // has no real index property and re-reads the host here.
            if self.prop_at(cell, key)?.is_some() {
                return Ok(None);
            }
            return self.dom_legacy_index_value(cell, *index);
        }
        let Some(shape) = self.dom_legacy_shape(cell)? else {
            return Ok(None);
        };
        let PKey::Str(name) = key else {
            return Ok(None);
        };
        if !self.dom_legacy_named_visible(cell, shape, name)? {
            return Ok(None);
        }
        self.dom_legacy_named_value(cell, shape, name)
    }

    /// Web IDL §3.9.1: whether `key` is an own property for `in` and
    /// `hasOwnProperty`. `None` defers to the ordinary lookup.
    pub(crate) fn dom_legacy_own_has(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<Option<bool>, Fail<'gc>> {
        if let PKey::Index(index) = key
            && self.dom_has_indexed_properties(cell)?
        {
            return Ok(Some(
                self.prop_at(cell, key)?.is_some()
                    || self.dom_legacy_index_supported(cell, *index)?,
            ));
        }
        let Some(shape) = self.dom_legacy_shape(cell)? else {
            return Ok(None);
        };
        let PKey::Str(name) = key else {
            return Ok(None);
        };
        if self.dom_legacy_named_visible(cell, shape, name)? {
            Ok(Some(true))
        } else {
            Ok(None)
        }
    }

    /// Web IDL §3.9.1: the own property descriptor of a visible named property.
    pub(crate) fn dom_legacy_named_own_property(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<Option<OwnProperty<'gc>>, Fail<'gc>> {
        let PKey::Str(name) = key else {
            return Ok(None);
        };
        let Some(shape) = self.dom_legacy_shape(cell)? else {
            return Ok(None);
        };
        if !self.dom_legacy_named_visible(cell, shape, name)? {
            return Ok(None);
        }
        let Some(value) = self.dom_legacy_named_value(cell, shape, name)? else {
            return Ok(None);
        };
        Ok(Some(OwnProperty {
            value,
            getter: None,
            setter: None,
            // A named property is writable only when the interface has a
            // named property setter.
            writable: shape.named_properties_writable(),
            enumerable: shape.named_properties_enumerable(),
            configurable: true,
            accessor: false,
        }))
    }

    /// The visible supported property names, as own keys.
    pub(crate) fn dom_legacy_named_keys(
        &mut self,
        cell: Gc<'gc, JsCell>,
        shape: LegacyShape,
    ) -> Result<Vec<PKey>, Fail<'gc>> {
        let names = self.dom_legacy_supported_names(cell, shape)?;
        let mut keys = Vec::with_capacity(names.len());
        for name in &names {
            if self.dom_legacy_named_not_shadowed(cell, shape, name)? {
                keys.push(PKey::Str(name.as_str().into()));
            }
        }
        Ok(keys)
    }

    /// Invokes the `DOMStringMap` named property setter (WHATWG HTML §3.2.6.5):
    /// an existing `data-*` attribute changes value, otherwise the attribute is
    /// created from the camelCase property name.
    fn dom_string_map_set(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
        value: &str,
    ) -> Result<(), Fail<'gc>> {
        // A `-` followed by an ASCII lower alpha cannot round-trip through the
        // camel-case mapping, so the specification rejects it outright.
        let mut units = name.chars().peekable();
        while let Some(unit) = units.next() {
            if unit == '-' && units.peek().is_some_and(|next| next.is_ascii_lowercase()) {
                return Err(self.dom_exception(
                    "SyntaxError",
                    "the property name contains a hyphen followed by a lowercase letter",
                ));
            }
        }
        let element = self.dom_string_map_element(cell)?;
        let attribute = dom_string_map_attribute(name);
        self.dom_host_call(|host| host.set_attribute_ns(element, None, &attribute, value))?;
        Ok(())
    }

    /// Invokes the `DOMStringMap` named property deleter.
    fn dom_string_map_delete(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<(), Fail<'gc>> {
        let element = self.dom_string_map_element(cell)?;
        let attribute = dom_string_map_attribute(name);
        self.dom_host_call(|host| host.remove_attribute_ns(element, None, &attribute))?;
        Ok(())
    }

    /// Web IDL §3.9.2 `[[Set]]` step 1: a legacy platform object with a named
    /// property setter handles the write itself when it is the receiver.
    /// Returns `true` when the write was intercepted.
    pub(crate) fn dom_legacy_named_set(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        value: Val<'gc>,
        receiver: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let same_receiver = receiver.cell.is_some_and(|receiver_cell| {
            receiver_cell.compressed().raw() == cell.compressed().raw()
        });
        if !same_receiver {
            return Ok(false);
        }
        let Some(shape) = self.dom_legacy_shape(cell)? else {
            return Ok(false);
        };
        let PKey::Str(name) = key else {
            return Ok(false);
        };
        let name = name.clone();
        match shape {
            LegacyShape::StringMap => {
                let value = self.to_string(value)?;
                self.dom_string_map_set(cell, &name, &value)?;
                Ok(true)
            }
            // An interface member (`cssText`, `setProperty`, …) is not a named
            // property, so the prototype setter runs. Any other name is the
            // CSS property setter, including a property that is not declared yet.
            LegacyShape::Style | LegacyShape::ComputedStyle => {
                let value = self.to_string(value)?;
                Ok(self.style_assign(cell, &name, &value)?)
            }
            LegacyShape::Collection | LegacyShape::AttributeMap => Ok(false),
        }
    }

    /// Web IDL §3.9.3 `[[DefineOwnProperty]]`. `Some` is the internal method's
    /// result; `None` defers to the ordinary algorithm.
    pub(crate) fn dom_legacy_define(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        desc: PropertyDesc<'gc>,
    ) -> Result<Option<bool>, Fail<'gc>> {
        // Step 1: none of these interfaces has an indexed property setter, so
        // an array index can never be defined.
        if let PKey::Index(_) = key
            && self.dom_has_indexed_properties(cell)?
        {
            return Ok(Some(false));
        }
        let Some(shape) = self.dom_legacy_shape(cell)? else {
            return Ok(None);
        };
        let PKey::Str(name) = key else {
            return Ok(None);
        };
        if self.prop_at(cell, key)?.is_some() {
            return Ok(None);
        }
        let names = self.dom_legacy_supported_names(cell, shape)?;
        let supported = names.iter().any(|candidate| name == candidate);
        match shape {
            LegacyShape::StringMap => {
                // Web IDL §3.9.3: an accessor or generic descriptor cannot
                // describe a named property, and the setter converts
                // `Desc.[[Value]]` to a DOMString.
                if !desc.is_data() {
                    return Ok(Some(false));
                }
                let name = name.clone();
                let value = self.to_string(desc.value.unwrap_or_else(Val::undef))?;
                self.dom_string_map_set(cell, &name, &value)?;
                Ok(Some(true))
            }
            LegacyShape::Style => {
                if !desc.is_data() {
                    return Ok(Some(false));
                }
                let name = name.clone();
                let value = self.to_string(desc.value.unwrap_or_else(Val::undef))?;
                if self.style_assign(cell, &name, &value)? {
                    Ok(Some(true))
                } else {
                    Ok(None)
                }
            }
            // Step 2: a supported name without a named property setter is not
            // definable; an unsupported name falls through to the ordinary
            // algorithm and becomes a shadowing expando.
            _ if supported => Ok(Some(false)),
            _ => Ok(None),
        }
    }

    /// Web IDL §3.9.4 `[[Delete]]`. `Some` is the internal method's result.
    pub(crate) fn dom_legacy_delete(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<Option<bool>, Fail<'gc>> {
        // Step 1: a supported index is exposed by a non-configurable-looking
        // descriptor, so the internal method always reports failure; an
        // unsupported index succeeds immediately.
        if let PKey::Index(index) = key
            && self.dom_has_indexed_properties(cell)?
        {
            if self.dom_legacy_index_supported(cell, *index)? {
                return Ok(Some(false));
            }
            return Ok(Some(true));
        }
        let Some(shape) = self.dom_legacy_shape(cell)? else {
            return Ok(None);
        };
        let PKey::Str(name) = key else {
            return Ok(None);
        };
        if !self.dom_legacy_named_visible(cell, shape, name)? {
            return Ok(None);
        }
        match shape {
            LegacyShape::StringMap => {
                let name = name.clone();
                self.dom_string_map_delete(cell, &name)?;
                Ok(Some(true))
            }
            LegacyShape::Style => {
                let name = name.clone();
                Ok(Some(self.style_delete_named(cell, &name)?))
            }
            // A named property with no deleter is not deletable.
            LegacyShape::Collection | LegacyShape::AttributeMap | LegacyShape::ComputedStyle => {
                Ok(Some(false))
            }
        }
    }

    /// The `[SameObject]` `HTMLElement.dataset` map (WHATWG HTML §3.2.6.5).
    pub(crate) fn dom_element_dataset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("s{element}");
        let cached = self.get_str(Val::from_cell(cache), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_STRING_MAP_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_STRING_MAP);
            cell.set_proto(token.field(proto));
            cell.set_text(element.to_string());
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(cache, &PKey::Str(key.into()), value, true, false, true)?;
        Ok(value)
    }
}
