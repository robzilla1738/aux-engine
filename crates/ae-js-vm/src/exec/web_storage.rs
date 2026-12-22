//! Web Storage legacy platform object behavior inside the interpreter.
//!
//! Spec: WHATWG HTML §12.2.1 and Web IDL §3.9. The VM owns object-capability
//! behavior; the embedder-owned [`WebStorageHost`] owns area selection,
//! transactions, quota, and broadcast side effects.

use ae_gc::Gc;

use super::exec_run::{fail_gc, utf16_units};
use super::{Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_WEB_STORAGE};
use crate::native::{WEB_STORAGE_LOCAL_ROOT, WEB_STORAGE_SESSION_ROOT};
use crate::value;
use crate::{WebStorageHostError, WebStorageType};

const STORAGE_LOCAL_ID: u32 = 1;
const STORAGE_SESSION_ID: u32 = 2;

impl<'gc> Interp<'gc> {
    pub(crate) fn storage_type(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<WebStorageType, Fail<'gc>> {
        if self.kind(cell)? != KIND_WEB_STORAGE {
            return Err(self.type_error("Storage method called on an incompatible receiver"));
        }
        match self.scope.get(cell).map_err(fail_gc)?.primitive_id() {
            STORAGE_LOCAL_ID => Ok(WebStorageType::Local),
            STORAGE_SESSION_ID => Ok(WebStorageType::Session),
            _ => Err(host("bad web storage object type")),
        }
    }

    pub(crate) fn storage_units_key(key: &PKey) -> Option<Vec<u16>> {
        match key {
            PKey::Str(text) => Some(utf16_units(text)),
            PKey::Index(index) => Some(index.to_string().encode_utf16().collect()),
            PKey::Sym(_) => None,
        }
    }

    pub(crate) fn storage_lookup(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let area = self.storage_type(cell)?;
        if matches!(key, PKey::Str(text) if text == "length") {
            let length = self.storage_host_call(area, |host| host.length(area))?;
            return Ok(Some(Val::number(length as f64)));
        }
        if !self.storage_named_visible(cell, key)? {
            return Ok(None);
        }
        let Some(key_units) = Self::storage_units_key(key) else {
            return Ok(None);
        };
        let value = self.storage_host_call(area, |host| host.get(area, &key_units))?;
        match value {
            Some(units) => Ok(Some(self.storage_string(&units)?)),
            None => Ok(None),
        }
    }

    pub(crate) fn storage_named_visible(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<bool, Fail<'gc>> {
        let Some(key_units) = Self::storage_units_key(key) else {
            return Ok(false);
        };
        // Web IDL §3.9.7: own properties hide supported names before the
        // prototype chain is considered.
        if self.prop_at(cell, key)?.is_some() {
            return Ok(false);
        }
        let mut seen = vec![cell.compressed().raw()];
        let mut current = self.proto_of(cell)?;
        while let Some(proto) = current {
            let raw = proto.compressed().raw();
            if seen.contains(&raw) {
                break;
            }
            seen.push(raw);
            if self.cell_has(proto, key)? {
                return Ok(false);
            }
            current = self.proto_of(proto)?;
        }
        let area = self.storage_type(cell)?;
        self.storage_host_call(area, |host| host.get(area, &key_units))
            .map(|value| value.is_some())
    }

    pub(crate) fn storage_keys(&mut self, cell: Gc<'gc, JsCell>) -> Result<Vec<String>, Fail<'gc>> {
        let area = self.storage_type(cell)?;
        let keys = self.storage_host_call(area, |host| host.keys(area))?;
        let mut visible = Vec::new();
        for units in keys {
            let text = String::from_utf16(&units).map_err(|_| {
                host("web storage key contains a lone surrogate not representable by this JS string type")
            })?;
            let key = super::exec_run::parse_key(&text);
            if self.storage_named_visible(cell, &key)? && !visible.contains(&text) {
                visible.push(text);
            }
        }
        Ok(visible)
    }

    pub(crate) fn storage_set_units(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: Vec<u16>,
        value: Vec<u16>,
    ) -> Result<(), Fail<'gc>> {
        let area = self.storage_type(cell)?;
        self.storage_host_call(area, |host| host.set(area, &key, &value))
    }

