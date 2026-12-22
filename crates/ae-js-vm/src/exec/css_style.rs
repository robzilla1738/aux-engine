//! `CSSStyleDeclaration` for inline, computed, and CSSOM rule styles (CSSOM §6.5–§6.7).
//!
//! Three backing modes share [`KIND_DOM_STYLE`] via `cell.primitive_id`:
//! - [`STYLE_INLINE`] (`0`): live inline `style` attribute of an element (`cell.text` = decimal handle).
//! - [`STYLE_COMPUTED`] (`1`): read-only live computed style of `(element, pseudoElt)` (`cell.text` =
//!   decimal handle, `cell.keys` = `[pseudo]` when `pseudoElt` is non-empty).
//! - [`STYLE_RULE`] (`2`): live declaration block of a `CSSStyleRule` or `CSSNestedDeclarations`
//!   (`cell.target` = owning [`crate::cell::KIND_CSS_RULE`] cell).
//!
//! Named properties expose CSS properties in camelCase IDL form plus kebab-case,
//! `float`, and `--*` custom property names. Interface members (`cssText`,
//! `setProperty`, `cssFloat`, and the rest) are not named properties, so their
//! prototype accessors run. `[LegacyOverrideBuiltIns]` is not set.

use ae_css::RawDeclaration;
use ae_css::parser::{
    ComponentValue, parse_declaration_list, serialize_component_values, trim_whitespace_slice,
};
use ae_css::tokenizer::Token;
use ae_css::values::resolve_math_number_or_percentage;
use ae_gc::Gc;

use super::exec_run::fail_gc;
use super::{Fail, Interp, Val, host};
use crate::DomHostError;
use crate::cell::{JsCell, KIND_DOM_STYLE};
use crate::native::{DOM_CACHE_ROOT, DOM_STYLE_PROTO_ROOT};
use crate::value;

/// Element inline `style` attribute (`HTMLElement.style`).
pub(crate) const STYLE_INLINE: u32 = 0;
/// Read-only live `Window.getComputedStyle(element, pseudoElt)`.
pub(crate) const STYLE_COMPUTED: u32 = 1;
/// CSSOM rule `style` declaration block (`CSSStyleRule.style` / `CSSNestedDeclarations.style`).
pub(crate) const STYLE_RULE: u32 = 2;

const NODE_ELEMENT: u16 = 1;

/// Interface members. A named set of one of these names falls through to the
/// prototype instead of becoming a CSS property.
const INTERFACE_MEMBERS: [&str; 9] = [
    "cssText",
    "length",
    "parentRule",
    "cssFloat",
    "item",
    "getPropertyValue",
    "getPropertyPriority",
    "setProperty",
    "removeProperty",
];

/// Shorthand CSS property names additionally exposed as named properties on
/// computed `CSSStyleDeclaration` objects so `'border-color' in getComputedStyle(el)`
/// and `getComputedStyle(el).borderColor` match CSSOM §6.5.
const COMPUTED_SHORTHAND_PROPERTIES: &[&str] = &[
    "background",
    "border",
    "border-color",
    "border-radius",
    "border-style",
    "border-width",
    "column-rule",
    "flex",
    "font",
    "gap",
    "inset",
    "list-style",
    "margin",
    "outline",
    "overflow",
    "padding",
    "place-content",
    "place-items",
    "place-self",
    "text-decoration",
];

/// One declaration stored in document order.
pub(crate) struct StyleDecl {
    pub(crate) name: String,
    pub(crate) value: String,
    // Specified CSSOM serialization can round channels and erase powerless hues.
    // Keep the authored color for subsequent cascade and interpolation.
    authored_color: Option<String>,
    pub(crate) important: bool,
}

/// Whether `id` is a `CSSStyleDeclaration` or `HTMLElement.style` native.
pub(crate) fn owns(id: u32) -> bool {
    (crate::native::N_DOM_STYLE..=crate::native::N_STYLE_CSS_FLOAT).contains(&id)
        || (crate::native::N_STYLE_PARENT_RULE..=crate::native::N_STYLE_GET_PROPERTY_PRIORITY)
            .contains(&id)
}

