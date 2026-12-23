//! `Navigator` legacy mixins, `UserActivation`, `Plugin`/`MimeType` arrays,
//! and the legacy `External` interface.
//!
//! Spec: WHATWG HTML §8.8.1 (`NavigatorID`, `NavigatorLanguage`,
//! `NavigatorOnLine`, `NavigatorContentUtils`, `NavigatorCookies`,
//! `NavigatorPlugins`), §8.8.2 (`PluginArray`, `Plugin`, `MimeTypeArray`,
//! `MimeType`), §8.8.3 (`External`), and §7.4.4 (`UserActivation`).

use ae_gc::{Gc, GcError, GcScope};

use super::{Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_ARRAY, KIND_ORDINARY, KIND_STRING, Key, Prop};
use crate::native::{
    Method, def_accessor_pair, def_brand, def_dom_attribute, def_gc, def_interface,
    install_enumerable, ordinary, set_proto,
};
use crate::value;

const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) AuxEngine/0.1 Chrome/131.0.0.0 Safari/537.36";
const APP_VERSION: &str = "5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) AuxEngine/0.1 Chrome/131.0.0.0 Safari/537.36";

const KEY_NAV_OBJECT: &str = "navigator.object";
const KEY_NAV_LANGUAGES: &str = "navigator.languages";
const KEY_NAV_USER_ACTIVATION: &str = "navigator.userActivation";
const KEY_NAV_PLUGINS: &str = "navigator.plugins";
const KEY_NAV_MIME_TYPES: &str = "navigator.mimeTypes";
const KEY_NAV_PROTOCOL_HANDLERS: &str = "navigator.protocolHandlers";
const KEY_EXTERNAL_OBJECT: &str = "external.object";

const BRAND_USER_ACTIVATION: &str = "\0userActivation.brand";
const BRAND_PLUGIN_ARRAY: &str = "\0pluginArray.brand";
const BRAND_PLUGIN: &str = "\0plugin.brand";
const BRAND_MIME_TYPE: &str = "\0mimeType.brand";
const BRAND_MIME_TYPE_ARRAY: &str = "\0mimeTypeArray.brand";
const BRAND_EXTERNAL: &str = "\0external.brand";

