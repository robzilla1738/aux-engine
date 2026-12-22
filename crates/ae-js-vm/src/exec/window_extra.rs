//! `Window` global attributes and operations: replaceable browsing-context
//! accessors, `BarProp` members, origin/security flags, the `Window` dialog and
//! close operations, and receiver brand checks shared by other modules.
//!
//! Spec: WHATWG HTML §7.1.2 (`Window` browsing context, `close`, `stop`,
//! `focus`, `blur`, `open`), §7.2 (`Window` prompts and `print`), §7.3
//! (`WindowOrWorkerGlobalScope`), §7.3.1 (`BarProp`), and WHATWG Web IDL
//! §3.7.5 (`[Replaceable]` attributes on the global object).

use ae_gc::{Gc, GcError, GcScope};

use super::{Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_ORDINARY, Key};
use crate::native::{
    def_accessor_pair, def_brand, def_dom_attribute, def_gc, def_interface, make_fn, ordinary,
    set_proto,
};
use crate::value;

pub(crate) const N_WIN_SELF: u32 = 6100;
pub(crate) const N_WIN_SELF_SET: u32 = 6101;
pub(crate) const N_WIN_ORIGIN: u32 = 6102;
pub(crate) const N_WIN_ORIGIN_SET: u32 = 6103;
pub(crate) const N_WIN_CLIENT_INFORMATION: u32 = 6104;
pub(crate) const N_WIN_CLIENT_INFORMATION_SET: u32 = 6105;
pub(crate) const N_WIN_BAR_GET_BASE: u32 = 6110;
pub(crate) const N_WIN_BAR_SET_BASE: u32 = 6120;
pub(crate) const N_BARPROP_VISIBLE: u32 = 6130;
pub(crate) const N_WIN_IS_SECURE_CONTEXT: u32 = 6131;
pub(crate) const N_WIN_CROSS_ORIGIN_ISOLATED: u32 = 6132;
pub(crate) const N_WIN_ORIGIN_AGENT_CLUSTER: u32 = 6133;
pub(crate) const N_WIN_CUSTOM_ELEMENTS: u32 = 6134;
pub(crate) const N_WIN_OPENER: u32 = 6135;
pub(crate) const N_WIN_OPENER_SET: u32 = 6136;
pub(crate) const N_WIN_CLOSE: u32 = 6137;
pub(crate) const N_WIN_STOP: u32 = 6138;
pub(crate) const N_WIN_FOCUS: u32 = 6139;
pub(crate) const N_WIN_BLUR: u32 = 6140;
pub(crate) const N_WIN_OPEN: u32 = 6141;
pub(crate) const N_WIN_ALERT: u32 = 6142;
pub(crate) const N_WIN_CONFIRM: u32 = 6143;
pub(crate) const N_WIN_PROMPT: u32 = 6144;
pub(crate) const N_WIN_PRINT: u32 = 6145;
pub(crate) const N_WIN_OUTER_WIDTH: u32 = 6146;
pub(crate) const N_WIN_OUTER_WIDTH_SET: u32 = 6147;
pub(crate) const N_WIN_OUTER_HEIGHT: u32 = 6148;
pub(crate) const N_WIN_OUTER_HEIGHT_SET: u32 = 6149;
pub(crate) const N_WIN_SCREEN_X: u32 = 6150;
pub(crate) const N_WIN_SCREEN_X_SET: u32 = 6151;
pub(crate) const N_WIN_SCREEN_Y: u32 = 6152;
pub(crate) const N_WIN_SCREEN_Y_SET: u32 = 6153;
pub(crate) const N_WIN_MOVE_TO: u32 = 6154;
pub(crate) const N_WIN_RESIZE_TO: u32 = 6155;

const BARPROP_NAMES: [&str; 6] = [
    "locationbar",
    "menubar",
    "personalbar",
    "scrollbars",
    "statusbar",
    "toolbar",
];

