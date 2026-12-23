use super::*;

impl<'gc> Interp<'gc> {
    /// `Document.readyState` (WHATWG HTML §3.1.3, §13.2.7).
    ///
    /// Tracks the primary document's readiness (`"loading"` -> `"interactive"`
    /// -> `"complete"`); secondary documents (`DOMParser`, `createHTMLDocument`)
    /// report `"complete"`.
    pub(crate) fn dom_document_ready_state(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let primary = self.dom_primary_document_handle()?;
        let state = if document == primary {
            self.document_ready_state
        } else {
            "complete"
        };
        self.new_string(state)
    }

    /// `Document.characterSet` (WHATWG DOM §4.5). The tier decodes everything
    /// as UTF-8.
    pub(crate) fn dom_document_character_set(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        self.new_string("UTF-8")
    }

    /// `Document.contentType` (WHATWG DOM §4.5). Answered from the host's
    /// per-document metadata: `"text/html"` for the realm document,
    /// `"application/xml"` for `new Document()`, and the namespace mapping
    /// of §4.5.1 for `createDocument` results.
    pub(crate) fn dom_document_content_type(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let content_type = self.dom_host_call(|host| host.document_content_type(document))?;
        self.new_string(&content_type)
    }

    /// `Document.referrer` (WHATWG HTML §3.1.3).
    pub(crate) fn dom_document_referrer(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        self.new_string("")
    }

    /// `get Document.prototype.domain` (WHATWG HTML §7.5.1).
    ///
    /// Returns the serialized host of the active document's origin, or `""` for
    /// opaque origins (such as `about:blank`) and browsing-context-less documents.
    pub(crate) fn dom_document_domain(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let primary = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        if document != primary {
            return self.new_string("");
        }
        let url = self.nav_current_url()?;
        self.new_string(&url.hostname())
    }

    /// `set Document.prototype.domain` (WHATWG HTML §7.5.1).
    ///
    /// Under modern default `Origin-Agent-Cluster` semantics, assigning
    /// `document.domain` converts the value to a string and is a no-op.
    pub(crate) fn dom_document_set_domain(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        let _ = self.to_string(value)?;
        Ok(Val::undef())
    }

    /// `Document.defaultView` (WHATWG HTML §7.3.1).
    ///
    /// Returns the active `Window` for the realm's primary document, the cached
    /// nested `contentWindow` for an attached frame document, or `null` when
    /// the document has no browsing context (e.g. `new Document()`,
    /// `DOMParser`, or `createHTMLDocument`).
    pub(crate) fn dom_document_default_view(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let primary = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        if document == primary {
            return self.window_object();
        }
        let cache_cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("w{document}");
        let cached = self.get_str(Val::from_cell(cache_cell), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        Ok(Val::null())
    }

    /// `get Document.prototype.cookie` (WHATWG HTML §3.1.3).
    pub(crate) fn dom_document_cookie(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let cookie = self.dom_host_call(|host| host.document_cookie(document))?;
        self.new_string(&cookie)
    }

    /// `set Document.prototype.cookie` (WHATWG HTML §3.1.3).
    pub(crate) fn dom_document_set_cookie(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.document_set_cookie(document, &text))?;
        Ok(Val::undef())
    }