pub(crate) const N_NAV_APP_CODE_NAME: u32 = 5800;
pub(crate) const N_NAV_APP_NAME: u32 = 5801;
pub(crate) const N_NAV_APP_VERSION: u32 = 5802;
pub(crate) const N_NAV_PLATFORM: u32 = 5803;
pub(crate) const N_NAV_PRODUCT: u32 = 5804;
pub(crate) const N_NAV_PRODUCT_SUB: u32 = 5805;
pub(crate) const N_NAV_USER_AGENT: u32 = 5806;
pub(crate) const N_NAV_VENDOR: u32 = 5807;
pub(crate) const N_NAV_VENDOR_SUB: u32 = 5808;
pub(crate) const N_NAV_TAINT_ENABLED: u32 = 5809;
pub(crate) const N_NAV_OSCPU: u32 = 5810;
pub(crate) const N_NAV_LANGUAGE: u32 = 5811;
pub(crate) const N_NAV_LANGUAGES: u32 = 5812;
pub(crate) const N_NAV_ONLINE: u32 = 5813;
pub(crate) const N_NAV_REGISTER_PROTOCOL: u32 = 5814;
pub(crate) const N_NAV_UNREGISTER_PROTOCOL: u32 = 5815;
pub(crate) const N_NAV_COOKIE_ENABLED: u32 = 5816;
pub(crate) const N_NAV_PLUGINS: u32 = 5817;
pub(crate) const N_NAV_MIME_TYPES: u32 = 5818;
pub(crate) const N_NAV_JAVA_ENABLED: u32 = 5819;
pub(crate) const N_NAV_PDF_VIEWER_ENABLED: u32 = 5820;
pub(crate) const N_NAV_HARDWARE_CONCURRENCY: u32 = 5821;
pub(crate) const N_NAV_USER_ACTIVATION: u32 = 5822;
pub(crate) const N_NAV_WEBDRIVER: u32 = 5823;
pub(crate) const N_NAV_MAX_TOUCH_POINTS: u32 = 5824;
pub(crate) const N_NAV_GLOBAL_GET: u32 = 5825;
pub(crate) const N_UA_HAS_BEEN_ACTIVE: u32 = 5826;
pub(crate) const N_UA_IS_ACTIVE: u32 = 5827;
pub(crate) const N_PLUGIN_ARRAY_REFRESH: u32 = 5828;
pub(crate) const N_PLUGIN_ARRAY_LENGTH: u32 = 5829;
pub(crate) const N_PLUGIN_ARRAY_ITEM: u32 = 5830;
pub(crate) const N_PLUGIN_ARRAY_NAMED_ITEM: u32 = 5831;
pub(crate) const N_PLUGIN_NAME: u32 = 5832;
pub(crate) const N_PLUGIN_DESCRIPTION: u32 = 5833;
pub(crate) const N_PLUGIN_FILENAME: u32 = 5834;
pub(crate) const N_PLUGIN_LENGTH: u32 = 5835;
pub(crate) const N_PLUGIN_ITEM: u32 = 5836;
pub(crate) const N_PLUGIN_NAMED_ITEM: u32 = 5837;
pub(crate) const N_MIME_TYPE_TYPE: u32 = 5838;
pub(crate) const N_MIME_TYPE_DESCRIPTION: u32 = 5839;
pub(crate) const N_MIME_TYPE_SUFFIXES: u32 = 5840;
pub(crate) const N_MIME_TYPE_ENABLED_PLUGIN: u32 = 5841;
pub(crate) const N_MIME_TYPE_ARRAY_LENGTH: u32 = 5842;
pub(crate) const N_MIME_TYPE_ARRAY_ITEM: u32 = 5843;
pub(crate) const N_MIME_TYPE_ARRAY_NAMED_ITEM: u32 = 5844;
pub(crate) const N_EXTERNAL_ADD_SEARCH_PROVIDER: u32 = 5845;
pub(crate) const N_EXTERNAL_IS_SEARCH_PROVIDER_INSTALLED: u32 = 5846;
pub(crate) const N_EXTERNAL_GLOBAL_GET: u32 = 5847;
pub(crate) const N_EXTERNAL_GLOBAL_SET: u32 = 5848;

/// Whether `id` belongs to this navigator extension module.
pub(crate) fn owns(id: u32) -> bool {
    (N_NAV_APP_CODE_NAME..=N_EXTERNAL_GLOBAL_SET).contains(&id)
}

