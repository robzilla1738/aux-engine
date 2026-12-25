//! `Location`, `History`, `PopStateEvent`, and `HashChangeEvent`.
//!
//! Spec: WHATWG HTML §7.2.2 (`History` interface, `pushState`/`replaceState`,
//! `back`/`forward`/`go`), §7.2.4 (`Location` interface), §7.2.5.1
//! (`PopStateEvent`), and §7.2.5.3 (`HashChangeEvent`).

use ae_gc::{Gc, GcError, GcScope};
use ae_url::Url as ParsedUrl;

use super::exec_run::fail_gc;
use super::window_event::WINDOW_TARGET_KEY;
use super::{Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_ARRAY, KIND_DOM_EVENT, KIND_ORDINARY};
use crate::native::{
    DOM_CACHE_ROOT, DOM_EVENT_PROTO_ROOT, DOM_HASH_CHANGE_PROTO_ROOT, SYM_TO_STRING_TAG,
    URL_BASE_ROOT, apply_new_target, def_accessor_pair, def_gc, def_gc_key, make_fn,
};

pub(crate) const N_LOCATION_ILLEGAL_CTOR: u32 = 3590;
pub(crate) const N_LOCATION_HREF: u32 = 3591;
pub(crate) const N_LOCATION_HREF_SET: u32 = 3592;
pub(crate) const N_LOCATION_ORIGIN: u32 = 3593;
pub(crate) const N_LOCATION_PROTOCOL: u32 = 3594;
pub(crate) const N_LOCATION_PROTOCOL_SET: u32 = 3595;
pub(crate) const N_LOCATION_HOST: u32 = 3596;
pub(crate) const N_LOCATION_HOST_SET: u32 = 3597;
pub(crate) const N_LOCATION_HOSTNAME: u32 = 3598;
pub(crate) const N_LOCATION_HOSTNAME_SET: u32 = 3599;
pub(crate) const N_LOCATION_PORT: u32 = 3600;
pub(crate) const N_LOCATION_PORT_SET: u32 = 3601;
pub(crate) const N_LOCATION_PATHNAME: u32 = 3602;
pub(crate) const N_LOCATION_PATHNAME_SET: u32 = 3603;
pub(crate) const N_LOCATION_SEARCH: u32 = 3604;
pub(crate) const N_LOCATION_SEARCH_SET: u32 = 3605;
pub(crate) const N_LOCATION_HASH: u32 = 3606;
pub(crate) const N_LOCATION_HASH_SET: u32 = 3607;
pub(crate) const N_LOCATION_ANCESTOR_ORIGINS: u32 = 3608;
pub(crate) const N_LOCATION_ASSIGN: u32 = 3609;
pub(crate) const N_LOCATION_REPLACE: u32 = 3610;
pub(crate) const N_LOCATION_RELOAD: u32 = 3611;
pub(crate) const N_LOCATION_TO_STRING: u32 = 3612;

pub(crate) const N_HISTORY_ILLEGAL_CTOR: u32 = 3614;
pub(crate) const N_HISTORY_LENGTH: u32 = 3615;
pub(crate) const N_HISTORY_SCROLL_RESTORATION: u32 = 3616;
pub(crate) const N_HISTORY_SCROLL_RESTORATION_SET: u32 = 3617;
pub(crate) const N_HISTORY_STATE: u32 = 3618;
pub(crate) const N_HISTORY_GO: u32 = 3619;
pub(crate) const N_HISTORY_BACK: u32 = 3620;
pub(crate) const N_HISTORY_FORWARD: u32 = 3621;
pub(crate) const N_HISTORY_PUSH_STATE: u32 = 3622;
pub(crate) const N_HISTORY_REPLACE_STATE: u32 = 3623;

pub(crate) const N_POP_STATE_EVENT_CTOR: u32 = 3625;
pub(crate) const N_POP_STATE_EVENT_STATE: u32 = 3626;
pub(crate) const N_POP_STATE_EVENT_HAS_UA_TRANSITION: u32 = 3627;

pub(crate) const N_HASH_CHANGE_EVENT_CTOR: u32 = 3629;
pub(crate) const N_HASH_CHANGE_EVENT_OLD_URL: u32 = 3630;
pub(crate) const N_HASH_CHANGE_EVENT_NEW_URL: u32 = 3631;
pub(crate) const N_WINDOW_LOCATION_GET: u32 = 3632;
pub(crate) const N_WINDOW_LOCATION_SET: u32 = 3633;
pub(crate) const N_WINDOW_HISTORY_GET: u32 = 3634;

const BRAND_LOCATION: u32 = 0x4C4F_434E;
const BRAND_HISTORY: u32 = 0x4849_5354;

const KEY_LOCATION_SINGLETON: &str = "\0navLocation";
const KEY_HISTORY_SINGLETON: &str = "\0navHistory";
const KEY_HISTORY_ENTRIES: &str = "\0navEntries";
const KEY_HISTORY_INDEX: &str = "\0navIndex";
const KEY_HISTORY_BASE_SYNC: &str = "\0navBaseSync";
const KEY_HISTORY_SCROLL: &str = "\0navScrollRestoration";
const KEY_ANCESTOR_ORIGINS: &str = "\0navAncestorOrigins";
const KEY_POP_STATE_PROTO: &str = "\0popStateEventProto";

