//! Streaming HTML insertion: `Element`/`ShadowRoot`/`CharacterData`
//! `stream*HTML` methods returning a real `WritableStream` whose sink buffers
//! chunks and applies the insertion on close.
//!
//! Spec: WHATWG HTML §13.2.6.4–§13.2.6.8 (`streamHTML`, `streamAppendHTML`,
//! `streamPrependHTML`, `streamBeforeHTML`, `streamAfterHTML`,
//! `streamReplaceWithHTML`, and their `Unsafe` variants).

use ae_gc::{Gc, GcError, GcScope};

use super::{Fail, Interp, PKey, Val, host};
use crate::native::{Method, install_enumerable};

pub(crate) const N_HS_SET: u32 = 6030;
pub(crate) const N_HS_APPEND: u32 = 6031;
pub(crate) const N_HS_PREPEND: u32 = 6032;
pub(crate) const N_HS_BEFORE: u32 = 6033;
pub(crate) const N_HS_AFTER: u32 = 6034;
pub(crate) const N_HS_REPLACE: u32 = 6035;
pub(crate) const N_HS_SET_UNSAFE: u32 = 6036;
pub(crate) const N_HS_APPEND_UNSAFE: u32 = 6037;
pub(crate) const N_HS_PREPEND_UNSAFE: u32 = 6038;
pub(crate) const N_HS_BEFORE_UNSAFE: u32 = 6039;
pub(crate) const N_HS_AFTER_UNSAFE: u32 = 6040;
pub(crate) const N_HS_REPLACE_UNSAFE: u32 = 6041;
pub(crate) const N_HS_WRITE: u32 = 6042;
pub(crate) const N_HS_CLOSE: u32 = 6043;
pub(crate) const N_HS_ABORT: u32 = 6044;

const SLOT_TARGET: &str = "\0stream.target";
const SLOT_OP: &str = "\0stream.op";
const SLOT_BUFFER: &str = "\0stream.buffer";

/// Whether `id` belongs to this streaming HTML module.
pub(crate) fn owns(id: u32) -> bool {
    (N_HS_SET..=N_HS_ABORT).contains(&id)
}

/// Dispatches the streaming HTML natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    let (mode, sanitize) = match id {
        N_HS_SET => (0, true),
        N_HS_APPEND => (1, true),
        N_HS_PREPEND => (2, true),
        N_HS_BEFORE => (3, true),
        N_HS_AFTER => (4, true),
        N_HS_REPLACE => (5, true),
        N_HS_SET_UNSAFE => (0, false),
        N_HS_APPEND_UNSAFE => (1, false),
        N_HS_PREPEND_UNSAFE => (2, false),
        N_HS_BEFORE_UNSAFE => (3, false),
        N_HS_AFTER_UNSAFE => (4, false),
        N_HS_REPLACE_UNSAFE => (5, false),
        N_HS_WRITE => return vm.html_stream_write(this, arg(0)),
        N_HS_CLOSE => return vm.html_stream_close(this),
        N_HS_ABORT => return vm.html_stream_abort(this),
        _ => return Err(host("unknown HTML stream native id")),
    };
    vm.html_stream_start(this, arg(0), args.len(), mode, sanitize)
}

/// Installs the streaming HTML methods on `Element`, `ShadowRoot`, and
/// `CharacterData`.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    element_proto: Gc<'gc, crate::cell::JsCell>,
    character_data_proto: Gc<'gc, crate::cell::JsCell>,
    shadow_root_proto: Gc<'gc, crate::cell::JsCell>,
    object_proto: Gc<'gc, crate::cell::JsCell>,
    string_proto: Gc<'gc, crate::cell::JsCell>,
    function_proto: Gc<'gc, crate::cell::JsCell>,
) -> Result<(), GcError> {
    let stream_methods = [
        Method {
            name: "streamHTML",
            id: N_HS_SET,
            length: 0,
        },
        Method {
            name: "streamAppendHTML",
            id: N_HS_APPEND,
            length: 0,
        },
        Method {
            name: "streamPrependHTML",
            id: N_HS_PREPEND,
            length: 0,
        },
        Method {
            name: "streamHTMLUnsafe",
            id: N_HS_SET_UNSAFE,
            length: 0,
        },
        Method {
            name: "streamAppendHTMLUnsafe",
            id: N_HS_APPEND_UNSAFE,
            length: 0,
        },
        Method {
            name: "streamPrependHTMLUnsafe",
            id: N_HS_PREPEND_UNSAFE,
            length: 0,
        },
    ];
    for proto in [element_proto, shadow_root_proto] {
        install_enumerable(
            scope,
            proto,
            object_proto,
            string_proto,
            function_proto,
            &stream_methods,
        )?;
    }
    let side_methods = [
        Method {
            name: "streamBeforeHTML",
            id: N_HS_BEFORE,
            length: 0,
        },
        Method {
            name: "streamAfterHTML",
            id: N_HS_AFTER,
            length: 0,
        },
        Method {
            name: "streamReplaceWithHTML",
            id: N_HS_REPLACE,
            length: 0,
        },
        Method {
            name: "streamBeforeHTMLUnsafe",
            id: N_HS_BEFORE_UNSAFE,
            length: 0,
        },
        Method {
            name: "streamAfterHTMLUnsafe",
            id: N_HS_AFTER_UNSAFE,
            length: 0,
        },
        Method {
            name: "streamReplaceWithHTMLUnsafe",
            id: N_HS_REPLACE_UNSAFE,
            length: 0,
        },
    ];
    for proto in [element_proto, character_data_proto] {
        install_enumerable(
            scope,
            proto,
            object_proto,
            string_proto,
            function_proto,
            &side_methods,
        )?;
    }
    Ok(())
}