/// Dispatches the navigator-extension native calls.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_NAV_APP_CODE_NAME => vm.nav_literal(this, "Mozilla"),
        N_NAV_APP_NAME => vm.nav_literal(this, "Netscape"),
        N_NAV_APP_VERSION => vm.nav_literal(this, APP_VERSION),
        N_NAV_PLATFORM => vm.nav_literal(this, "MacIntel"),
        N_NAV_PRODUCT => vm.nav_literal(this, "Gecko"),
        N_NAV_PRODUCT_SUB => vm.nav_literal(this, "20030107"),
        N_NAV_USER_AGENT => vm.nav_literal(this, USER_AGENT),
        N_NAV_VENDOR | N_NAV_VENDOR_SUB | N_NAV_OSCPU => vm.nav_literal(this, ""),
        N_NAV_TAINT_ENABLED => {
            vm.require_navigator(this)?;
            Ok(Val::bool(false))
        }
        N_NAV_LANGUAGE => vm.nav_literal(this, "en-US"),
        N_NAV_LANGUAGES => {
            vm.require_navigator(this)?;
            let cache = vm.dom_cache_value()?;
            vm.get_str(cache, KEY_NAV_LANGUAGES)
        }
        N_NAV_ONLINE | N_NAV_COOKIE_ENABLED => {
            vm.require_navigator(this)?;
            Ok(Val::bool(true))
        }
        N_NAV_REGISTER_PROTOCOL => vm.nav_register_protocol(this, args),
        N_NAV_UNREGISTER_PROTOCOL => vm.nav_unregister_protocol(this, args),
        N_NAV_PLUGINS => {
            vm.require_navigator(this)?;
            let cache = vm.dom_cache_value()?;
            vm.get_str(cache, KEY_NAV_PLUGINS)
        }
        N_NAV_MIME_TYPES => {
            vm.require_navigator(this)?;
            let cache = vm.dom_cache_value()?;
            vm.get_str(cache, KEY_NAV_MIME_TYPES)
        }
        N_NAV_JAVA_ENABLED => {
            vm.require_navigator(this)?;
            Ok(Val::bool(false))
        }
        N_NAV_PDF_VIEWER_ENABLED | N_NAV_WEBDRIVER => {
            vm.require_navigator(this)?;
            Ok(Val::bool(false))
        }
        N_NAV_HARDWARE_CONCURRENCY => {
            vm.require_navigator(this)?;
            Ok(Val::number(4.0))
        }
        N_NAV_MAX_TOUCH_POINTS => {
            vm.require_navigator(this)?;
            Ok(Val::number(0.0))
        }
        N_NAV_USER_ACTIVATION => {
            vm.require_navigator(this)?;
            let cache = vm.dom_cache_value()?;
            vm.get_str(cache, KEY_NAV_USER_ACTIVATION)
        }
        N_NAV_GLOBAL_GET => vm.window_cached_object(this, KEY_NAV_OBJECT),
        N_UA_HAS_BEEN_ACTIVE | N_UA_IS_ACTIVE => {
            vm.require_brand(this, BRAND_USER_ACTIVATION)?;
            let (sticky, transient) = vm
                .dom_host
                .as_ref()
                .map_or((false, false), |dom| dom.user_activation());
            Ok(Val::bool(if id == N_UA_IS_ACTIVE {
                transient
            } else {
                sticky
            }))
        }
        N_PLUGIN_ARRAY_REFRESH => {
            vm.require_brand(this, BRAND_PLUGIN_ARRAY)?;
            Ok(Val::undef())
        }
        N_PLUGIN_ARRAY_LENGTH => vm.collection_array_length(this, BRAND_PLUGIN_ARRAY),
        N_PLUGIN_ARRAY_ITEM => vm.collection_array_item(this, BRAND_PLUGIN_ARRAY, arg(0)),
        N_PLUGIN_ARRAY_NAMED_ITEM => {
            vm.collection_array_named_item(this, BRAND_PLUGIN_ARRAY, arg(0), "\0plugin.name")
        }
        N_PLUGIN_NAME => vm.object_hidden_string(this, BRAND_PLUGIN, "\0plugin.name"),
        N_PLUGIN_DESCRIPTION => vm.object_hidden_string(this, BRAND_PLUGIN, "\0plugin.description"),
        N_PLUGIN_FILENAME => vm.object_hidden_string(this, BRAND_PLUGIN, "\0plugin.filename"),
        N_PLUGIN_LENGTH => vm.plugin_length(this),
        N_PLUGIN_ITEM => vm.plugin_item(this, arg(0)),
        N_PLUGIN_NAMED_ITEM => vm.plugin_named_item(this, arg(0)),
        N_MIME_TYPE_TYPE => vm.object_hidden_string(this, BRAND_MIME_TYPE, "\0mimeType.type"),
        N_MIME_TYPE_DESCRIPTION => {
            vm.object_hidden_string(this, BRAND_MIME_TYPE, "\0mimeType.description")
        }
        N_MIME_TYPE_SUFFIXES => {
            vm.object_hidden_string(this, BRAND_MIME_TYPE, "\0mimeType.suffixes")
        }
        N_MIME_TYPE_ENABLED_PLUGIN => {
            vm.require_brand(this, BRAND_MIME_TYPE)?;
            let plugin = vm.get_str(this, "\0mimeType.enabledPlugin")?;
            if vm.is_undefined(plugin) {
                Ok(Val::null())
            } else {
                Ok(plugin)
            }
        }
        N_MIME_TYPE_ARRAY_LENGTH => vm.collection_array_length(this, BRAND_MIME_TYPE_ARRAY),
        N_MIME_TYPE_ARRAY_ITEM => vm.collection_array_item(this, BRAND_MIME_TYPE_ARRAY, arg(0)),
        N_MIME_TYPE_ARRAY_NAMED_ITEM => {
            vm.collection_array_named_item(this, BRAND_MIME_TYPE_ARRAY, arg(0), "\0mimeType.type")
        }
        N_EXTERNAL_ADD_SEARCH_PROVIDER | N_EXTERNAL_IS_SEARCH_PROVIDER_INSTALLED => {
            vm.require_brand(this, BRAND_EXTERNAL)?;
            Ok(Val::undef())
        }
        N_EXTERNAL_GLOBAL_GET => vm.window_cached_object(this, KEY_EXTERNAL_OBJECT),
        N_EXTERNAL_GLOBAL_SET => vm.external_global_set(this, arg(0)),
        _ => Err(host("unknown navigator extension native id")),
    }
}