/// Dispatches the style natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        crate::native::N_DOM_STYLE => vm.dom_element_style(this),
        crate::native::N_DOM_STYLE_SET => vm.dom_element_set_style(this, arg(0)),
        crate::native::N_STYLE_CSS_TEXT => vm.style_css_text(this),
        crate::native::N_STYLE_CSS_TEXT_SET => vm.style_set_css_text(this, arg(0)),
        crate::native::N_STYLE_LENGTH => vm.style_length(this),
        crate::native::N_STYLE_ITEM => vm.style_item(this, arg(0)),
        crate::native::N_STYLE_GET_PROPERTY_VALUE => vm.style_get_property_value(this, arg(0)),
        crate::native::N_STYLE_SET_PROPERTY => {
            vm.style_set_property(this, arg(0), arg(1), arg(2), args.len())
        }
        crate::native::N_STYLE_REMOVE_PROPERTY => vm.style_remove_property(this, arg(0)),
        crate::native::N_STYLE_CSS_FLOAT => vm.style_css_float(this),
        crate::native::N_STYLE_CSS_FLOAT_SET => vm.style_set_css_float(this, arg(0)),
        crate::native::N_STYLE_PARENT_RULE => vm.style_parent_rule(this),
        crate::native::N_STYLE_GET_PROPERTY_PRIORITY => {
            vm.style_get_property_priority(this, arg(0))
        }
        _ => Err(host(format!("unknown style native {id}"))),
    }
}

/// The CSS property a JavaScript property name sets, or `None` for an
/// interface member.
fn js_name_to_css(name: &str) -> Option<String> {
    if INTERFACE_MEMBERS.contains(&name) {
        return None;
    }
    if name == "float" || name.starts_with("--") {
        return Some(name.to_owned());
    }
    if name.contains('-') {
        return Some(name.to_ascii_lowercase());
    }
    if name.starts_with("webkit") && name.as_bytes().get(6).is_some_and(u8::is_ascii_uppercase) {
        let mut property = String::with_capacity(name.len() + 2);
        property.push('-');
        for unit in name.chars() {
            if unit.is_ascii_uppercase() {
                property.push('-');
                property.push(unit.to_ascii_lowercase());
            } else {
                property.push(unit);
            }
        }
        return Some(property);
    }
    let mut property = String::with_capacity(name.len());
    for unit in name.chars() {
        if unit.is_ascii_uppercase() {
            property.push('-');
            property.push(unit.to_ascii_lowercase());
        } else {
            property.push(unit);
        }
    }
    Some(property)
}

/// The IDL attribute name of a CSS property.
///
/// `float` and custom properties stay raw names. A result that collides with
/// an interface member is omitted so the prototype member stays reachable.
fn css_to_idl(property: &str) -> Option<String> {
    if property == "float" || property.starts_with("--") {
        return None;
    }
    let trimmed = property.strip_prefix('-').unwrap_or(property);
    let mut name = String::with_capacity(trimmed.len());
    let mut units = trimmed.chars();
    while let Some(unit) = units.next() {
        if unit == '-' {
            if let Some(next) = units.next() {
                name.push(next.to_ascii_uppercase());
            }
        } else {
            name.push(unit);
        }
    }
    if name.is_empty() || INTERFACE_MEMBERS.contains(&name.as_str()) {
        None
    } else {
        Some(name)
    }
}

fn canonical_property(name: &str) -> String {
    if name.starts_with("--") {
        name.to_owned()
    } else {
        name.to_ascii_lowercase()
    }
}

fn names_equal(stored: &str, property: &str) -> bool {
    if stored.starts_with("--") || property.starts_with("--") {
        stored == property
    } else {
        stored.eq_ignore_ascii_case(property)
    }
}

fn push_unique(names: &mut Vec<String>, name: String) {
    if !names.iter().any(|existing| existing == &name) {
        names.push(name);
    }
}

/// Formats one evaluated specified-value scalar the way token serialization
/// prints a `<number>` token, normalizing `-0.0` to `0`.
fn format_specified_number(value: f64) -> String {
    let value = if value == 0.0 { 0.0 } else { value };
    format!("{value}")
}

/// Canonical specified-value serialization for `opacity`.
///
/// Spec: CSS Color Level 3 §3.2 (the specified value is unclamped; clamping
/// to `[0, 1]` happens only at computed-value time) and CSS Color Level 4
/// §15 (specified values serialize percentages as numbers and math functions
/// as a single evaluated `calc()`). Returns `None` for values this
/// canonicalization does not apply to (keywords, `var()`, unresolvable math),
/// leaving the token serialization untouched.
fn specified_opacity_value(values: &[ComponentValue]) -> Option<String> {
    let trimmed = trim_whitespace_slice(values);
    match trimmed {
        [ComponentValue::PreservedToken(Token::Percentage { value, .. })] if value.is_finite() => {
            Some(format_specified_number(*value / 100.0))
        }
        [ComponentValue::Function { .. }] => {
            let (value, is_percentage) = resolve_math_number_or_percentage(trimmed)?;
            if is_percentage {
                Some(format!("calc({}%)", format_specified_number(value)))
            } else {
                Some(format!("calc({})", format_specified_number(value)))
            }
        }
        _ => None,
    }
}

