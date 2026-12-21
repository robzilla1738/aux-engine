//! HTML §9.3 `MessageChannel` and `MessagePort` channel messaging.
//!
//! Spec: WHATWG HTML §9.3 (`MessageChannel`, `MessagePort`). Messages posted to an
//! open partner port run asynchronously as tasks in the realm's task queue (backed
//! by the 0-ms deterministic timer queue so `EventLoop::pump` interleaves them in
//! FIFO order and drains microtasks after each delivery).

use ae_gc::Gc;

use super::dom_event::{FLAG_INITIALIZED, FLAG_TRUSTED};
use super::exec_run::fail_gc;
use super::{Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_DOM_EVENT, KIND_DOM_EVENT_TARGET, KIND_ORDINARY};
use crate::native::{DOM_MESSAGE_EVENT_PROTO_ROOT, apply_new_target};

/// Free block between the XSLT natives (end 5076) and the HTML table natives
/// (start 5200). Earlier channel-messaging IDs sat at 4080..4087 and could not
/// grow without colliding with `Document.cookie` (4088/4089).
pub(crate) const N_MSG_BASE: u32 = 5100;
/// `new MessageChannel()` constructor (HTML §9.3.2).
pub(crate) const N_MSG_CHANNEL_CTOR: u32 = N_MSG_BASE;
/// `MessagePort` constructor (Illegal constructor, HTML §9.3.3).
pub(crate) const N_MSG_PORT_CTOR: u32 = N_MSG_BASE + 1;
/// `MessagePort.prototype.postMessage(message)` (HTML §9.3.3).
pub(crate) const N_MSG_PORT_POST_MESSAGE: u32 = N_MSG_BASE + 2;
/// `MessagePort.prototype.start()` (HTML §9.3.3).
pub(crate) const N_MSG_PORT_START: u32 = N_MSG_BASE + 3;
/// `MessagePort.prototype.close()` (HTML §9.3.3).
pub(crate) const N_MSG_PORT_CLOSE: u32 = N_MSG_BASE + 4;
/// `get MessagePort.prototype.onmessage` (HTML §9.3.3).
pub(crate) const N_MSG_PORT_ONMESSAGE_GET: u32 = N_MSG_BASE + 5;
/// `set MessagePort.prototype.onmessage` (HTML §9.3.3 — implicitly enables port queue).
pub(crate) const N_MSG_PORT_ONMESSAGE_SET: u32 = N_MSG_BASE + 6;
/// Internal task callback delivering one queued message to a `MessagePort`.
pub(crate) const N_MSG_PORT_DELIVER: u32 = N_MSG_BASE + 7;
/// `MessageChannel.prototype.port1` (HTML §9.3.2).
pub(crate) const N_MSG_CHANNEL_PORT1: u32 = N_MSG_BASE + 8;
/// `MessageChannel.prototype.port2` (HTML §9.3.2).
pub(crate) const N_MSG_CHANNEL_PORT2: u32 = N_MSG_BASE + 9;
const N_MSG_END: u32 = N_MSG_BASE + 10;
const _: () = assert!(
    N_MSG_BASE > crate::exec::xslt::N_DOM_XSLT_PROCESSOR_RESET
        && N_MSG_END <= crate::exec::tables::N_TABLE_CAPTION
);

/// Whether `id` belongs to channel messaging.
pub(crate) fn owns(id: u32) -> bool {
    (N_MSG_BASE..N_MSG_END).contains(&id)
}

/// Dispatches a `MessageChannel` / `MessagePort` native call.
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
        N_MSG_CHANNEL_CTOR => vm.msg_channel_constructor(new_target, construct),
        N_MSG_PORT_CTOR => Err(vm.type_error("Illegal constructor")),
        N_MSG_PORT_POST_MESSAGE => vm.msg_port_post_message(this, arg(0)),
        N_MSG_PORT_START => vm.msg_port_start(this),
        N_MSG_PORT_CLOSE => vm.msg_port_close(this),
        N_MSG_PORT_ONMESSAGE_GET => vm.msg_port_onmessage_get(this),
        N_MSG_PORT_ONMESSAGE_SET => vm.msg_port_onmessage_set(this, arg(0)),
        N_MSG_PORT_DELIVER => vm.msg_port_deliver(arg(0), arg(1)),
        N_MSG_CHANNEL_PORT1 => vm.msg_channel_port(this, false),
        N_MSG_CHANNEL_PORT2 => vm.msg_channel_port(this, true),
        _ => Err(host("unknown MessageChannel/MessagePort native id")),
    }
}

