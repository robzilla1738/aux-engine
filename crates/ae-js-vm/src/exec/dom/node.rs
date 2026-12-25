use super::*;

impl<'gc> Interp<'gc> {
    /// `Node.prototype.baseURI` getter (WHATWG DOM §4.4).
    ///
    /// Returns this node's node document's document base URL, serialized.
    pub(crate) fn dom_base_uri(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let document = self.dom_document_of(handle)?;
        let base = self.dom_document_base_url(document, false)?;
        self.new_string(&base.href())
    }

    pub(crate) fn dom_parent_element(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.parent(handle))? {
            Some(parent)
                if self.dom_host_call(|host| host.node_type(parent))? == NODE_TYPE_ELEMENT =>
            {
                self.dom_wrap(parent)
            }
            _ => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_children(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        self.dom_cached_collection(
            handle,
            'h',
            COLLECTION_CHILDREN,
            DOM_HTML_COLLECTION_PROTO_ROOT,
            1,
        )
    }

    pub(crate) fn dom_child_element_count(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let count = self.dom_host_call(|host| host.children(handle))?.len();
        Ok(Val::number(f64::from(
            u32::try_from(count).unwrap_or(u32::MAX),
        )))
    }

    pub(crate) fn dom_first_element_child(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.first_element_child(handle))? {
            Some(child) => self.dom_wrap(child),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_last_element_child(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.last_element_child(handle))? {
            Some(child) => self.dom_wrap(child),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_next_element_sibling(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.next_element_sibling(handle))? {
            Some(sibling) => self.dom_wrap(sibling),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_previous_element_sibling(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.previous_element_sibling(handle))? {
            Some(sibling) => self.dom_wrap(sibling),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_data(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        let data = self.dom_host_call(|host| host.text_content(handle))?;
        self.new_string(&data)
    }

    pub(crate) fn dom_doctype_public_id(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let id = self.dom_host_call(|host| host.doctype_public_id(handle))?;
        self.new_string(&id)
    }

    pub(crate) fn dom_doctype_system_id(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let id = self.dom_host_call(|host| host.doctype_system_id(handle))?;
        self.new_string(&id)
    }

    pub(crate) fn dom_document_element(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        match self.dom_host_call(|host| host.document_element_of(document))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_body(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        match self.dom_host_call(|host| host.body_of(document))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// `Document.scrollingElement` (CSSOM View §6.2).
    ///
    /// In quirks mode returns `document.body`; otherwise returns
    /// `document.documentElement`.
    pub(crate) fn dom_scrolling_element(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let quirks = self.dom_host_call(|host| host.document_in_quirks_mode(document))?;
        let target = if quirks {
            self.dom_host_call(|host| host.body_of(document))?
        } else {
            self.dom_host_call(|host| host.document_element_of(document))?
        };
        match target {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// `Document.prototype.hasFocus()` (WHATWG HTML §6.6.2).
    pub(crate) fn dom_document_has_focus(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.dom_document_handle(this)?;
        Ok(Val::bool(true))
    }

    /// String-reflecting global `HTMLElement` content attribute getter
    /// (`title`, `lang`, `dir`, `accessKey`, `nonce`; WHATWG HTML §3.2.6).
    pub(crate) fn dom_html_reflected_attr_get(
        &mut self,
        this: Val<'gc>,
        attr: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let value = self
            .dom_host_call(|host| host.get_attribute(handle, attr))?
            .unwrap_or_default();
        self.new_string(&value)
    }

    /// `HTMLOrSVGElement.nonce` getter reading `[[CryptographicNonce]]`
    /// (WHATWG HTML §3.2.6.6).
    pub(crate) fn dom_html_nonce_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let value = self.dom_host_call(|host| host.cryptographic_nonce(handle))?;
        self.new_string(&value)
    }

    /// String-reflecting global `HTMLElement` content attribute setter
    /// (`title`, `lang`, `dir`, `accessKey`, `nonce`; WHATWG HTML §3.2.6).
    pub(crate) fn dom_html_reflected_attr_set(
        &mut self,
        this: Val<'gc>,
        attr: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute(handle, attr, &text))?;
        Ok(Val::undef())
    }

    /// Nullable string-reflecting CORS attribute getter (`crossOrigin`;
    /// WHATWG HTML §2.6.6 / §4.2.4 / §4.8.3 / §4.12.1).
    pub(crate) fn dom_html_nullable_attr_get(
        &mut self,
        this: Val<'gc>,
        attr: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        match self.dom_host_call(|host| host.get_attribute(handle, attr))? {
            Some(value) => self.new_string(&value),
            None => Ok(Val::null()),
        }
    }

    /// Nullable string-reflecting CORS attribute setter (`crossOrigin`;
    /// WHATWG HTML §2.6.6 — setting `null` removes the content attribute).
    pub(crate) fn dom_html_nullable_attr_set(
        &mut self,
        this: Val<'gc>,
        attr: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        if self.is_null(value) {
            self.dom_host_call(|host| host.remove_attribute(handle, attr))?;
        } else {
            let text = self.to_string(value)?;
            self.dom_host_call(|host| host.set_attribute(handle, attr, &text))?;
        }
        Ok(Val::undef())
    }

    /// Boolean-reflecting global `HTMLElement` content attribute getter
    /// (`hidden`; WHATWG HTML §6.1).
    pub(crate) fn dom_html_bool_attr_get(
        &mut self,
        this: Val<'gc>,
        attr: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let present = self
            .dom_host_call(|host| host.get_attribute(handle, attr))?
            .is_some();
        Ok(Val::bool(present))
    }

    /// Boolean-reflecting global `HTMLElement` content attribute setter
    /// (`hidden`; WHATWG HTML §6.1).
    pub(crate) fn dom_html_bool_attr_set(
        &mut self,
        this: Val<'gc>,
        attr: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        if self.to_boolean(value)? {
            self.dom_host_call(|host| host.set_attribute(handle, attr, ""))?;
        } else {
            self.dom_host_call(|host| host.remove_attribute(handle, attr))?;
        }
        Ok(Val::undef())
    }

    /// `HTMLElement.click()`.
    ///
    /// Spec: WHATWG HTML §6.5 ("the `click()` method"). An element carrying a
    /// `disabled` attribute — this tier's reading of a disabled form control —
    /// returns without firing, and a click listener that calls `click()` on the
    /// same element does not re-enter: each element has a click-in-progress flag,
    /// held here in a hidden handle-keyed object. The fired event is an untrusted
    /// `MouseEvent("click")` with `bubbles`, `cancelable`, and `composed` set.
    /// `click()` does not focus the element: focusing is not part
    /// of its activation behavior.
    pub(crate) fn dom_click(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let disabled = self
            .dom_host_call(|host| host.get_attribute(handle, "disabled"))?
            .is_some();
        if disabled || self.dom_click_in_progress(handle)? {
            return Ok(Val::undef());
        }
        self.dom_set_click_in_progress(handle, true)?;
        let fired = self.dom_fire_synthetic(handle, "click", true, true);
        self.dom_set_click_in_progress(handle, false)?;
        fired?;
        Ok(Val::undef())
    }

    /// `HTMLElement.focus()`.
    ///
    /// Spec: WHATWG HTML §6.6.4 (focusing steps) and §6.6.6. A non-focusable
    /// element, or the element that already holds focus, is a no-op. Otherwise
    /// the element that loses focus runs first — `blur` (no bubble) then
    /// `focusout` (bubbles) — and the winning element runs `focus` then `focusin`
    /// after the host designates it, which is the focus update steps' order: a
    /// `focus` handler on the new element sees itself as
    /// `document.activeElement`, while a `blur` handler still sees the element
    /// that is losing focus.
    pub(crate) fn dom_focus(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        if !self.dom_host_call(|host| host.is_focusable(handle))? {
            return Ok(Val::undef());
        }
        let previous = self.dom_host_call(|host| host.focused_element())?;
        if previous == Some(handle) {
            return Ok(Val::undef());
        }
        if let Some(previous) = previous {
            self.dom_fire_focus_event(previous, "blur", false, Some(handle))?;
            self.dom_fire_focus_event(previous, "focusout", true, Some(handle))?;
        }
        self.dom_host_call(|host| host.set_focused_element(Some(handle)))?;
        self.dom_fire_focus_event(handle, "focus", false, previous)?;
        self.dom_fire_focus_event(handle, "focusin", true, previous)?;
        Ok(Val::undef())
    }

    /// `HTMLElement.blur()`.
    ///
    /// Spec: WHATWG HTML §6.6.4 (unfocusing steps) and §6.6.6. An element that
    /// does not hold focus is a no-op; otherwise it loses focus (`blur`, then
    /// `focusout`) and the document's focused element returns to the viewport.
    /// No `focus`/`focusin` pair fires because there is no new focus target.
    pub(crate) fn dom_blur(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        if self.dom_host_call(|host| host.focused_element())? != Some(handle) {
            return Ok(Val::undef());
        }
        self.dom_fire_focus_event(handle, "blur", false, None)?;
        self.dom_fire_focus_event(handle, "focusout", true, None)?;
        self.dom_host_call(|host| host.set_focused_element(None))?;
        Ok(Val::undef())
    }

    fn dom_fire_focus_event(
        &mut self,
        handle: u64,
        type_name: &str,
        bubbles: bool,
        related: Option<u64>,
    ) -> Result<(), Fail<'gc>> {
        let target = self.dom_wrap(handle)?;
        let name = self.new_string(type_name)?;
        let init = self.new_object()?;
        self.set_str(init, "bubbles", Val::bool(bubbles), true)?;
        self.set_str(init, "cancelable", Val::bool(false), true)?;
        self.set_str(init, "composed", Val::bool(true), true)?;
        let rel_val = match related {
            Some(rel) => self.dom_wrap(rel)?,
            None => Val::null(),
        };
        self.set_str(init, "relatedTarget", rel_val, true)?;
        let event = self.dom_focus_event_constructor(name, init, Val::undef(), true, 2)?;
        self.dom_dispatch_event(target, event, 1)?;
        Ok(())
    }

    /// `Document.activeElement`.
    ///
    /// Spec: WHATWG HTML §6.6.6. With no focused element the getter falls back
    /// to the body element and then the document element; a document with
    /// neither is `null`.
    pub(crate) fn dom_active_element(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        let focused = self.dom_host_call(|host| host.focused_element())?;
        let handle = match focused {
            Some(handle) => Some(handle),
            None => match self.dom_host_call(|host| host.body())? {
                Some(body) => Some(body),
                None => self.dom_host_call(|host| host.document_element())?,
            },
        };
        match handle {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// Fires one synthetic, untrusted, composed event at `handle`.
    ///
    /// The event is built through the same `Event` constructor path as
    /// `new Event(type, init)`, so it carries the realm's `Event.prototype` and
    /// the regular `target`/`currentTarget`/`eventPhase` bookkeeping of
    /// [`Interp::dom_dispatch_event`]. The dispatch return value is discarded:
    /// `click()`/`focus()`/`blur()` are `undefined`.
    fn dom_fire_synthetic(
        &mut self,
        handle: u64,
        type_name: &str,
        bubbles: bool,
        cancelable: bool,
    ) -> Result<(), Fail<'gc>> {
        let target = self.dom_wrap(handle)?;
        let name = self.new_string(type_name)?;
        let init = self.new_object()?;
        self.set_str(init, "bubbles", Val::bool(bubbles), true)?;
        self.set_str(init, "cancelable", Val::bool(cancelable), true)?;
        self.set_str(init, "composed", Val::bool(true), true)?;
        let event = if type_name == "click" {
            self.dom_mouse_event_constructor(name, init, Val::undef(), true, 2)?
        } else {
            self.dom_event_constructor(name, init, Val::undef(), true, false, false, 2)?
        };
        self.dom_dispatch_event(target, event, 1)?;
        Ok(())
    }

    /// One element's click-in-progress flag, WHATWG HTML §6.5.
    fn dom_click_in_progress(&mut self, handle: u64) -> Result<bool, Fail<'gc>> {
        let guard = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CLICK_IN_PROGRESS_ROOT)
            .map_err(fail_gc)?;
        let value = self.get_str(Val::from_cell(guard), &format!("c{handle}"))?;
        self.to_boolean(value)
    }

    fn dom_set_click_in_progress(&mut self, handle: u64, on: bool) -> Result<(), Fail<'gc>> {
        let guard = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CLICK_IN_PROGRESS_ROOT)
            .map_err(fail_gc)?;
        self.set_str(
            Val::from_cell(guard),
            &format!("c{handle}"),
            Val::bool(on),
            true,
        )
    }

    /// `new DocumentFragment()`, `new Text(data = "")`, `new Comment(data = "")`.
    ///
    /// Spec: WHATWG DOM §4.12, §4.11, §4.14 and WHATWG Web IDL §3.7.1. These
    /// three are the DOM interfaces with a Web IDL constructor; the new node
    /// belongs to the realm document. `Node`, `Element`, `CharacterData`,
    /// `DocumentType`, `HTMLElement`, and the `HTML*Element` interfaces stay
    /// host-only, so calling or constructing them still throws `TypeError:
    /// Illegal constructor`.
    pub(crate) fn dom_node_constructor(
        &mut self,
        kind: DomConstructor,
        data: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let name = match kind {
            DomConstructor::Fragment => "DocumentFragment",
            DomConstructor::Text => "Text",
            DomConstructor::Comment => "Comment",
        };
        if !construct {
            return Err(self.type_error(&format!("Constructor {name} requires 'new'")));
        }
        let handle = match kind {
            DomConstructor::Fragment => {
                let _ = arg_count;
                self.dom_host_call(|host| host.create_document_fragment())?
            }
            DomConstructor::Text | DomConstructor::Comment => {
                // Web IDL: an optional argument's default also applies to an
                // explicit `undefined`.
                let text = if arg_count == 0 || self.is_undefined(data) {
                    String::new()
                } else {
                    self.to_string(data)?
                };
                match kind {
                    DomConstructor::Text => self.dom_host_call(|host| host.create_text(&text))?,
                    _ => self.dom_host_call(|host| host.create_comment(&text))?,
                }
            }
        };
        let node = self.dom_wrap(handle)?;
        crate::native::apply_new_target(self, node, new_target)
    }

    /// The receiver's handle, requiring the `CharacterData` brand.
    ///
    /// Spec: WHATWG DOM §4.10. `CharacterData` is abstract, so only `Text` and
    /// `Comment` wrappers satisfy the check; the mixin members are installed on
    /// the `CharacterData.prototype` both share.
    fn dom_character_data_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if !matches!(
            node_type,
            NODE_TYPE_TEXT | NODE_TYPE_CDATA | NODE_TYPE_PI | NODE_TYPE_COMMENT
        ) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The node's data as UTF-16 code units (WHATWG DOM §4.10, "length").
    fn dom_data_units(&mut self, handle: u64) -> Result<Vec<u16>, Fail<'gc>> {
        let data = self.dom_host_call(|host| host.text_content(handle))?;
        Ok(data.encode_utf16().collect())
    }

    /// Web IDL `unsigned long` conversion (WHATWG Web IDL §3.2.7).
    ///
    /// `CharacterData` offsets and counts are `unsigned long`, so a negative
    /// input wraps modulo 2^32 rather than clamping: `substringData(0, -1)`
    /// counts 4,294,967,295 units and therefore runs to the end of the data.
    pub(crate) fn dom_unsigned_long(&mut self, value: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let number = self.to_number(value)?;
        if !number.is_finite() {
            return Ok(0);
        }
        let modulo = number.trunc() % 4_294_967_296.0;
        let positive = if modulo < 0.0 {
            modulo + 4_294_967_296.0
        } else {
            modulo
        };
        // `positive` is an integer in `[0, 2^32)`, so the cast cannot saturate.
        Ok(positive as u32)
    }

    /// A `DOMException` for an out-of-range `CharacterData` offset.
    ///
    /// Spec: WHATWG DOM §4.10, `IndexSizeError` when "offset is greater than
    /// node's length".
    fn dom_index_size_error(&mut self) -> Fail<'gc> {
        self.dom_exception(
            "IndexSizeError",
            "The offset is larger than the data length",
        )
    }

    /// `CharacterData.data` setter.
    ///
    /// Spec: WHATWG DOM §4.10 and Web IDL `[LegacyNullToEmptyString]`: `null`
    /// becomes the empty string, while `undefined` stringifies to `"undefined"`.
    pub(crate) fn dom_set_data(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        let data = if self.is_null(value) {
            String::new()
        } else {
            self.to_string(value)?
        };
        let length = self.dom_host_call(|host| host.text_content(handle))?;
        let length = u32::try_from(length.encode_utf16().count()).unwrap_or(u32::MAX);
        self.dom_host_call(|host| host.replace_data_range(handle, 0, length, &data))?;
        Ok(Val::undef())
    }

    /// `CharacterData.length`, in UTF-16 code units.
    pub(crate) fn dom_data_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        let length = self.dom_data_units(handle)?.len();
        Ok(Val::number(f64::from(
            u32::try_from(length).unwrap_or(u32::MAX),
        )))
    }