const KEY_CUSTOM_ELEMENTS: &str = "window.customElements.object";
const KEY_NAVIGATOR_OBJECT: &str = "navigator.object";
const KEY_CLOSED: &str = "\0windowClosed";
const KEY_OPENER: &str = "\0windowOpener";
const BRAND_BARPROP: &str = "\0barProp.brand";
const SLOT_BAR_VISIBLE: &str = "\0barProp.visible";

/// Whether `id` belongs to this window extension module.
pub(crate) fn owns(id: u32) -> bool {
    (N_WIN_SELF..=N_WIN_RESIZE_TO).contains(&id)
}

/// Requires the receiver to be this realm's `Window` global object.
///
/// `allow_nullish` is true for Window operations, where a sloppy-mode bare
/// call has an undefined/global receiver; accesses on the global accessor
/// properties pass the global object itself.
pub(crate) fn window_this<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    allow_nullish: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let global = vm.window_object()?;
    if vm.same_value(this, global)? || (allow_nullish && vm.is_nullish(this)) {
        Ok(global)
    } else {
        Err(vm.type_error("Illegal invocation"))
    }
}

/// Dispatches the window extension native calls.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    if (N_WIN_BAR_GET_BASE..N_WIN_BAR_GET_BASE + 6).contains(&id) {
        let index = (id - N_WIN_BAR_GET_BASE) as usize;
        return barprop_global_get(vm, this, index);
    }
    if (N_WIN_BAR_SET_BASE..N_WIN_BAR_SET_BASE + 6).contains(&id) {
        let index = (id - N_WIN_BAR_SET_BASE) as usize;
        return replace_global_property(vm, this, BARPROP_NAMES[index], arg(0));
    }
    match id {
        N_WIN_SELF => {
            window_this(vm, this, false)?;
            vm.window_object()
        }
        N_WIN_SELF_SET => replace_global_property(vm, this, "self", arg(0)),
        N_WIN_ORIGIN => {
            window_this(vm, this, false)?;
            let url = vm.nav_current_url()?;
            let origin = url.origin().serialize();
            vm.new_string(&origin)
        }
        N_WIN_ORIGIN_SET => replace_global_property(vm, this, "origin", arg(0)),
        N_WIN_CLIENT_INFORMATION => {
            window_this(vm, this, false)?;
            let cache = vm.dom_cache_value()?;
            vm.get_str(cache, KEY_NAVIGATOR_OBJECT)
        }
        N_WIN_CLIENT_INFORMATION_SET => {
            replace_global_property(vm, this, "clientInformation", arg(0))
        }
        N_BARPROP_VISIBLE => barprop_visible(vm, this),
        N_WIN_IS_SECURE_CONTEXT => {
            window_this(vm, this, false)?;
            Ok(Val::bool(window_is_secure(vm)?))
        }
        N_WIN_CROSS_ORIGIN_ISOLATED => {
            window_this(vm, this, false)?;
            Ok(Val::bool(false))
        }
        N_WIN_ORIGIN_AGENT_CLUSTER => {
            window_this(vm, this, false)?;
            Ok(Val::bool(true))
        }
        N_WIN_CUSTOM_ELEMENTS => {
            window_this(vm, this, false)?;
            let cache = vm.dom_cache_value()?;
            vm.get_str(cache, KEY_CUSTOM_ELEMENTS)
        }
        N_WIN_OPENER => {
            window_this(vm, this, false)?;
            let cache = vm.dom_cache_value()?;
            let value = vm.get_str(cache, KEY_OPENER)?;
            if vm.is_undefined(value) {
                Ok(Val::null())
            } else {
                Ok(value)
            }
        }
        N_WIN_OPENER_SET => {
            window_this(vm, this, false)?;
            let cache = vm.dom_cache_value()?;
            vm.set_str(cache, KEY_OPENER, arg(0), true)?;
            Ok(Val::undef())
        }
        N_WIN_CLOSE => {
            window_this(vm, this, true)?;
            let cache = vm.dom_cache_value()?;
            vm.set_str(cache, KEY_CLOSED, Val::bool(true), true)?;
            Ok(Val::undef())
        }
        N_WIN_STOP | N_WIN_FOCUS | N_WIN_BLUR | N_WIN_PRINT => {
            window_this(vm, this, true)?;
            Ok(Val::undef())
        }
        N_WIN_OPEN => {
            window_this(vm, this, true)?;
            for index in 0..3 {
                if let Some(&value) = args.get(index)
                    && !vm.is_undefined(value)
                {
                    let _ = vm.to_string(value)?;
                }
            }
            // This embedder owns a single browsing context and creates no
            // auxiliary windows, so the operation reports a blocked popup.
            Ok(Val::null())
        }
        N_WIN_ALERT => {
            window_this(vm, this, true)?;
            if let Some(&message) = args.first()
                && !vm.is_undefined(message)
            {
                let _ = vm.to_string(message)?;
            }
            Ok(Val::undef())
        }
        N_WIN_CONFIRM => {
            window_this(vm, this, true)?;
            if let Some(&message) = args.first()
                && !vm.is_undefined(message)
            {
                let _ = vm.to_string(message)?;
            }
            // HTML §7.2: a user agent configured to suppress dialogs answers
            // false without showing anything.
            Ok(Val::bool(false))
        }
        N_WIN_PROMPT => {
            window_this(vm, this, true)?;
            for index in 0..2 {
                if let Some(&value) = args.get(index)
                    && !vm.is_undefined(value)
                {
                    let _ = vm.to_string(value)?;
                }
            }
            // HTML §7.2: a suppressed dialog answers null.
            Ok(Val::null())
        }
        N_WIN_OUTER_WIDTH => {
            window_this(vm, this, false)?;
            vm.window_viewport_dimension(true)
        }
        N_WIN_OUTER_WIDTH_SET => replace_global_property(vm, this, "outerWidth", arg(0)),
        N_WIN_OUTER_HEIGHT => {
            window_this(vm, this, false)?;
            vm.window_viewport_dimension(false)
        }
        N_WIN_OUTER_HEIGHT_SET => replace_global_property(vm, this, "outerHeight", arg(0)),
        N_WIN_SCREEN_X => {
            window_this(vm, this, false)?;
            Ok(Val::number(0.0))
        }
        N_WIN_SCREEN_X_SET => replace_global_property(vm, this, "screenX", arg(0)),
        N_WIN_SCREEN_Y => {
            window_this(vm, this, false)?;
            Ok(Val::number(0.0))
        }
        N_WIN_SCREEN_Y_SET => replace_global_property(vm, this, "screenY", arg(0)),
        N_WIN_MOVE_TO | N_WIN_RESIZE_TO => {
            window_this(vm, this, true)?;
            // CSSOM View §4: single headless viewport ignores move/resize requests after coercing args.
            let _ = vm.to_number(arg(0))?;
            let _ = vm.to_number(arg(1))?;
            Ok(Val::undef())
        }
        _ => Err(host("unknown window extension native id")),
    }
}

