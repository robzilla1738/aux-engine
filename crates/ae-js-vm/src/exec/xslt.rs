//! Host-backed `XSLTProcessor` interface and XSLT 1.0 transformation bridge.
//!
//! Spec: WHATWG DOM §9.1 (`XSLTProcessor`), XSLT 1.0, and DOM Parsing and
//! Serialization. The pure XSLT engine lives in `ae-xslt`; this module owns the
//! Web IDL surface, per-processor stylesheet and parameter state, and the host
//! calls that serialize DOM nodes into XML and parse transformed output back
//! into the live DOM.
//!
//! Each processor cell stores the imported stylesheet node handle as decimal in
//! `text`, a `has stylesheet` flag in `iter_done`, the hidden parameter `Map`
//! in `target`, and insertion-ordered `(namespaceURI, localName)` pairs in
//! `keys`. Parameter values stay as arbitrary JavaScript values until a
//! transformation stringifies them.

use std::collections::BTreeMap;

use ae_gc::{Gc, GcError, GcScope};
use ae_xslt::XsltStylesheet;

use super::exec_run::fail_gc;
use super::{Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_DOM_XSLT_PROCESSOR};
use crate::native::{
    apply_new_target, def_brand, def_constructible_interface, def_gc, install_enumerable,
};

/// `new XSLTProcessor()`.
pub(crate) const N_DOM_XSLT_PROCESSOR_CTOR: u32 = 5068;
/// `XSLTProcessor.prototype.importStylesheet(style)`.
pub(crate) const N_DOM_XSLT_PROCESSOR_IMPORT_STYLESHEET: u32 = 5069;
/// `XSLTProcessor.prototype.transformToFragment(source, output)`.
pub(crate) const N_DOM_XSLT_PROCESSOR_TRANSFORM_TO_FRAGMENT: u32 = 5070;
/// `XSLTProcessor.prototype.transformToDocument(source)`.
pub(crate) const N_DOM_XSLT_PROCESSOR_TRANSFORM_TO_DOCUMENT: u32 = 5071;
/// `XSLTProcessor.prototype.setParameter(namespaceURI, localName, value)`.
pub(crate) const N_DOM_XSLT_PROCESSOR_SET_PARAMETER: u32 = 5072;
/// `XSLTProcessor.prototype.getParameter(namespaceURI, localName)`.
pub(crate) const N_DOM_XSLT_PROCESSOR_GET_PARAMETER: u32 = 5073;
/// `XSLTProcessor.prototype.removeParameter(namespaceURI, localName)`.
pub(crate) const N_DOM_XSLT_PROCESSOR_REMOVE_PARAMETER: u32 = 5074;
/// `XSLTProcessor.prototype.clearParameters()`.
pub(crate) const N_DOM_XSLT_PROCESSOR_CLEAR_PARAMETERS: u32 = 5075;
/// `XSLTProcessor.prototype.reset()`.
pub(crate) const N_DOM_XSLT_PROCESSOR_RESET: u32 = 5076;

const KEY_XSLT_PROCESSOR_PROTO: &str = "xslt.processor.proto";
const NODE_TYPE_ELEMENT: u16 = 1;
const NODE_TYPE_DOCUMENT: u16 = 9;

/// Whether `id` belongs to the `XSLTProcessor` natives.
pub(crate) fn owns(id: u32) -> bool {
    (N_DOM_XSLT_PROCESSOR_CTOR..=N_DOM_XSLT_PROCESSOR_RESET).contains(&id)
}

/// Dispatches `XSLTProcessor` native calls.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_DOM_XSLT_PROCESSOR_CTOR => vm.xslt_processor_constructor(new_target, construct),
        N_DOM_XSLT_PROCESSOR_IMPORT_STYLESHEET => vm.xslt_import_stylesheet(this, arg(0)),
        N_DOM_XSLT_PROCESSOR_TRANSFORM_TO_FRAGMENT => {
            vm.xslt_transform_to_fragment(this, arg(0), arg(1))
        }
        N_DOM_XSLT_PROCESSOR_TRANSFORM_TO_DOCUMENT => vm.xslt_transform_to_document(this, arg(0)),
        N_DOM_XSLT_PROCESSOR_SET_PARAMETER => vm.xslt_set_parameter(this, arg(0), arg(1), arg(2)),
        N_DOM_XSLT_PROCESSOR_GET_PARAMETER => vm.xslt_get_parameter(this, arg(0), arg(1)),
        N_DOM_XSLT_PROCESSOR_REMOVE_PARAMETER => vm.xslt_remove_parameter(this, arg(0), arg(1)),
        N_DOM_XSLT_PROCESSOR_CLEAR_PARAMETERS => vm.xslt_clear_parameters(this),
        N_DOM_XSLT_PROCESSOR_RESET => vm.xslt_reset(this),
        _ => Err(host("unknown XSLTProcessor native id")),
    }
}

