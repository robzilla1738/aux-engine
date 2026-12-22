//! WHATWG HTML global utilities and promise rejection events.
//!
//! Spec: WHATWG HTML §8.4 (`atob` / `btoa` forgiving Base64 utilities) and
//! §8.1.7.3.1 (`PromiseRejectionEvent` interface).

use ae_gc::{Gc, GcError, GcScope};

use super::exec_run::fail_gc;
use super::fetch_api::decode_forgiving_base64;
use super::{Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_ORDINARY, KIND_STRING, Key};
use crate::native::{
    DOM_CACHE_ROOT, SYM_TO_STRING_TAG, apply_new_target, def_accessor_pair, def_gc, def_gc_key,
    def_num, make_fn,
};

const N_ATOB: u32 = 31_100;
const N_BTOA: u32 = 31_101;
const N_PROMISE_REJECTION_EVENT_CTOR: u32 = 31_102;
const N_PROMISE_REJECTION_EVENT_PROMISE: u32 = 31_103;
const N_PROMISE_REJECTION_EVENT_REASON: u32 = 31_104;
const N_WINDOW_NAME_GET: u32 = 31_105;
const N_WINDOW_NAME_SET: u32 = 31_106;
const N_WINDOW_STATUS_GET: u32 = 31_107;
const N_WINDOW_STATUS_SET: u32 = 31_108;
const N_WINDOW_CLOSED_GET: u32 = 31_109;
const N_WINDOW_FRAME_ELEMENT_GET: u32 = 31_110;

const KEY_PROMISE_REJECTION_PROTO: &str = "html.promiseRejectionEvent.proto";
const KEY_WINDOW_NAME: &str = "\0windowName";
const KEY_WINDOW_STATUS: &str = "\0windowStatus";
const MARK_PROMISE_REJECTION: &str = "\0preMark";
const SLOT_PROMISE: &str = "\0prePromise";
const SLOT_REASON: &str = "\0preReason";

/// Returns `true` when `id` belongs to this HTML globals module.
pub(crate) fn owns(id: u32) -> bool {
    (N_ATOB..=N_WINDOW_FRAME_ELEMENT_GET).contains(&id)
}

/// Dispatches HTML global natives (`atob`, `btoa`, `PromiseRejectionEvent`, `Window` browsing-context attributes).
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        N_ATOB => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            html_atob(vm, args)
        }
        N_BTOA => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            html_btoa(vm, args)
        }
        N_PROMISE_REJECTION_EVENT_CTOR => {
            promise_rejection_event_ctor(vm, args, new_target, construct)
        }
        N_PROMISE_REJECTION_EVENT_PROMISE => promise_rejection_event_slot(vm, this, SLOT_PROMISE),
        N_PROMISE_REJECTION_EVENT_REASON => promise_rejection_event_slot(vm, this, SLOT_REASON),
        N_WINDOW_NAME_GET => {
            crate::exec::window_extra::window_this(vm, this, false)?;
            window_string_slot_get(vm, KEY_WINDOW_NAME)
        }
        N_WINDOW_NAME_SET => {
            crate::exec::window_extra::window_this(vm, this, false)?;
            window_string_slot_set(vm, KEY_WINDOW_NAME, args)
        }
        N_WINDOW_STATUS_GET => {
            crate::exec::window_extra::window_this(vm, this, false)?;
            window_string_slot_get(vm, KEY_WINDOW_STATUS)
        }
        N_WINDOW_STATUS_SET => {
            crate::exec::window_extra::window_this(vm, this, false)?;
            window_string_slot_set(vm, KEY_WINDOW_STATUS, args)
        }
        N_WINDOW_CLOSED_GET => {
            crate::exec::window_extra::window_this(vm, this, false)?;
            Ok(Val::bool(crate::exec::window_extra::window_closed(vm)?))
        }
        N_WINDOW_FRAME_ELEMENT_GET => {
            crate::exec::window_extra::window_this(vm, this, false)?;
            Ok(Val::null())
        }
        _ => Err(host("unknown HTML global native")),
    }
}