const EVENT_FLAG_BUBBLES: u32 = 1 << 0;
const EVENT_FLAG_CANCELABLE: u32 = 1 << 1;
const EVENT_FLAG_TRUSTED: u32 = 1 << 5;
const EVENT_FLAG_COMPOSED: u32 = 1 << 7;
const EVENT_FLAG_INITIALIZED: u32 = 1 << 10;

/// Whether `id` belongs to `navigation`.
pub(crate) fn owns(id: u32) -> bool {
    (N_LOCATION_ILLEGAL_CTOR..=N_WINDOW_HISTORY_GET).contains(&id)
}

/// Dispatches `navigation` natives.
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
        N_LOCATION_ILLEGAL_CTOR | N_HISTORY_ILLEGAL_CTOR => {
            Err(vm.type_error("Illegal constructor"))
        }
        N_WINDOW_LOCATION_GET => vm.nav_window_or_doc_location(this),
        N_WINDOW_LOCATION_SET => {
            let loc = vm.nav_window_or_doc_location(this)?;
            // Spec: WHATWG HTML §7.3.1 (`[PutForwards=href]` on nullable
            // `Document.location`): assigning when `location` is `null` is a no-op.
            if vm.is_null(loc) {
                return Ok(Val::undef());
            }
            vm.location_navigate(loc, arg(0), false, args.len())
        }
        N_WINDOW_HISTORY_GET => vm.nav_window_history(this),

        N_LOCATION_HREF | N_LOCATION_TO_STRING => vm.location_get_part(this, id),
        N_LOCATION_ORIGIN | N_LOCATION_PROTOCOL | N_LOCATION_HOST | N_LOCATION_HOSTNAME
        | N_LOCATION_PORT | N_LOCATION_PATHNAME | N_LOCATION_SEARCH | N_LOCATION_HASH => {
            vm.location_get_part(this, id)
        }
        N_LOCATION_ANCESTOR_ORIGINS => {
            vm.location_check(this)?;
            let cache = vm.nav_cache()?;
            let existing = vm.get_str(cache, KEY_ANCESTOR_ORIGINS)?;
            if vm.is_undefined(existing) {
                let list = vm.collections_string_list(&[])?;
                vm.set_str(cache, KEY_ANCESTOR_ORIGINS, list, true)?;
                Ok(list)
            } else {
                Ok(existing)
            }
        }
        N_LOCATION_HREF_SET | N_LOCATION_ASSIGN => {
            vm.location_navigate(this, arg(0), false, args.len())
        }
        N_LOCATION_REPLACE => vm.location_navigate(this, arg(0), true, args.len()),
        N_LOCATION_RELOAD => {
            vm.location_check(this)?;
            let current = vm.nav_current_url()?;
            vm.pending_navigation = Some(crate::PendingLocationNavigation {
                url: current.href(),
                replace: true,
                reload: true,
                history_delta: 0,
            });
            Ok(Val::undef())
        }
        N_LOCATION_PROTOCOL_SET
        | N_LOCATION_HOST_SET
        | N_LOCATION_HOSTNAME_SET
        | N_LOCATION_PORT_SET
        | N_LOCATION_PATHNAME_SET
        | N_LOCATION_SEARCH_SET
        | N_LOCATION_HASH_SET => vm.location_set_part(this, id, arg(0)),

        N_HISTORY_LENGTH => vm.history_length(this),
        N_HISTORY_SCROLL_RESTORATION => vm.history_scroll_restoration(this),
        N_HISTORY_SCROLL_RESTORATION_SET => vm.history_set_scroll_restoration(this, arg(0)),
        N_HISTORY_STATE => vm.history_state(this),
        N_HISTORY_BACK => vm.history_step(this, -1),
        N_HISTORY_FORWARD => vm.history_step(this, 1),
        N_HISTORY_GO => {
            let delta = if args.is_empty() || vm.is_undefined(arg(0)) {
                0
            } else {
                crate::value::to_int32(vm.to_number(arg(0))?)
            };
            vm.history_step(this, delta)
        }
        N_HISTORY_PUSH_STATE => vm.history_push_or_replace(this, args, false),
        N_HISTORY_REPLACE_STATE => vm.history_push_or_replace(this, args, true),

        N_POP_STATE_EVENT_CTOR => {
            vm.pop_state_event_construct(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_POP_STATE_EVENT_STATE => vm.nav_event_prop(this, "\0popState", Val::null()),
        N_POP_STATE_EVENT_HAS_UA_TRANSITION => {
            vm.nav_event_prop(this, "\0hasUAVisualTransition", Val::bool(false))
        }
        N_HASH_CHANGE_EVENT_CTOR => {
            vm.hash_change_event_construct(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_HASH_CHANGE_EVENT_OLD_URL => {
            let empty = vm.new_string("")?;
            vm.nav_event_prop(this, "\0oldURL", empty)
        }
        N_HASH_CHANGE_EVENT_NEW_URL => {
            let empty = vm.new_string("")?;
            vm.nav_event_prop(this, "\0newURL", empty)
        }
        _ => Err(host(format!("unknown navigation native {id}"))),
    }
}

fn alloc_proto<'gc>(
    scope: &mut GcScope<'gc>,
    parent: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    name: &str,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let proto = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(parent));
        cell
    })?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.set_extensible(false);
        cell.assign_text(name);
        cell.set_proto(token.field(string_proto));
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        crate::cell::Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok(proto)
}