    /// `CharacterData.appendData(data)`.
    pub(crate) fn dom_append_data(
        &mut self,
        this: Val<'gc>,
        data: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        // Spec: WHATWG DOM §4.10 — appendData is replace data at the end.
        let appended = String::from_utf16_lossy(&self.string_units(data)?);
        let length = self.dom_host_call(|host| host.text_content(handle))?;
        let length = u32::try_from(length.encode_utf16().count()).unwrap_or(u32::MAX);
        self.dom_host_call(|host| host.replace_data_range(handle, length, 0, &appended))?;
        Ok(Val::undef())
    }

    /// `CharacterData.insertData(offset, data)`.
    pub(crate) fn dom_insert_data(
        &mut self,
        this: Val<'gc>,
        offset: Val<'gc>,
        data: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        if arg_count < 2 {
            return Err(self.type_error("2 arguments required, but fewer present"));
        }
        let offset = self.dom_unsigned_long(offset)?;
        // Spec: WHATWG DOM §4.10 — insert data is replace data with a zero count.
        let inserted = String::from_utf16_lossy(&self.string_units(data)?);
        self.dom_host_call(|host| host.replace_data_range(handle, offset, 0, &inserted))?;
        Ok(Val::undef())
    }

    /// `CharacterData.deleteData(offset, count)`.
    pub(crate) fn dom_delete_data(
        &mut self,
        this: Val<'gc>,
        offset: Val<'gc>,
        count: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        if arg_count < 2 {
            return Err(self.type_error("2 arguments required, but fewer present"));
        }
        let offset = self.dom_unsigned_long(offset)?;
        let count = self.dom_unsigned_long(count)?;
        // Spec: WHATWG DOM §4.10 — delete data is replace data with empty data;
        // the host clamps a count that runs past the data.
        self.dom_host_call(|host| host.replace_data_range(handle, offset, count, ""))?;
        Ok(Val::undef())
    }