/// Installs `atob`, `btoa`, and `PromiseRejectionEvent` onto the DOM global.
///
/// Spec: WHATWG HTML §8.4 and §8.1.7.3.1.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    event_proto: Gc<'gc, JsCell>,
    event_ctor: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let atob_fn = make_fn(scope, "atob", 1, N_ATOB, function_proto, false)?;
    let btoa_fn = make_fn(scope, "btoa", 1, N_BTOA, function_proto, false)?;
    def_gc(scope, global, "atob", atob_fn, true, true, true)?;
    def_gc(scope, global, "btoa", btoa_fn, true, true, true)?;

    let pre_proto = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(event_proto));
        cell
    })?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.set_proto(token.field(string_proto));
        cell.assign_text("PromiseRejectionEvent");
        cell
    })?;
    def_gc_key(
        scope,
        pre_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;

    let promise_get = make_fn(
        scope,
        "get promise",
        0,
        N_PROMISE_REJECTION_EVENT_PROMISE,
        function_proto,
        false,
    )?;
    let reason_get = make_fn(
        scope,
        "get reason",
        0,
        N_PROMISE_REJECTION_EVENT_REASON,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, pre_proto, "promise", Some(promise_get), None)?;
    def_accessor_pair(scope, pre_proto, "reason", Some(reason_get), None)?;

    let pre_ctor = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_FUNCTION);
        cell.set_constructable(true);
        cell.set_native_id(N_PROMISE_REJECTION_EVENT_CTOR);
        cell.set_length(2.0);
        cell.assign_name("PromiseRejectionEvent");
        cell.set_proto(token.field(event_ctor));
        cell
    })?;
    def_num(
        scope,
        pre_ctor,
        "length",
        crate::value::float_bits(2.0),
        false,
        false,
        true,
    )?;
    def_gc(scope, pre_ctor, "prototype", pre_proto, false, false, false)?;
    def_gc(scope, pre_proto, "constructor", pre_ctor, true, false, true)?;
    def_gc(
        scope,
        global,
        "PromiseRejectionEvent",
        pre_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_PROMISE_REJECTION_PROTO,
        pre_proto,
        false,
        false,
        false,
    )?;

    // Spec: WHATWG HTML §7.2.2 (`Window.name`, `Window.status`, `Window.closed`,
    // `Window.opener`, `Window.frameElement`).
    let name_get = make_fn(
        scope,
        "get name",
        0,
        N_WINDOW_NAME_GET,
        function_proto,
        false,
    )?;
    let name_set = make_fn(
        scope,
        "set name",
        1,
        N_WINDOW_NAME_SET,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, global, "name", Some(name_get), Some(name_set))?;

    let status_get = make_fn(
        scope,
        "get status",
        0,
        N_WINDOW_STATUS_GET,
        function_proto,
        false,
    )?;
    let status_set = make_fn(
        scope,
        "set status",
        1,
        N_WINDOW_STATUS_SET,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, global, "status", Some(status_get), Some(status_set))?;

    let closed_get = make_fn(
        scope,
        "get closed",
        0,
        N_WINDOW_CLOSED_GET,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, global, "closed", Some(closed_get), None)?;

    let frame_el_get = make_fn(
        scope,
        "get frameElement",
        0,
        N_WINDOW_FRAME_ELEMENT_GET,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, global, "frameElement", Some(frame_el_get), None)?;

    def_num(scope, global, "opener", Val::null().bits, true, true, true)?;
    Ok(())
}

/// WHATWG HTML §8.4 `WindowOrWorkerGlobalScope.btoa(data)`.
fn html_btoa<'gc>(vm: &mut Interp<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(&arg) = args.first() else {
        return Err(
            vm.type_error("Failed to execute 'btoa': 1 argument required, but only 0 present.")
        );
    };
    let text = vm.to_string(arg)?;
    let mut bytes = Vec::with_capacity(text.len());
    for ch in text.chars() {
        let Ok(byte) = u8::try_from(u32::from(ch)) else {
            return Err(vm.dom_exception(
                "InvalidCharacterError",
                "Failed to execute 'btoa': The string to be encoded contains characters outside of the Latin1 range.",
            ));
        };
        bytes.push(byte);
    }
    let encoded = vm.base64_encode(&bytes, false);
    vm.new_string(&encoded)
}

/// WHATWG HTML §8.4 `WindowOrWorkerGlobalScope.atob(data)`.
fn html_atob<'gc>(vm: &mut Interp<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(&arg) = args.first() else {
        return Err(
            vm.type_error("Failed to execute 'atob': 1 argument required, but only 0 present.")
        );
    };
    let text = vm.to_string(arg)?;
    let Some(bytes) = decode_forgiving_base64(&text) else {
        return Err(vm.dom_exception(
            "InvalidCharacterError",
            "Failed to execute 'atob': The string to be decoded is not correctly encoded.",
        ));
    };
    let decoded: String = bytes.into_iter().map(char::from).collect();
    vm.new_string(&decoded)
}

