//! `HTMLMarqueeElement`: reflected obsolete attributes and `start()`/`stop()`.
//!
//! Spec: WHATWG HTML §12.1 (`HTMLMarqueeElement`).

use ae_gc::{Gc, GcError, GcScope};

use super::{Fail, Interp, PKey, Val, host};
use crate::native::{Method, install_enumerable};

pub(crate) const N_MARQUEE_GET_BASE: u32 = 6400;
pub(crate) const N_MARQUEE_SET_BASE: u32 = 6420;
pub(crate) const N_MARQUEE_START: u32 = 6430;
pub(crate) const N_MARQUEE_STOP: u32 = 6431;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AttrKind {
    String,
    Unsigned,
    Long,
    Bool,
}

struct MarqueeAttr {
    name: &'static str,
    attr: &'static str,
    kind: AttrKind,
    default: f64,
}

const ATTRS: [MarqueeAttr; 11] = [
    MarqueeAttr {
        name: "behavior",
        attr: "behavior",
        kind: AttrKind::String,
        default: 0.0,
    },
    MarqueeAttr {
        name: "bgColor",
        attr: "bgcolor",
        kind: AttrKind::String,
        default: 0.0,
    },
    MarqueeAttr {
        name: "direction",
        attr: "direction",
        kind: AttrKind::String,
        default: 0.0,
    },
    MarqueeAttr {
        name: "height",
        attr: "height",
        kind: AttrKind::String,
        default: 0.0,
    },
    MarqueeAttr {
        name: "hspace",
        attr: "hspace",
        kind: AttrKind::Unsigned,
        default: 0.0,
    },
    MarqueeAttr {
        name: "loop",
        attr: "loop",
        kind: AttrKind::Long,
        default: -1.0,
    },
    MarqueeAttr {
        name: "scrollAmount",
        attr: "scrollamount",
        kind: AttrKind::Unsigned,
        default: 6.0,
    },
    MarqueeAttr {
        name: "scrollDelay",
        attr: "scrolldelay",
        kind: AttrKind::Unsigned,
        default: 85.0,
    },
    MarqueeAttr {
        name: "trueSpeed",
        attr: "truespeed",
        kind: AttrKind::Bool,
        default: 0.0,
    },
    MarqueeAttr {
        name: "vspace",
        attr: "vspace",
        kind: AttrKind::Unsigned,
        default: 0.0,
    },
    MarqueeAttr {
        name: "width",
        attr: "width",
        kind: AttrKind::String,
        default: 0.0,
    },
];

/// Whether `id` belongs to this marquee module.
pub(crate) fn owns(id: u32) -> bool {
    (N_MARQUEE_GET_BASE..=N_MARQUEE_STOP).contains(&id)
}

/// Dispatches marquee natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    if (N_MARQUEE_GET_BASE..N_MARQUEE_GET_BASE + 11).contains(&id) {
        let index = (id - N_MARQUEE_GET_BASE) as usize;
        return vm.marquee_get(this, index);
    }
    if (N_MARQUEE_SET_BASE..N_MARQUEE_SET_BASE + 11).contains(&id) {
        let index = (id - N_MARQUEE_SET_BASE) as usize;
        return vm.marquee_set(this, index, arg(0));
    }
    match id {
        N_MARQUEE_START => vm.marquee_running(this, true),
        N_MARQUEE_STOP => vm.marquee_running(this, false),
        _ => Err(host("unknown marquee native id")),
    }
}

/// Installs the marquee reflected attributes and methods.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, crate::cell::JsCell>,
    object_proto: Gc<'gc, crate::cell::JsCell>,
    string_proto: Gc<'gc, crate::cell::JsCell>,
    function_proto: Gc<'gc, crate::cell::JsCell>,
) -> Result<(), GcError> {
    for (index, attr) in ATTRS.iter().enumerate() {
        crate::native::def_dom_accessor(
            scope,
            proto,
            attr.name,
            N_MARQUEE_GET_BASE + index as u32,
            Some(N_MARQUEE_SET_BASE + index as u32),
            function_proto,
        )?;
    }
    install_enumerable(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "start",
                id: N_MARQUEE_START,
                length: 0,
            },
            Method {
                name: "stop",
                id: N_MARQUEE_STOP,
                length: 0,
            },
        ],
    )?;
    Ok(())
}

impl<'gc> Interp<'gc> {
    fn marquee_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
        let local = self.dom_host_call(|host| host.local_name(handle))?;
        if namespace.as_deref() != Some("http://www.w3.org/1999/xhtml") || local != "marquee" {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    fn marquee_get(&mut self, this: Val<'gc>, index: usize) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.marquee_handle(this)?;
        let attr = &ATTRS[index];
        let raw = self.dom_host_call(|host| host.get_attribute(handle, attr.attr))?;
        match attr.kind {
            AttrKind::String => {
                let text = raw.unwrap_or_default();
                self.new_string(&text)
            }
            AttrKind::Bool => Ok(Val::bool(raw.is_some())),
            AttrKind::Unsigned => {
                let value = raw
                    .and_then(|text| text.trim().parse::<u32>().ok())
                    .map_or(attr.default, f64::from);
                Ok(Val::number(value))
            }
            AttrKind::Long => {
                let value = raw
                    .and_then(|text| text.trim().parse::<i64>().ok())
                    .map_or(attr.default, |value| value as f64);
                Ok(Val::number(value))
            }
        }
    }

    fn marquee_set(
        &mut self,
        this: Val<'gc>,
        index: usize,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.marquee_handle(this)?;
        let attr = &ATTRS[index];
        match attr.kind {
            AttrKind::String => {
                let text = self.to_string(value)?;
                self.dom_host_call(|host| host.set_attribute_ns(handle, None, attr.attr, &text))?;
            }
            AttrKind::Bool => {
                if self.to_boolean(value)? {
                    self.dom_host_call(|host| host.set_attribute_ns(handle, None, attr.attr, ""))?;
                } else {
                    self.dom_host_call(|host| host.remove_attribute_ns(handle, None, attr.attr))?;
                }
            }
            AttrKind::Unsigned => {
                let number = self.dom_unsigned_long(value)?;
                let text = number.to_string();
                self.dom_host_call(|host| host.set_attribute_ns(handle, None, attr.attr, &text))?;
            }
            AttrKind::Long => {
                let number = self.to_integer(value)?;
                if !number.is_finite() || number.abs() > 9_007_199_254_740_991.0 {
                    return Err(self.type_error("loop is out of range"));
                }
                #[allow(clippy::cast_possible_truncation)]
                let text = format!("{}", number as i64);
                self.dom_host_call(|host| host.set_attribute_ns(handle, None, attr.attr, &text))?;
            }
        }
        Ok(Val::undef())
    }

    fn marquee_running(&mut self, this: Val<'gc>, running: bool) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.marquee_handle(this)?;
        if let Some(cell) = this.cell {
            self.def_val(
                cell,
                &PKey::Str("\0marquee.running".to_owned()),
                Val::bool(running),
                true,
                false,
                true,
            )?;
        }
        Ok(Val::undef())
    }
}