fn alloc_str<'gc>(
    scope: &mut GcScope<'gc>,
    string_proto: Gc<'gc, JsCell>,
    text: &str,
) -> Result<Gc<'gc, JsCell>, GcError> {
    scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.set_extensible(false);
        cell.assign_text(text);
        cell.set_proto(token.field(string_proto));
        cell
    })
}

fn mark_brand<'gc>(
    scope: &mut GcScope<'gc>,
    object: Gc<'gc, JsCell>,
    key: &str,
) -> Result<(), GcError> {
    scope.mutate_cell(object, |cell, _| {
        let mut prop = Prop::data(Key::Str(key.into()), value::bool_bits(true));
        prop.writable = false;
        prop.enumerable = false;
        prop.configurable = false;
        cell.push_prop(prop);
    })
}

#[allow(clippy::too_many_arguments)]
fn install_plugins<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    array_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(Gc<'gc, JsCell>, Gc<'gc, JsCell>), GcError> {
    let plugin_proto = ordinary(scope)?;
    set_proto(scope, plugin_proto, object_proto)?;
    def_brand(scope, plugin_proto, string_proto, "Plugin")?;
    for (name, id) in [
        ("name", N_PLUGIN_NAME),
        ("description", N_PLUGIN_DESCRIPTION),
        ("filename", N_PLUGIN_FILENAME),
        ("length", N_PLUGIN_LENGTH),
    ] {
        def_dom_attribute(scope, plugin_proto, name, id, function_proto)?;
    }
    install_enumerable(
        scope,
        plugin_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "item",
                id: N_PLUGIN_ITEM,
                length: 1,
            },
            Method {
                name: "namedItem",
                id: N_PLUGIN_NAMED_ITEM,
                length: 1,
            },
        ],
    )?;
    let plugin_ctor = def_interface(scope, "Plugin", plugin_proto, function_proto, None)?;
    def_gc(scope, global, "Plugin", plugin_ctor, true, false, true)?;

    let mime_proto = ordinary(scope)?;
    set_proto(scope, mime_proto, object_proto)?;
    def_brand(scope, mime_proto, string_proto, "MimeType")?;
    for (name, id) in [
        ("type", N_MIME_TYPE_TYPE),
        ("description", N_MIME_TYPE_DESCRIPTION),
        ("suffixes", N_MIME_TYPE_SUFFIXES),
        ("enabledPlugin", N_MIME_TYPE_ENABLED_PLUGIN),
    ] {
        def_dom_attribute(scope, mime_proto, name, id, function_proto)?;
    }
    let mime_ctor = def_interface(scope, "MimeType", mime_proto, function_proto, None)?;
    def_gc(scope, global, "MimeType", mime_ctor, true, false, true)?;

    let plugin_array_proto = ordinary(scope)?;
    set_proto(scope, plugin_array_proto, object_proto)?;
    def_brand(scope, plugin_array_proto, string_proto, "PluginArray")?;
    def_dom_attribute(
        scope,
        plugin_array_proto,
        "length",
        N_PLUGIN_ARRAY_LENGTH,
        function_proto,
    )?;
    install_enumerable(
        scope,
        plugin_array_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "refresh",
                id: N_PLUGIN_ARRAY_REFRESH,
                length: 0,
            },
            Method {
                name: "item",
                id: N_PLUGIN_ARRAY_ITEM,
                length: 1,
            },
            Method {
                name: "namedItem",
                id: N_PLUGIN_ARRAY_NAMED_ITEM,
                length: 1,
            },
        ],
    )?;
    let plugin_array_ctor = def_interface(
        scope,
        "PluginArray",
        plugin_array_proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        global,
        "PluginArray",
        plugin_array_ctor,
        true,
        false,
        true,
    )?;

    let mime_array_proto = ordinary(scope)?;
    set_proto(scope, mime_array_proto, object_proto)?;
    def_brand(scope, mime_array_proto, string_proto, "MimeTypeArray")?;
    def_dom_attribute(
        scope,
        mime_array_proto,
        "length",
        N_MIME_TYPE_ARRAY_LENGTH,
        function_proto,
    )?;
    install_enumerable(
        scope,
        mime_array_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "item",
                id: N_MIME_TYPE_ARRAY_ITEM,
                length: 1,
            },
            Method {
                name: "namedItem",
                id: N_MIME_TYPE_ARRAY_NAMED_ITEM,
                length: 1,
            },
        ],
    )?;
    let mime_array_ctor = def_interface(
        scope,
        "MimeTypeArray",
        mime_array_proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        global,
        "MimeTypeArray",
        mime_array_ctor,
        true,
        false,
        true,
    )?;

    let plugins = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(plugin_array_proto));
        cell
    })?;
    mark_brand(scope, plugins, BRAND_PLUGIN_ARRAY)?;
    let plugin_items = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.set_proto(token.field(array_proto));
        cell
    })?;
    def_gc(
        scope,
        plugins,
        "\0pluginArray.items",
        plugin_items,
        false,
        false,
        false,
    )?;

    let mime_types = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(mime_array_proto));
        cell
    })?;
    mark_brand(scope, mime_types, BRAND_MIME_TYPE_ARRAY)?;
    let mime_items = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.set_proto(token.field(array_proto));
        cell
    })?;
    def_gc(
        scope,
        mime_types,
        "\0mimeTypeArray.items",
        mime_items,
        false,
        false,
        false,
    )?;
    Ok((plugins, mime_types))
}