/// WHATWG HTML §8.1.7.3.1 `new PromiseRejectionEvent(type, eventInitDict)`.
fn promise_rejection_event_ctor<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("Constructor PromiseRejectionEvent requires 'new'"));
    }
    if args.len() < 2 {
        return Err(
            vm.type_error("Failed to construct 'PromiseRejectionEvent': 2 arguments required.")
        );
    }
    let type_name = vm.to_string(args[0])?;
    let Some(dict) = vm.dom_dictionary(args[1])? else {
        return Err(vm.type_error(
            "Failed to construct 'PromiseRejectionEvent': 2nd argument must be a dictionary with required 'promise' member.",
        ));
    };
    let dict_root = vm.root_native(dict);
    let promise_val = vm.get_str(dict_root.get(vm), "promise")?;
    if vm.is_undefined(promise_val) {
        return Err(vm.type_error(
            "Failed to construct 'PromiseRejectionEvent': Required member 'promise' is undefined.",
        ));
    }
    let promise_root = vm.root_native(promise_val);
    let reason_val = vm.get_str(dict_root.get(vm), "reason")?;
    let reason_root = vm.root_native(reason_val);
    let (bubbles, cancelable, composed) = vm.dom_ui_flags(Some(dict_root.get(vm)))?;
    let cache = vm
        .scope
        .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
        .map_err(fail_gc)?;
    let proto_val = vm.get_str(Val::from_cell(cache), KEY_PROMISE_REJECTION_PROTO)?;
    let proto = proto_val
        .cell()
        .ok_or_else(|| host("PromiseRejectionEvent.prototype missing from cache"))?;
    let (cell, _event) =
        vm.dom_event_alloc_with_proto(&type_name, bubbles, cancelable, composed, proto)?;
    let cell_root = vm.root_cell(cell);
    vm.dom_ui_store(cell_root.get(vm), MARK_PROMISE_REJECTION, Val::bool(true))?;
    vm.dom_ui_store(cell_root.get(vm), SLOT_PROMISE, promise_root.get(vm))?;
    vm.dom_ui_store(cell_root.get(vm), SLOT_REASON, reason_root.get(vm))?;
    apply_new_target(vm, Val::from_cell(cell_root.get(vm)), new_target)
}

fn promise_rejection_event_slot<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    slot: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let mark = vm.dom_ui_load(this, MARK_PROMISE_REJECTION)?;
    if mark.bits != crate::value::bool_bits(true) {
        return Err(vm.type_error("Illegal invocation"));
    }
    vm.dom_ui_load(this, slot)
}

/// Spec: WHATWG HTML §7.2.2 (`Window.name` / `Window.status` string slot, default `""`).
fn window_string_slot_get<'gc>(vm: &mut Interp<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
    vm.with_native_roots(|vm| {
        let cache = vm
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let current = vm.get_str(Val::from_cell(cache), key)?;
        if vm.is_undefined(current) {
            vm.new_string("")
        } else {
            Ok(current)
        }
    })
}

/// Spec: WHATWG HTML §7.2.2 (`Window.name` / `Window.status` setter coerces via `DOMString`).
fn window_string_slot_set<'gc>(
    vm: &mut Interp<'gc>,
    key: &str,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = args.first().copied().unwrap_or_else(Val::undef);
    vm.with_native_roots(|vm| {
        let arg_root = vm.root_native(arg);
        let text = vm.to_string(arg_root.get(vm))?;
        let str_val = vm.new_string(&text)?;
        let str_root = vm.root_native(str_val);
        let cache = vm
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        vm.set_str(Val::from_cell(cache), key, str_root.get(vm), true)?;
        Ok(Val::undef())
    })
}

#[cfg(test)]
mod tests {
    use super::super::dom_traversal_test_host::TraversalDom;
    use crate::{Realm, VmError, test_config};

    #[test]
    fn window_name_status_closed_opener_and_frame_element_follow_html_spec() -> Result<(), VmError>
    {
        let mut realm = Realm::with_config(test_config())?;
        realm.install_dom(Box::new(TraversalDom::new()))?;
        let out = realm.eval(
            r"
            const init = [typeof window.name, window.name === '', window.name.split('###').length,
                          window.status === '', window.closed, window.opener === null, window.frameElement === null];
            window.name = 12345;
            const afterNum = window.name;
            window.name = 'a###b###c###d';
            const parts = window.name.split('###').length;
            window.status = 'ready';
            [...init, afterNum, parts, window.status].join(',')
            ",
        )?;
        assert_eq!(
            out.value,
            "string,true,1,true,false,true,true,12345,4,ready"
        );
        Ok(())
    }
}