/// Installs the `XSLTProcessor` interface, prototype, and constructor.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let proto = crate::native::ordinary(scope)?;
    crate::native::set_proto(scope, proto, object_proto)?;
    def_brand(scope, proto, string_proto, "XSLTProcessor")?;
    install_enumerable(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            crate::native::Method {
                name: "importStylesheet",
                id: N_DOM_XSLT_PROCESSOR_IMPORT_STYLESHEET,
                length: 1,
            },
            crate::native::Method {
                name: "transformToFragment",
                id: N_DOM_XSLT_PROCESSOR_TRANSFORM_TO_FRAGMENT,
                length: 2,
            },
            crate::native::Method {
                name: "transformToDocument",
                id: N_DOM_XSLT_PROCESSOR_TRANSFORM_TO_DOCUMENT,
                length: 1,
            },
            crate::native::Method {
                name: "setParameter",
                id: N_DOM_XSLT_PROCESSOR_SET_PARAMETER,
                length: 3,
            },
            crate::native::Method {
                name: "getParameter",
                id: N_DOM_XSLT_PROCESSOR_GET_PARAMETER,
                length: 2,
            },
            crate::native::Method {
                name: "removeParameter",
                id: N_DOM_XSLT_PROCESSOR_REMOVE_PARAMETER,
                length: 2,
            },
            crate::native::Method {
                name: "clearParameters",
                id: N_DOM_XSLT_PROCESSOR_CLEAR_PARAMETERS,
                length: 0,
            },
            crate::native::Method {
                name: "reset",
                id: N_DOM_XSLT_PROCESSOR_RESET,
                length: 0,
            },
        ],
    )?;
    let ctor = def_constructible_interface(
        scope,
        "XSLTProcessor",
        0,
        N_DOM_XSLT_PROCESSOR_CTOR,
        proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        cache,
        KEY_XSLT_PROCESSOR_PROTO,
        proto,
        false,
        false,
        false,
    )?;
    def_gc(scope, global, "XSLTProcessor", ctor, true, false, true)?;
    Ok(())
}

/// Start tag of the first element, skipping the prolog.
fn root_start_tag(xml: &str) -> Option<&str> {
    let mut rest = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if let Some(after) = rest.strip_prefix("<?") {
            let end = after.find("?>")?;
            rest = after.get(end + 2..)?;
        } else if let Some(after) = rest.strip_prefix("<!--") {
            let end = after.find("-->")?;
            rest = after.get(end + 3..)?;
        } else if let Some(after) = rest.strip_prefix("<!DOCTYPE") {
            let end = after.find('>')?;
            rest = after.get(end + 1..)?;
        } else {
            let after = rest.strip_prefix('<')?;
            let mut quote = None;
            for (index, byte) in after.bytes().enumerate() {
                match quote {
                    Some(open) if byte == open => quote = None,
                    Some(_) => {}
                    None if byte == b'"' || byte == b'\'' => quote = Some(byte),
                    None if byte == b'>' => {
                        return after
                            .get(..index)
                            .map(|tag| tag.trim_end_matches('/').trim());
                    }
                    None => {}
                }
            }
            return None;
        }
    }
}

/// Splits a qualified name into optional prefix and local name.
fn split_qname(name: &str) -> (Option<&str>, &str) {
    name.split_once(':')
        .map_or((None, name), |(prefix, local)| (Some(prefix), local))
}

