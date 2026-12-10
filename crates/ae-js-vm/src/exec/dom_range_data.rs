//! `Node.normalize()` and `Text.splitText()` over the DOM bridge.
//!
//! Spec: WHATWG DOM §4.4 (`normalize()`) and §4.11 (split a `Text` node). Both
//! members mutate the host tree and maintain the host's live range registry, so
//! The algorithm stays in the embedder-owned [`crate::DomHost`] and the VM only
//! checks the receiver brand, converts the Web IDL argument, and wraps the
//! result:
//!
//! * `normalize()` returns `undefined`; the host queues the `characterData` and
//!   `childList` records its merge and removal steps cause (§4.4 steps 4 and 7).
//! * `splitText(offset)` returns the new `Text` node as a `[NewObject]` wrapper
//!   (§4.11). The host shortens the receiver, inserts the tail, and applies the
//!   §4.11 step 7 live range steps.
//!
//! Neither method is exposed on `Comment`: §4.11 installs `splitText` on `Text`
//! alone, while `normalize()` is a `Node` member and therefore applies to every
//! wrapper.

use super::{Fail, Interp, Val};

const NODE_TYPE_TEXT: u16 = 3;

impl<'gc> Interp<'gc> {
    /// The receiver's handle, requiring the `Text` brand.
    ///
    /// Spec: WHATWG DOM §4.11: `splitText` is declared by `Text`, so a
    /// `CharacterData` receiver that is not a `Text` is an illegal invocation.
    fn dom_text_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if node_type != NODE_TYPE_TEXT {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// `Text.splitText(offset)` (WHATWG DOM §4.11).
    pub(crate) fn dom_split_text(
        &mut self,
        this: Val<'gc>,
        offset: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_text_handle(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let offset = self.dom_unsigned_long(offset)?;
        let created = self.dom_host_call(|host| host.split_text(handle, offset))?;
        self.dom_wrap(created)
    }

    /// `Node.normalize()` (WHATWG DOM §4.4).
    pub(crate) fn dom_normalize(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        self.dom_host_call(|host| host.normalize(handle))?;
        Ok(Val::undef())
    }
}