    /// `CharacterData.replaceData(offset, count, data)`.
    pub(crate) fn dom_replace_data(
        &mut self,
        this: Val<'gc>,
        offset: Val<'gc>,
        count: Val<'gc>,
        data: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        if arg_count < 3 {
            return Err(self.type_error("3 arguments required, but fewer present"));
        }
        let offset = self.dom_unsigned_long(offset)?;
        let count = self.dom_unsigned_long(count)?;
        let replacement = String::from_utf16_lossy(&self.string_units(data)?);
        self.dom_host_call(|host| host.replace_data_range(handle, offset, count, &replacement))?;
        Ok(Val::undef())
    }

    /// `CharacterData.substringData(offset, count)`: UTF-16 code units, so a
    /// range may split a surrogate pair (WHATWG DOM §4.10).
    pub(crate) fn dom_substring_data(
        &mut self,
        this: Val<'gc>,
        offset: Val<'gc>,
        count: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        if arg_count < 2 {
            return Err(self.type_error("2 arguments required, but fewer present"));
        }
        let offset = self.dom_unsigned_long(offset)?;
        let count = self.dom_unsigned_long(count)?;
        let units = self.dom_data_units(handle)?;
        let length = u32::try_from(units.len()).unwrap_or(u32::MAX);
        if offset > length {
            return Err(self.dom_index_size_error());
        }
        let at = usize::try_from(offset).unwrap_or(usize::MAX);
        let end = usize::try_from(offset.saturating_add(count))
            .unwrap_or(usize::MAX)
            .min(units.len());
        self.new_string_units(&units[at..end])
    }

