//! `DOMParser` and the multi-document entry points.
//!
//! Spec: WHATWG DOM Parsing and Serialization §3 (`DOMParser`,
//! `DOMParser.parseFromString`). The VM owns the platform object, the Web IDL
//! argument and enum conversions, and the wrapper identity; the host owns the
//! parse and the new document's tree. Every `Document` the parser returns is a
//! real node of the embedder's document store, so its wrappers, `ownerDocument`,
//! and creation members route through the ordinary [`crate::DomHost`] surface.
//!
//! `parseFromString` never throws for malformed input: an XML well-formedness
//! failure comes back as a document whose root is a `parsererror` element, which
//! is the host's answer ([`crate::DomHost::parse_xml_document`]). Only Web IDL
//! failures (a missing argument or an unsupported `SupportedType`) are
//! exceptions.

use crate::cell::{JsCell, KIND_DOM_PARSER, KIND_ORDINARY};
use crate::native::{DOM_PARSER_PROTO_ROOT, apply_new_target};

use super::exec_run::fail_gc;
use super::{Fail, Interp, Val, host};

const XML_SERIALIZER_BRAND: &str = "XMLSerializer";
pub(crate) const XML_SERIALIZER_PROTO_KEY: &str = "xmlSerializer.proto";

impl<'gc> Interp<'gc> {
    /// `new DOMParser()` (WHATWG DOM Parsing §3). The object carries no state:
    /// `parseFromString` is a pure host call.
    pub(crate) fn dom_parser_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor DOMParser requires 'new'"));
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_PARSER_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_PARSER);
            object.proto = token.field(proto);
            object
        })?;
        apply_new_target(self, Val::from_cell(cell), new_target)
    }

    /// The `DOMParser` brand check (Web IDL §3.7.1).
    fn dom_parser_brand(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_PARSER {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(())
    }

    /// `DOMParser.parseFromString(str, type)`.
    ///
    /// Spec: WHATWG DOM Parsing §3. `type` is the `SupportedType` enum: the HTML
    /// parser answers `text/html`; XML parsing answers `text/xml`,
    /// `application/xml`, `application/xhtml+xml`, and `image/svg+xml`. Every
    /// other string is an enum-conversion `TypeError`.
    pub(crate) fn dom_parser_parse_from_string(
        &mut self,
        this: Val<'gc>,
        text: Val<'gc>,
        mime: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_parser_brand(this)?;
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let text = self.to_string(text)?;
        let mime = self.to_string(mime)?;
        let handle = match mime.as_str() {
            "text/html" => self.dom_host_call(|host| host.parse_html_document(&text))?,
            "text/xml" | "application/xml" | "application/xhtml+xml" | "image/svg+xml" => {
                let content_type = mime.clone();
                self.dom_host_call(|host| host.parse_xml_document(&text, &content_type))?
            }
            _ => {
                return Err(self.type_error(&format!(
                    "The provided value '{mime}' is not a valid enum value of type SupportedType."
                )));
            }
        };
        self.dom_wrap(handle)
    }

    /// `new XMLSerializer()` (W3C DOM Parsing & Serialization §4).
    pub(crate) fn xml_serializer_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor XMLSerializer requires 'new'"));
        }
        let cache = self.dom_cache_value()?;
        let proto = self
            .get_str(cache, XML_SERIALIZER_PROTO_KEY)?
            .cell
            .ok_or_else(|| host("XMLSerializer lost its prototype"))?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_ORDINARY);
            object.proto = token.field(proto);
            XML_SERIALIZER_BRAND.clone_into(&mut object.name);
            object
        })?;
        apply_new_target(self, Val::from_cell(cell), new_target)
    }

    fn xml_serializer_brand(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_ORDINARY {
            return Err(self.type_error("Illegal invocation"));
        }
        if self.scope.get(cell).map_err(fail_gc)?.name != XML_SERIALIZER_BRAND {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(())
    }

    /// `XMLSerializer.prototype.serializeToString(root)` (W3C DOM Parsing & Serialization §4).
    pub(crate) fn xml_serializer_serialize_to_string(
        &mut self,
        this: Val<'gc>,
        root: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.xml_serializer_brand(this)?;
        if arg_count < 1 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let handle = self.dom_node_argument(root)?;
        let serialized = self.dom_host_call(|host| host.serialize_xml(handle))?;
        self.new_string(&serialized)
    }
}