fn replace_global_property<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    name: &str,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let global = window_this(vm, this, false)?;
    let Some(cell) = global.cell else {
        return Err(host("window lost its global cell"));
    };
    vm.def_val(cell, &PKey::Str(name.into()), value, true, true, true)?;
    Ok(Val::undef())
}

fn barprop_global_get<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    index: usize,
) -> Result<Val<'gc>, Fail<'gc>> {
    window_this(vm, this, false)?;
    let cache = vm.dom_cache_value()?;
    vm.get_str(cache, &format!("window.barProp.{}", BARPROP_NAMES[index]))
}

fn barprop_require<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
    let Some(cell) = this.cell else {
        return Err(vm.type_error("Illegal invocation"));
    };
    if vm.kind(cell)? != KIND_ORDINARY {
        return Err(vm.type_error("Illegal invocation"));
    }
    let brand = vm.get_str(this, BRAND_BARPROP)?;
    if vm.is_undefined(brand) || !vm.to_boolean(brand)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    Ok(cell)
}

fn barprop_visible<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    barprop_require(vm, this)?;
    let value = vm.get_str(this, SLOT_BAR_VISIBLE)?;
    if vm.is_undefined(value) {
        Ok(Val::bool(false))
    } else {
        Ok(Val::bool(vm.to_boolean(value)?))
    }
}