    /// The receiver's handle for the `ChildNode` mixin.
    ///
    /// Spec: WHATWG DOM §4.2.4. `ChildNode` is included by `Element`,
    /// `CharacterData` (`Text`/`Comment`), and `DocumentType`; this lane installs
    /// it on the first two, so a doctype receiver is an illegal invocation.
    fn dom_child_node_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if !matches!(
            node_type,
            NODE_TYPE_ELEMENT | NODE_TYPE_TEXT | NODE_TYPE_CDATA | NODE_TYPE_PI | NODE_TYPE_COMMENT
        ) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The node handles among `args`, without converting strings.
    ///
    /// Spec: WHATWG DOM §4.2.4 — `before`/`after`/`replaceWith` skip siblings that
    /// appear in `nodes`. A string is never a sibling, so only branded wrappers
    /// contribute here; the string is still stringified later by
    /// [`Interp::dom_convert_nodes`].
    fn dom_argument_node_handles(&mut self, args: &[Val<'gc>]) -> Result<Vec<u64>, Fail<'gc>> {
        let mut handles = Vec::new();
        for value in args {
            if let Some(cell) = value.cell
                && self.kind(cell)? == KIND_DOM_NODE
            {
                handles.push(self.dom_cell_handle(cell)?);
            }
        }
        Ok(handles)
    }

    /// "Converting nodes into a node", WHATWG DOM §4.4.
    ///
    /// One argument is returned as that node (a string becomes one new `Text`);
    /// zero or several arguments are appended in order to a fresh
    /// `DocumentFragment`, which also moves any that are already in the tree so
    /// the insertion point is measured after the move. An empty fragment
    /// pre-inserts nothing, which is the zero-argument no-op.
    fn dom_convert_nodes(&mut self, args: &[Val<'gc>], document: u64) -> Result<u64, Fail<'gc>> {
        if let [single] = args {
            let node = self.dom_node_or_text(*single, document)?;
            return self.dom_adopt_into_parent(document, node);
        }
        let fragment = self.dom_host_call(|host| host.create_document_fragment_in(document))?;
        for value in args {
            let node = self.dom_node_or_text(*value, document)?;
            let node = self.dom_adopt_into_parent(fragment, node)?;
            self.dom_host_call(|host| host.append_child(fragment, node))?;
        }
        Ok(fragment)
    }

    /// The first preceding sibling of `handle` that is not in `excluded`.
    fn dom_viable_previous_sibling(
        &mut self,
        handle: u64,
        excluded: &[u64],
    ) -> Result<Option<u64>, Fail<'gc>> {
        let mut cursor = self.dom_host_call(|host| host.previous_sibling(handle))?;
        while let Some(sibling) = cursor {
            if !excluded.contains(&sibling) {
                return Ok(Some(sibling));
            }
            cursor = self.dom_host_call(|host| host.previous_sibling(sibling))?;
        }
        Ok(None)
    }

    /// The first following sibling of `handle` that is not in `excluded`.
    fn dom_viable_next_sibling(
        &mut self,
        handle: u64,
        excluded: &[u64],
    ) -> Result<Option<u64>, Fail<'gc>> {
        let mut cursor = self.dom_host_call(|host| host.next_sibling(handle))?;
        while let Some(sibling) = cursor {
            if !excluded.contains(&sibling) {
                return Ok(Some(sibling));
            }
            cursor = self.dom_host_call(|host| host.next_sibling(sibling))?;
        }
        Ok(None)
    }

    /// `ChildNode.before(...nodes)`, WHATWG DOM §4.2.4.
    pub(crate) fn dom_before(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_child_node_handle(this)?;
        let Some(parent) = self.dom_host_call(|host| host.parent(handle))? else {
            return Ok(Val::undef());
        };
        let excluded = self.dom_argument_node_handles(args)?;
        let viable = self.dom_viable_previous_sibling(handle, &excluded)?;
        let document = self.dom_document_of(parent)?;
        let node = self.dom_convert_nodes(args, document)?;
        let reference = match viable {
            Some(sibling) => self.dom_host_call(|host| host.next_sibling(sibling))?,
            None => self.dom_host_call(|host| host.first_child(parent))?,
        };
        let roots = self.dom_mutation_inserted_roots(node)?;
        self.dom_host_call(|host| host.insert_before(parent, node, reference))?;
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    /// `ChildNode.after(...nodes)`, WHATWG DOM §4.2.4.
    pub(crate) fn dom_after(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_child_node_handle(this)?;
        let Some(parent) = self.dom_host_call(|host| host.parent(handle))? else {
            return Ok(Val::undef());
        };
        let excluded = self.dom_argument_node_handles(args)?;
        let viable = self.dom_viable_next_sibling(handle, &excluded)?;
        let document = self.dom_document_of(parent)?;
        let node = self.dom_convert_nodes(args, document)?;
        let roots = self.dom_mutation_inserted_roots(node)?;
        self.dom_host_call(|host| host.insert_before(parent, node, viable))?;
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    /// `ChildNode.replaceWith(...nodes)`, WHATWG DOM §4.2.4.
    ///
    /// The parent is re-checked after conversion: when the receiver itself is one
    /// of the arguments it has moved into the temporary fragment, so the
    /// pre-insert branch runs instead of the replace branch.
    pub(crate) fn dom_replace_with(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_child_node_handle(this)?;
        let Some(parent) = self.dom_host_call(|host| host.parent(handle))? else {
            return Ok(Val::undef());
        };
        let excluded = self.dom_argument_node_handles(args)?;
        let viable = self.dom_viable_next_sibling(handle, &excluded)?;
        let document = self.dom_document_of(parent)?;
        let node = self.dom_convert_nodes(args, document)?;
        let inserted_roots = self.dom_mutation_inserted_roots(node)?;
        let mut roots = Vec::with_capacity(inserted_roots.len() + 1);
        if self.dom_host_call(|host| host.parent(handle))? == Some(parent) {
            self.dom_pre_remove_node(handle)?;
            self.dom_host_call(|host| host.replace_child(parent, node, handle))?;
            // The removal runs before the replacement is inserted; queue the
            // disconnected reaction root first to preserve CEReactions order.
            roots.push(handle);
        } else {
            self.dom_host_call(|host| host.insert_before(parent, node, viable))?;
        }
        roots.extend(inserted_roots);
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    /// `HTMLDialogElement.open` getter (WHATWG HTML §4.11): whether the
    /// null-namespace `open` content attribute is present. A namespaced
    /// `open` never opens the dialog.
    pub(crate) fn dom_dialog_open(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let open = self.dom_host_call(|host| host.has_attribute_ns(element, None, "open"))?;
        Ok(Val::bool(open))
    }

    /// `HTMLDialogElement.open` setter: boolean reflection of the `open`
    /// content attribute.
    pub(crate) fn dom_set_dialog_open(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let open = self.to_boolean(value)?;
        if open {
            self.dom_host_call(|host| host.set_attribute_ns(element, None, "open", ""))?;
        } else {
            self.dom_host_call(|host| host.remove_attribute_ns(element, None, "open"))?;
        }
        Ok(Val::undef())
    }

    /// `HTMLIFrameElement.src` getter (WHATWG HTML §4.8): the null-namespace
    /// `src` content attribute, or the empty string when absent.
    pub(crate) fn dom_iframe_src(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let src = self
            .dom_host_call(|host| host.get_attribute_ns(element, None, "src"))?
            .unwrap_or_default();
        self.new_string(&src)
    }

    /// `HTMLIFrameElement.src` setter: reflects the `src` content attribute.
    pub(crate) fn dom_set_iframe_src(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let src = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute_ns(element, None, "src", &src))?;
        Ok(Val::undef())
    }

    /// Document base URL for `document` (WHATWG HTML §2.5.1.2).
    pub(crate) fn dom_document_base_url(
        &mut self,
        document: u64,
        ignore_base_elements: bool,
    ) -> Result<ae_url::Url, Fail<'gc>> {
        let fallback = self.nav_current_url()?;
        if ignore_base_elements {
            return Ok(fallback);
        }
        if let Some(cached) = self.dom_host_call_raw(|host| host.document_base_href(document))? {
            if let Some(raw) = cached
                && let Ok(resolved) = ae_url::Url::parse_with_base(&raw, Some(&fallback))
            {
                return Ok(resolved);
            }
            return Ok(fallback);
        }
        for base_el in self.dom_host_call(|host| host.get_elements_by_tag_name(document, "base"))? {
            if self
                .dom_host_call(|host| host.namespace_uri(base_el))?
                .as_deref()
                != Some(HTML_NAMESPACE_URI)
            {
                continue;
            }
            if let Some(raw) =
                self.dom_host_call(|host| host.get_attribute_ns(base_el, None, "href"))?
            {
                if let Ok(resolved) = ae_url::Url::parse_with_base(&raw, Some(&fallback)) {
                    return Ok(resolved);
                }
                return Ok(fallback);
            }
        }
        Ok(fallback)
    }

    /// `HTMLAnchorElement.href` / `HTMLAreaElement.href` / `HTMLLinkElement.href` /
    /// `HTMLBaseElement.href` getter (WHATWG HTML §4.6.3, §4.2.4, §4.2.3).
    pub(crate) fn dom_hyperlink_href(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let local = self.dom_host_call(|host| host.local_name(element))?;
        let ns = self.dom_host_call(|host| host.namespace_uri(element))?;
        if ns.as_deref() != Some(HTML_NAMESPACE_URI)
            || !matches!(local.as_str(), "a" | "area" | "link" | "base")
        {
            return Err(self.type_error("Illegal invocation"));
        }
        let is_base = local == "base";
        let raw = self.dom_host_call(|host| host.get_attribute_ns(element, None, "href"))?;
        let Some(raw) = raw else {
            if is_base {
                let document = self.dom_document_of(element)?;
                let base_url = self.dom_document_base_url(document, true)?;
                return self.new_string(&base_url.href());
            }
            return self.new_string("");
        };
        let document = self.dom_document_of(element)?;
        let base_url = self.dom_document_base_url(document, is_base)?;
        match ae_url::Url::parse_with_base(&raw, Some(&base_url)) {
            Ok(url) => self.new_string(&url.href()),
            Err(_) => self.new_string(&raw),
        }
    }

    /// `href` setter for `a` / `area` / `link` / `base`.
    pub(crate) fn dom_set_hyperlink_href(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let local = self.dom_host_call(|host| host.local_name(element))?;
        let ns = self.dom_host_call(|host| host.namespace_uri(element))?;
        if ns.as_deref() != Some(HTML_NAMESPACE_URI)
            || !matches!(local.as_str(), "a" | "area" | "link" | "base")
        {
            return Err(self.type_error("Illegal invocation"));
        }
        let href = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute_ns(element, None, "href", &href))?;
        Ok(Val::undef())
    }

    fn dom_hyperlink_utils_url(
        &mut self,
        this: Val<'gc>,
    ) -> Result<(u64, Option<ae_url::Url>), Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let local = self.dom_host_call(|host| host.local_name(element))?;
        let ns = self.dom_host_call(|host| host.namespace_uri(element))?;
        if ns.as_deref() != Some(HTML_NAMESPACE_URI) || !matches!(local.as_str(), "a" | "area") {
            return Err(self.type_error("Illegal invocation"));
        }
        let Some(raw) = self.dom_host_call(|host| host.get_attribute_ns(element, None, "href"))?
        else {
            return Ok((element, None));
        };
        let document = self.dom_document_of(element)?;
        let base_url = self.dom_document_base_url(document, false)?;
        let parsed = ae_url::Url::parse_with_base(&raw, Some(&base_url)).ok();
        Ok((element, parsed))
    }

    /// `HTMLHyperlinkElementUtils` component getters (WHATWG HTML §4.6.4).
    pub(crate) fn dom_hyperlink_part(
        &mut self,
        this: Val<'gc>,
        part: super::web_url::UrlPart,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, parsed) = self.dom_hyperlink_utils_url(this)?;
        let Some(url) = parsed else {
            return self.new_string(if part == super::web_url::UrlPart::Protocol {
                ":"
            } else {
                ""
            });
        };
        let text = Self::url_part_string(&url, part)?;
        self.new_string(&text)
    }

    /// `HTMLHyperlinkElementUtils` component setters (WHATWG HTML §4.6.4).
    pub(crate) fn dom_set_hyperlink_part(
        &mut self,
        this: Val<'gc>,
        part: super::web_url::UrlPart,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (element, parsed) = self.dom_hyperlink_utils_url(this)?;
        let text = self.to_string(value)?;
        let Some(mut url) = parsed else {
            return Ok(Val::undef());
        };
        Self::apply_url_part_mutation(&mut url, part, &text)?;
        let href = url.href();
        self.dom_host_call(|host| host.set_attribute_ns(element, None, "href", &href))?;
        Ok(Val::undef())
    }

    /// String reflection of one null-namespace content attribute, with the
    /// empty string when absent (WHATWG HTML §2.6.4, `[CEReactions]`
    /// reflection).
    pub(crate) fn dom_string_attribute(
        &mut self,
        this: Val<'gc>,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let value = self
            .dom_host_call(|host| host.get_attribute_ns(element, None, name))?
            .unwrap_or_default();
        self.new_string(&value)
    }