fn encode_op(mode: u32, sanitize: bool) -> f64 {
    let base = if sanitize { mode } else { mode + 6 };
    f64::from(base)
}

fn decode_op(code: u32) -> (u32, bool) {
    if code < 6 {
        (code, true)
    } else {
        (code.saturating_sub(6), false)
    }
}

impl<'gc> Interp<'gc> {
    fn html_stream_start(
        &mut self,
        this: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
        mode: u32,
        sanitize: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count > 0
            && !self.is_undefined(options)
            && !self.is_null(options)
            && !self.is_object(options)?
        {
            return Err(self.type_error("SetHTMLOptions must be an object"));
        }
        let target = self.element_stream_target(this, mode)?;
        let _ = target;
        let sink = self.new_object()?;
        let Some(sink_cell) = sink.cell else {
            return Err(host("stream sink is not an object"));
        };
        let function_proto = self
            .scope
            .handle_from_named_root::<crate::cell::JsCell>("function.proto")
            .map_err(super::exec_run::fail_gc)?;
        let write_fn = crate::native::make_fn(
            &mut self.scope,
            "write",
            1,
            N_HS_WRITE,
            function_proto,
            false,
        )
        .map_err(|_| host("GC failure"))?;
        let close_fn = crate::native::make_fn(
            &mut self.scope,
            "close",
            0,
            N_HS_CLOSE,
            function_proto,
            false,
        )
        .map_err(|_| host("GC failure"))?;
        let abort_fn = crate::native::make_fn(
            &mut self.scope,
            "abort",
            1,
            N_HS_ABORT,
            function_proto,
            false,
        )
        .map_err(|_| host("GC failure"))?;
        self.def_val(
            sink_cell,
            &PKey::Str("write".to_owned()),
            Val::from_cell(write_fn),
            true,
            true,
            true,
        )?;
        self.def_val(
            sink_cell,
            &PKey::Str("close".to_owned()),
            Val::from_cell(close_fn),
            true,
            true,
            true,
        )?;
        self.def_val(
            sink_cell,
            &PKey::Str("abort".to_owned()),
            Val::from_cell(abort_fn),
            true,
            true,
            true,
        )?;
        self.def_val(
            sink_cell,
            &PKey::Str(SLOT_TARGET.to_owned()),
            this,
            false,
            false,
            false,
        )?;
        self.def_val(
            sink_cell,
            &PKey::Str(SLOT_OP.to_owned()),
            Val::number(encode_op(mode, sanitize)),
            false,
            false,
            false,
        )?;
        let empty = self.new_string("")?;
        self.def_val(
            sink_cell,
            &PKey::Str(SLOT_BUFFER.to_owned()),
            empty,
            true,
            false,
            false,
        )?;
        let global = Val::from_cell(self.global);
        let ctor = self.get_str(global, "WritableStream")?;
        self.construct(ctor, vec![sink])
    }

    fn html_stream_write(
        &mut self,
        this: Val<'gc>,
        chunk: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let buffer = self.get_str(this, SLOT_BUFFER)?;
        if self.is_undefined(buffer) {
            return Err(self.type_error("Illegal invocation"));
        }
        let previous = self.to_string(buffer)?;
        let extra = self.to_string(chunk)?;
        let combined = format!("{previous}{extra}");
        let value = self.new_string(&combined)?;
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        self.def_val(
            cell,
            &PKey::Str(SLOT_BUFFER.to_owned()),
            value,
            true,
            false,
            false,
        )?;
        Ok(Val::undef())
    }

    fn html_stream_close(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let buffer = self.get_str(this, SLOT_BUFFER)?;
        let op = self.get_str(this, SLOT_OP)?;
        let target = self.get_str(this, SLOT_TARGET)?;
        if self.is_undefined(buffer) || self.is_undefined(op) || self.is_undefined(target) {
            return Err(self.type_error("Illegal invocation"));
        }
        let markup = self.to_string(buffer)?;
        let code = self.dom_unsigned_long(op)?;
        let (mode, sanitize) = decode_op(code);
        let target_handle = self.dom_handle(target)?;
        let document = self.dom_host_call(|host| host.owner_document(target_handle))?;
        let children = self.parsed_children(document, &markup, sanitize)?;
        self.element_apply_children(target_handle, mode, children)?;
        Ok(Val::undef())
    }

    fn html_stream_abort(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let buffer = self.get_str(this, SLOT_BUFFER)?;
        if self.is_undefined(buffer) {
            return Err(self.type_error("Illegal invocation"));
        }
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let empty = self.new_string("")?;
        self.def_val(
            cell,
            &PKey::Str(SLOT_BUFFER.to_owned()),
            empty,
            true,
            false,
            false,
        )?;
        Ok(Val::undef())
    }
}