fn window_is_secure<'gc>(vm: &mut Interp<'gc>) -> Result<bool, Fail<'gc>> {
    let url = vm.nav_current_url()?;
    let scheme = url.scheme();
    let host_port = url.host();
    let host = host_port
        .rsplit_once(':')
        .filter(|(_, port)| port.chars().all(|unit| unit.is_ascii_digit()))
        .map_or(host_port.as_str(), |(host, _)| host);
    Ok(matches!(scheme, "https" | "wss" | "file" | "about")
        || matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1"))
}

/// Installs `BarProp`, the additional `Window` attributes, and the legacy
/// global operations.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let bar_proto = ordinary(scope)?;
    set_proto(scope, bar_proto, object_proto)?;
    def_brand(scope, bar_proto, string_proto, "BarProp")?;
    def_dom_attribute(
        scope,
        bar_proto,
        "visible",
        N_BARPROP_VISIBLE,
        function_proto,
    )?;
    let bar_ctor = def_interface(scope, "BarProp", bar_proto, function_proto, None)?;
    def_gc(scope, global, "BarProp", bar_ctor, true, false, true)?;

    for (index, name) in BARPROP_NAMES.iter().enumerate() {
        let bar = scope.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.set_proto(token.field(bar_proto));
            cell
        })?;
        scope.mutate_cell(bar, |cell, _| {
            for (key, bits) in [
                (BRAND_BARPROP, value::bool_bits(true)),
                (SLOT_BAR_VISIBLE, value::bool_bits(false)),
            ] {
                let mut prop = crate::cell::Prop::data(Key::Str(key.into()), bits);
                prop.writable = false;
                prop.enumerable = false;
                prop.configurable = false;
                cell.push_prop(prop);
            }
        })?;
        def_gc(
            scope,
            cache,
            &format!("window.barProp.{name}"),
            bar,
            false,
            false,
            false,
        )?;
        let getter = make_fn(
            scope,
            &format!("get {name}"),
            0,
            N_WIN_BAR_GET_BASE + index as u32,
            function_proto,
            false,
        )?;
        let setter = make_fn(
            scope,
            &format!("set {name}"),
            1,
            N_WIN_BAR_SET_BASE + index as u32,
            function_proto,
            false,
        )?;
        def_accessor_pair(scope, global, name, Some(getter), Some(setter))?;
    }

    // Replaceable `self`, `origin`, `clientInformation`, and viewport/window geometry.
    for (name, get_id, set_id) in [
        ("self", N_WIN_SELF, N_WIN_SELF_SET),
        ("origin", N_WIN_ORIGIN, N_WIN_ORIGIN_SET),
        (
            "clientInformation",
            N_WIN_CLIENT_INFORMATION,
            N_WIN_CLIENT_INFORMATION_SET,
        ),
        ("outerWidth", N_WIN_OUTER_WIDTH, N_WIN_OUTER_WIDTH_SET),
        ("outerHeight", N_WIN_OUTER_HEIGHT, N_WIN_OUTER_HEIGHT_SET),
        ("screenX", N_WIN_SCREEN_X, N_WIN_SCREEN_X_SET),
        ("screenY", N_WIN_SCREEN_Y, N_WIN_SCREEN_Y_SET),
    ] {
        let getter = make_fn(
            scope,
            &format!("get {name}"),
            0,
            get_id,
            function_proto,
            false,
        )?;
        let setter = make_fn(
            scope,
            &format!("set {name}"),
            1,
            set_id,
            function_proto,
            false,
        )?;
        def_accessor_pair(scope, global, name, Some(getter), Some(setter))?;
    }

    for (name, id) in [
        ("isSecureContext", N_WIN_IS_SECURE_CONTEXT),
        ("crossOriginIsolated", N_WIN_CROSS_ORIGIN_ISOLATED),
        ("originAgentCluster", N_WIN_ORIGIN_AGENT_CLUSTER),
        ("customElements", N_WIN_CUSTOM_ELEMENTS),
    ] {
        def_dom_attribute(scope, global, name, id, function_proto)?;
    }
    let opener_getter = make_fn(scope, "get opener", 0, N_WIN_OPENER, function_proto, false)?;
    let opener_setter = make_fn(
        scope,
        "set opener",
        1,
        N_WIN_OPENER_SET,
        function_proto,
        false,
    )?;
    def_accessor_pair(
        scope,
        global,
        "opener",
        Some(opener_getter),
        Some(opener_setter),
    )?;

    for (name, length, id) in [
        ("stop", 0, N_WIN_STOP),
        ("focus", 0, N_WIN_FOCUS),
        ("blur", 0, N_WIN_BLUR),
        ("open", 0, N_WIN_OPEN),
        ("alert", 0, N_WIN_ALERT),
        ("confirm", 0, N_WIN_CONFIRM),
        ("prompt", 0, N_WIN_PROMPT),
        ("print", 0, N_WIN_PRINT),
        ("moveTo", 2, N_WIN_MOVE_TO),
        ("resizeTo", 2, N_WIN_RESIZE_TO),
    ] {
        let function = make_fn(scope, name, length, id, function_proto, false)?;
        def_gc(scope, global, name, function, true, true, true)?;
    }
    // Legacy `Window.captureEvents`/`releaseEvents` are own global operations
    // even though the shared implementation also sits on `Window.prototype`.
    for (name, id, length) in [
        ("captureEvents", crate::exec::events::N_CAPTURE_EVENTS, 0),
        ("releaseEvents", crate::exec::events::N_RELEASE_EVENTS, 0),
    ] {
        let function = make_fn(scope, name, length, id, function_proto, false)?;
        def_gc(scope, global, name, function, true, true, true)?;
    }
    Ok(())
}