    /// Sets one null-namespace content attribute from a string value.
    pub(crate) fn dom_set_string_attribute(
        &mut self,
        this: Val<'gc>,
        name: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute_ns(element, None, name, &text))?;
        Ok(Val::undef())
    }

    /// Unsigned-long reflection of a dimension attribute: the parsed
    /// non-negative integer, or 0 when absent or invalid (WHATWG HTML §2.6.4).
    pub(crate) fn dom_unsigned_attribute(
        &mut self,
        this: Val<'gc>,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let raw = self
            .dom_host_call(|host| host.get_attribute_ns(element, None, name))?
            .unwrap_or_default();
        let value = raw.trim().parse::<u32>().ok().map_or(0.0, f64::from);
        Ok(Val::number(value))
    }

    /// Stores an unsigned-long value as its decimal attribute string.
    pub(crate) fn dom_set_unsigned_attribute(
        &mut self,
        this: Val<'gc>,
        name: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let number = self.to_number(value)?;
        // Web IDL `unsigned long` conversion: truncate, then reduce modulo
        // 2^32 (a negative value wraps, it does not clamp).
        let clamped = if number.is_finite() {
            let modulus = 4_294_967_296.0_f64;
            let mut reduced = number.trunc() % modulus;
            if reduced < 0.0 {
                reduced += modulus;
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let narrowed = reduced as u32;
            narrowed
        } else {
            0
        };
        self.dom_host_call(|host| {
            host.set_attribute_ns(element, None, name, &clamped.to_string())
        })?;
        Ok(Val::undef())
    }

    /// `HTMLObjectElement.data` getter (WHATWG HTML §4.8.7): reflects the `data` attribute.
    pub(crate) fn dom_object_data(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let data = self
            .dom_host_call(|host| host.get_attribute_ns(element, None, "data"))?
            .unwrap_or_default();
        self.new_string(&data)
    }

    /// `HTMLObjectElement.data` setter (WHATWG HTML §4.8.7): reflects the `data` attribute.
    pub(crate) fn dom_set_object_data(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let data = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute_ns(element, None, "data", &data))?;
        Ok(Val::undef())
    }

    /// Brand-checks an `HTMLIFrameElement` or `HTMLObjectElement` receiver.
    fn dom_frame_owner_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let ns = self.dom_host_call(|host| host.namespace_uri(element))?;
        let local = self.dom_host_call(|host| host.local_name(element))?;
        if ns.as_deref() != Some(HTML_NAMESPACE_URI)
            || !matches!(local.as_str(), "iframe" | "object")
        {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(element)
    }

    /// `HTMLIFrameElement.contentDocument` / `HTMLObjectElement.contentDocument`
    /// (WHATWG HTML §4.8.5 and §4.8.7).
    pub(crate) fn dom_content_document(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_frame_owner_handle(this)?;
        match self.dom_host_call(|host| host.content_document(element))? {
            Some(doc_handle) => self.dom_wrap(doc_handle),
            None => Ok(Val::null()),
        }
    }

    /// `HTMLIFrameElement.contentWindow` / `HTMLObjectElement.contentWindow`
    /// (WHATWG HTML §4.8.5 and §4.8.7).
    pub(crate) fn dom_content_window(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_frame_owner_handle(this)?;
        let Some(doc_handle) = self.dom_host_call(|host| host.content_document(element))? else {
            return Ok(Val::null());
        };
        let cache_cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("w{doc_handle}");
        let cached = self.get_str(Val::from_cell(cache_cell), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let doc_val = self.dom_wrap(doc_handle)?;
        let parent_win = self.window_object()?;
        let win_val = self.new_object()?;
        let Some(win_cell) = win_val.cell else {
            return Err(host("window proxy object missing cell"));
        };
        self.def_val(
            win_cell,
            &PKey::Str("document".into()),
            doc_val,
            false,
            true,
            true,
        )?;
        self.def_val(
            win_cell,
            &PKey::Str("window".into()),
            win_val,
            false,
            true,
            true,
        )?;
        self.def_val(
            win_cell,
            &PKey::Str("self".into()),
            win_val,
            false,
            true,
            true,
        )?;
        self.def_val(
            win_cell,
            &PKey::Str("parent".into()),
            parent_win,
            false,
            true,
            true,
        )?;
        self.def_val(
            win_cell,
            &PKey::Str("top".into()),
            parent_win,
            false,
            true,
            true,
        )?;
        self.def_val(
            cache_cell,
            &PKey::Str(key.into()),
            win_val,
            true,
            false,
            false,
        )?;
        Ok(win_val)
    }

    /// Window-linked event handler content attributes shared by
    /// `HTMLBodyElement`, `HTMLFrameSetElement`, and `Window` (WHATWG HTML
    /// §7.4.1, body/frameset event handler content attributes forward to the
    /// window). Only these six are modelled.
    const BODY_HANDLER_ATTRS: [&'static str; 6] = [
        "onblur", "onerror", "onfocus", "onload", "onscroll", "onresize",
    ];

    /// The hidden window slot holding one handler function, if any.
    fn dom_handler_slot(index: usize) -> String {
        format!("\0handler:{index}")
    }

    /// Brand-checks an event-handler receiver: the realm global or an element
    /// wrapper (the accessors live on body/frameset prototypes and the
    /// window itself).
    fn dom_handler_receiver(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let window = self.window_object()?;
        if self.is_nullish(this) || self.same_value(this, window)? {
            return Ok(());
        }
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? == KIND_DOM_NODE {
            return Ok(());
        }
        Err(self.type_error("Illegal invocation"))
    }

    /// Reads the window's handler slot: the stored function, else `null`.
    fn dom_handler_get_at(&mut self, index: usize) -> Result<Val<'gc>, Fail<'gc>> {
        let window = self.window_object()?;
        let value = self.get_str(window, &Self::dom_handler_slot(index))?;
        if self.is_undefined(value) || self.is_null(value) {
            return Ok(Val::null());
        }
        Ok(value)
    }

    /// Stores `value` (or clears) in the window's handler slot and syncs the
    /// window's active IDL listener record so `window.dispatchEvent(...)`
    /// invokes `window.onload` / `window.onresize` / etc. in registration order.
    fn dom_handler_store_at(&mut self, value: Val<'gc>, index: usize) -> Result<(), Fail<'gc>> {
        let window = self.window_object()?;
        let cell = window.cell.ok_or_else(|| host("window lost its global"))?;
        self.def_val(
            cell,
            &PKey::Str(Self::dom_handler_slot(index).into()),
            value,
            true,
            false,
            true,
        )?;
        let type_name = &Self::BODY_HANDLER_ATTRS[index][2..];
        if self.is_callable(value)? {
            self.dom_activate_or_update_idl_handler(
                super::window_event::WINDOW_TARGET_KEY,
                type_name,
                value,
            )?;
        } else {
            self.dom_deactivate_idl_handler(super::window_event::WINDOW_TARGET_KEY, type_name)?;
        }
        Ok(())
    }

    /// Compiles an event-handler body to `function(event){ body }` in global
    /// scope, or `None` when it does not parse (a body that never compiles
    /// leaves the handler `null`).
    ///
    /// Spec: WHATWG HTML §8.1.8.1. [`super::dom_event`] uses this for an
    /// element's `on<type>` content attribute; [`Self::dom_forward_body_handler`]
    /// uses it for the window-linked `body`/`frameset` attributes. The body goes
    /// through the `Function`-constructor machinery, whose Dynamic Function
    /// compilation closes over the realm global and needs no calling frame — a
    /// host-fired dispatch compiles a handler before any frame exists, where
    /// `eval` would have nothing to evaluate against.
    pub(crate) fn dom_compile_handler(
        &mut self,
        body: &str,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if !self.code_policy.handlers {
            return Ok(None);
        }
        let parameter = self.new_string("event")?;
        let source = self.new_string(body)?;
        match self.compile_dynamic_function(
            &[parameter, source],
            false,
            false,
            Val::undef(),
            Val::undef(),
            false,
        ) {
            Ok(function) => Ok(Some(function)),
            // A parse or compile failure is not an event: the spec reports it
            // to the global error handler and leaves the handler null.
            Err(Fail::Throw(_)) => Ok(None),
            Err(fail) => Err(fail),
        }
    }

    /// `on*` getter for body/frameset/window (index into
    /// [`Self::BODY_HANDLER_ATTRS`]).
    pub(crate) fn dom_event_handler_get(
        &mut self,
        this: Val<'gc>,
        index: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_handler_receiver(this)?;
        self.dom_handler_get_at(index)
    }

    /// `on*` setter: a callable is stored on the window slot (shared by the
    /// element and window views); anything else, including strings, clears
    /// the slot without compiling.
    pub(crate) fn dom_event_handler_set(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        index: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_handler_receiver(this)?;
        if self.is_callable(value)? {
            self.dom_handler_store_at(value, index)?;
        } else {
            self.dom_handler_store_at(Val::null(), index)?;
        }
        Ok(Val::undef())
    }

    /// Routes a `body`/`frameset` event-handler content-attribute write to the
    /// window slot: compiling on set, clearing on remove. Only the six
    /// modelled attributes in the HTML namespace forward; namespaced
    /// lookalikes never do. Called from the `setAttribute`/`removeAttribute`
    /// natives after the host write succeeds.
    pub(super) fn dom_forward_body_handler(
        &mut self,
        element: u64,
        name: &str,
        value: Option<&str>,
    ) -> Result<(), Fail<'gc>> {
        let Some(index) = Self::BODY_HANDLER_ATTRS
            .iter()
            .position(|attr| *attr == name)
        else {
            return Ok(());
        };
        let local = self.dom_host_call(|host| host.local_name(element))?;
        if local != "body" && local != "frameset" {
            return Ok(());
        }
        let namespace = self.dom_host_call(|host| host.namespace_uri(element))?;
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Ok(());
        }
        match value {
            Some(body) => match self.dom_compile_handler(body)? {
                Some(function) => self.dom_handler_store_at(function, index),
                None => self.dom_handler_store_at(Val::null(), index),
            },
            None => self.dom_handler_store_at(Val::null(), index),
        }
    }

    /// `Element.classList`, and the associated `DOMTokenList` identity.
    ///
    /// Spec: WHATWG DOM §4.6 and §7.1. `classList` is `[SameObject]`, so the
    /// wrapper is cached by element handle in a hidden root exactly like node
    /// wrappers. The token set is not stored: every member reads the `class`
    /// attribute, so the object reflects tree mutations made through any path.
    pub(crate) fn dom_class_list(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        self.dom_token_list_for(element, 0)
    }

    /// A `[SameObject]` `DOMTokenList` for `element` over the content
    /// attribute selected by `attr_index` (see [`Self::TOKEN_LIST_ATTRS`]).
    ///
    /// Spec: WHATWG DOM §7.1. The wrapper holds only the element handle and
    /// the discriminant; every read is live, so the object reflects tree
    /// mutations made through any path.
    fn dom_token_list_for(
        &mut self,
        element: u64,
        attr_index: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let attr = Self::TOKEN_LIST_ATTRS
            .get(attr_index)
            .copied()
            .ok_or_else(|| host("unknown DOMTokenList attribute"))?;
        let _ = attr;
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_TOKEN_LIST_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("t{element}:{attr_index}");
        let cached = self.get_str(Val::from_cell(cache), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_TOKEN_LIST_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_TOKEN_LIST);
            cell.set_proto(token.field(proto));
            cell.set_text(element.to_string());
            cell.set_primitive_id(attr_index as u32);
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(cache, &PKey::Str(key.into()), value, true, false, false)?;
        Ok(value)
    }

    /// The `(localName, namespace)` support rule for the `relList`/`sizes`/
    /// `sandbox`/`htmlFor` reflections (WHATWG HTML §4.6): `relList` serves
    /// `a`/`area`/`link` in the HTML namespace plus `a` in the SVG and MathML
    /// namespaces; `htmlFor` serves `output`, `sandbox` serves `iframe`, and
    /// `sizes` serves `link`, all in the HTML namespace only.
    fn dom_token_list_supported(
        &mut self,
        element: u64,
        attr_index: usize,
    ) -> Result<bool, Fail<'gc>> {
        let local_name = self.dom_host_call(|host| host.local_name(element))?;
        let namespace = self.dom_host_call(|host| host.namespace_uri(element))?;
        let is_html = namespace.as_deref() == Some(HTML_NAMESPACE_URI);
        Ok(match attr_index {
            1 => {
                (local_name == "a"
                    && matches!(
                        namespace.as_deref(),
                        Some(SVG_NAMESPACE_URI | MATHML_NAMESPACE_URI)
                    ))
                    || (is_html && matches!(local_name.as_str(), "a" | "area" | "form" | "link"))
            }
            2 => is_html && local_name == "link",
            3 => is_html && local_name == "iframe",
            4 => is_html && local_name == "output",
            6 => is_html && matches!(local_name.as_str(), "link" | "script" | "style"),
            _ => true,
        })
    }

    /// `Element.relList` (WHATWG HTML §4.6): the `rel` tokens, or `undefined`
    /// outside the supported (namespace, local name) pairs.
    pub(crate) fn dom_rel_list(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        if !self.dom_token_list_supported(element, 1)? {
            return Ok(Val::undef());
        }
        self.dom_token_list_for(element, 1)
    }

    /// `Element.sizes` (WHATWG HTML §4.6): the `sizes` tokens of an HTML
    /// `link`, else `undefined`.
    pub(crate) fn dom_sizes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        if !self.dom_token_list_supported(element, 2)? {
            return Ok(Val::undef());
        }
        self.dom_token_list_for(element, 2)
    }

    /// `Element.sandbox` (WHATWG HTML §4.6): the `sandbox` tokens of an HTML
    /// `iframe`, else `undefined`.
    pub(crate) fn dom_sandbox(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        if !self.dom_token_list_supported(element, 3)? {
            return Ok(Val::undef());
        }
        self.dom_token_list_for(element, 3)
    }

    /// `Element.htmlFor` (WHATWG HTML §4.6): the `for` tokens of an HTML
    /// `output`, else `undefined`.
    pub(crate) fn dom_html_for(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        if !self.dom_token_list_supported(element, 4)? {
            return Ok(Val::undef());
        }
        self.dom_token_list_for(element, 4)
    }

    /// `blocking` DOMTokenList reflection (WHATWG HTML §4.6): the `blocking`
    /// tokens of an HTML `link`, `script`, or `style` element.
    pub(crate) fn dom_blocking(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        if !self.dom_token_list_supported(element, 6)? {
            return Ok(Val::undef());
        }
        self.dom_token_list_for(element, 6)
    }

    /// `Element.part` (CSS Shadow Parts §5.1): the live token list over the
    /// `part` content attribute.
    pub(crate) fn dom_part(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        self.dom_token_list_for(element, 5)
    }

    /// `Element.part` assignment: `[PutForwards=value]`, so the assigned string
    /// replaces the `part` content attribute through `part.value`.
    pub(crate) fn dom_set_part(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute(element, "part", &text))?;
        Ok(Val::undef())
    }

    /// `Element.classList` assignment: `[PutForwards=value]`, so assigning the
    /// string `"a b"` behaves as `element.classList.value = "a b"`.
    pub(crate) fn dom_set_class_list(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_class_name(element, &text))?;
        Ok(Val::undef())
    }

    /// The associated element handle of a `DOMTokenList` receiver, with the Web
    /// IDL brand check.
    fn dom_token_list_element(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_TOKEN_LIST {
            return Err(self.type_error("Illegal invocation"));
        }
        self.dom_cell_handle(cell)
    }

    /// The live token set: the associated content attribute split on ASCII
    /// whitespace, in order and without duplicates (WHATWG DOM §7.1, "ordered
    /// set parser"). `classList` reads `class`; `relList`, `sizes`,
    /// `sandbox`, and `htmlFor` read their own attribute.
    pub(crate) fn dom_live_token_set(
        &mut self,
        element: u64,
        attr: &str,
    ) -> Result<Vec<String>, Fail<'gc>> {
        let value = self
            .dom_host_call(|host| host.get_attribute(element, attr))?
            .unwrap_or_default();
        Ok(ascii_whitespace_tokens(&value))
    }

    /// The token list update steps (WHATWG DOM §7.1): serialize the ordered set
    /// back to the associated content attribute, or leave an already-absent
    /// attribute alone when the set is empty.
    fn dom_update_token_set(
        &mut self,
        element: u64,
        attr: &str,
        tokens: &[String],
    ) -> Result<(), Fail<'gc>> {
        let present = self
            .dom_host_call(|host| host.get_attribute(element, attr))?
            .is_some();
        if tokens.is_empty() && !present {
            return Ok(());
        }
        let value = tokens.join(" ");
        self.dom_host_call(|host| host.set_attribute(element, attr, &value))?;
        Ok(())
    }

    /// Token-list content attributes by wrapper discriminant: `class` plus the
    /// `relList`/`sizes`/`sandbox`/`htmlFor` attributes (WHATWG DOM §7.1,
    /// WHATWG HTML §4.6). `htmlFor` reflects the `for` content attribute.
    const TOKEN_LIST_ATTRS: [&'static str; 7] = [
        "class", "rel", "sizes", "sandbox", "for", "part", "blocking",
    ];

    /// The content attribute of a `DOMTokenList` receiver.
    fn dom_token_list_attr(&mut self, this: Val<'gc>) -> Result<&'static str, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        self.dom_token_list_attr_cell(cell)
    }

    /// The content attribute of a `DOMTokenList` cell.
    pub(crate) fn dom_token_list_attr_cell(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<&'static str, Fail<'gc>> {
        if self.kind(cell)? != KIND_DOM_TOKEN_LIST {
            return Err(self.type_error("Illegal invocation"));
        }
        let index = self.scope.get(cell).map_err(fail_gc)?.primitive_id() as usize;
        Self::TOKEN_LIST_ATTRS
            .get(index)
            .copied()
            .ok_or_else(|| host("DOMTokenList holds a corrupt attribute"))
    }

    /// Validates one `DOMTokenList` token argument.
    ///
    /// Spec: WHATWG DOM §7.1: the empty string is a `SyntaxError`, and ASCII
    /// whitespace inside a token is an `InvalidCharacterError`.
    fn dom_validate_token(&mut self, value: Val<'gc>) -> Result<String, Fail<'gc>> {
        let token = self.to_string(value)?;
        if token.is_empty() {
            return Err(self.dom_exception("SyntaxError", "The token provided must not be empty"));
        }
        if contains_ascii_whitespace(&token) {
            return Err(self.dom_exception(
                "InvalidCharacterError",
                "The token provided contains ASCII whitespace, which is not valid in tokens",
            ));
        }
        Ok(token)
    }

    /// `DOMTokenList.length`.
    pub(crate) fn dom_token_list_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let tokens = self.dom_live_token_set(element, attr)?;
        Ok(Val::number(f64::from(
            u32::try_from(tokens.len()).unwrap_or(u32::MAX),
        )))
    }

    /// `DOMTokenList.value` getter and `toString`: the attribute verbatim, with
    /// an absent attribute answering the empty string.
    pub(crate) fn dom_token_list_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        match self.dom_host_call(|host| host.get_attribute(element, attr))? {
            Some(value) => self.new_string(&value),
            None => self.new_string(""),
        }
    }

    /// `DOMTokenList.value` setter: sets the associated content attribute
    /// verbatim.
    pub(crate) fn dom_set_token_list_value(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute(element, attr, &text))?;
        Ok(Val::undef())
    }

    /// The indexed getter of `DOMTokenList` (`getter DOMString? item(unsigned long index)`).
    ///
    /// Spec: WHATWG DOM §7.1 and Web IDL §3.7.6. Only the supported property
    /// indices `0 <= index < length` answer; any other index falls through to the
    /// ordinary lookup, which is `undefined` rather than `null`.
    pub(crate) fn dom_token_list_index(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let element = self.dom_cell_handle(cell)?;
        let attr = self.dom_token_list_attr_cell(cell)?;
        let tokens = self.dom_live_token_set(element, attr)?;
        match usize::try_from(index).ok().and_then(|i| tokens.get(i)) {
            Some(token) => Ok(Some(self.new_string(token)?)),
            None => Ok(None),
        }
    }

    /// `DOMTokenList.item(index)`.
    pub(crate) fn dom_token_list_item(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let index = self.dom_unsigned_long(index)?;
        let tokens = self.dom_live_token_set(element, attr)?;
        match usize::try_from(index).ok().and_then(|i| tokens.get(i)) {
            Some(token) => self.new_string(token),
            None => Ok(Val::null()),
        }
    }

    /// `DOMTokenList.contains(token)`: no token validation in the current spec.
    pub(crate) fn dom_token_list_contains(
        &mut self,
        this: Val<'gc>,
        token: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let token = self.to_string(token)?;
        let tokens = self.dom_live_token_set(element, attr)?;
        Ok(Val::bool(tokens.contains(&token)))
    }

    /// `DOMTokenList.add(...tokens)`.
    pub(crate) fn dom_token_list_add(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let mut incoming = Vec::with_capacity(args.len());
        for value in args {
            incoming.push(self.dom_validate_token(*value)?);
        }
        let mut tokens = self.dom_live_token_set(element, attr)?;
        for token in incoming {
            if !tokens.contains(&token) {
                tokens.push(token);
            }
        }
        self.dom_update_token_set(element, attr, &tokens)?;
        Ok(Val::undef())
    }

    /// `DOMTokenList.remove(...tokens)`.
    pub(crate) fn dom_token_list_remove(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let mut remove = Vec::with_capacity(args.len());
        for value in args {
            remove.push(self.dom_validate_token(*value)?);
        }
        let mut tokens = self.dom_live_token_set(element, attr)?;
        tokens.retain(|token| !remove.iter().any(|removed| removed == token));
        self.dom_update_token_set(element, attr, &tokens)?;
        Ok(Val::undef())
    }

    /// `DOMTokenList.toggle(token, force)`.
    ///
    /// Spec: WHATWG DOM §7.1. `force` is `boolean?`: an omitted or `undefined`
    /// force toggles, `null` behaves as `false`, and a present token with `force
    /// true` returns `true` without running the update steps.
    pub(crate) fn dom_token_list_toggle(
        &mut self,
        this: Val<'gc>,
        token: Val<'gc>,
        force: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let token = self.dom_validate_token(token)?;
        let force = if self.is_undefined(force) {
            None
        } else if self.is_null(force) {
            Some(false)
        } else {
            Some(self.to_boolean(force)?)
        };
        let mut tokens = self.dom_live_token_set(element, attr)?;
        let position = tokens.iter().position(|existing| *existing == token);
        match (position, force) {
            (Some(index), None | Some(false)) => {
                tokens.remove(index);
                self.dom_update_token_set(element, attr, &tokens)?;
                Ok(Val::bool(false))
            }
            (Some(_), Some(true)) => Ok(Val::bool(true)),
            (None, None | Some(true)) => {
                tokens.push(token);
                self.dom_update_token_set(element, attr, &tokens)?;
                Ok(Val::bool(true))
            }
            (None, Some(false)) => Ok(Val::bool(false)),
        }
    }

    /// `DOMTokenList.replace(token, newToken)`.
    ///
    /// Spec: WHATWG DOM §7.1. Both tokens are validated before either whitespace
    /// check so `replace(" ", "")` is a `SyntaxError`, matching the required
    /// "either is the empty string" ordering.
    pub(crate) fn dom_token_list_replace(
        &mut self,
        this: Val<'gc>,
        token: Val<'gc>,
        new_token: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let token = self.to_string(token)?;
        let new_token = self.to_string(new_token)?;
        if token.is_empty() || new_token.is_empty() {
            return Err(self.dom_exception("SyntaxError", "The token provided must not be empty"));
        }
        if contains_ascii_whitespace(&token) || contains_ascii_whitespace(&new_token) {
            return Err(self.dom_exception(
                "InvalidCharacterError",
                "The token provided contains ASCII whitespace, which is not valid in tokens",
            ));
        }
        let mut tokens = self.dom_live_token_set(element, attr)?;
        // WHATWG DOM §7.1 step 3: a token that is not in the token set is a
        // no-op, even when the replacement is present.
        if !tokens.contains(&token) {
            return Ok(Val::bool(false));
        }
        // WHATWG DOM §7.1 "replace within" (WHATWG Infra §5.2): the replacement
        // takes the position of the first instance of *either* token, and every
        // other instance of either token is dropped. So replacing `c` with `a`
        // in "a b c" leaves "a b", not "a b a".
        let Some(position) = tokens
            .iter()
            .position(|existing| *existing == token || *existing == new_token)
        else {
            return Ok(Val::bool(false));
        };
        let before = tokens[..position]
            .iter()
            .filter(|existing| **existing != token && **existing != new_token)
            .count();
        tokens.retain(|existing| *existing != token && *existing != new_token);
        tokens.insert(before, new_token);
        self.dom_update_token_set(element, attr, &tokens)?;
        Ok(Val::bool(true))
    }

    /// `DOMTokenList.supports(token)` (WHATWG DOM §7.1; supported tokens per
    /// WHATWG HTML §4.6.6 and §4.8.5).
    pub(crate) fn dom_token_list_supports(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let Some(&raw_token) = args.first() else {
            return Err(self.type_error("DOMTokenList.supports requires 1 argument"));
        };
        let ns = self.dom_host_call(|host| host.namespace_uri(element))?;
        let local = self.dom_host_call(|host| host.local_name(element))?;
        let supported: Option<&[&str]> = if ns.as_deref() == Some(HTML_NAMESPACE_URI) {
            match (local.as_str(), attr) {
                ("link", "rel") => Some(&[
                    "alternate",
                    "canonical",
                    "compression-dictionary",
                    "dns-prefetch",
                    "expect",
                    "icon",
                    "manifest",
                    "modulepreload",
                    "next",
                    "pingback",
                    "preconnect",
                    "prefetch",
                    "preload",
                    "prev",
                    "search",
                    "stylesheet",
                ]),
                ("a" | "area", "rel") => Some(&[
                    "alternate",
                    "author",
                    "bookmark",
                    "external",
                    "help",
                    "license",
                    "next",
                    "nofollow",
                    "noopener",
                    "noreferrer",
                    "opener",
                    "prev",
                    "privacy-policy",
                    "search",
                    "tag",
                    "terms-of-service",
                ]),
                ("form", "rel") => Some(&[
                    "external",
                    "help",
                    "license",
                    "next",
                    "nofollow",
                    "noopener",
                    "noreferrer",
                    "opener",
                    "prev",
                    "search",
                ]),
                ("link" | "script" | "style", "blocking") => Some(&["render"]),
                ("iframe", "sandbox") => Some(&[
                    "allow-downloads",
                    "allow-forms",
                    "allow-modals",
                    "allow-orientation-lock",
                    "allow-pointer-lock",
                    "allow-popups",
                    "allow-popups-to-escape-sandbox",
                    "allow-presentation",
                    "allow-same-origin",
                    "allow-scripts",
                    "allow-top-navigation",
                    "allow-top-navigation-by-user-activation",
                    "allow-top-navigation-to-custom-protocols",
                ]),
                _ => None,
            }
        } else {
            None
        };
        let Some(tokens) = supported else {
            return Err(self.type_error(&format!(
                "DOMTokenList has no supported tokens for attribute '{attr}'"
            )));
        };
        let token = self.to_string(raw_token)?.to_ascii_lowercase();
        Ok(Val::bool(tokens.contains(&token.as_str())))
    }

    /// `DOMTokenList.forEach(callback, thisArg)` (WHATWG Web IDL §3.7.4).
    pub(crate) fn dom_token_list_for_each(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        if !self.is_callable(callback)? {
            return Err(self.type_error("DOMTokenList.forEach callback is not callable"));
        }
        let tokens = self.dom_live_token_set(element, attr)?;
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let callback_root = vm.root_native(callback);
            let this_arg_root = vm.root_native(this_arg);
            for (index, token) in tokens.iter().enumerate() {
                let value = vm.new_string(token)?;
                let index = Val::number(f64::from(u32::try_from(index).unwrap_or(u32::MAX)));
                vm.call_value(
                    callback_root.get(vm),
                    this_arg_root.get(vm),
                    &[value, index, this_root.get(vm)],
                    CallMode::Call,
                )?;
            }
            Ok(Val::undef())
        })
    }

    /// `DOMTokenList.prototype.values`/`keys`/`entries`/`@@iterator`.
    ///
    /// The interface is iterable, so the snapshot is an ordinary array and the
    /// result is that array's own iterator method (WHATWG DOM §7.1, Web IDL
    /// §3.7.5).
    pub(crate) fn dom_token_list_iterator(
        &mut self,
        this: Val<'gc>,
        method: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let tokens = self.dom_live_token_set(element, attr)?;
        let snapshot = self.new_array()?;
        for (index, token) in tokens.iter().enumerate() {
            let value = self.new_string(token)?;
            self.set_str(snapshot, &index.to_string(), value, false)?;
        }
        let next = self.get_str(snapshot, method)?;
        self.call_value(next, snapshot, &[], CallMode::Call)
    }

    /// `Document.implementation`, `[SameObject]` (WHATWG DOM §4.7).
    ///
    /// Every `Document` has its own implementation object; the realm document's
    /// install-time instance is cached under the document handle, and a document
    /// that `DOMParser`/`createHTMLDocument` adds gets one on first access. Its
    /// cell carries the document handle so `createDocumentType` can create the
    /// doctype in the same document.
    pub(crate) fn dom_implementation(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let cache_cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("i{document}");
        let cached = self.get_str(Val::from_cell(cache_cell), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_IMPLEMENTATION_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut implementation = JsCell::blank(KIND_DOM_IMPLEMENTATION);
            implementation.set_proto(token.field(proto));
            implementation.set_text(document.to_string());
            implementation
        })?;
        let value = Val::from_cell(cell);
        self.def_val(
            cache_cell,
            &PKey::Str(key.into()),
            value,
            true,
            false,
            false,
        )?;
        Ok(value)
    }

    /// The `DOMImplementation` brand check and its document handle.
    ///
    /// Spec: WHATWG DOM §4.7. The cell's text is the owning `Document`'s node
    /// handle, so a doctype created through this interface lands in that document.
    fn dom_implementation_cell(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_IMPLEMENTATION {
            return Err(self.type_error("Illegal invocation"));
        }
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        text.parse::<u64>()
            .map_err(|_| host("DOMImplementation holds a corrupt document handle"))
    }

    /// `DOMImplementation.hasFeature(feature, version)`.
    ///
    /// Spec: WHATWG DOM §4.7 returns `true` unconditionally: the legacy
    /// `hasFeature` result is always true, and both arguments are ignored.
    pub(crate) fn dom_has_feature(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_implementation_cell(this)?;
        Ok(Val::bool(true))
    }

    /// `DOMImplementation.createDocumentType(name, publicId, systemId)`.
    pub(crate) fn dom_implementation_create_document_type(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        public_id: Val<'gc>,
        system_id: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_implementation_cell(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let name = self.to_string(name)?;
        let public_id = self.dom_optional_string(public_id)?;
        let system_id = self.dom_optional_string(system_id)?;
        let handle = self.dom_host_call(|host| {
            host.create_document_type_in(document, &name, &public_id, &system_id)
        })?;
        self.dom_wrap(handle)
    }

    /// `DOMImplementation.createDocument(namespace, qualifiedName, doctype)`.
    ///
    /// Spec: WHATWG DOM §4.5.1. `namespace` is nullable (`null`/`undefined`
    /// mean the null namespace); `qualifiedName` is
    /// `LegacyNullToEmptyString`; `doctype` is nullable and, when given, must
    /// be a branded wrapper whose data the host recreates in the new
    /// document. The result wraps with the `XMLDocument` prototype. Web IDL
    /// still checks required arguments first, so fewer than two arguments is
    /// a `TypeError`, not a host error.
    pub(crate) fn dom_implementation_multi_document(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        qualified_name: Val<'gc>,
        doctype: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_implementation_cell(this)?;
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let namespace = if self.is_null(namespace) || self.is_undefined(namespace) {
            None
        } else {
            Some(self.to_string(namespace)?)
        };
        let qualified_name = if self.is_null(qualified_name) || self.is_undefined(qualified_name) {
            String::new()
        } else {
            self.to_string(qualified_name)?
        };
        let doctype = if self.is_null(doctype) || self.is_undefined(doctype) {
            None
        } else {
            Some(self.dom_node_argument(doctype)?)
        };
        let handle = self.dom_host_call(|host| {
            host.create_document(namespace.as_deref(), &qualified_name, doctype)
        })?;
        self.dom_wrap_xml_document(handle)
    }

    /// Wraps `handle` with the `XMLDocument` prototype (WHATWG DOM §4.5,
    /// `createDocument` results).
    ///
    /// The wrapper shares the node cache with [`Self::dom_wrap`]: the first
    /// wrap of a handle wins, so `document === node.ownerDocument` keeps
    /// holding inside documents created by `createDocument`.
    pub(crate) fn dom_wrap_xml_document(&mut self, handle: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let cache_cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("n{handle}");
        let cached = self.get_str(Val::from_cell(cache_cell), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_XML_DOCUMENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_NODE);
            cell.set_proto(token.field(proto));
            cell.set_text(handle.to_string());
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(
            cache_cell,
            &PKey::Str(key.into()),
            value,
            true,
            false,
            false,
        )?;
        Ok(value)
    }

    /// `DOMImplementation.createHTMLDocument(title)`.
    ///
    /// Spec: WHATWG DOM §4.7. Returns a new `text/html` document with an
    /// `html`/`head`/`body` skeleton and, when `title` was given (even as the
    /// empty string), a `title` child of `head` carrying it. An omitted or
    /// explicitly `undefined` title adds no element.
    pub(crate) fn dom_implementation_create_html_document(
        &mut self,
        this: Val<'gc>,
        title: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_implementation_cell(this)?;
        let title = if arg_count == 0 || self.is_undefined(title) {
            None
        } else {
            Some(self.to_string(title)?)
        };
        let handle = self.dom_host_call(|host| host.create_html_document(title.as_deref()))?;
        self.dom_wrap(handle)
    }

    /// `new Document()` (WHATWG DOM §4.5).
    ///
    /// Creates an empty XML document with no browsing context: no doctype, no
    /// document element, `contentType` `"application/xml"`, and case-sensitive
    /// `createElement` (the host records it as non-HTML).
    pub(crate) fn dom_document_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor Document requires 'new'"));
        }
        let handle = self.dom_host_call(|host| host.create_document(None, "", None))?;
        let document = self.dom_wrap(handle)?;
        crate::native::apply_new_target(self, document, new_target)
    }

    /// `Document.URL` (WHATWG DOM §4.5).
    ///
    /// Returns the active session history URL for the realm's primary document
    /// and `"about:blank"` for browsing-context-less documents.
    pub(crate) fn dom_document_url(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let primary = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        if document == primary {
            let url = self.nav_current_url()?;
            return self.new_string(&url.href());
        }
        self.new_string("about:blank")
    }

    /// `Document.documentURI` (WHATWG DOM §4.5). Same answer as `URL`.
    pub(crate) fn dom_document_uri(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_url(this)
    }

    /// Spec: WHATWG DOM §4.5. Only quirks documents report `BackCompat`.
    pub(crate) fn dom_document_compat_mode(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let quirks = self.dom_host_call(|host| host.document_in_quirks_mode(document))?;
        self.new_string(if quirks { "BackCompat" } else { "CSS1Compat" })
    }
}