/// Parses the element name and attributes of one serialized start tag.
fn parse_start_tag(tag: &str) -> Option<(&str, Vec<(&str, &str)>)> {
    let name_end = tag
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(tag.len());
    let element_name = tag.get(..name_end)?;
    let mut rest = tag.get(name_end..)?.trim_start();
    let mut attributes = Vec::new();
    while !rest.is_empty() {
        let equals = rest.find('=')?;
        let name = rest.get(..equals)?.trim();
        let after = rest.get(equals + 1..)?.trim_start();
        let quote = after.chars().next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let value_rest = after.get(quote.len_utf8()..)?;
        let close = value_rest.find(quote)?;
        let value = value_rest.get(..close)?;
        attributes.push((name, value));
        rest = value_rest.get(close + quote.len_utf8()..)?.trim_start();
    }
    Some((element_name, attributes))
}

/// Whether serialized XML has an XSLT 1.0 stylesheet document element.
///
/// Accepts `xsl:stylesheet`/`xsl:transform` in the XSLT namespace under any
/// prefix, plus a simplified literal-result-element stylesheet carrying an
/// `xsl:version` attribute. `ae-xslt`'s compiler treats any XML tree as a
/// stylesheet with built-in rules, so the bridge enforces the XSLT 1.0 §2.2
/// document-element requirement before invoking it.
fn is_xslt_stylesheet(xml: &str) -> bool {
    const XSLT_NAMESPACE: &str = "http://www.w3.org/1999/XSL/Transform";
    let Some(tag) = root_start_tag(xml) else {
        return false;
    };
    let Some((element_name, attributes)) = parse_start_tag(tag) else {
        return false;
    };
    let mut default_namespace = None;
    let mut prefix_namespaces: Vec<(&str, &str)> = Vec::new();
    for &(name, value) in &attributes {
        if name == "xmlns" {
            default_namespace = Some(value);
        } else if let Some(prefix) = name.strip_prefix("xmlns:") {
            prefix_namespaces.push((prefix, value));
        }
    }
    let namespace_for = |prefix: Option<&str>| match prefix {
        Some(prefix) => prefix_namespaces
            .iter()
            .find(|(known, _)| *known == prefix)
            .map(|(_, uri)| *uri),
        None => default_namespace,
    };
    let (prefix, local) = split_qname(element_name);
    if namespace_for(prefix) == Some(XSLT_NAMESPACE) && matches!(local, "stylesheet" | "transform")
    {
        return true;
    }
    attributes.iter().any(|&(name, value)| {
        let (prefix, local) = split_qname(name);
        local == "version" && !value.is_empty() && namespace_for(prefix) == Some(XSLT_NAMESPACE)
    })
}

/// Composite Map key for one `(namespaceURI, localName)` pair.
///
/// Length prefixes make the encoding injective for arbitrary DOMString values,
/// including NUL and colons.
fn parameter_key(namespace: &str, local_name: &str) -> String {
    format!(
        "{}:{}:{}:{}",
        namespace.len(),
        local_name.len(),
        namespace,
        local_name
    )
}