    pub(crate) fn storage_remove_units(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: Vec<u16>,
    ) -> Result<(), Fail<'gc>> {
        let area = self.storage_type(cell)?;
        self.storage_host_call(area, |host| host.remove(area, &key))
    }

    pub(crate) fn storage_open_window_object(
        &mut self,
        area: WebStorageType,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.storage_host_call(area, |host| host.open(area))?;
        let root = match area {
            WebStorageType::Local => WEB_STORAGE_LOCAL_ROOT,
            WebStorageType::Session => WEB_STORAGE_SESSION_ROOT,
        };
        let object = self
            .scope
            .handle_from_named_root::<JsCell>(root)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(object))
    }

    pub(crate) fn storage_constructor(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        Err(self.type_error("Storage constructor is not available"))
    }

    pub(crate) fn storage_window_getter(
        &mut self,
        callee: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = callee.cell else {
            return Err(host("bad web storage getter"));
        };
        let area = match self.scope.get(cell).map_err(fail_gc)?.primitive_id() {
            STORAGE_LOCAL_ID => WebStorageType::Local,
            STORAGE_SESSION_ID => WebStorageType::Session,
            _ => return Err(host("bad web storage getter type")),
        };
        self.storage_open_window_object(area)
    }

    pub(crate) fn storage_length_method(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Storage method called on an incompatible receiver"));
        };
        let area = self.storage_type(cell)?;
        let length = self.storage_host_call(area, |host| host.length(area))?;
        Ok(Val::number(length as f64))
    }

    pub(crate) fn storage_key_method(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Storage method called on an incompatible receiver"));
        };
        let area = self.storage_type(cell)?;
        let number = self.to_number(index)?;
        let index =
            usize::try_from(value::to_uint32(number)).map_err(|_| host("index conversion"))?;
        let key = self.storage_host_call(area, |host| host.key(area, index))?;
        match key {
            Some(units) => self.storage_string(&units),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn storage_get_method(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Storage method called on an incompatible receiver"));
        };
        let area = self.storage_type(cell)?;
        let key = self.to_string(key)?;
        let key_units = utf16_units(&key);
        let value = self.storage_host_call(area, |host| host.get(area, &key_units))?;
        match value {
            Some(units) => self.storage_string(&units),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn storage_set_method(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Storage method called on an incompatible receiver"));
        };
        let key = self.to_string(key)?;
        let value = self.to_string(value)?;
        self.storage_set_units(cell, utf16_units(&key), utf16_units(&value))?;
        Ok(Val::undef())
    }

    pub(crate) fn storage_remove_method(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Storage method called on an incompatible receiver"));
        };
        let key = self.to_string(key)?;
        self.storage_remove_units(cell, utf16_units(&key))?;
        Ok(Val::undef())
    }

    pub(crate) fn storage_clear_method(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Storage method called on an incompatible receiver"));
        };
        let area = self.storage_type(cell)?;
        self.storage_host_call(area, |host| host.clear(area))?;
        Ok(Val::undef())
    }

    fn storage_string(&mut self, units: &[u16]) -> Result<Val<'gc>, Fail<'gc>> {
        let text = String::from_utf16(units).map_err(|_| {
            host("web storage value contains a lone surrogate not representable by this JS string type")
        })?;
        self.new_string(&text)
    }

    fn storage_host_call<T>(
        &mut self,
        area: WebStorageType,
        call: impl FnOnce(&mut dyn crate::WebStorageHost) -> Result<T, WebStorageHostError>,
    ) -> Result<T, Fail<'gc>> {
        let _ = area;
        let Some(host) = self.web_storage_host.as_mut() else {
            // WHATWG HTML §12.2.1: access without an installed storage backend
            // (opaque origin or denied policy) throws `SecurityError`.
            return Err(self.storage_host_fail(WebStorageHostError::Security(
                "The operation is insecure.".to_owned(),
            )));
        };
        match call(host.as_mut()) {
            Ok(value) => Ok(value),
            Err(error) => Err(self.storage_host_fail(error)),
        }
    }

    fn storage_host_fail(&mut self, error: WebStorageHostError) -> Fail<'gc> {
        let (name, message) = match error {
            WebStorageHostError::Security(message) => ("SecurityError".to_owned(), message),
            WebStorageHostError::QuotaExceeded { used, quota } => (
                "QuotaExceededError".to_owned(),
                format!("quota exceeded: {used} bytes would exceed {quota}"),
            ),
            WebStorageHostError::Storage(message) => ("UnknownError".to_owned(), message),
        };
        match self.make_error(self.error_proto, &name, &message) {
            Ok(value) => {
                // Web storage errors carry DOMException-flavored names that
                // the Error prototype chain cannot supply, so the name
                // installs as an own property here.
                if let (Some(cell), Ok(text)) = (value.cell, self.new_string(&name)) {
                    let _ = self.def_val(
                        cell,
                        &crate::exec::PKey::Str("name".into()),
                        text,
                        true,
                        false,
                        true,
                    );
                }
                Fail::Throw(value)
            }
            Err(fail) => fail,
        }
    }
}