    /// `Element.hasAttributes()` (WHATWG DOM §4.6).
    pub(crate) fn dom_has_attributes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_attribute_receiver_handle(this)?;
        let names = self.dom_host_call(|host| host.attribute_names(element))?;
        Ok(Val::bool(!names.is_empty()))
    }

    /// The insertion point of an `insertAdjacent*` call.
    ///
    /// Spec: WHATWG DOM §4.6, "insert adjacent", and DOM Parsing
    /// `insertAdjacentHTML`. The position is matched ASCII case-insensitively;
    /// any other string is a `SyntaxError`. `None` means a `beforebegin`/
    /// `afterend` call on a parentless node, whose answer is a no-op.
    fn dom_insert_adjacent_target(
        &mut self,
        element: u64,
        position: &str,
    ) -> Result<Option<(u64, Option<u64>)>, Fail<'gc>> {
        match position.to_ascii_lowercase().as_str() {
            "beforebegin" => match self.dom_host_call(|host| host.parent(element))? {
                Some(parent) => Ok(Some((parent, Some(element)))),
                None => Ok(None),
            },
            "afterbegin" => {
                let first = self.dom_host_call(|host| host.first_child(element))?;
                Ok(Some((element, first)))
            }
            "beforeend" => Ok(Some((element, None))),
            "afterend" => match self.dom_host_call(|host| host.parent(element))? {
                Some(parent) => {
                    let next = self.dom_host_call(|host| host.next_sibling(element))?;
                    Ok(Some((parent, next)))
                }
                None => Ok(None),
            },
            _ => Err(self.dom_exception(
                "SyntaxError",
                "The value provided is not one of 'beforebegin', 'afterbegin', 'beforeend', or 'afterend'",
            )),
        }
    }

    /// `Element.insertAdjacentElement(position, element)`.
    pub(crate) fn dom_insert_adjacent_element(
        &mut self,
        this: Val<'gc>,
        position: Val<'gc>,
        element: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let anchor = self.dom_element_handle(this)?;
        let position = self.to_string(position)?;
        let inserted = self.dom_node_argument(element)?;
        if self.dom_host_call(|host| host.node_type(inserted))? != NODE_TYPE_ELEMENT {
            return Err(self.type_error("parameter is not of type 'Element'"));
        }
        let Some((parent, reference)) = self.dom_insert_adjacent_target(anchor, &position)? else {
            return Ok(Val::null());
        };
        if self.dom_host_call(|host| host.parent(inserted))?.is_some() {
            self.dom_pre_remove_node(inserted)?;
        }
        let inserted = self.dom_adopt_into_parent(parent, inserted)?;
        let roots = vec![inserted];
        self.dom_host_call(|host| host.insert_before(parent, inserted, reference))?;
        let result = self.dom_wrap(inserted)?;
        self.ce_after_tree_mutation(result, &roots)
    }

    /// `Element.insertAdjacentText(position, data)`.
    pub(crate) fn dom_insert_adjacent_text(
        &mut self,
        this: Val<'gc>,
        position: Val<'gc>,
        data: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let anchor = self.dom_element_handle(this)?;
        let position = self.to_string(position)?;
        let data = self.to_string(data)?;
        let Some((parent, reference)) = self.dom_insert_adjacent_target(anchor, &position)? else {
            return Ok(Val::undef());
        };
        let document = self.dom_document_of(parent)?;
        let text = self.dom_host_call(|host| host.create_text_in(document, &data))?;
        self.dom_host_call(|host| host.insert_before(parent, text, reference))?;
        Ok(Val::undef())
    }

    /// `Element.insertAdjacentHTML(position, text)`.
    ///
    /// Spec: DOM Parsing and Serialization, `insertAdjacentHTML`. The markup is
    /// parsed in the context element's tag and namespace through the same
    /// `innerHTML` fragment parser, then the parsed children are moved into a
    /// fragment and inserted adjacent. HTML elements parse exactly; a scratch
    /// element is created through `create_element`, so a foreign-namespace or
    /// foreign-tag context approximates the parser context.
    pub(crate) fn dom_insert_adjacent_html(
        &mut self,
        this: Val<'gc>,
        position: Val<'gc>,
        text: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let anchor = self.dom_element_handle(this)?;
        let position = self.to_string(position)?;
        let html = self.to_string(text)?;
        let Some((parent, reference)) = self.dom_insert_adjacent_target(anchor, &position)? else {
            return Ok(Val::undef());
        };
        if self.dom_host_call(|host| host.node_type(parent))? == NODE_TYPE_DOCUMENT {
            return Err(self.dom_exception(
                "NoModificationAllowedError",
                "The insertion point is a document",
            ));
        }
        let context = if parent == anchor
            || self.dom_host_call(|host| host.node_type(parent))? != NODE_TYPE_ELEMENT
        {
            anchor
        } else {
            parent
        };
        let context_name = self.dom_host_call(|host| host.local_name(context))?;
        let document = self.dom_document_of(context)?;
        let scratch = self.dom_host_call(|host| host.create_element_in(document, &context_name))?;
        self.dom_host_call(|host| host.set_inner_html(scratch, &html))?;
        let fragment = self.dom_host_call(|host| host.create_document_fragment_in(document))?;
        for child in self.dom_host_call(|host| host.child_nodes(scratch))? {
            self.dom_host_call(|host| host.append_child(fragment, child))?;
        }
        let roots = self.dom_host_call(|host| host.child_nodes(fragment))?;
        self.dom_host_call(|host| host.insert_before(parent, fragment, reference))?;
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    pub(crate) fn dom_host_call<T>(
        &mut self,
        call: impl FnOnce(&mut dyn DomHost) -> Result<T, DomHostError>,
    ) -> Result<T, Fail<'gc>> {
        let value = self.dom_host_call_raw(call)?;
        self.dom_note_activity();
        self.queue_pending_stylesheet_links();
        Ok(value)
    }

    /// [`Interp::dom_host_call`] without queueing the mutation observer microtask.
    ///
    /// Notification itself must not create work, or a `takeRecords` call inside
    /// delivery would enqueue another delivery pass forever.
    pub(crate) fn dom_host_call_raw<T>(
        &mut self,
        call: impl FnOnce(&mut dyn DomHost) -> Result<T, DomHostError>,
    ) -> Result<T, Fail<'gc>> {
        let Some(dom) = self.dom_host.as_mut() else {
            return Err(host("DOM host is not installed"));
        };
        match call(dom.as_mut()) {
            Ok(value) => Ok(value),
            Err(error) => Err(self.dom_host_fail(error)),
        }
    }

    /// Queues the mutation observer microtask (WHATWG DOM §4.3, queue a mutation
    /// observer microtask) when the realm has observers.
    ///
    /// A DOM operation is a superset of the mutations that can queue a record;
    /// queuing on any operation is unobservable (a pass with no records invokes
    /// nothing) and keeps the ordering promise jobs see exact: a record queued
    /// during a script block or microtask is notified before a promise reaction
    /// queued after that operation.
    fn dom_note_activity(&mut self) {
        let Ok(observers) = self
            .scope
            .handle_from_named_root::<JsCell>(crate::native::DOM_OBSERVERS_ROOT)
        else {
            return;
        };
        let has_observers = self
            .scope
            .get(observers)
            .map(|cell| cell.length() > 0.0)
            .unwrap_or(false);
        if !has_observers
            || self
                .microtasks
                .iter()
                .any(|job| matches!(job, super::Microtask::MutationObservers))
        {
            return;
        }
        self.microtasks
            .push_back(super::Microtask::MutationObservers);
    }

    pub(super) fn dom_host_fail(&mut self, error: DomHostError) -> Fail<'gc> {
        let (name, message) = match error {
            DomHostError::TypeMismatch(message) => return self.type_error(&message),
            DomHostError::NotFound(message) => ("NotFoundError", message),
            DomHostError::HierarchyRequest(message) => ("HierarchyRequestError", message),
            DomHostError::InvalidCharacter(message) => ("InvalidCharacterError", message),
            DomHostError::Namespace(message) => ("NamespaceError", message),
            DomHostError::NotSupported(message) => ("NotSupportedError", message),
            DomHostError::IndexSize(message) => ("IndexSizeError", message),
            DomHostError::Syntax(message) => ("SyntaxError", message),
            DomHostError::InvalidNodeType(message) => ("InvalidNodeTypeError", message),
            DomHostError::WrongDocument(message) => ("WrongDocumentError", message),
            DomHostError::InvalidState(message) => ("InvalidStateError", message),
            DomHostError::Host(message) => ("UnknownError", message),
        };
        self.dom_exception(name, &message)
    }

    /// A `DOMException` with `name`.
    ///
    /// Spec: WHATWG DOM §2.9 (`DOMException` names) and WHATWG Web IDL §4.4.
    /// The instance is minted with the realm's `DOMException` prototype, so
    /// `error instanceof DOMException` and the inherited `Error` members hold.
    pub(crate) fn dom_exception(&mut self, name: &str, message: &str) -> Fail<'gc> {
        match self.dom_exception_value(name, message) {
            Ok(value) => Fail::Throw(value),
            Err(fail) => fail,
        }
    }

    /// The Web IDL metadata carried by a reflected attribute accessor function.
    fn dom_reflect_metadata(&mut self, callee: Val<'gc>) -> Result<(String, u32, f64), Fail<'gc>> {
        let Some(cell) = callee.cell else {
            return Err(host("reflected attribute accessor lost its metadata"));
        };
        let cell = self.scope.get(cell).map_err(fail_gc)?;
        Ok((cell.text().to_owned(), cell.primitive_id(), cell.number()))
    }

    /// Reads the receiver element for a reflected property, applying the Web
    /// IDL brand check: a prototype or wrong object is `TypeError`.
    fn dom_reflect_element(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        self.dom_element_handle(this)
    }

    /// `Element` content-attribute reflection getter (WHATWG HTML §2.6.5).
    ///
    /// The accessor function's hidden metadata selects the attribute or state
    /// slot; every kind brand-checks the element receiver first.
    pub(crate) fn dom_reflect_get(
        &mut self,
        callee: Val<'gc>,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (name, kind, default) = self.dom_reflect_metadata(callee)?;
        let element = self.dom_reflect_element(this)?;
        use crate::native::{
            REFLECT_BOOL, REFLECT_CONST_BOOL, REFLECT_CONST_NUMBER, REFLECT_CONST_STRING,
            REFLECT_NULLABLE_STRING, REFLECT_NUMBER, REFLECT_READONLY_ATTR_STRING,
            REFLECT_STATE_ATTR_BOOL, REFLECT_STATE_BOOL, REFLECT_STATE_NUMBER,
            REFLECT_STATE_OBJECT, REFLECT_STRING, REFLECT_TAB_INDEX, REFLECT_TEXT,
            REFLECT_TEXT_LENGTH,
        };
        match kind {
            REFLECT_STRING => {
                match self.dom_host_call(|host| host.get_attribute(element, &name))? {
                    Some(value) => self.new_string(&value),
                    None => self.new_string(""),
                }
            }
            REFLECT_READONLY_ATTR_STRING => {
                match self.dom_host_call(|host| host.get_attribute(element, &name))? {
                    Some(value) => self.new_string(&value),
                    None => self.new_string(""),
                }
            }
            REFLECT_NULLABLE_STRING => {
                match self.dom_host_call(|host| host.get_attribute(element, &name))? {
                    Some(value) => self.new_string(&value),
                    None => Ok(Val::null()),
                }
            }
            REFLECT_BOOL => {
                let present = self
                    .dom_host_call(|host| host.get_attribute(element, &name))?
                    .is_some();
                Ok(Val::bool(present))
            }
            REFLECT_TAB_INDEX => {
                let attribute =
                    self.dom_host_call(|host| host.get_attribute(element, "tabindex"))?;
                if let Some(text) = attribute {
                    let parsed = text.trim().parse::<i32>().map_or(0.0, f64::from);
                    return Ok(Val::number(parsed));
                }
                let focusable = self.dom_host_call(|host| host.is_focusable(element))?;
                Ok(Val::number(if focusable { 0.0 } else { -1.0 }))
            }
            REFLECT_CONST_STRING => self.new_string(&name),
            REFLECT_TEXT_LENGTH => {
                let value = self.dom_host_call(|host| host.control_value(element))?;
                let length = value.encode_utf16().count();
                let length = u32::try_from(length).unwrap_or(u32::MAX);
                Ok(Val::number(f64::from(length)))
            }
            REFLECT_NUMBER => {
                let value = self.dom_host_call(|host| host.get_attribute(element, &name))?;
                let parsed = value
                    .as_deref()
                    .and_then(|text| text.trim().parse::<f64>().ok())
                    .filter(|n| n.is_finite())
                    .map_or(default, f64::trunc);
                Ok(Val::number(parsed))
            }
            REFLECT_TEXT => self.dom_text_content(this),
            REFLECT_STATE_BOOL => {
                let stored = self.get_str(this, &name)?;
                if self.is_undefined(stored) {
                    Ok(Val::bool(default != 0.0))
                } else {
                    Ok(Val::bool(self.to_boolean(stored)?))
                }
            }
            REFLECT_STATE_ATTR_BOOL => {
                let (key, attr) = name.split_once('|').unwrap_or((name.as_str(), ""));
                let stored = self.get_str(this, key)?;
                if self.is_undefined(stored) {
                    let present = self
                        .dom_host_call(|host| host.get_attribute(element, attr))?
                        .is_some();
                    Ok(Val::bool(present))
                } else {
                    Ok(Val::bool(self.to_boolean(stored)?))
                }
            }
            REFLECT_STATE_NUMBER => {
                let stored = self.get_str(this, &name)?;
                if self.is_undefined(stored) {
                    Ok(Val::number(default))
                } else {
                    Ok(Val::number(self.to_number(stored)?))
                }
            }
            REFLECT_STATE_OBJECT => {
                let stored = self.get_str(this, &name)?;
                if self.is_undefined(stored) {
                    Ok(Val::null())
                } else {
                    Ok(stored)
                }
            }
            REFLECT_CONST_BOOL => Ok(Val::bool(default != 0.0)),
            REFLECT_CONST_NUMBER => Ok(Val::number(default)),
            _ => Err(host("unknown reflected attribute kind")),
        }
    }

    /// `Element` content-attribute reflection setter (WHATWG HTML §2.6.5).
    pub(crate) fn dom_reflect_set(
        &mut self,
        callee: Val<'gc>,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (name, kind, _default) = self.dom_reflect_metadata(callee)?;
        let _element = self.dom_reflect_element(this)?;
        use crate::native::{
            REFLECT_BOOL, REFLECT_NULLABLE_STRING, REFLECT_NUMBER, REFLECT_STATE_ATTR_BOOL,
            REFLECT_STATE_BOOL, REFLECT_STATE_NUMBER, REFLECT_STATE_OBJECT, REFLECT_STRING,
            REFLECT_TAB_INDEX, REFLECT_TEXT,
        };
        match kind {
            REFLECT_STRING | REFLECT_NULLABLE_STRING => {
                if kind == REFLECT_NULLABLE_STRING
                    && (self.is_null(value) || self.is_undefined(value))
                {
                    let attr = self.new_string(&name)?;
                    self.dom_remove_attribute_observed(this, attr)?;
                } else {
                    let text = self.to_string(value)?;
                    let attr = self.new_string(&name)?;
                    let text_value = self.new_string(&text)?;
                    self.dom_set_attribute_observed(this, attr, text_value)?;
                }
                Ok(Val::undef())
            }
            REFLECT_BOOL => {
                let attr = self.new_string(&name)?;
                if self.to_boolean(value)? {
                    let empty = self.new_string("")?;
                    self.dom_set_attribute_observed(this, attr, empty)?;
                } else {
                    self.dom_remove_attribute_observed(this, attr)?;
                }
                Ok(Val::undef())
            }
            REFLECT_NUMBER | REFLECT_TAB_INDEX => {
                let number = self.to_number(value)?;
                let integer = if number.is_finite() {
                    number.trunc()
                } else {
                    0.0
                };
                let attr = self.new_string(&name)?;
                let text = self.new_string(&format!("{integer}"))?;
                self.dom_set_attribute_observed(this, attr, text)?;
                Ok(Val::undef())
            }
            REFLECT_TEXT => self.dom_set_text_content(this, value),
            REFLECT_STATE_BOOL => {
                let flag = self.to_boolean(value)?;
                self.set_str(this, &name, Val::bool(flag), true)?;
                Ok(Val::undef())
            }
            REFLECT_STATE_ATTR_BOOL => {
                let key = name.split_once('|').map_or(name.as_str(), |(key, _)| key);
                let flag = self.to_boolean(value)?;
                self.set_str(this, key, Val::bool(flag), true)?;
                Ok(Val::undef())
            }
            REFLECT_STATE_NUMBER => {
                let number = self.to_number(value)?;
                let accepted = match name.as_str() {
                    "__aeMediaTime" => number.is_finite() && number >= 0.0,
                    "__aeMediaVol" => number.is_finite() && (0.0..=1.0).contains(&number),
                    "__aeMediaRate" | "__aeMediaDefaultRate" => number.is_finite(),
                    _ => number.is_finite(),
                };
                if accepted {
                    self.set_str(this, &name, Val::number(number), true)?;
                }
                Ok(Val::undef())
            }
            REFLECT_STATE_OBJECT => {
                self.set_str(this, &name, value, true)?;
                Ok(Val::undef())
            }
            _ => Err(host("reflected attribute is read-only")),
        }
    }
}