pub(crate) fn from_raw(decl: &RawDeclaration) -> StyleDecl {
    let name = canonical_property(&decl.name);
    let serialized = serialize_component_values(&decl.value).trim().to_owned();
    let mut authored_color = None;
    let value = if name == "display" {
        ae_css::canonical_display_value(&decl.value).unwrap_or(serialized)
    } else if name == "opacity" {
        specified_opacity_value(&decl.value).unwrap_or(serialized)
    } else if ae_css::color::is_css_color_property(&name) {
        match ae_css::color::canonical_specified_color_value(&decl.value) {
            Some(specified) if specified != serialized => {
                authored_color = Some(serialized);
                specified
            }
            _ => serialized,
        }
    } else if matches!(name.as_str(), "display-visibility" | "reading-flow") {
        match ae_css::parser::trim_whitespace_slice(&decl.value) {
            [
                ae_css::parser::ComponentValue::PreservedToken(ae_css::tokenizer::Token::Ident(
                    ident,
                )),
            ] => ident.to_ascii_lowercase(),
            _ => serialized,
        }
    } else {
        serialized
    };
    StyleDecl {
        name,
        value,
        authored_color,
        important: decl.important,
    }
}

pub(crate) fn parse_block(text: &str) -> Vec<StyleDecl> {
    parse_declaration_list(text).iter().map(from_raw).collect()
}

pub(crate) fn serialize_block(decls: &[StyleDecl]) -> String {
    format_block(decls, |decl| {
        decl.authored_color.as_deref().unwrap_or(&decl.value)
    })
}

