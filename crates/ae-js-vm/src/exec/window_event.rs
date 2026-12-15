//! The realm global as an `EventTarget`.
//!
//! Spec: WHATWG HTML §7.3 (`Window` exposes the `EventTarget` surface) and
//! WHATWG DOM §2.7/§2.9 (`addEventListener`, `removeEventListener`, and
//! dispatch). The realm global *is* the `Window` object — `window`, `self`, and
//! `globalThis` are its aliases — and it has no host handle, so its listener
//! records live in the shared `web.dom.listeners` registry under
//! [`WINDOW_TARGET_KEY`]. The dispatch engine in `exec/dom_event.rs` treats that
//! key exactly like a node key, so duplicate suppression, `once`, removal
//! bookkeeping, and listener-exception isolation are the same code path.
//!
//! A window dispatch has a one-element path, so the window's capture and bubble
//! listeners both run at `AT_TARGET` (WHATWG DOM §2.9, dispatch). A node
//! dispatch builds its ancestor chain in `exec/dom_event.rs` and appends this
//! window once the chain reaches the realm document, so the global participates
//! in a node event's capture and bubble passes like any other ancestor.

use super::exec_run::fail_gc;
use super::{Fail, Interp, Val};
use crate::cell::JsCell;

/// Listener-registry key of the realm global.
///
/// Host handles are decimal `u64` indices, so this non-numeric key cannot
/// collide with a node.
pub(crate) const WINDOW_TARGET_KEY: &str = "window";

/// Named root of the realm's global object.
const GLOBAL_ROOT: &str = "global";

impl<'gc> Interp<'gc> {
    /// The realm global (`Window`) object.
    pub(crate) fn window_object(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let global = self
            .scope
            .handle_from_named_root::<JsCell>(GLOBAL_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(global))
    }

    /// The Web IDL receiver check for `Window`'s event methods.
    ///
    /// Only the realm global is a `Window`; a node or a plain object is an
    /// `Illegal invocation`, matching the brand checks the wrapper methods use.
    /// A nullish receiver is the sloppy-mode bare call (`addEventListener(...)`)
    /// whose `this` is the global, so it resolves to the global too.
    fn window_receiver(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let global = self.window_object()?;
        if self.is_nullish(this) || self.same_value(this, global)? {
            Ok(global)
        } else {
            Err(self.type_error("Illegal invocation"))
        }
    }

    /// `Window.addEventListener(type, callback, options)`.
    ///
    /// Spec: WHATWG DOM §2.7. The global is an `EventTarget`, so the record is
    /// duplicated-checked and stored exactly like a node listener.
    pub(crate) fn window_add_listener(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        self.window_receiver(this)?;
        self.dom_add_listener_for(WINDOW_TARGET_KEY, true, type_arg, callback, options)
    }

    /// `Window.removeEventListener(type, callback, options)`.
    ///
    /// Spec: WHATWG DOM §2.7, remove an event listener.
    pub(crate) fn window_remove_listener(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        self.window_receiver(this)?;
        self.dom_remove_listener_for(WINDOW_TARGET_KEY, type_arg, callback, options)
    }

    /// `Window.dispatchEvent(event)`, returning `!defaultPrevented`.
    ///
    /// Spec: WHATWG DOM §2.9. The window has no ancestors, so dispatch runs the
    /// target's capture listeners, then its bubble listeners, both
    /// `AT_TARGET`; `bubbles` has no higher path to reach.
    pub(crate) fn window_dispatch_event(
        &mut self,
        this: Val<'gc>,
        event: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        self.window_receiver(this)?;
        self.dom_dispatch_path(event, &[WINDOW_TARGET_KEY.to_owned()])
    }

    /// `Window.event` getter (`[Replaceable] readonly attribute any event`, WHATWG HTML §7.3).
    pub(crate) fn window_event_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let win = self.window_receiver(this)?;
        self.get_str(win, "\0currentEvent")
    }

    /// `Window.event` `[Replaceable]` setter (Web IDL §4.3.7): defines an own
    /// data property `"event"` on `Window`, shadowing the accessor.
    pub(crate) fn window_event_set(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let win = self.window_receiver(this)?;
        let Some(cell) = win.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        self.def_val(
            cell,
            &super::PKey::Str("event".to_owned()),
            value,
            true,
            true,
            true,
        )?;
        Ok(Val::undef())
    }
}
