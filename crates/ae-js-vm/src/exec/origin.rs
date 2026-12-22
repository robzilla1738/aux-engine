//! The `Origin` platform object and `Origin.from(any)` factory.
//!
//! Spec: WHATWG HTML §7.5 (`Origin` interface): a constructor for a fresh
//! opaque origin, a static `from(any)` factory over strings, `URL` objects,
//! `Origin` objects, globals, and hyperlink elements, plus `opaque`,
//! `isSameOrigin(Origin)`, and `isSameSite(Origin)`. Origin tuple identity,
//! serialization, and schemeful same-site comparison come from `ae-url`.
//!
//! Opaque origins are unique per allocation and compare same-origin/same-site
//! only to themselves. A fresh `Origin.from(<opaque URL>)` allocates a new
//! opaque origin, matching the specification's origin serialization and the
//! WPT origin API tests.

use std::sync::atomic::{AtomicU64, Ordering};

use ae_gc::{Gc, GcError, GcScope};
use ae_url::Origin as UrlOrigin;
use ae_url::Url;

use super::dom::HTML_NAMESPACE_URI;
use super::{Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_DOM_NODE, KIND_DOM_ORIGIN, KIND_URL};
use crate::native::{
    DOM_CACHE_ROOT, Method, apply_new_target, def_brand, def_constructible_interface,
    def_dom_accessor, def_gc, install_enumerable, ordinary, set_proto,
};

pub(crate) const N_ORIGIN_CTOR: u32 = 5250;
pub(crate) const N_ORIGIN_FROM: u32 = 5251;
pub(crate) const N_ORIGIN_OPAQUE: u32 = 5252;
pub(crate) const N_ORIGIN_IS_SAME_ORIGIN: u32 = 5253;
pub(crate) const N_ORIGIN_IS_SAME_SITE: u32 = 5254;

const KEY_ORIGIN_PROTO: &str = "origin.proto";
const SVG_NAMESPACE_URI: &str = "http://www.w3.org/2000/svg";
const MATHML_NAMESPACE_URI: &str = "http://www.w3.org/1998/Math/MathML";
const XLINK_NAMESPACE_URI: &str = "http://www.w3.org/1999/xlink";

static NEXT_OPAQUE_ID: AtomicU64 = AtomicU64::new(1);

/// Whether `id` belongs to the `Origin` natives.
pub(crate) fn owns(id: u32) -> bool {
    (N_ORIGIN_CTOR..=N_ORIGIN_IS_SAME_SITE).contains(&id)
}

/// Dispatches `Origin` native calls.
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
        N_ORIGIN_CTOR => vm.origin_constructor(new_target, construct),
        N_ORIGIN_FROM => vm.origin_from(arg(0)),
        N_ORIGIN_OPAQUE => vm.origin_opaque(this),
        N_ORIGIN_IS_SAME_ORIGIN => vm.origin_is_same(this, arg(0), true),
        N_ORIGIN_IS_SAME_SITE => vm.origin_is_same(this, arg(0), false),
        _ => Err(host("unknown Origin native id")),
    }
}

/// Installs the `Origin` interface object and prototype.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    def_brand(scope, proto, string_proto, "Origin")?;
    def_dom_accessor(
        scope,
        proto,
        "opaque",
        N_ORIGIN_OPAQUE,
        None,
        function_proto,
    )?;
    install_enumerable(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "isSameOrigin",
                id: N_ORIGIN_IS_SAME_ORIGIN,
                length: 1,
            },
            Method {
                name: "isSameSite",
                id: N_ORIGIN_IS_SAME_SITE,
                length: 1,
            },
        ],
    )?;
    let ctor = def_constructible_interface(
        scope,
        "Origin",
        0,
        N_ORIGIN_CTOR,
        proto,
        function_proto,
        None,
    )?;
    install_enumerable(
        scope,
        ctor,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "from",
            id: N_ORIGIN_FROM,
            length: 1,
        }],
    )?;
    def_gc(scope, cache, KEY_ORIGIN_PROTO, proto, false, false, false)?;
    def_gc(scope, global, "Origin", ctor, true, false, true)?;
    Ok(())
}

/// A stored origin value on a [`KIND_DOM_ORIGIN`] cell.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StoredOrigin {
    Opaque(u64),
    Tuple(String),
}