/// Installs `Location`, `History`, `PopStateEvent`, and `HashChangeEvent`
/// members onto `global`, `document_proto`, and `cache`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    document_proto: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    event_proto: Gc<'gc, JsCell>,
    event_ctor: Gc<'gc, JsCell>,
    hash_change_proto: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    array_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    // 1. Location
    let location_proto = alloc_proto(scope, object_proto, string_proto, "Location")?;
    let location_ctor = make_fn(
        scope,
        "Location",
        0,
        N_LOCATION_ILLEGAL_CTOR,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        location_ctor,
        "prototype",
        location_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        location_proto,
        "constructor",
        location_ctor,
        true,
        false,
        true,
    )?;
    def_gc(scope, global, "Location", location_ctor, true, false, true)?;
    let location_to_string = make_fn(
        scope,
        "toString",
        0,
        N_LOCATION_TO_STRING,
        function_proto,
        false,
    )?;
    // The stringifier mirrors `[LegacyUnforgeable] href`, so the operation is
    // enumerable but not writable for the Web IDL harness.
    def_gc(
        scope,
        location_proto,
        "toString",
        location_to_string,
        false,
        true,
        true,
    )?;

    let loc_singleton = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(location_proto));
        cell.set_primitive_id(BRAND_LOCATION);
        cell
    })?;
    // Web IDL `[LegacyUnforgeable]` members live directly on the `Location`
    // instance (WHATWG HTML §7.2.4).
    for (name, get_id, set_id) in [
        ("href", N_LOCATION_HREF, Some(N_LOCATION_HREF_SET)),
        ("origin", N_LOCATION_ORIGIN, None),
        (
            "protocol",
            N_LOCATION_PROTOCOL,
            Some(N_LOCATION_PROTOCOL_SET),
        ),
        ("host", N_LOCATION_HOST, Some(N_LOCATION_HOST_SET)),
        (
            "hostname",
            N_LOCATION_HOSTNAME,
            Some(N_LOCATION_HOSTNAME_SET),
        ),
        ("port", N_LOCATION_PORT, Some(N_LOCATION_PORT_SET)),
        (
            "pathname",
            N_LOCATION_PATHNAME,
            Some(N_LOCATION_PATHNAME_SET),
        ),
        ("search", N_LOCATION_SEARCH, Some(N_LOCATION_SEARCH_SET)),
        ("hash", N_LOCATION_HASH, Some(N_LOCATION_HASH_SET)),
        ("ancestorOrigins", N_LOCATION_ANCESTOR_ORIGINS, None),
    ] {
        let getter = make_fn(
            scope,
            &format!("get {name}"),
            0,
            get_id,
            function_proto,
            false,
        )?;
        let setter = match set_id {
            Some(sid) => Some(make_fn(
                scope,
                &format!("set {name}"),
                1,
                sid,
                function_proto,
                false,
            )?),
            None => None,
        };
        def_accessor_pair(scope, loc_singleton, name, Some(getter), setter)?;
    }
    for (name, len, id) in [
        ("assign", 1, N_LOCATION_ASSIGN),
        ("replace", 1, N_LOCATION_REPLACE),
        ("reload", 0, N_LOCATION_RELOAD),
        ("toString", 0, N_LOCATION_TO_STRING),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, loc_singleton, name, f, false, true, false)?;
    }

    def_gc(
        scope,
        cache,
        KEY_LOCATION_SINGLETON,
        loc_singleton,
        false,
        false,
        false,
    )?;

    let loc_get = make_fn(
        scope,
        "get location",
        0,
        N_WINDOW_LOCATION_GET,
        function_proto,
        false,
    )?;
    let loc_set = make_fn(
        scope,
        "set location",
        1,
        N_WINDOW_LOCATION_SET,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, global, "location", Some(loc_get), Some(loc_set))?;
    def_accessor_pair(
        scope,
        document_proto,
        "location",
        Some(loc_get),
        Some(loc_set),
    )?;

    // 2. History
    let history_proto = alloc_proto(scope, object_proto, string_proto, "History")?;
    for (name, get_id, set_id) in [
        ("length", N_HISTORY_LENGTH, None),
        (
            "scrollRestoration",
            N_HISTORY_SCROLL_RESTORATION,
            Some(N_HISTORY_SCROLL_RESTORATION_SET),
        ),
        ("state", N_HISTORY_STATE, None),
    ] {
        let getter = make_fn(
            scope,
            &format!("get {name}"),
            0,
            get_id,
            function_proto,
            false,
        )?;
        let setter = match set_id {
            Some(sid) => Some(make_fn(
                scope,
                &format!("set {name}"),
                1,
                sid,
                function_proto,
                false,
            )?),
            None => None,
        };
        def_accessor_pair(scope, history_proto, name, Some(getter), setter)?;
    }
    for (name, len, id) in [
        ("go", 0, N_HISTORY_GO),
        ("back", 0, N_HISTORY_BACK),
        ("forward", 0, N_HISTORY_FORWARD),
        ("pushState", 2, N_HISTORY_PUSH_STATE),
        ("replaceState", 2, N_HISTORY_REPLACE_STATE),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, history_proto, name, f, true, true, true)?;
    }
    let history_ctor = make_fn(
        scope,
        "History",
        0,
        N_HISTORY_ILLEGAL_CTOR,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        history_ctor,
        "prototype",
        history_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        history_proto,
        "constructor",
        history_ctor,
        true,
        false,
        true,
    )?;
    def_gc(scope, global, "History", history_ctor, true, false, true)?;

    let hist_singleton = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(history_proto));
        cell.set_primitive_id(BRAND_HISTORY);
        cell
    })?;
    def_gc(
        scope,
        cache,
        KEY_HISTORY_SINGLETON,
        hist_singleton,
        false,
        false,
        false,
    )?;
    let hist_entries = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.set_proto(token.field(array_proto));
        cell
    })?;
    def_gc(
        scope,
        cache,
        KEY_HISTORY_ENTRIES,
        hist_entries,
        true,
        false,
        false,
    )?;

    let hist_get = make_fn(
        scope,
        "get history",
        0,
        N_WINDOW_HISTORY_GET,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, global, "history", Some(hist_get), None)?;

    // 3. PopStateEvent (WHATWG HTML §7.2.5.1)
    let pop_proto = alloc_proto(scope, event_proto, string_proto, "PopStateEvent")?;
    let state_get = make_fn(
        scope,
        "get state",
        0,
        N_POP_STATE_EVENT_STATE,
        function_proto,
        false,
    )?;
    let ua_get = make_fn(
        scope,
        "get hasUAVisualTransition",
        0,
        N_POP_STATE_EVENT_HAS_UA_TRANSITION,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, pop_proto, "state", Some(state_get), None)?;
    def_accessor_pair(
        scope,
        pop_proto,
        "hasUAVisualTransition",
        Some(ua_get),
        None,
    )?;
    let pop_ctor = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_FUNCTION);
        cell.set_constructable(true);
        cell.set_native_id(N_POP_STATE_EVENT_CTOR);
        cell.set_length(1.0);
        cell.assign_name("PopStateEvent");
        cell.set_proto(token.field(event_ctor));
        cell
    })?;
    crate::native::def_num(
        scope,
        pop_ctor,
        "length",
        crate::value::float_bits(1.0),
        false,
        false,
        true,
    )?;
    def_gc(scope, pop_ctor, "prototype", pop_proto, false, false, false)?;
    def_gc(scope, pop_proto, "constructor", pop_ctor, true, false, true)?;
    def_gc(scope, global, "PopStateEvent", pop_ctor, true, false, true)?;
    def_gc(
        scope,
        cache,
        KEY_POP_STATE_PROTO,
        pop_proto,
        false,
        false,
        false,
    )?;

    // 4. Upgrade HashChangeEvent with `oldURL` / `newURL` (WHATWG HTML §7.2.5.3)
    let old_get = make_fn(
        scope,
        "get oldURL",
        0,
        N_HASH_CHANGE_EVENT_OLD_URL,
        function_proto,
        false,
    )?;
    let new_get = make_fn(
        scope,
        "get newURL",
        0,
        N_HASH_CHANGE_EVENT_NEW_URL,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, hash_change_proto, "oldURL", Some(old_get), None)?;
    def_accessor_pair(scope, hash_change_proto, "newURL", Some(new_get), None)?;
    let hash_ctor = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_FUNCTION);
        cell.set_constructable(true);
        cell.set_native_id(N_HASH_CHANGE_EVENT_CTOR);
        cell.set_length(1.0);
        cell.assign_name("HashChangeEvent");
        cell.set_proto(token.field(event_ctor));
        cell
    })?;
    crate::native::def_num(
        scope,
        hash_ctor,
        "length",
        crate::value::float_bits(1.0),
        false,
        false,
        true,
    )?;
    def_gc(
        scope,
        hash_ctor,
        "prototype",
        hash_change_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        hash_change_proto,
        "constructor",
        hash_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        global,
        "HashChangeEvent",
        hash_ctor,
        true,
        false,
        true,
    )?;

    Ok(())
}