fn format_block(decls: &[StyleDecl], value: impl Fn(&StyleDecl) -> &str) -> String {
    decls
        .iter()
        .map(|decl| {
            if decl.important {
                format!("{}: {} !important", decl.name, value(decl))
            } else {
                format!("{}: {}", decl.name, value(decl))
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Priority is empty or ASCII-case-insensitive `important`. Anything else
/// makes the set a no-op.
fn priority_flag(priority: &str) -> Option<bool> {
    if priority.is_empty() {
        Some(false)
    } else if priority.eq_ignore_ascii_case("important") {
        Some(true)
    } else {
        None
    }
}

fn supported_names(decls: &[StyleDecl]) -> Vec<String> {
    let mut names = Vec::new();
    for decl in decls {
        if let Some(idl) = css_to_idl(&decl.name) {
            push_unique(&mut names, idl);
        }
        if decl.name.contains('-') || decl.name == "float" || decl.name.starts_with("--") {
            push_unique(&mut names, decl.name.clone());
        }
    }
    names
}

fn supported_names_from_properties(props: &[String], include_shorthands: bool) -> Vec<String> {
    let mut names = Vec::with_capacity(props.len() * 2 + 40);
    for prop in props {
        if let Some(idl) = css_to_idl(prop) {
            push_unique(&mut names, idl);
        }
        if prop.contains('-') || prop == "float" || prop.starts_with("--") {
            push_unique(&mut names, prop.clone());
        }
    }
    if include_shorthands {
        for &prop in COMPUTED_SHORTHAND_PROPERTIES {
            if let Some(idl) = css_to_idl(prop) {
                push_unique(&mut names, idl);
            }
            if prop.contains('-') {
                push_unique(&mut names, (*prop).to_owned());
            }
        }
    }
    names
}

fn find_value<'a>(decls: &'a [StyleDecl], property: &str) -> Option<&'a str> {
    decls
        .iter()
        .find(|decl| names_equal(&decl.name, property))
        .map(|decl| decl.value.as_str())
}

impl<'gc> Interp<'gc> {
    fn style_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_STYLE {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    pub(crate) fn style_mode(&mut self, cell: Gc<'gc, JsCell>) -> Result<u32, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id())
    }

    fn ensure_style_writable(&mut self, cell: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        if self.style_mode(cell)? == STYLE_COMPUTED {
            return Err(self.dom_exception(
                "NoModificationAllowedError",
                "Computed CSSStyleDeclaration is read-only",
            ));
        }
        Ok(())
    }

    fn style_element(&mut self, cell: Gc<'gc, JsCell>) -> Result<u64, Fail<'gc>> {
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        text.parse::<u64>()
            .map_err(|_| host("CSSStyleDeclaration holds a corrupt element handle"))
    }

    fn style_pseudo(&mut self, cell: Gc<'gc, JsCell>) -> Result<Option<String>, Fail<'gc>> {
        Ok(self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .keys_slice()
            .first()
            .cloned())
    }

    fn style_owner_rule(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let raw = self.scope.get(cell).map_err(fail_gc)?.target().raw();
        if raw.is_null() {
            Ok(None)
        } else {
            self.scope.handle_from_live(raw).map(Some).map_err(fail_gc)
        }
    }

    fn validate_style_declaration(
        &mut self,
        property: &str,
        value: &str,
    ) -> Result<bool, Fail<'gc>> {
        if property.starts_with("--") {
            return Ok(property.len() > 2);
        }
        if self.dom_host.is_none() {
            let source = format!("{property}: {value}");
            return Ok(parse_declaration_list(&source).len() == 1);
        }
        self.dom_host_call_raw(|host| Ok(host.css_supports_declaration(property, value)))
    }

    fn parse_validated_block(&mut self, text: &str) -> Result<Vec<StyleDecl>, Fail<'gc>> {
        let raw = parse_declaration_list(text);
        let mut kept: Vec<StyleDecl> = Vec::new();
        for decl in &raw {
            let entry = from_raw(decl);
            if !self.validate_style_declaration(&entry.name, &entry.value)? {
                continue;
            }
            if let Some(existing) = kept.iter_mut().find(|d| names_equal(&d.name, &entry.name)) {
                if existing.important && !entry.important {
                    continue;
                }
                *existing = entry;
            } else {
                kept.push(entry);
            }
        }
        Ok(kept)
    }

    fn apply_validated_set(
        &mut self,
        decls: &mut Vec<StyleDecl>,
        property: &str,
        value: &str,
        priority: &str,
    ) -> Result<bool, Fail<'gc>> {
        let Some(important) = priority_flag(priority) else {
            return Ok(false);
        };
        let property = canonical_property(property);
        if value.trim().is_empty() {
            let before = decls.len();
            decls.retain(|decl| !names_equal(&decl.name, &property));
            return Ok(decls.len() != before);
        }
        let mut source = format!("{property}: {value}");
        if important {
            source.push_str(" !important");
        }
        let parsed = parse_declaration_list(&source);
        if parsed.len() != 1 {
            return Ok(false);
        }
        let decl = &parsed[0];
        if !names_equal(&decl.name, &property) || decl.important != important {
            return Ok(false);
        }
        let next = from_raw(decl);
        if !self.validate_style_declaration(&next.name, &next.value)? {
            return Ok(false);
        }
        if let Some(existing) = decls.iter_mut().find(|d| names_equal(&d.name, &property)) {
            *existing = next;
        } else {
            decls.push(next);
        }
        Ok(true)
    }

    fn read_style(&mut self, cell: Gc<'gc, JsCell>) -> Result<Vec<StyleDecl>, Fail<'gc>> {
        match self.style_mode(cell)? {
            STYLE_INLINE => {
                let element = self.style_element(cell)?;
                let text = self
                    .dom_host_call_raw(|host| host.get_attribute(element, "style"))?
                    .unwrap_or_default();
                self.parse_validated_block(&text)
            }
            STYLE_RULE => {
                let Some(rule) = self.style_owner_rule(cell)? else {
                    return Ok(Vec::new());
                };
                let text = self.scope.get(rule).map_err(fail_gc)?.text().to_owned();
                self.parse_validated_block(&text)
            }
            _ => Ok(Vec::new()),
        }
    }

    fn write_style(&mut self, cell: Gc<'gc, JsCell>, decls: &[StyleDecl]) -> Result<(), Fail<'gc>> {
        let text = serialize_block(decls);
        match self.style_mode(cell)? {
            STYLE_INLINE => {
                let element = self.style_element(cell)?;
                self.dom_host_call(|host| host.set_attribute(element, "style", &text))?;
                Ok(())
            }
            STYLE_RULE => {
                let Some(rule) = self.style_owner_rule(cell)? else {
                    return Ok(());
                };
                self.scope
                    .mutate_cell(rule, |r, _| {
                        r.assign_text(&text);
                    })
                    .map_err(fail_gc)?;
                self.cssom_flush_rule_mutation(rule)
            }
            _ => Err(self.dom_exception(
                "NoModificationAllowedError",
                "Computed CSSStyleDeclaration is read-only",
            )),
        }
    }

    fn computed_property_value_for(
        &mut self,
        cell: Gc<'gc, JsCell>,
        property: &str,
    ) -> Result<String, Fail<'gc>> {
        self.cssom_sync_all_adopted_sheets()?;
        let element = self.style_element(cell)?;
        let pseudo = self.style_pseudo(cell)?;
        if pseudo.is_none() && property == "background-color" {
            if let Some(animated) = self.waapi_active_background(element)? {
                return Ok(animated);
            }
        }
        if pseudo.is_none() && property == "list-style-image" {
            if let Ok(image) = self.dom_host_call_raw(|host| host.computed_list_image(element))
                && !image.is_empty()
            {
                return Ok(image);
            }
        }
        match self.dom_host_call_raw(|host| {
            host.computed_property_value(element, pseudo.as_deref(), property)
        }) {
            Ok(value) => Ok(value),
            Err(Fail::Throw(_) | Fail::Host(_)) => {
                // Check whether the host simply lacks a style resolver (e.g. unit-test mock host).
                let raw_result = match self.dom_host.as_mut() {
                    Some(host) => {
                        host.computed_property_value(element, pseudo.as_deref(), property)
                    }
                    None => Err(DomHostError::NotSupported("no dom".to_owned())),
                };
                if matches!(raw_result, Err(DomHostError::NotSupported(_))) {
                    let inline_text = self
                        .dom_host_call_raw(|host| host.get_attribute(element, "style"))?
                        .unwrap_or_default();
                    let decls = parse_block(&inline_text);
                    if let Some(val) = find_value(&decls, property) {
                        return Ok(val.to_owned());
                    }
                    if property == "background-color" {
                        return Ok("rgba(0, 0, 0, 0)".to_owned());
                    }
                    return Ok(String::new());
                }
                Ok(String::new())
            }
        }
    }

    fn computed_names_for(&mut self, cell: Gc<'gc, JsCell>) -> Result<Vec<String>, Fail<'gc>> {
        self.cssom_sync_all_adopted_sheets()?;
        let element = self.style_element(cell)?;
        let pseudo = self.style_pseudo(cell)?;
        let raw_result = match self.dom_host.as_mut() {
            Some(host) => host.computed_property_names(element, pseudo.as_deref()),
            None => Err(DomHostError::NotSupported("no dom".to_owned())),
        };
        match raw_result {
            Ok(names) => Ok(names),
            Err(DomHostError::NotSupported(_)) => {
                let inline_text = self
                    .dom_host_call_raw(|host| host.get_attribute(element, "style"))?
                    .unwrap_or_default();
                let mut names: Vec<String> = parse_block(&inline_text)
                    .into_iter()
                    .map(|d| d.name)
                    .collect();
                for base in ["background-color", "color", "display", "list-style-image"] {
                    push_unique(&mut names, base.to_owned());
                }
                Ok(names)
            }
            Err(_) => Ok(Vec::new()),
        }
    }

    /// `Window.getComputedStyle(elt, pseudoElt)` (CSSOM §6.5).
    pub(crate) fn window_get_computed_style(
        &mut self,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(&element) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let handle = self.dom_node_argument(element)?;
        if self.dom_host_call_raw(|host| host.node_type(handle))? != NODE_ELEMENT {
            return Err(self.type_error("parameter 1 is not of type 'Element'"));
        }
        let pseudo = if let Some(&raw_pseudo) = args.get(1)
            && !self.is_undefined(raw_pseudo)
            && !self.is_null(raw_pseudo)
        {
            let text = self.to_string(raw_pseudo)?;
            if text.is_empty() { None } else { Some(text) }
        } else {
            None
        };
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_STYLE_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_STYLE);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(STYLE_COMPUTED);
            cell.set_text(handle.to_string());
            if let Some(pseudo) = pseudo {
                cell.extra_mut().keys_mut().push(pseudo);
            }
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// Allocates a `[SameObject]` `CSSStyleDeclaration` owned by `rule_cell` (`STYLE_RULE`).
    pub(crate) fn alloc_rule_style_declaration(
        &mut self,
        rule_cell: Gc<'gc, JsCell>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_STYLE_PROTO_ROOT)
            .map_err(fail_gc)?;
        self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_STYLE);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(STYLE_RULE);
            cell.set_target(token.field(rule_cell));
            cell
        })
    }

    fn dom_string(&mut self, value: Val<'gc>) -> Result<String, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            Ok(String::new())
        } else {
            self.to_string(value)
        }
    }

    /// `[SameObject]` inline style for an element.
    fn dom_element_style(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("y{element}");
        let cached = self.get_str(Val::from_cell(cache), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_STYLE_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_STYLE);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(STYLE_INLINE);
            cell.set_text(element.to_string());
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(
            cache,
            &super::PKey::Str(key.into()),
            value,
            true,
            false,
            true,
        )?;
        Ok(value)
    }

    /// `[PutForwards=cssText]`: assign the declaration's `cssText`.
    fn dom_element_set_style(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let style = self.dom_element_style(this)?;
        self.style_set_css_text(style, value)
    }

    fn style_parent_rule(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.style_cell(this)?;
        if self.style_mode(cell)? == STYLE_RULE
            && let Some(rule) = self.style_owner_rule(cell)?
        {
            return Ok(Val::from_cell(rule));
        }
        Ok(Val::null())
    }

    pub(crate) fn style_css_text(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.style_cell(this)?;
        if self.style_mode(cell)? == STYLE_COMPUTED {
            return self.new_string("");
        }
        let decls = self.read_style(cell)?;
        self.new_string(&format_block(&decls, |decl| &decl.value))
    }

    pub(crate) fn style_set_css_text(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.style_cell(this)?;
        self.ensure_style_writable(cell)?;
        let text = self.dom_string(value)?;
        let decls = self.parse_validated_block(&text)?;
        self.write_style(cell, &decls)?;
        Ok(Val::undef())
    }

    fn style_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.style_cell(this)?;
        let len = self.style_len(cell)?;
        let len = u32::try_from(len).unwrap_or(u32::MAX);
        Ok(Val::number(f64::from(len)))
    }

    fn style_item(&mut self, this: Val<'gc>, index: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.style_cell(this)?;
        let index = value::to_uint32(self.to_number(index)?);
        let name = self.style_item_name(cell, index)?.unwrap_or_default();
        self.new_string(&name)
    }

    fn style_get_property_value(
        &mut self,
        this: Val<'gc>,
        property: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.style_cell(this)?;
        let property = canonical_property(&self.to_string(property)?);
        if self.style_mode(cell)? == STYLE_COMPUTED {
            let val = self.computed_property_value_for(cell, &property)?;
            return self.new_string(&val);
        }
        let decls = self.read_style(cell)?;
        self.new_string(find_value(&decls, &property).unwrap_or(""))
    }

    fn style_get_property_priority(
        &mut self,
        this: Val<'gc>,
        property: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.style_cell(this)?;
        let _ = self.to_string(property)?;
        if self.style_mode(cell)? == STYLE_COMPUTED {
            return self.new_string("");
        }
        let property = canonical_property(&self.to_string(property)?);
        let decls = self.read_style(cell)?;
        let priority = decls
            .iter()
            .find(|decl| names_equal(&decl.name, &property) && decl.important)
            .map_or("", |_| "important");
        self.new_string(priority)
    }

    fn style_set_property(
        &mut self,
        this: Val<'gc>,
        property: Val<'gc>,
        value: Val<'gc>,
        priority: Val<'gc>,
        argc: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.style_cell(this)?;
        self.ensure_style_writable(cell)?;
        let property = self.to_string(property)?;
        let value = self.dom_string(value)?;
        let priority = if argc >= 3 {
            self.dom_string(priority)?
        } else {
            String::new()
        };
        let mut decls = self.read_style(cell)?;
        if self.apply_validated_set(&mut decls, &property, &value, &priority)? {
            self.write_style(cell, &decls)?;
        }
        Ok(Val::undef())
    }

    fn style_remove_property(
        &mut self,
        this: Val<'gc>,
        property: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.style_cell(this)?;
        self.ensure_style_writable(cell)?;
        let property = canonical_property(&self.to_string(property)?);
        let mut decls = self.read_style(cell)?;
        let removed = decls
            .iter()
            .find(|decl| names_equal(&decl.name, &property))
            .map(|decl| decl.value.clone())
            .unwrap_or_default();
        let before = decls.len();
        decls.retain(|decl| !names_equal(&decl.name, &property));
        if decls.len() != before {
            self.write_style(cell, &decls)?;
        }
        self.new_string(&removed)
    }

    fn style_css_float(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.style_cell(this)?;
        if self.style_mode(cell)? == STYLE_COMPUTED {
            let val = self.computed_property_value_for(cell, "float")?;
            return self.new_string(&val);
        }
        let decls = self.read_style(cell)?;
        self.new_string(find_value(&decls, "float").unwrap_or(""))
    }

    fn style_set_css_float(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.style_cell(this)?;
        self.ensure_style_writable(cell)?;
        let value = self.dom_string(value)?;
        let mut decls = self.read_style(cell)?;
        if self.apply_validated_set(&mut decls, "float", &value, "")? {
            self.write_style(cell, &decls)?;
        }
        Ok(Val::undef())
    }

    /// Declared or computed property names exposed as Web IDL named properties.
    pub(crate) fn style_supported_names(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Vec<String>, Fail<'gc>> {
        if self.style_mode(cell)? == STYLE_COMPUTED {
            let mut names = self.computed_names_for(cell)?;
            if names.is_empty() {
                for base in [
                    "background-color",
                    "color",
                    "display",
                    "font-family",
                    "font-size",
                    "height",
                    "line-height",
                    "list-style-image",
                    "opacity",
                    "position",
                    "visibility",
                    "width",
                ] {
                    names.push(base.to_owned());
                }
            }
            return Ok(supported_names_from_properties(&names, true));
        }
        let decls = self.read_style(cell)?;
        Ok(supported_names(&decls))
    }

    /// Whether an unset CSS property `name` / `property` is a host-supported
    /// CSSOM §6.7.2 IDL attribute on `CSSStyleDeclaration`.
    fn style_host_supports_unset_named(
        &mut self,
        name: &str,
        property: &str,
    ) -> Result<bool, Fail<'gc>> {
        if property.starts_with("--") {
            return Ok(false);
        }
        // CSSOM §6.7.2 dashed attributes are lowercase; uppercase dashes like
        // `BORDER-COLOR` are not IDL attributes on `CSSStyleDeclaration`.
        if name.contains('-') && name.bytes().any(|b| b.is_ascii_uppercase()) {
            return Ok(false);
        }
        if self.dom_host.is_none() {
            return Ok(false);
        }
        self.dom_host_call_raw(|host| Ok(host.css_property_is_supported(property)))
    }

    /// Fast O(1) CSSOM §6.7.2 named-property visibility check for computed
    /// `CSSStyleDeclaration` objects, avoiding a full document cascade and
    /// property-list allocation on prototype methods, non-CSS keys, and
    /// standard CSS properties on connected elements.
    ///
    /// Returns `Ok(None)` when the full `computed_names_for` walk is required
    /// (custom properties `--*`, pseudo-elements, or hosts without CSS property
    /// metadata).
    pub(crate) fn style_computed_has_named_fast(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<Option<bool>, Fail<'gc>> {
        let Some(property) = js_name_to_css(name) else {
            return Ok(Some(false));
        };
        if property.starts_with("--") {
            return Ok(None);
        }
        if name.contains('-') && name.bytes().any(|b| b.is_ascii_uppercase()) {
            return Ok(Some(false));
        }
        if self.dom_host.is_none() {
            return Ok(Some(false));
        }
        if self.style_pseudo(cell)?.is_some() {
            return Ok(None);
        }
        let supported =
            self.dom_host_call_raw(|host| Ok(host.css_property_is_supported(&property)))?;
        if !supported {
            // Distinguish real runtime hosts (which report `display` as
            // supported) from minimal mock hosts that fall back to inline
            // styles in `computed_names_for`.
            let host_has_css_table =
                self.dom_host_call_raw(|host| Ok(host.css_property_is_supported("display")))?;
            return Ok(host_has_css_table.then_some(false));
        }
        // Spec: CSSOM §6.7.2 — every supported CSS property is a named IDL
        // attribute on `CSSStyleDeclaration` even for disconnected elements
        // (returning `""` or active Web Animations values).
        Ok(Some(true))
    }

    /// Whether `name` is a supported CSSOM §6.7.2 named property on an inline
    /// or rule `CSSStyleDeclaration` (either declared in the block or a
    /// supported CSS property in canonical camelCase/kebab-case spelling).
    pub(crate) fn style_inline_has_named(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<bool, Fail<'gc>> {
        let Some(property) = js_name_to_css(name) else {
            return Ok(false);
        };
        let decls = self.read_style(cell)?;
        if find_value(&decls, &property).is_some() {
            return Ok(true);
        }
        self.style_host_supports_unset_named(name, &property)
    }

    /// The value of a visible named property, if this declaration has it.
    ///
    /// Spec: CSSOM §6.7.2 — supported CSS properties exist as attributes on
    /// `CSSStyleDeclaration` and return `""` when not set in the declaration
    /// block, so feature checks such as `'transform' in el.style` succeed.
    pub(crate) fn style_named_value(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<Option<String>, Fail<'gc>> {
        let Some(property) = js_name_to_css(name) else {
            return Ok(None);
        };
        if self.style_mode(cell)? == STYLE_COMPUTED {
            return self.computed_property_value_for(cell, &property).map(Some);
        }
        let decls = self.read_style(cell)?;
        if let Some(value) = find_value(&decls, &property) {
            return Ok(Some(value.to_owned()));
        }
        if self.style_host_supports_unset_named(name, &property)? {
            return Ok(Some(String::new()));
        }
        Ok(None)
    }

    /// Named property setter. `false` means `name` is an interface member and
    /// the prototype setter must run. An invalid value is intercepted and
    /// leaves the attribute unchanged.
    pub(crate) fn style_assign(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
        value: &str,
    ) -> Result<bool, Fail<'gc>> {
        let Some(property) = js_name_to_css(name) else {
            return Ok(false);
        };
        self.ensure_style_writable(cell)?;
        let mut decls = self.read_style(cell)?;
        if self.apply_validated_set(&mut decls, &property, value, "")? {
            self.write_style(cell, &decls)?;
        }
        Ok(true)
    }

    /// Removes the declaration a visible named property reflects.
    pub(crate) fn style_delete_named(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<bool, Fail<'gc>> {
        let Some(property) = js_name_to_css(name) else {
            return Ok(false);
        };
        if self.style_mode(cell)? == STYLE_COMPUTED {
            return Ok(false);
        }
        let mut decls = self.read_style(cell)?;
        let before = decls.len();
        decls.retain(|decl| !names_equal(&decl.name, &property));
        if decls.len() == before {
            return Ok(false);
        }
        self.write_style(cell, &decls)?;
        Ok(true)
    }

    pub(crate) fn style_len(&mut self, cell: Gc<'gc, JsCell>) -> Result<usize, Fail<'gc>> {
        if self.style_mode(cell)? == STYLE_COMPUTED {
            return Ok(self.computed_names_for(cell)?.len());
        }
        Ok(self.read_style(cell)?.len())
    }

    /// `item(index)`: the property name, or `None` past the end.
    pub(crate) fn style_item_name(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<Option<String>, Fail<'gc>> {
        let idx = usize::try_from(index).ok();
        if self.style_mode(cell)? == STYLE_COMPUTED {
            let names = self.computed_names_for(cell)?;
            return Ok(idx.and_then(|i| names.get(i).cloned()));
        }
        let decls = self.read_style(cell)?;
        Ok(idx.and_then(|i| decls.get(i)).map(|decl| decl.name.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn specified_value(declaration: &str) -> Option<String> {
        parse_declaration_list(declaration)
            .first()
            .map(|decl| from_raw(decl).value)
    }

    #[test]
    fn style_storage_preserves_color_components_before_interpolation() {
        let source = "color: hsl(from hsl(180 0.001% 50%) h calc(s * 1000) l)";
        let decls = parse_block(source);
        assert_eq!(serialize_block(&decls), source);
        assert_ne!(format_block(&decls, |decl| &decl.value), source);
    }

    #[test]
    fn opacity_specified_values_stay_unclamped() {
        // CSS Color 3 §3.2 / CSS Color 4 §15: specified serialization evaluates
        // percentages and math functions but never clamps to [0, 1] — clamping
        // is a computed-value step (see ae-style `compute_value`).
        for (specified, expected) in [
            ("opacity: 1", "1"),
            ("opacity: 0.5", "0.5"),
            ("opacity: 0", "0"),
            ("opacity: -2", "-2"),
            ("opacity: 3", "3"),
            ("opacity: -100%", "-1"),
            ("opacity: 50%", "0.5"),
            ("opacity: 300%", "3"),
            ("opacity: calc(-50% - 50%)", "calc(-100%)"),
            ("opacity: calc(25% * 2)", "calc(50%)"),
            ("opacity: calc(100% + 100%)", "calc(200%)"),
            ("opacity: calc(-0.5 - 0.5)", "calc(-1)"),
            ("opacity: calc(0.25 * 2)", "calc(0.5)"),
            ("opacity: calc(1 + 1)", "calc(2)"),
            ("opacity: clamp(50%, 0%, 70%)", "calc(50%)"),
            ("opacity: clamp(50%, 80%, 70%)", "calc(70%)"),
            ("opacity: clamp(50%, 60%, 70%)", "calc(60%)"),
            ("opacity: min(50%, 0%)", "calc(0%)"),
            ("opacity: min(0%, 50%)", "calc(0%)"),
            ("opacity: max(50%, 0%)", "calc(50%)"),
            ("opacity: max(0%, 50%)", "calc(50%)"),
            ("opacity: min(-40%, 50%)", "calc(-40%)"),
            ("opacity: clamp(0.5, 0, 0.7)", "calc(0.5)"),
            ("opacity: clamp(0.5, 0.8, 0.7)", "calc(0.7)"),
            ("opacity: clamp(0.5, 0.6, 0.7)", "calc(0.6)"),
            ("opacity: min(0.5, 0)", "calc(0)"),
            ("opacity: min(0, 0.5)", "calc(0)"),
            ("opacity: max(0.5, 0)", "calc(0.5)"),
            ("opacity: max(0, 0.5)", "calc(0.5)"),
            ("opacity: min(-0.4, 0.5)", "calc(-0.4)"),
            ("opacity: 2.5e-1", "0.25"),
            ("opacity: 2.5e1%", "0.25"),
            ("opacity: 100.25%", "1.0025"),
        ] {
            assert_eq!(
                specified_value(specified).as_deref(),
                Some(expected),
                "{specified}"
            );
        }
    }
}
