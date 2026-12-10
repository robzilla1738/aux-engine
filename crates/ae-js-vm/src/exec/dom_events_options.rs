//! `AddEventListenerOptions` for the DOM event engine.
//!
//! Spec: WHATWG DOM §2.7 (`addEventListener`/`removeEventListener` and the
//! default passive value) and §3.3 (`AbortSignal` abort steps). Web IDL §3.2.2
//! fixes the dictionary member order as lexicographic, so `addEventListener`
//! reads `capture`, `once`, `passive`, then `signal`; `removeEventListener`
//! flattens `EventListenerOptions`, so it reads only `capture`.
//!
//! A member whose value is `undefined` behaves as absent, matching the
//! default-passive WPT matrix (`{passive: undefined}` keeps the per-target
//! default). An explicit `null` signal is not an `AbortSignal` and is a
//! `TypeError`.

use super::dom_event::{LISTENER_REMOVED, RECORD_SIGNAL_SLOT};
use super::exec_run::fail_gc;
use super::{Fail, Interp, Val};
use crate::cell::JsCell;
use crate::native::DOM_LISTENERS_ROOT;

/// The flattened `AddEventListenerOptions` members.
#[derive(Clone, Copy)]
pub(crate) struct ListenerOptions<'gc> {
    /// `capture`: the listener runs in the capture pass.
    pub(crate) capture: bool,
    /// `once`: remove the record before invoking the callback.
    pub(crate) once: bool,
    /// `passive`, or `None` when the member was absent.
    pub(crate) passive: Option<bool>,
    /// `signal`, already brand-checked.
    pub(crate) signal: Option<Val<'gc>>,
}

impl<'gc> Interp<'gc> {
    /// Flattens `(AddEventListenerOptions or boolean) options`.
    ///
    /// The boolean form is the legacy `capture` shorthand. Any other primitive
    /// converts through the boolean branch, which is what the Web IDL union
    /// does for a non-object that is not already a Boolean.
    pub(crate) fn dom_listener_options(
        &mut self,
        options: Val<'gc>,
    ) -> Result<ListenerOptions<'gc>, Fail<'gc>> {
        if self.is_nullish(options) {
            return Ok(ListenerOptions {
                capture: false,
                once: false,
                passive: None,
                signal: None,
            });
        }
        if let Some(capture) = self.as_bool(options) {
            return Ok(ListenerOptions {
                capture,
                once: false,
                passive: None,
                signal: None,
            });
        }
        if !self.is_object(options)? {
            return Ok(ListenerOptions {
                capture: self.to_boolean(options)?,
                once: false,
                passive: None,
                signal: None,
            });
        }
        let capture = self.get_str(options, "capture")?;
        let capture = self.to_boolean(capture)?;
        let once = self.get_str(options, "once")?;
        let once = self.to_boolean(once)?;
        let passive = self.get_str(options, "passive")?;
        let passive = if self.is_undefined(passive) {
            None
        } else {
            Some(self.to_boolean(passive)?)
        };
        let signal = self.get_str(options, "signal")?;
        let signal = if self.is_undefined(signal) {
            None
        } else if self.abort_value_is_signal(signal)? {
            Some(signal)
        } else {
            return Err(self.type_error("The provided value is not of type 'AbortSignal'"));
        };
        Ok(ListenerOptions {
            capture,
            once,
            passive,
            signal,
        })
    }

    /// Flattens `(EventListenerOptions or boolean) options` for removal.
    ///
    /// Spec: WHATWG DOM §2.7, `removeEventListener` reads only `capture`, so
    /// the add-only members (`once`, `passive`, `signal`) are never observed.
    pub(crate) fn dom_remove_listener_capture(
        &mut self,
        options: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if self.is_nullish(options) {
            return Ok(false);
        }
        if let Some(capture) = self.as_bool(options) {
            return Ok(capture);
        }
        if self.is_object(options)? {
            let capture = self.get_str(options, "capture")?;
            return self.to_boolean(capture);
        }
        self.to_boolean(options)
    }

    /// The default passive value (WHATWG DOM §2.7) for one target and type.
    ///
    /// `target_qualifies` is true for a `Window`, a `Document`, the document
    /// element, or the body element; the type test is the scroll-event set.
    pub(crate) fn dom_default_passive(type_name: &str, target_qualifies: bool) -> bool {
        target_qualifies
            && matches!(
                type_name,
                "touchstart" | "touchmove" | "wheel" | "mousewheel"
            )
    }

    /// Whether a node handle names a default-passive target.
    ///
    /// Spec: WHATWG DOM §2.7, the default passive value: a `Document` or an
    /// element whose local name is `body` or `html`.
    pub(crate) fn dom_node_default_passive_target(
        &mut self,
        handle: u64,
    ) -> Result<bool, Fail<'gc>> {
        const NODE_TYPE_ELEMENT: u16 = 1;
        const NODE_TYPE_DOCUMENT: u16 = 9;
        match self.dom_host_call(|host| host.node_type(handle))? {
            NODE_TYPE_DOCUMENT => Ok(true),
            NODE_TYPE_ELEMENT => {
                let local = self.dom_host_call(|host| host.local_name(handle))?;
                Ok(matches!(local.as_str(), "body" | "html"))
            }
            _ => Ok(false),
        }
    }

    /// Runs the `AbortSignal` abort steps for every listener added with
    /// `signal` (WHATWG DOM §3.3.2, step 6 of add an event listener).
    pub(crate) fn dom_remove_listeners_for_signal(
        &mut self,
        signal: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let registry = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_LISTENERS_ROOT)
            .map_err(fail_gc)?;
        let registry = Val::from_cell(registry);
        let length = self.dom_listener_count(registry)?;
        for index in 0..length {
            let record = self.get_str(registry, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let stored = self.get_str(record, RECORD_SIGNAL_SLOT)?;
            if !self.same_value(stored, signal)? {
                continue;
            }
            let flags = self.dom_record_flags(record)?;
            if flags & LISTENER_REMOVED == 0 {
                self.dom_set_record_flags(record, flags | LISTENER_REMOVED)?;
            }
        }
        Ok(())
    }
}