impl<'gc> Interp<'gc> {
    fn msg_channel_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor MessageChannel requires 'new'"));
        }
        let cache = self.dom_cache_value()?;
        let channel_proto = self
            .get_str(cache, "messageChannel.proto")?
            .cell
            .ok_or_else(|| host("MessageChannel lost its prototype"))?;
        let port_proto = self
            .get_str(cache, "messagePort.proto")?
            .cell
            .ok_or_else(|| host("MessagePort lost its prototype"))?;

        let port1 = self.alloc_message_port(port_proto)?;
        let port2 = self.alloc_message_port(port_proto)?;
        self.init_port_state(port1, port2)?;
        self.init_port_state(port2, port1)?;

        let channel_cell = self.alloc_with(|token| {
            let mut obj = JsCell::blank(KIND_ORDINARY);
            obj.proto = token.field(channel_proto);
            obj
        })?;
        let channel = apply_new_target(self, Val::from_cell(channel_cell), new_target)?;
        if let Some(cell) = channel.cell {
            self.def_val(
                cell,
                &super::PKey::Str("\0channel.brand".to_owned()),
                Val::bool(true),
                false,
                false,
                false,
            )?;
            self.def_val(
                cell,
                &super::PKey::Str("\0channel.port1".to_owned()),
                port1,
                false,
                false,
                false,
            )?;
            self.def_val(
                cell,
                &super::PKey::Str("\0channel.port2".to_owned()),
                port2,
                false,
                false,
                false,
            )?;
        }
        Ok(channel)
    }

    fn msg_channel_port(&mut self, this: Val<'gc>, second: bool) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_ORDINARY {
            return Err(self.type_error("Illegal invocation"));
        }
        let brand = self.get_str(this, "\0channel.brand")?;
        if self.is_undefined(brand) || !self.to_boolean(brand)? {
            return Err(self.type_error("Illegal invocation"));
        }
        self.get_str(
            this,
            if second {
                "\0channel.port2"
            } else {
                "\0channel.port1"
            },
        )
    }

    fn alloc_message_port(&mut self, port_proto: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.dom_event_target_allocate_key()?;
        let cell = self.alloc_with(|token| {
            let mut obj = JsCell::blank(KIND_DOM_EVENT_TARGET);
            obj.proto = token.field(port_proto);
            "MessagePort".clone_into(&mut obj.name);
            obj.text.clone_from(&key);
            obj
        })?;
        let val = Val::from_cell(cell);
        let cache = self.dom_cache_value()?;
        self.set_str(cache, &key, val, true)?;
        Ok(val)
    }

    fn init_port_state(&mut self, port: Val<'gc>, peer: Val<'gc>) -> Result<(), Fail<'gc>> {
        let key = self.require_message_port_key(port)?;
        let state = self.new_object()?;
        let queue = self.new_array()?;
        self.set_str(state, "peer", peer, true)?;
        self.set_str(state, "started", Val::bool(false), true)?;
        self.set_str(state, "closed", Val::bool(false), true)?;
        self.set_str(state, "queue", queue, true)?;
        self.set_str(state, "onmessage", Val::null(), true)?;
        let cache = self.dom_cache_value()?;
        self.set_str(cache, &format!("mp.{key}"), state, true)?;
        Ok(())
    }

    fn require_message_port_key(&mut self, this: Val<'gc>) -> Result<String, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_EVENT_TARGET {
            return Err(self.type_error("Illegal invocation"));
        }
        let obj = self.scope.get(cell).map_err(fail_gc)?;
        if obj.name != "MessagePort" {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(obj.text.clone())
    }

    fn port_state(&mut self, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let state = self.get_str(cache, &format!("mp.{key}"))?;
        if self.is_undefined(state) {
            return Err(host("missing MessagePort state"));
        }
        Ok(state)
    }

    fn msg_port_post_message(
        &mut self,
        this: Val<'gc>,
        data: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_message_port_key(this)?;
        let state = self.port_state(&key)?;
        let closed = self.get_str(state, "closed")?;
        if self.to_boolean(closed)? {
            return Ok(Val::undef());
        }
        let peer = self.get_str(state, "peer")?;
        let peer_key = self.require_message_port_key(peer)?;
        let peer_state = self.port_state(&peer_key)?;
        let peer_closed = self.get_str(peer_state, "closed")?;
        if self.to_boolean(peer_closed)? {
            return Ok(Val::undef());
        }
        let peer_started = self.get_str(peer_state, "started")?;
        if self.to_boolean(peer_started)? {
            self.schedule_port_delivery(peer, data)?;
        } else {
            let queue = self.get_str(peer_state, "queue")?;
            let len_val = self.get_str(queue, "length")?;
            let len = self.to_index(len_val)?;
            self.set_str(queue, &len.to_string(), data, true)?;
        }
        Ok(Val::undef())
    }

    fn schedule_port_delivery(&mut self, port: Val<'gc>, data: Val<'gc>) -> Result<(), Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let deliver_fn = self.get_str(cache, "messagePort.deliver")?;
        if !self.is_callable(deliver_fn)? {
            return Err(host("missing MessagePort delivery callback"));
        }
        self.queue_event_loop_task(deliver_fn, &[port, data])?;
        Ok(())
    }

    fn msg_port_start(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_message_port_key(this)?;
        self.enable_port_queue(this, &key)?;
        Ok(Val::undef())
    }

    fn enable_port_queue(&mut self, port: Val<'gc>, key: &str) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let port_root = vm.root_native(port);
            let state = vm.port_state(key)?;
            let state_root = vm.root_native(state);
            let started = vm.get_str(state_root.get(vm), "started")?;
            if vm.to_boolean(started)? {
                return Ok(());
            }
            vm.set_str(state_root.get(vm), "started", Val::bool(true), true)?;
            let closed = vm.get_str(state_root.get(vm), "closed")?;
            if vm.to_boolean(closed)? {
                return Ok(());
            }
            let queue_val = vm.get_str(state_root.get(vm), "queue")?;
            let queue = vm.root_native(queue_val);
            let len_val = vm.get_str(queue.get(vm), "length")?;
            let len = usize::try_from(vm.to_index(len_val)?).unwrap_or(0);
            for index in 0..len {
                let msg = vm.get_str(queue.get(vm), &index.to_string())?;
                vm.schedule_port_delivery(port_root.get(vm), msg)?;
            }
            let fresh = vm.new_array()?;
            vm.set_str(state_root.get(vm), "queue", fresh, true)?;
            Ok(())
        })
    }

    fn msg_port_close(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_message_port_key(this)?;
        let state = self.port_state(&key)?;
        self.set_str(state, "closed", Val::bool(true), true)?;
        Ok(Val::undef())
    }

    fn msg_port_onmessage_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_message_port_key(this)?;
        Ok(self
            .dom_find_active_idl_handler(&key, "message")?
            .map_or_else(Val::null, |record| {
                self.get_str(record, "2").unwrap_or_else(|_| Val::null())
            }))
    }

    fn msg_port_onmessage_set(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_message_port_key(this)?;
        if self.is_callable(value)? {
            self.dom_activate_or_update_idl_handler(&key, "message", value)?;
            // HTML §9.3.3: setting `onmessage` implicitly enables the port message queue.
            self.enable_port_queue(this, &key)?;
        } else {
            self.dom_deactivate_idl_handler(&key, "message")?;
        }
        Ok(Val::undef())
    }

    fn msg_port_deliver(&mut self, port: Val<'gc>, data: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Ok(key) = self.require_message_port_key(port) else {
            return Ok(Val::undef());
        };
        self.with_native_roots(|vm| {
            let data_root = vm.root_native(data);
            let state = vm.port_state(&key)?;
            let closed = vm.get_str(state, "closed")?;
            if vm.to_boolean(closed)? {
                return Ok(Val::undef());
            }
            let event_proto = vm
                .scope
                .handle_from_named_root::<JsCell>(DOM_MESSAGE_EVENT_PROTO_ROOT)
                .map_err(fail_gc)?;
            let time_stamp = vm.dom_event_next_time_stamp()?;
            let event_cell = vm.alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_DOM_EVENT);
                cell.proto = token.field(event_proto);
                cell.primitive_id = FLAG_INITIALIZED | FLAG_TRUSTED;
                cell.number = time_stamp;
                "message".clone_into(&mut cell.text);
                cell
            })?;
            let event = vm.root_native(Val::from_cell(event_cell));
            vm.dom_event_attach_own_is_trusted(event.get(vm))?;
            // `MessageEvent.data` is a prototype getter over the event's
            // hidden detail slot (WHATWG HTML §7.3.2).
            vm.dom_event_set_detail(event_cell, data_root.get(vm))?;
            let empty_str = vm.new_string("")?;
            vm.dom_ui_store(event_cell, "\0origin", empty_str)?;
            let empty_id = vm.new_string("")?;
            vm.dom_ui_store(event_cell, "\0lastEventId", empty_id)?;
            vm.dom_ui_store(event_cell, "\0source", Val::null())?;
            let ports = vm.new_array()?;
            vm.dom_ui_store(event_cell, "\0ports", ports)?;

            vm.dom_dispatch_path_host_trusted(event.get(vm), &[key])?;
            Ok(Val::undef())
        })
    }
}
