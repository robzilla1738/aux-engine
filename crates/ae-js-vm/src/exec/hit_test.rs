//! `Document.elementFromPoint` and `Element.getBoundingClientRect`.
//!
//! Spec: CSSOM View §5 and §6. The VM checks the receiver and builds the
//! `DOMRect`-like object. The host owns the fragment tree. A host with no
//! layout reports no hit and an empty rect.

use super::{Fail, Interp, Val, host};
use crate::ClientRect;
use crate::native::{N_DOM_ELEMENT_FROM_POINT, N_DOM_GET_BOUNDING_CLIENT_RECT};

/// Whether `id` is a hit-testing native.
pub(crate) fn owns(id: u32) -> bool {
    matches!(
        id,
        N_DOM_ELEMENT_FROM_POINT | N_DOM_GET_BOUNDING_CLIENT_RECT
    )
}

/// Dispatches the hit-testing natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_DOM_ELEMENT_FROM_POINT => vm.element_from_point(this, arg(0), arg(1)),
        N_DOM_GET_BOUNDING_CLIENT_RECT => vm.bounding_client_rect(this),
        _ => Err(host("unknown hit-test native")),
    }
}

impl<'gc> Interp<'gc> {
    /// `Document.elementFromPoint(x, y)`, CSSOM View §5.
    fn element_from_point(
        &mut self,
        this: Val<'gc>,
        x: Val<'gc>,
        y: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let x = self.to_number(x)?;
        let y = self.to_number(y)?;
        match self.dom_host_call(|host| host.element_from_point(document, x, y))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// `Element.getBoundingClientRect()`, CSSOM View §6.
    fn bounding_client_rect(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let rect = self.dom_host_call(|host| host.bounding_client_rect(element))?;
        self.client_rect(rect)
    }

    /// A fresh object with the eight `DOMRect` members. Not live.
    fn client_rect(&mut self, rect: ClientRect) -> Result<Val<'gc>, Fail<'gc>> {
        let object = self.new_object()?;
        let right = rect.x + rect.width;
        let bottom = rect.y + rect.height;
        let fields = [
            ("x", rect.x),
            ("y", rect.y),
            ("width", rect.width),
            ("height", rect.height),
            ("left", rect.x),
            ("top", rect.y),
            ("right", right),
            ("bottom", bottom),
        ];
        for (name, value) in fields {
            self.create_data_str(object, name, Val::number(value))?;
        }
        Ok(object)
    }
}