/// Installs `UserActivation`, plugin interfaces, `External`, Navigator
/// prototype accessors, and the `window.navigator`/`window.external` getters.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    nav_proto: Gc<'gc, JsCell>,
    nav_obj: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    array_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let _ = nav_obj;
    let languages = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.set_proto(token.field(array_proto));
        cell.set_length(2.0);
        cell
    })?;
    let lang_us = alloc_str(scope, string_proto, "en-US")?;
    let lang_en = alloc_str(scope, string_proto, "en")?;
    def_gc(scope, languages, "0", lang_us, false, true, false)?;
    def_gc(scope, languages, "1", lang_en, false, true, false)?;
    def_gc(
        scope,
        cache,
        KEY_NAV_LANGUAGES,
        languages,
        false,
        false,
        false,
    )?;

    // UserActivation (WHATWG HTML §6.4.2): the host's input events set it.
    let ua_proto = ordinary(scope)?;
    set_proto(scope, ua_proto, object_proto)?;
    def_brand(scope, ua_proto, string_proto, "UserActivation")?;
    def_dom_attribute(
        scope,
        ua_proto,
        "hasBeenActive",
        N_UA_HAS_BEEN_ACTIVE,
        function_proto,
    )?;
    def_dom_attribute(scope, ua_proto, "isActive", N_UA_IS_ACTIVE, function_proto)?;
    let ua_ctor = def_interface(scope, "UserActivation", ua_proto, function_proto, None)?;
    def_gc(scope, global, "UserActivation", ua_ctor, true, false, true)?;
    let user_activation = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(ua_proto));
        cell
    })?;
    mark_brand(scope, user_activation, BRAND_USER_ACTIVATION)?;
    def_gc(
        scope,
        cache,
        KEY_NAV_USER_ACTIVATION,
        user_activation,
        false,
        false,
        false,
    )?;

    let (plugins, mime_types) = install_plugins(
        scope,
        global,
        object_proto,
        array_proto,
        string_proto,
        function_proto,
    )?;
    def_gc(scope, cache, KEY_NAV_PLUGINS, plugins, false, false, false)?;
    def_gc(
        scope,
        cache,
        KEY_NAV_MIME_TYPES,
        mime_types,
        false,
        false,
        false,
    )?;

    let handlers = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(object_proto));
        cell
    })?;
    def_gc(
        scope,
        cache,
        KEY_NAV_PROTOCOL_HANDLERS,
        handlers,
        false,
        false,
        false,
    )?;

    for (name, id) in [
        ("appCodeName", N_NAV_APP_CODE_NAME),
        ("appName", N_NAV_APP_NAME),
        ("appVersion", N_NAV_APP_VERSION),
        ("platform", N_NAV_PLATFORM),
        ("product", N_NAV_PRODUCT),
        ("productSub", N_NAV_PRODUCT_SUB),
        ("userAgent", N_NAV_USER_AGENT),
        ("vendor", N_NAV_VENDOR),
        ("vendorSub", N_NAV_VENDOR_SUB),
        ("oscpu", N_NAV_OSCPU),
        ("language", N_NAV_LANGUAGE),
        ("languages", N_NAV_LANGUAGES),
        ("onLine", N_NAV_ONLINE),
        ("cookieEnabled", N_NAV_COOKIE_ENABLED),
        ("plugins", N_NAV_PLUGINS),
        ("mimeTypes", N_NAV_MIME_TYPES),
        ("pdfViewerEnabled", N_NAV_PDF_VIEWER_ENABLED),
        ("hardwareConcurrency", N_NAV_HARDWARE_CONCURRENCY),
        ("userActivation", N_NAV_USER_ACTIVATION),
        ("webdriver", N_NAV_WEBDRIVER),
        ("maxTouchPoints", N_NAV_MAX_TOUCH_POINTS),
    ] {
        def_dom_attribute(scope, nav_proto, name, id, function_proto)?;
    }
    install_enumerable(
        scope,
        nav_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "taintEnabled",
                id: N_NAV_TAINT_ENABLED,
                length: 0,
            },
            Method {
                name: "registerProtocolHandler",
                id: N_NAV_REGISTER_PROTOCOL,
                length: 2,
            },
            Method {
                name: "unregisterProtocolHandler",
                id: N_NAV_UNREGISTER_PROTOCOL,
                length: 2,
            },
            Method {
                name: "javaEnabled",
                id: N_NAV_JAVA_ENABLED,
                length: 0,
            },
        ],
    )?;

    // External interface and `window.external` object (WHATWG HTML §8.8.3).
    let external_proto = ordinary(scope)?;
    set_proto(scope, external_proto, object_proto)?;
    def_brand(scope, external_proto, string_proto, "External")?;
    install_enumerable(
        scope,
        external_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "AddSearchProvider",
                id: N_EXTERNAL_ADD_SEARCH_PROVIDER,
                length: 0,
            },
            Method {
                name: "IsSearchProviderInstalled",
                id: N_EXTERNAL_IS_SEARCH_PROVIDER_INSTALLED,
                length: 0,
            },
        ],
    )?;
    let external_ctor = def_interface(scope, "External", external_proto, function_proto, None)?;
    def_gc(scope, global, "External", external_ctor, true, false, true)?;
    let external_obj = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(external_proto));
        cell
    })?;
    mark_brand(scope, external_obj, BRAND_EXTERNAL)?;

    // Window interface attributes are enumerable accessors on the global
    // object (WHATWG Web IDL §3.7.3).
    let nav_getter = make_getter(scope, "navigator", N_NAV_GLOBAL_GET, function_proto)?;
    def_accessor_pair(scope, global, "navigator", Some(nav_getter), None)?;
    let external_getter = make_getter(scope, "external", N_EXTERNAL_GLOBAL_GET, function_proto)?;
    let external_setter = crate::native::make_fn(
        scope,
        "set external",
        1,
        N_EXTERNAL_GLOBAL_SET,
        function_proto,
        false,
    )?;
    // WHATWG HTML §8.8.3 / WHATWG Web IDL §3.7.5: `external` is `[Replaceable]`,
    // so assigning it replaces the global property with the assigned value.
    def_accessor_pair(
        scope,
        global,
        "external",
        Some(external_getter),
        Some(external_setter),
    )?;
    def_gc(scope, cache, KEY_NAV_OBJECT, nav_obj, false, false, false)?;
    def_gc(
        scope,
        cache,
        KEY_EXTERNAL_OBJECT,
        external_obj,
        false,
        false,
        false,
    )?;
    Ok(())
}