impl<'gc> Interp<'gc> {
    /// The number of child navigables: `iframe`/`frame` elements in the
    /// document tree. No nested browsing context is created in this embedder,
    /// but `Window.length` still reports the frame elements present.
    pub(crate) fn window_frame_count(&mut self) -> Result<f64, Fail<'gc>> {
        let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        let mut stack = self.dom_host_call(|host| host.child_nodes(document))?;
        stack.reverse();
        let mut seen = std::collections::HashSet::new();
        let mut count = 0u32;
        while let Some(node) = stack.pop() {
            if !seen.insert(node) {
                continue;
            }
            if self.dom_host_call(|host| host.node_type(node))? == 1 {
                let namespace = self.dom_host_call(|host| host.namespace_uri(node))?;
                let local = self.dom_host_call(|host| host.local_name(node))?;
                if namespace.as_deref() == Some("http://www.w3.org/1999/xhtml")
                    && matches!(local.as_str(), "iframe" | "frame")
                {
                    count += 1;
                }
            }
            let mut children = self.dom_host_call(|host| host.child_nodes(node))?;
            children.reverse();
            stack.extend(children);
        }
        Ok(f64::from(count))
    }
}

pub(crate) fn window_closed<'gc>(vm: &mut Interp<'gc>) -> Result<bool, Fail<'gc>> {
    let cache = vm.dom_cache_value()?;
    let value = vm.get_str(cache, KEY_CLOSED)?;
    if vm.is_undefined(value) {
        Ok(false)
    } else {
        vm.to_boolean(value)
    }
}