impl<'gc> Interp<'gc> {
    /// The receiver's branded processor cell (Web IDL §3.7.1).
    fn xslt_processor_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_XSLT_PROCESSOR {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// The hidden parameter `Map` owned by `cell`.
    fn xslt_parameter_map(&mut self, cell: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        match self
            .scope
            .read_field(cell, |object| object.target())
            .map_err(fail_gc)?
        {
            Some(map) => Ok(Val::from_cell(map)),
            None => Err(host("XSLTProcessor lost its parameter map")),
        }
    }

    /// Converts a `[LegacyNullToEmptyString] DOMString` argument.
    fn xslt_legacy_namespace(&mut self, value: Val<'gc>) -> Result<String, Fail<'gc>> {
        if self.is_null(value) {
            Ok(String::new())
        } else {
            self.to_string(value)
        }
    }

    /// `new XSLTProcessor()` (WHATWG DOM §9.1).
    fn xslt_processor_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor XSLTProcessor requires 'new'"));
        }
        let cache = self.dom_cache_value()?;
        let proto = self
            .get_str(cache, KEY_XSLT_PROCESSOR_PROTO)?
            .cell
            .ok_or_else(|| host("XSLTProcessor lost its prototype"))?;
        let parameters = self.new_map()?;
        let parameter_map = parameters
            .cell
            .ok_or_else(|| host("XSLTProcessor parameter Map has no cell"))?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_XSLT_PROCESSOR);
            cell.set_proto(token.field(proto));
            cell.set_target(token.field(parameter_map));
            cell
        })?;
        apply_new_target(self, Val::from_cell(cell), new_target)
    }

    /// `XSLTProcessor.importStylesheet(style)` (WHATWG DOM §9.1).
    fn xslt_import_stylesheet(
        &mut self,
        this: Val<'gc>,
        style: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xslt_processor_cell(this)?;
        let handle = self.dom_node_argument(style)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if node_type != NODE_TYPE_ELEMENT && node_type != NODE_TYPE_DOCUMENT {
            return Err(self.type_error("The node provided is not a Document or Element."));
        }
        let handle_text = handle.to_string();
        self.scope
            .mutate_cell(cell, |object, _| {
                object.set_text(handle_text);
                object.set_iter_done(true);
            })
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    /// Collects the processor's parameters into the string map `ae-xslt` takes.
    fn xslt_collect_parameters(
        &mut self,
        cell: Gc<'gc, JsCell>,
        map: Val<'gc>,
    ) -> Result<BTreeMap<String, String>, Fail<'gc>> {
        let keys = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            object.keys_slice().to_vec()
        };
        if keys.len() % 2 != 0 {
            return Err(host("XSLTProcessor parameter table is corrupt"));
        }
        let mut parameters = BTreeMap::new();
        for pair in keys.as_chunks::<2>().0 {
            let key = parameter_key(&pair[0], &pair[1]);
            let key_value = self.new_string(&key)?;
            let has = self.map_has(map, key_value)?;
            let present = self.as_bool(has) == Some(true);
            if present {
                let value = self.map_get(map, key_value)?;
                let text = self.to_string(value)?;
                // `ae-xslt` binds top-level parameters by their QName attribute
                // text; an unprefixed namespace-local name maps directly.
                parameters.insert(pair[1].clone(), text);
            }
        }
        Ok(parameters)
    }

    /// Serializes the imported stylesheet and source, then runs `ae-xslt`.
    ///
    /// A missing stylesheet, invalid stylesheet, or evaluation failure answers
    /// `None`, which the methods expose as `null`.
    fn xslt_transform_xml(
        &mut self,
        cell: Gc<'gc, JsCell>,
        source_handle: u64,
    ) -> Result<Option<String>, Fail<'gc>> {
        let (has_stylesheet, style_handle) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            let handle = if object.iter_done() {
                object.text().parse::<u64>().ok()
            } else {
                None
            };
            (object.iter_done(), handle)
        };
        if !has_stylesheet {
            return Ok(None);
        }
        let Some(style_handle) = style_handle else {
            return Ok(None);
        };
        let map = self.xslt_parameter_map(cell)?;
        let parameters = self.xslt_collect_parameters(cell, map)?;
        let source_xml = self.dom_host_call(|host| host.serialize_xml(source_handle))?;
        let stylesheet_xml = self.dom_host_call(|host| host.serialize_xml(style_handle))?;
        if !is_xslt_stylesheet(&stylesheet_xml) {
            return Ok(None);
        }
        let Ok(mut stylesheet) = XsltStylesheet::compile(&stylesheet_xml) else {
            return Ok(None);
        };
        match stylesheet.transform(&source_xml, &parameters) {
            Ok(output) => Ok(Some(output)),
            Err(_) => Ok(None),
        }
    }

    /// `XSLTProcessor.transformToDocument(source)` (WHATWG DOM §9.1).
    fn xslt_transform_to_document(
        &mut self,
        this: Val<'gc>,
        source: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xslt_processor_cell(this)?;
        let source_handle = self.dom_node_argument(source)?;
        let Some(output_xml) = self.xslt_transform_xml(cell, source_handle)? else {
            return Ok(Val::null());
        };
        let Some(handle) = self.dom_host_call(|host| host.xslt_document_from_xml(&output_xml))?
        else {
            return Ok(Val::null());
        };
        self.dom_wrap_xml_document(handle)
    }

    /// `XSLTProcessor.transformToFragment(source, output)` (WHATWG DOM §9.1).
    fn xslt_transform_to_fragment(
        &mut self,
        this: Val<'gc>,
        source: Val<'gc>,
        output: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xslt_processor_cell(this)?;
        let source_handle = self.dom_node_argument(source)?;
        let output_handle = self.dom_node_argument(output)?;
        if self.dom_host_call(|host| host.node_type(output_handle))? != NODE_TYPE_DOCUMENT {
            return Err(self.type_error("parameter 2 is not of type 'Document'"));
        }
        let Some(output_xml) = self.xslt_transform_xml(cell, source_handle)? else {
            return Ok(Val::null());
        };
        let Some(handle) =
            self.dom_host_call(|host| host.xslt_fragment_from_xml(output_handle, &output_xml))?
        else {
            return Ok(Val::null());
        };
        self.dom_wrap(handle)
    }

    /// `XSLTProcessor.setParameter(namespaceURI, localName, value)`.
    fn xslt_set_parameter(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xslt_processor_cell(this)?;
        let namespace = self.xslt_legacy_namespace(namespace)?;
        let local_name = self.to_string(local_name)?;
        let map = self.xslt_parameter_map(cell)?;
        let key_text = parameter_key(&namespace, &local_name);
        let key_value = self.new_string(&key_text)?;
        let has = self.map_has(map, key_value)?;
        let present = self.as_bool(has) == Some(true);
        if !present {
            let namespace = namespace.clone();
            let local_name = local_name.clone();
            self.scope
                .mutate_cell(cell, |object, _| {
                    let keys = object.extra_mut().keys_mut();
                    keys.push(namespace);
                    keys.push(local_name);
                })
                .map_err(fail_gc)?;
        }
        self.map_set(map, key_value, value)?;
        Ok(Val::undef())
    }

    /// `XSLTProcessor.getParameter(namespaceURI, localName)`.
    fn xslt_get_parameter(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xslt_processor_cell(this)?;
        let namespace = self.xslt_legacy_namespace(namespace)?;
        let local_name = self.to_string(local_name)?;
        let map = self.xslt_parameter_map(cell)?;
        let key = parameter_key(&namespace, &local_name);
        let key_value = self.new_string(&key)?;
        let has = self.map_has(map, key_value)?;
        if self.as_bool(has) != Some(true) {
            return Ok(Val::null());
        }
        self.map_get(map, key_value)
    }

    /// `XSLTProcessor.removeParameter(namespaceURI, localName)`.
    fn xslt_remove_parameter(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xslt_processor_cell(this)?;
        let namespace = self.xslt_legacy_namespace(namespace)?;
        let local_name = self.to_string(local_name)?;
        let map = self.xslt_parameter_map(cell)?;
        let key = parameter_key(&namespace, &local_name);
        let key_value = self.new_string(&key)?;
        let has = self.map_has(map, key_value)?;
        let present = self.as_bool(has) == Some(true);
        if !present {
            return Ok(Val::undef());
        }
        self.map_delete(map, key_value)?;
        self.scope
            .mutate_cell(cell, |object, _| {
                if let Some(keys) = object.allocated_extra_mut().map(|extra| extra.keys_mut()) {
                    if let Some(position) = keys
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .position(|pair| pair[0] == namespace && pair[1] == local_name)
                    {
                        keys.drain(position * 2..position * 2 + 2);
                    }
                }
            })
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    /// `XSLTProcessor.clearParameters()` (WHATWG DOM §9.1).
    fn xslt_clear_parameters(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xslt_processor_cell(this)?;
        let map = self.xslt_parameter_map(cell)?;
        self.map_clear(map)?;
        self.scope
            .mutate_cell(cell, |object, _| {
                if let Some(extra) = object.allocated_extra_mut() {
                    extra.keys_mut().clear();
                }
            })
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    /// `XSLTProcessor.reset()` (WHATWG DOM §9.1): drops parameters and the
    /// imported stylesheet.
    fn xslt_reset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xslt_processor_cell(this)?;
        let map = self.xslt_parameter_map(cell)?;
        self.map_clear(map)?;
        self.scope
            .mutate_cell(cell, |object, _| {
                object.set_iter_done(false);
                object.assign_text("");
                if let Some(extra) = object.allocated_extra_mut() {
                    extra.keys_mut().clear();
                }
            })
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }
}