fn make_getter<'gc>(
    scope: &mut GcScope<'gc>,
    name: &str,
    id: u32,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    crate::native::make_fn(scope, &format!("get {name}"), 0, id, function_proto, false)
}

impl<'gc> Interp<'gc> {
    fn require_brand(&mut self, this: Val<'gc>, brand: &str) -> Result<(), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_ORDINARY {
            return Err(self.type_error("Illegal invocation"));
        }
        let value = self.get_str(this, brand)?;
        if self.is_undefined(value) || !self.to_boolean(value)? {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(())
    }

    fn require_navigator(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let nav = self.get_str(cache, KEY_NAV_OBJECT)?;
        if !self.same_value(this, nav)? {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(())
    }

    fn nav_literal(&mut self, this: Val<'gc>, text: &str) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_navigator(this)?;
        self.new_string(text)
    }

    fn window_cached_object(
        &mut self,
        this: Val<'gc>,
        cache_key: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let global = self.window_object()?;
        if !self.same_value(this, global)? {
            return Err(self.type_error("Illegal invocation"));
        }
        let cache = self.dom_cache_value()?;
        self.get_str(cache, cache_key)
    }

    fn external_global_set(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let global = self.window_object()?;
        if !self.same_value(this, global)? {
            return Err(self.type_error("Illegal invocation"));
        }
        let Some(cell) = global.cell else {
            return Err(host("window lost its global object"));
        };
        self.def_val(
            cell,
            &crate::exec::PKey::Str("external".into()),
            value,
            true,
            true,
            true,
        )?;
        Ok(Val::undef())
    }

    fn nav_register_protocol(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_navigator(this)?;
        let scheme = self.to_string(args.first().copied().unwrap_or_else(Val::undef))?;
        let url = self.to_string(args.get(1).copied().unwrap_or_else(Val::undef))?;
        let mut chars = scheme.chars();
        let valid_scheme = chars
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
            && chars.all(|unit| unit.is_ascii_alphanumeric() || matches!(unit, '+' | '-' | '.'));
        if !valid_scheme || !url.contains("%s") {
            return Err(self.dom_exception(
                "SyntaxError",
                "scheme must be a valid URL scheme and url must contain '%s'",
            ));
        }
        let cache = self.dom_cache_value()?;
        let handlers = self.get_str(cache, KEY_NAV_PROTOCOL_HANDLERS)?;
        let key = format!("{scheme}\u{1f}{url}");
        self.set_str(handlers, &key, Val::bool(true), true)?;
        Ok(Val::undef())
    }

    fn nav_unregister_protocol(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_navigator(this)?;
        let scheme = self.to_string(args.first().copied().unwrap_or_else(Val::undef))?;
        let url = self.to_string(args.get(1).copied().unwrap_or_else(Val::undef))?;
        let cache = self.dom_cache_value()?;
        let handlers = self.get_str(cache, KEY_NAV_PROTOCOL_HANDLERS)?;
        let key = format!("{scheme}\u{1f}{url}");
        let existing = self.get_str(handlers, &key)?;
        if self.is_undefined(existing) {
            return Err(self.dom_exception(
                "NotFoundError",
                "no matching protocol handler is registered",
            ));
        }
        self.set_str(handlers, &key, Val::undef(), true)?;
        Ok(Val::undef())
    }

    fn collection_array_length(
        &mut self,
        this: Val<'gc>,
        brand: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_brand(this, brand)?;
        let items_key = brand.replace(".brand", ".items");
        let items = self.get_str(this, &items_key)?;
        let length = self.length_of(items)?;
        Ok(Val::number(length.max(0.0)))
    }

    fn collection_array_item(
        &mut self,
        this: Val<'gc>,
        brand: &str,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_brand(this, brand)?;
        let items_key = brand.replace(".brand", ".items");
        let items = self.get_str(this, &items_key)?;
        let index = self.dom_unsigned_long(index)?;
        let length = self.length_of(items)?;
        if f64::from(index) >= length {
            return Ok(Val::null());
        }
        self.get_index(items, index)
    }

    fn collection_array_named_item(
        &mut self,
        this: Val<'gc>,
        brand: &str,
        name: Val<'gc>,
        field: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_brand(this, brand)?;
        let target = self.to_string(name)?;
        if target.is_empty() {
            return Ok(Val::null());
        }
        let items_key = brand.replace(".brand", ".items");
        let items = self.get_str(this, &items_key)?;
        let length = self.length_of(items)?;
        let count = u32::try_from(length.max(0.0) as u64).unwrap_or(0);
        for index in 0..count {
            let entry = self.get_index(items, index)?;
            let value = self.get_str(entry, field)?;
            if !self.is_undefined(value) && self.to_string(value)? == target {
                return Ok(entry);
            }
        }
        Ok(Val::null())
    }

    fn object_hidden_string(
        &mut self,
        this: Val<'gc>,
        brand: &str,
        field: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_brand(this, brand)?;
        let value = self.get_str(this, field)?;
        if self.is_undefined(value) {
            self.new_string("")
        } else {
            Ok(value)
        }
    }

    fn plugin_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_brand(this, BRAND_PLUGIN)?;
        let mimes = self.get_str(this, "\0plugin.mimes")?;
        if self.is_undefined(mimes) || self.is_null(mimes) {
            return Ok(Val::number(0.0));
        }
        let length = self.length_of(mimes)?;
        Ok(Val::number(length.max(0.0)))
    }

    fn plugin_item(&mut self, this: Val<'gc>, index: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_brand(this, BRAND_PLUGIN)?;
        let index = self.dom_unsigned_long(index)?;
        let mimes = self.get_str(this, "\0plugin.mimes")?;
        if self.is_undefined(mimes) || self.is_null(mimes) {
            return Ok(Val::null());
        }
        let length = self.length_of(mimes)?;
        if f64::from(index) >= length {
            return Ok(Val::null());
        }
        self.get_index(mimes, index)
    }

    fn plugin_named_item(&mut self, this: Val<'gc>, name: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_brand(this, BRAND_PLUGIN)?;
        let target = self.to_string(name)?;
        let mimes = self.get_str(this, "\0plugin.mimes")?;
        if self.is_undefined(mimes) || self.is_null(mimes) {
            return Ok(Val::null());
        }
        let length = self.length_of(mimes)?;
        let count = u32::try_from(length.max(0.0) as u64).unwrap_or(0);
        for index in 0..count {
            let entry = self.get_index(mimes, index)?;
            let kind = self.get_str(entry, "\0mimeType.type")?;
            if !self.is_undefined(kind) && self.to_string(kind)? == target {
                return Ok(entry);
            }
        }
        Ok(Val::null())
    }
}