impl<'gc> Interp<'gc> {
    fn origin_proto(&mut self) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(|_| host("DOM cache is not installed"))?;
        let proto = self.get_str(Val::from_cell(cache), KEY_ORIGIN_PROTO)?;
        proto
            .cell
            .ok_or_else(|| host("Origin prototype is not installed"))
    }

    fn allocate_origin(&mut self, stored: StoredOrigin) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.origin_proto()?;
        let (opaque, id, text) = match stored {
            StoredOrigin::Opaque(id) => (1u32, id as f64, String::new()),
            StoredOrigin::Tuple(serialized) => (0u32, 0.0, serialized),
        };
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_ORIGIN);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(opaque);
            cell.set_number(id);
            cell.set_text(text);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    fn origin_stored(&mut self, value: Val<'gc>) -> Result<StoredOrigin, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter 1 is not of type 'Origin'"));
        };
        if self.kind(cell)? != KIND_DOM_ORIGIN {
            return Err(self.type_error("parameter 1 is not of type 'Origin'"));
        }
        let object = self.scope.get(cell).map_err(crate::exec::fail_gc)?;
        if object.primitive_id() == 1 {
            let id = object.number();
            if !id.is_finite() || id < 0.0 {
                return Err(host("Origin holds a corrupt opaque id"));
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            Ok(StoredOrigin::Opaque(id as u64))
        } else {
            Ok(StoredOrigin::Tuple(object.text().to_owned()))
        }
    }

    fn origin_receiver(&mut self, this: Val<'gc>) -> Result<StoredOrigin, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_ORIGIN {
            return Err(self.type_error("Illegal invocation"));
        }
        self.origin_stored(this)
    }

    fn fresh_opaque(&self) -> StoredOrigin {
        StoredOrigin::Opaque(NEXT_OPAQUE_ID.fetch_add(1, Ordering::Relaxed))
    }

    fn stored_from_url_origin(&self, origin: UrlOrigin) -> StoredOrigin {
        match origin {
            UrlOrigin::Opaque(_) => self.fresh_opaque(),
            UrlOrigin::Tuple { .. } => StoredOrigin::Tuple(origin.serialize()),
        }
    }

    fn origin_value_from_url(&mut self, url: &Url) -> Result<Val<'gc>, Fail<'gc>> {
        let stored = self.stored_from_url_origin(url.origin());
        self.allocate_origin(stored)
    }

    /// `new Origin()` (WHATWG HTML §7.5): a fresh opaque origin.
    fn origin_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor Origin requires 'new'"));
        }
        let stored = self.fresh_opaque();
        let value = self.allocate_origin(stored)?;
        apply_new_target(self, value, new_target)
    }

    /// `Origin.from(any)` (WHATWG HTML §7.5).
    fn origin_from(&mut self, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // Strings are the common path: parse as an absolute URL; invalid URLs
        // throw TypeError, opaque URL origins become fresh opaque origins.
        if self.is_string(value)? {
            let text = self.string_text(value)?;
            let url =
                Url::parse(&text).map_err(|_| self.type_error(&format!("Invalid URL: {text}")))?;
            return self.origin_value_from_url(&url);
        }
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter 1 is not an origin source"));
        };
        match self.kind(cell)? {
            KIND_DOM_ORIGIN => {
                let stored = self.origin_stored(value)?;
                self.allocate_origin(stored)
            }
            KIND_URL => {
                let href = self
                    .scope
                    .get(cell)
                    .map_err(crate::exec::fail_gc)?
                    .text()
                    .to_owned();
                let url = Url::parse(&href)
                    .map_err(|_| self.type_error("URL object holds no valid URL"))?;
                self.origin_value_from_url(&url)
            }
            KIND_DOM_NODE => self.origin_from_element(value),
            _ => {
                // A Window global resolves to its active document's URL/origin.
                let global = Val::from_cell(self.global);
                if self.same_value(value, global)? {
                    let url = self.nav_current_url()?;
                    return self.origin_value_from_url(&url);
                }
                Err(self.type_error("parameter 1 is not a valid origin source"))
            }
        }
    }

    /// `Origin.from(a|area)` for HTML/SVG/MathML hyperlink elements.
    fn origin_from_element(&mut self, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_node_argument(value)?;
        let node_type = self.dom_host_call(|host| host.node_type(element))?;
        if node_type != 1 {
            return Err(self.type_error("parameter 1 is not an origin source"));
        }
        let namespace = self.dom_host_call(|host| host.namespace_uri(element))?;
        let name = self.dom_host_call(|host| host.local_name(element))?;
        let hyperlink = match namespace.as_deref() {
            Some(HTML_NAMESPACE_URI) => matches!(name.as_str(), "a" | "area"),
            Some(SVG_NAMESPACE_URI | MATHML_NAMESPACE_URI) => name == "a",
            _ => false,
        };
        if !hyperlink {
            return Err(self.type_error("parameter 1 is not an origin source"));
        }
        let mut raw = self.dom_host_call(|host| host.get_attribute_ns(element, None, "href"))?;
        if raw.is_none() && namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            raw = self.dom_host_call(|host| {
                host.get_attribute_ns(element, Some(XLINK_NAMESPACE_URI), "href")
            })?;
        }
        let raw = raw.ok_or_else(|| self.type_error("hyperlink element has no href"))?;
        let document = self.dom_document_of(element)?;
        let base = self.dom_document_base_url(document, false)?;
        let url = Url::parse_with_base(&raw, Some(&base))
            .map_err(|_| self.type_error("hyperlink href is not a valid URL"))?;
        self.origin_value_from_url(&url)
    }

    fn origin_opaque(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        match self.origin_receiver(this)? {
            StoredOrigin::Opaque(_) => Ok(Val::bool(true)),
            StoredOrigin::Tuple(_) => Ok(Val::bool(false)),
        }
    }

    /// `Origin.prototype.isSameOrigin(other)` / `isSameSite(other)`.
    fn origin_is_same(
        &mut self,
        this: Val<'gc>,
        other: Val<'gc>,
        same_origin: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let left = self.origin_receiver(this)?;
        let right = self.origin_stored(other)?;
        let left = self.resolve_url_origin(&left)?;
        let right = self.resolve_url_origin(&right)?;
        let result = if same_origin {
            left.is_same_origin(&right)
        } else {
            left.is_same_site(&right)
        };
        Ok(Val::bool(result))
    }

    fn resolve_url_origin(&mut self, stored: &StoredOrigin) -> Result<UrlOrigin, Fail<'gc>> {
        match stored {
            StoredOrigin::Opaque(id) => Ok(UrlOrigin::Opaque(*id)),
            StoredOrigin::Tuple(serialized) => {
                let url = Url::parse(serialized)
                    .map_err(|_| host("Origin holds a corrupt serialized origin"))?;
                Ok(url.origin())
            }
        }
    }
}