impl<'gc> Interp<'gc> {
    fn nav_cache(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(root))
    }

    fn nav_url_base_raw(&mut self) -> Result<String, Fail<'gc>> {
        let cell = self
            .scope
            .handle_from_named_root::<JsCell>(URL_BASE_ROOT)
            .map_err(fail_gc)?;
        Ok(self.scope.get(cell).map_err(fail_gc)?.text().to_owned())
    }

    fn nav_set_url_base_raw(&mut self, href: &str) -> Result<(), Fail<'gc>> {
        let cell = self
            .scope
            .handle_from_named_root::<JsCell>(URL_BASE_ROOT)
            .map_err(fail_gc)?;
        self.scope
            .mutate_cell(cell, |c, _| c.assign_text(href))
            .map_err(fail_gc)
    }

    /// Current same-document history position and length.
    pub(crate) fn history_position_inner(&mut self) -> Result<(usize, usize), Fail<'gc>> {
        let (_, index, length) = self.nav_ensure_history()?;
        Ok((index, length))
    }

    /// Ensures the session history array is initialized and stays synchronized
    /// when `Realm::set_url_base` changes the base URL externally.
    fn nav_ensure_history(&mut self) -> Result<(Val<'gc>, usize, usize), Fail<'gc>> {
        let cache = self.nav_cache()?;
        let entries = self.get_str(cache, KEY_HISTORY_ENTRIES)?;
        let len = self.length_of_array_like(entries)? as usize;
        let raw_base = self.nav_url_base_raw()?;
        let effective_base = if raw_base.is_empty() {
            "about:blank".to_owned()
        } else {
            raw_base.clone()
        };

        let synced = self.get_str(cache, KEY_HISTORY_BASE_SYNC)?;
        let last_synced = self.primitive_string(synced)?.unwrap_or_default();

        if len == 0 || (!raw_base.is_empty() && raw_base != last_synced) {
            let fresh = self.new_array()?;
            let entry = self.new_object()?;
            let url_val = self.new_string(&effective_base)?;
            let sync_val = self.new_string(&effective_base)?;
            self.set_str(entry, "url", url_val, true)?;
            self.set_str(entry, "state", Val::null(), true)?;
            self.set_str(fresh, "0", entry, true)?;
            self.set_str(cache, KEY_HISTORY_ENTRIES, fresh, true)?;
            self.set_str(cache, KEY_HISTORY_INDEX, Val::number(0.0), true)?;
            self.set_str(cache, KEY_HISTORY_BASE_SYNC, sync_val, true)?;
            let value = self.get_str(cache, KEY_HISTORY_SCROLL)?;
            if self.is_undefined(value) {
                let auto_s = self.new_string("auto")?;
                self.set_str(cache, KEY_HISTORY_SCROLL, auto_s, true)?;
            }
            return Ok((fresh, 0, 1));
        }
        let idx =
            (self.number_property(cache, KEY_HISTORY_INDEX)? as usize).min(len.saturating_sub(1));
        Ok((entries, idx, len))
    }

    pub(crate) fn nav_current_url(&mut self) -> Result<ParsedUrl, Fail<'gc>> {
        let (entries, idx, _) = self.nav_ensure_history()?;
        let entry = self.get_str(entries, &idx.to_string())?;
        let url_str = self.string_property(entry, "url")?;
        ParsedUrl::parse(&url_str)
            .or_else(|_| ParsedUrl::parse("about:blank"))
            .map_err(|_| host("failed to parse session history URL"))
    }

    fn nav_store_synced_url(&mut self, href: &str) -> Result<(), Fail<'gc>> {
        let cache = self.nav_cache()?;
        let s = self.new_string(href)?;
        self.set_str(cache, KEY_HISTORY_BASE_SYNC, s, true)?;
        self.nav_set_url_base_raw(href)
    }

    fn nav_window_or_doc_location(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let win = self.window_object()?;
        if !self.is_nullish(this) && !self.same_value(this, win)? {
            let doc_handle = self.dom_document_handle(this)?;
            let primary = self.dom_host_call(|h| Ok(h.handle_of_document()))?;
            if doc_handle != primary {
                return Ok(Val::null());
            }
        }
        let cache = self.nav_cache()?;
        self.get_str(cache, KEY_LOCATION_SINGLETON)
    }

    fn nav_window_history(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let win = self.window_object()?;
        if !self.is_nullish(this) && !self.same_value(this, win)? {
            return Err(self.type_error("Illegal invocation"));
        }
        let cache = self.nav_cache()?;
        self.get_str(cache, KEY_HISTORY_SINGLETON)
    }

    fn location_check(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id() != BRAND_LOCATION {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(())
    }

    fn history_check(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id() != BRAND_HISTORY {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(())
    }

    fn location_get_part(&mut self, this: Val<'gc>, id: u32) -> Result<Val<'gc>, Fail<'gc>> {
        self.location_check(this)?;
        let url = self.nav_current_url()?;
        let text = match id {
            N_LOCATION_HREF | N_LOCATION_TO_STRING => url.href(),
            N_LOCATION_ORIGIN => url.origin().serialize(),
            N_LOCATION_PROTOCOL => url.protocol(),
            N_LOCATION_HOST => url.host(),
            N_LOCATION_HOSTNAME => url.hostname(),
            N_LOCATION_PORT => url.port_str(),
            N_LOCATION_PATHNAME => url.pathname(),
            N_LOCATION_SEARCH => url.search(),
            N_LOCATION_HASH => url.hash(),
            _ => String::new(),
        };
        self.new_string(&text)
    }

    fn location_set_part(
        &mut self,
        this: Val<'gc>,
        id: u32,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.location_check(this)?;
        let text = self.to_string(value)?;
        let mut url = self.nav_current_url()?;
        match id {
            N_LOCATION_PROTOCOL_SET => url.set_protocol(&text),
            N_LOCATION_HOST_SET => url.set_host(&text),
            N_LOCATION_HOSTNAME_SET => url.set_hostname(&text),
            N_LOCATION_PORT_SET => url.set_port(&text),
            N_LOCATION_PATHNAME_SET => url.set_pathname(&text),
            N_LOCATION_SEARCH_SET => url.set_search(&text),
            N_LOCATION_HASH_SET => url.set_hash(&text),
            _ => {}
        }
        let next_href = url.href();
        self.nav_apply_url_navigation(&next_href, false)
    }

    fn location_navigate(
        &mut self,
        this: Val<'gc>,
        url_arg: Val<'gc>,
        replace: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.location_check(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let raw = self.to_string(url_arg)?;
        let current = self.nav_current_url()?;
        let Ok(resolved) = ParsedUrl::parse_with_base(&raw, Some(&current)) else {
            return Err(self.dom_exception("SyntaxError", &format!("Invalid URL: {raw}")));
        };
        self.nav_apply_url_navigation(&resolved.href(), replace)
    }

    pub(crate) fn nav_apply_url_navigation(
        &mut self,
        new_href: &str,
        replace: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let old_url = self.nav_current_url()?;
        let old_href = old_url.href();
        let new_url = ParsedUrl::parse(new_href)
            .map_err(|_| self.dom_exception("SyntaxError", "Invalid URL"))?;

        if !can_rewrite_url(&old_url, &new_url) {
            if !self.allow_cross_origin_navigation {
                return Err(
                    self.dom_exception("SecurityError", "Navigation requires a new document")
                );
            }
            // Spec: WHATWG HTML §7.2.4 (`Location` navigate) — in a real
            // browsing context, cross-origin `location.href = ...` / `assign` /
            // `replace` schedules a top-level document navigation without
            // throwing `SecurityError` or mutating the current document's URL.
            self.pending_navigation = Some(crate::PendingLocationNavigation {
                url: new_href.to_owned(),
                replace,
                reload: false,
                history_delta: 0,
            });
            return Ok(Val::undef());
        }

        let (entries, idx, _) = self.nav_ensure_history()?;
        let next_idx = if replace { idx } else { idx + 1 };
        let entry = self.new_object()?;
        let url_val = self.new_string(new_href)?;
        self.set_str(entry, "url", url_val, true)?;
        self.set_str(entry, "state", Val::null(), true)?;
        self.set_str(entries, &next_idx.to_string(), entry, true)?;
        self.set_length(entries, (next_idx + 1) as f64)?;

        let cache = self.nav_cache()?;
        self.set_str(cache, KEY_HISTORY_INDEX, Val::number(next_idx as f64), true)?;
        self.nav_store_synced_url(new_href)?;

        let same_doc_except_hash =
            old_url.serialize(true) == new_url.serialize(true) && old_url.hash() != new_url.hash();
        if same_doc_except_hash {
            self.dispatch_popstate_event(Val::null())?;
            self.dispatch_hashchange_event(&old_href, new_href)?;
        } else {
            // Spec: WHATWG HTML §7.2.4 — non-fragment `Location` navigation
            // (`location.href = ...`, `location.assign`, `location.replace`)
            // requests a document navigation from the embedder.
            self.pending_navigation = Some(crate::PendingLocationNavigation {
                url: new_href.to_owned(),
                replace,
                reload: false,
                history_delta: 0,
            });
        }
        Ok(Val::undef())
    }

    fn history_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.history_check(this)?;
        let (_, _, len) = self.nav_ensure_history()?;
        Ok(Val::number(len as f64))
    }

    fn history_scroll_restoration(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.history_check(this)?;
        let _ = self.nav_ensure_history()?;
        let cache = self.nav_cache()?;
        self.get_str(cache, KEY_HISTORY_SCROLL)
    }

    fn history_set_scroll_restoration(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.history_check(this)?;
        let _ = self.nav_ensure_history()?;
        let text = self.to_string(value)?;
        if matches!(text.as_str(), "auto" | "manual") {
            let cache = self.nav_cache()?;
            let s = self.new_string(&text)?;
            self.set_str(cache, KEY_HISTORY_SCROLL, s, true)?;
        }
        Ok(Val::undef())
    }

    fn history_state(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.history_check(this)?;
        let (entries, idx, _) = self.nav_ensure_history()?;
        let entry = self.get_str(entries, &idx.to_string())?;
        self.get_str(entry, "state")
    }

    fn history_push_or_replace(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        replace: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.history_check(this)?;
        if args.len() < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {} present",
                args.len()
            )));
        }
        let data = args[0];
        let _unused = self.to_string(args[1])?;
        let url_arg = args.get(2).copied();

        // WHATWG HTML §7.2.2.2 step 2: StructuredSerializeForStorage(data)
        let cloned_state = self.structured_clone(data, Val::undef())?;

        let current_url = self.nav_current_url()?;
        let target_href = match url_arg {
            Some(v) if !self.is_nullish(v) => {
                let raw = self.to_string(v)?;
                if raw.is_empty() {
                    current_url.href()
                } else {
                    let Ok(parsed) = ParsedUrl::parse_with_base(&raw, Some(&current_url)) else {
                        return Err(self.dom_exception(
                            "SecurityError",
                            &format!("Failed to parse history URL '{raw}'"),
                        ));
                    };
                    // WHATWG HTML §7.2.2.2 step 5: same-origin check (plus path/origin rules).
                    if !can_rewrite_url(&current_url, &parsed) {
                        return Err(self.dom_exception(
                            "SecurityError",
                            "History state URL cannot cross origins",
                        ));
                    }
                    parsed.href()
                }
            }
            _ => current_url.href(),
        };

        let (entries, idx, _) = self.nav_ensure_history()?;
        let next_idx = if replace { idx } else { idx + 1 };
        let entry = self.new_object()?;
        let url_val = self.new_string(&target_href)?;
        self.set_str(entry, "url", url_val, true)?;
        self.set_str(entry, "state", cloned_state, true)?;
        self.set_str(entries, &next_idx.to_string(), entry, true)?;
        if !replace {
            self.set_length(entries, (next_idx + 1) as f64)?;
        }
        let cache = self.nav_cache()?;
        self.set_str(cache, KEY_HISTORY_INDEX, Val::number(next_idx as f64), true)?;
        self.nav_store_synced_url(&target_href)?;
        Ok(Val::undef())
    }

    fn history_step(&mut self, this: Val<'gc>, delta: i32) -> Result<Val<'gc>, Fail<'gc>> {
        self.history_check(this)?;
        if delta == 0 {
            return Ok(Val::undef());
        }
        let (entries, idx, len) = self.nav_ensure_history()?;
        let target = (idx as i64) + i64::from(delta);
        if target < 0 || target >= (len as i64) {
            // Spec: WHATWG HTML §7.2.2.1 (traverse the history by a delta):
            // a traversal past this document's same-document entries asks the
            // browsing context to move through its document history.
            if (target < 0 && idx == 0) || (target >= len as i64 && idx + 1 == len) {
                let current = self.nav_current_url()?.href();
                self.pending_navigation = Some(crate::PendingLocationNavigation {
                    url: current,
                    replace: false,
                    reload: false,
                    history_delta: delta,
                });
            }
            return Ok(Val::undef());
        }
        let target_idx = target as usize;
        if target_idx == idx {
            return Ok(Val::undef());
        }

        let old_entry = self.get_str(entries, &idx.to_string())?;
        let old_href = self.string_property(old_entry, "url")?;
        let new_entry = self.get_str(entries, &target_idx.to_string())?;
        let new_href = self.string_property(new_entry, "url")?;
        let stored_state = self.get_str(new_entry, "state")?;
        let state_copy = self.structured_clone(stored_state, Val::undef())?;

        let cache = self.nav_cache()?;
        self.set_str(
            cache,
            KEY_HISTORY_INDEX,
            Val::number(target_idx as f64),
            true,
        )?;
        self.nav_store_synced_url(&new_href)?;

        self.dispatch_popstate_event(state_copy)?;
        if let (Ok(u1), Ok(u2)) = (ParsedUrl::parse(&old_href), ParsedUrl::parse(&new_href))
            && u1.hash() != u2.hash()
        {
            self.dispatch_hashchange_event(&old_href, &new_href)?;
        }
        self.drain_microtasks()?;
        Ok(Val::undef())
    }

    // --- PopStateEvent & HashChangeEvent ---

    fn read_event_init_flags(&mut self, init: Val<'gc>, has_init: bool) -> Result<u32, Fail<'gc>> {
        let mut flags = EVENT_FLAG_INITIALIZED;
        if has_init && !self.is_nullish(init) {
            if !self.is_object(init)? {
                return Err(self.type_error("EventInit dictionary must be an object"));
            }
            let value = self.get_str(init, "bubbles")?;
            if self.to_boolean(value)? {
                flags |= EVENT_FLAG_BUBBLES;
            }
            let value = self.get_str(init, "cancelable")?;
            if self.to_boolean(value)? {
                flags |= EVENT_FLAG_CANCELABLE;
            }
            let value = self.get_str(init, "composed")?;
            if self.to_boolean(value)? {
                flags |= EVENT_FLAG_COMPOSED;
            }
        }
        Ok(flags)
    }

    fn alloc_nav_event(
        &mut self,
        proto: Gc<'gc, JsCell>,
        type_name: &str,
        flags: u32,
    ) -> Result<(Gc<'gc, JsCell>, Val<'gc>), Fail<'gc>> {
        let time_stamp = (self.performance.now_ms() * 200.0).floor() / 200.0;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_DOM_EVENT);
            c.set_proto(token.field(proto));
            c.set_primitive_id(flags);
            c.assign_text(type_name);
            c.set_number(time_stamp);
            c
        })?;
        let val = Val::from_cell(cell);
        // Attach `[LegacyUnforgeable] isTrusted` getter from DOM cache.
        let cache = self.nav_cache()?;
        let getter = self.get_str(cache, "event.isTrusted.getter")?;
        if let Some(getter_cell) = getter.cell {
            crate::native::def_unforgeable_accessor_pair(
                &mut self.scope,
                cell,
                "isTrusted",
                Some(getter_cell),
                None,
            )
            .map_err(fail_gc)?;
        }
        Ok((cell, val))
    }

    fn pop_state_event_construct(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor PopStateEvent requires 'new'"));
        }
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let flags = self.read_event_init_flags(init, arg_count >= 2)?;
        let mut state_val = Val::null();
        let mut ua_trans = false;
        if arg_count >= 2 && !self.is_nullish(init) {
            let sv = self.get_str(init, "state")?;
            if !self.is_undefined(sv) {
                state_val = sv;
            }
            let uv = self.get_str(init, "hasUAVisualTransition")?;
            if !self.is_undefined(uv) {
                ua_trans = self.to_boolean(uv)?;
            }
        }
        let cache = self.nav_cache()?;
        let proto = self
            .get_str(cache, KEY_POP_STATE_PROTO)?
            .cell
            .ok_or_else(|| {
                self.scope
                    .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
                    .map_err(fail_gc)
            })
            .or_else(|e| e)?;
        let (cell, val) = self.alloc_nav_event(proto, &type_name, flags)?;
        self.def_val(
            cell,
            &PKey::Str("\0popState".into()),
            state_val,
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0hasUAVisualTransition".into()),
            Val::bool(ua_trans),
            true,
            false,
            true,
        )?;
        apply_new_target(self, val, new_target)
    }

    fn hash_change_event_construct(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor HashChangeEvent requires 'new'"));
        }
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let flags = self.read_event_init_flags(init, arg_count >= 2)?;
        let mut old_url = String::new();
        let mut new_url = String::new();
        if arg_count >= 2 && !self.is_nullish(init) {
            let ov = self.get_str(init, "oldURL")?;
            if !self.is_undefined(ov) {
                old_url = self.to_string(ov)?;
            }
            let nv = self.get_str(init, "newURL")?;
            if !self.is_undefined(nv) {
                new_url = self.to_string(nv)?;
            }
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_HASH_CHANGE_PROTO_ROOT)
            .map_err(fail_gc)?;
        let (cell, val) = self.alloc_nav_event(proto, &type_name, flags)?;
        let old_v = self.new_string(&old_url)?;
        let new_v = self.new_string(&new_url)?;
        self.def_val(
            cell,
            &PKey::Str("\0oldURL".into()),
            old_v,
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0newURL".into()),
            new_v,
            true,
            false,
            true,
        )?;
        apply_new_target(self, val, new_target)
    }

    fn nav_event_prop(
        &mut self,
        this: Val<'gc>,
        key: &str,
        default: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_EVENT {
            return Err(self.type_error("Illegal invocation"));
        }
        let v = self.get_str(Val::from_cell(cell), key)?;
        if self.is_undefined(v) {
            Ok(default)
        } else {
            Ok(v)
        }
    }

    fn dispatch_popstate_event(&mut self, state: Val<'gc>) -> Result<(), Fail<'gc>> {
        let cache = self.nav_cache()?;
        let Some(proto) = self.get_str(cache, KEY_POP_STATE_PROTO)?.cell else {
            return Ok(());
        };
        let (cell, event) = self.alloc_nav_event(
            proto,
            "popstate",
            EVENT_FLAG_INITIALIZED | EVENT_FLAG_TRUSTED,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0popState".into()),
            state,
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0hasUAVisualTransition".into()),
            Val::bool(false),
            true,
            false,
            true,
        )?;
        self.dom_dispatch_path_host_trusted(event, &[WINDOW_TARGET_KEY.to_owned()])?;
        Ok(())
    }

    fn dispatch_hashchange_event(&mut self, old_url: &str, new_url: &str) -> Result<(), Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_HASH_CHANGE_PROTO_ROOT)
            .map_err(fail_gc)?;
        let (cell, event) = self.alloc_nav_event(
            proto,
            "hashchange",
            EVENT_FLAG_INITIALIZED | EVENT_FLAG_TRUSTED,
        )?;
        let old_v = self.new_string(old_url)?;
        let new_v = self.new_string(new_url)?;
        self.def_val(
            cell,
            &PKey::Str("\0oldURL".into()),
            old_v,
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0newURL".into()),
            new_v,
            true,
            false,
            true,
        )?;
        self.dom_dispatch_path_host_trusted(event, &[WINDOW_TARGET_KEY.to_owned()])?;
        Ok(())
    }
}

/// Spec: WHATWG HTML §7.2.2.2 Can have its URL rewritten.
fn can_rewrite_url(current: &ParsedUrl, target: &ParsedUrl) -> bool {
    if matches!(current.scheme(), "http" | "https") {
        current.scheme() == target.scheme()
            && current.origin() == target.origin()
            && current.username() == target.username()
            && current.password() == target.password()
    } else {
        current.serialize(true) == target.serialize(true)
    }
}
