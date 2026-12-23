use super::*;

/// Whether the string value `value` holds an unpaired surrogate.
pub(crate) fn value_has_unpaired_surrogate<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<bool, Fail<'gc>> {
    let units = vm.string_units(value)?;
    Ok(has_unpaired_surrogate(&units))
}

/// Whether `units` holds a high surrogate without a following low surrogate, or a
/// low surrogate without a preceding high one (ECMA-262 §6.1.4).
fn has_unpaired_surrogate(units: &[u16]) -> bool {
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        if (0xD800..=0xDBFF).contains(&unit) {
            if !units
                .get(index + 1)
                .is_some_and(|next| (0xDC00..=0xDFFF).contains(next))
            {
                return true;
            }
            index += 2;
            continue;
        }
        if (0xDC00..=0xDFFF).contains(&unit) {
            return true;
        }
        index += 1;
    }
    false
}

/// The ordered set parser for `class`/`rel`-style token lists.
///
/// Spec: WHATWG DOM §7.1. ASCII whitespace is exactly Rust's
/// `char::is_ascii_whitespace` (U+0009, U+000A, U+000C, U+000D, U+0020), and the
/// structure is an ordered set, so duplicates keep their first position.
pub(super) fn ascii_whitespace_tokens(value: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    for token in value.split_ascii_whitespace() {
        if !tokens.iter().any(|existing| existing == token) {
            tokens.push(token.to_owned());
        }
    }
    tokens
}

/// Whether `token` contains an ASCII whitespace code point (WHATWG Infra §1.3).
pub(super) fn contains_ascii_whitespace(token: &str) -> bool {
    token.chars().any(|ch| ch.is_ascii_whitespace())
}

impl<'gc> Interp<'gc> {
    /// Wraps `handle`, returning the cached wrapper when one already exists.
    pub(crate) fn dom_wrap(&mut self, handle: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let cache_cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("n{handle}");
        let cached = self.get_str(Val::from_cell(cache_cell), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        let proto_root = match node_type {
            NODE_TYPE_ELEMENT => self.dom_element_proto_root(handle)?,
            NODE_TYPE_TEXT => DOM_TEXT_PROTO_ROOT,
            NODE_TYPE_PI => DOM_PI_PROTO_ROOT,
            NODE_TYPE_COMMENT => DOM_COMMENT_PROTO_ROOT,
            NODE_TYPE_DOCUMENT => DOM_DOCUMENT_PROTO_ROOT,
            NODE_TYPE_DOCUMENT_TYPE => DOM_DOCTYPE_PROTO_ROOT,
            NODE_TYPE_FRAGMENT => DOM_FRAGMENT_PROTO_ROOT,
            _ => DOM_NODE_PROTO_ROOT,
        };
        let mut proto = self
            .scope
            .handle_from_named_root::<JsCell>(proto_root)
            .map_err(fail_gc)?;
        if node_type == 4
            && let Some(cdata_proto) = self
                .get_str(Val::from_cell(cache_cell), "cdataSection.proto")?
                .cell
        {
            proto = cdata_proto;
        }
        if node_type == NODE_TYPE_ELEMENT
            && self
                .dom_host_call(|host| host.namespace_uri(handle))?
                .as_deref()
                == Some(SVG_NAMESPACE_URI)
            && let Some(svg_proto) = self
                .get_str(Val::from_cell(cache_cell), super::cssom::PROTO_SVG_ELEMENT)?
                .cell
        {
            proto = svg_proto;
        }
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

    /// The prototype root for an element wrapper.
    ///
    /// Spec: WHATWG DOM §1.4 "create an element" and §4.6 (`Element`), and
    /// WHATWG HTML §4.4 (`HTMLElement` and its element-specific interfaces). An
    /// HTML-namespace element takes the interface for its local name when this
    /// tier installs one, `HTMLUnknownElement.prototype` when the name has no
    /// interface (an upper-case or otherwise unmapped name), and the generic
    /// `HTMLElement.prototype` for a valid custom element name; an element in
    /// any other namespace (SVG, MathML, a null namespace) stays on the generic
    /// `Element.prototype`.
    fn dom_element_proto_root(&mut self, handle: u64) -> Result<&'static str, Fail<'gc>> {
        let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Ok(DOM_ELEMENT_PROTO_ROOT);
        }
        let local_name = self.dom_host_call(|host| host.local_name(handle))?;
        Ok(match local_name.as_str() {
            "div" => DOM_HTML_DIV_PROTO_ROOT,
            "span" => DOM_HTML_SPAN_PROTO_ROOT,
            "form" => DOM_HTML_FORM_PROTO_ROOT,
            "input" => DOM_HTML_INPUT_PROTO_ROOT,
            "textarea" => DOM_HTML_TEXTAREA_PROTO_ROOT,
            "select" => DOM_HTML_SELECT_PROTO_ROOT,
            "option" => DOM_HTML_OPTION_PROTO_ROOT,
            "button" => DOM_HTML_BUTTON_PROTO_ROOT,
            "fieldset" => DOM_HTML_FIELDSET_PROTO_ROOT,
            _ => match crate::exec::dom_nodes_interfaces::proto_root_for_tag(&local_name) {
                Some(root) => root,
                None => crate::native::DOM_HTML_UNKNOWN_PROTO_ROOT,
            },
        })
    }

    pub(crate) fn dom_cell_handle(&mut self, cell: Gc<'gc, JsCell>) -> Result<u64, Fail<'gc>> {
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        text.parse::<u64>()
            .map_err(|_| host("DOM wrapper holds a corrupt handle"))
    }

    /// The receiver's handle, with the Web IDL brand check.
    pub(crate) fn dom_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("Illegal invocation"));
        }
        self.dom_cell_handle(cell)
    }

    /// A `Node` argument, with the Web IDL typed-argument message.
    pub(crate) fn dom_node_argument(&mut self, value: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter is not of type 'Node'"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("parameter is not of type 'Node'"));
        }
        self.dom_cell_handle(cell)
    }

    /// A `Node?` argument: `null`/`undefined` is `None`, anything else must
    /// still be a branded wrapper.
    fn dom_nullable_node_argument(&mut self, value: Val<'gc>) -> Result<Option<u64>, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(None);
        }
        self.dom_node_argument(value).map(Some)
    }

    /// Converts one `(Node or DOMString)` argument: a wrapper is its handle,
    /// anything else is stringified into a new `Text` node in `document`.
    ///
    /// Spec: WHATWG DOM §4.4, converting nodes into a node, and the
    /// `ParentNode`/`ChildNode` union conversions in §4.2.3. The new `Text`
    /// belongs to the receiver's document, which need not be the realm's primary
    /// one once `DOMParser` hands script a second `Document`.
    pub(super) fn dom_node_or_text(
        &mut self,
        value: Val<'gc>,
        document: u64,
    ) -> Result<u64, Fail<'gc>> {
        if let Some(cell) = value.cell
            && self.kind(cell)? == KIND_DOM_NODE
        {
            return self.dom_cell_handle(cell);
        }
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.create_text_in(document, &text))
    }

    /// The document that owns `handle` (WHATWG DOM §4.4, `Node.ownerDocument`).
    ///
    /// The VM uses it to create helper nodes — the temporary `DocumentFragment`
    /// for the variadic insertion methods, or a new `Text` — in the same document
    /// as the receiver instead of the realm's primary document.
    pub(crate) fn dom_document_of(&mut self, handle: u64) -> Result<u64, Fail<'gc>> {
        self.dom_host_call(|host| host.owner_document(handle))
    }

    /// Builds the throwaway `DocumentFragment` that `append`/`prepend`/
    /// `replaceChildren` convert their arguments into.
    ///
    /// Spec: WHATWG DOM §4.4, converting nodes into a node. Moving the nodes
    /// into the fragment first also fixes the insertion point when one of the
    /// arguments is the current first child.
    fn dom_build_fragment(&mut self, args: &[Val<'gc>], document: u64) -> Result<u64, Fail<'gc>> {
        let fragment = self.dom_host_call(|host| host.create_document_fragment_in(document))?;
        for value in args {
            let mut node = self.dom_node_or_text(*value, document)?;
            if self.dom_host_call(|host| host.parent(node))?.is_some() {
                self.dom_pre_remove_node(node)?;
            }
            node = self.dom_adopt_into_parent(fragment, node)?;
            self.dom_host_call(|host| host.append_child(fragment, node))?;
        }
        Ok(fragment)
    }

    /// Roots of the elements a node insertion adds to the tree: the node
    /// itself, or the children of a DocumentFragment that are moved out of it.
    pub(super) fn dom_mutation_inserted_roots(&mut self, node: u64) -> Result<Vec<u64>, Fail<'gc>> {
        if self.dom_host_call(|host| host.node_type(node))? == NODE_TYPE_FRAGMENT {
            self.dom_host_call(|host| host.child_nodes(node))
        } else {
            Ok(vec![node])
        }
    }

    /// Converts an absent or explicitly `undefined` Web IDL optional string to
    /// its default; any other value goes through `ToString`.
    pub(super) fn dom_optional_string(&mut self, value: Val<'gc>) -> Result<String, Fail<'gc>> {
        if self.is_undefined(value) {
            return Ok(String::new());
        }
        self.to_string(value)
    }

    /// Converts a `DOMString?` namespace argument.
    ///
    /// Spec: WHATWG Web IDL (nullable types): `null` and `undefined` convert to
    /// the null value. The empty string is a namespace whose URI is empty, which
    /// WHATWG DOM §1.4 treats as the null namespace.
    pub(crate) fn dom_namespace_argument(
        &mut self,
        value: Val<'gc>,
    ) -> Result<Option<String>, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(None);
        }
        let text = self.to_string(value)?;
        Ok(if text.is_empty() { None } else { Some(text) })
    }

    /// The receiver's handle, requiring the document node brand.
    pub(crate) fn dom_document_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_DOCUMENT {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    pub(crate) fn dom_create_element(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let name = self.to_string(name)?;
        let is_html = self.dom_host_call(|host| host.document_is_html(document))?;
        let handle = if is_html {
            self.dom_host_call(|host| host.create_element_in(document, &name))?
        } else {
            self.dom_host_call(|host| host.create_element_xml_in(document, &name))?
        };
        self.dom_wrap(handle)
    }

    /// `Document.createElementNS(namespace, qualifiedName)`.
    ///
    /// Spec: WHATWG DOM §4.5 and §1.4. The namespace is `DOMString?` (`null` and
    /// `undefined` are the null namespace); the qualified name is split and
    /// validated by the host. The element keeps the given local name verbatim,
    /// unlike `createElement`.
    pub(crate) fn dom_create_element_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        qualified_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let name = self.to_string(qualified_name)?;
        let handle = self.dom_host_call(|host| {
            host.create_element_ns_in(document, namespace.as_deref(), &name)
        })?;
        self.dom_wrap(handle)
    }

    pub(crate) fn dom_create_text(
        &mut self,
        this: Val<'gc>,
        data: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let data = self.to_string(data)?;
        let handle = self.dom_host_call(|host| host.create_text_in(document, &data))?;
        self.dom_wrap(handle)
    }

    pub(crate) fn dom_create_document_fragment(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let handle = self.dom_host_call(|host| host.create_document_fragment_in(document))?;
        self.dom_wrap(handle)
    }

    pub(crate) fn dom_create_comment(
        &mut self,
        this: Val<'gc>,
        data: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let data = self.to_string(data)?;
        let handle = self.dom_host_call(|host| host.create_comment_in(document, &data))?;
        self.dom_wrap(handle)
    }

    /// `Document.createCDATASection(data)` (WHATWG DOM §4.11).
    ///
    /// The host rejects HTML documents, which the bridge surfaces as
    /// `NotSupportedError`; a CDATA section is otherwise an ordinary `Text`
    /// subclass wrapper.
    pub(crate) fn dom_create_cdata_section(
        &mut self,
        this: Val<'gc>,
        data: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let data = self.to_string(data)?;
        let handle = self.dom_host_call(|host| host.create_cdata_section_in(document, &data))?;
        self.dom_wrap(handle)
    }

    /// `Document.createProcessingInstruction(target, data)` (WHATWG DOM §4.5).
    pub(crate) fn dom_create_processing_instruction(
        &mut self,
        this: Val<'gc>,
        target: Val<'gc>,
        data: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let target = self.to_string(target)?;
        let data = self.to_string(data)?;
        let handle = self.dom_host_call(|host| {
            host.create_processing_instruction_in(document, &target, &data)
        })?;
        self.dom_wrap(handle)
    }

    /// `new ProcessingInstruction(target, data = "")` (WHATWG DOM §4.15).
    ///
    /// Spec: WHATWG DOM §4.15 constructor: create a `ProcessingInstruction`
    /// node whose target and data are the arguments and whose node document is
    /// the current global object's associated document. A missing or
    /// `undefined` data argument takes the IDL default of the empty string.
    pub(crate) fn dom_pi_constructor(
        &mut self,
        target: Val<'gc>,
        data: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor ProcessingInstruction requires 'new'"));
        }
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let target = self.to_string(target)?;
        let data = if arg_count < 2 || self.is_undefined(data) {
            String::new()
        } else {
            self.to_string(data)?
        };
        let document = self.dom_primary_document_handle()?;
        let handle = self.dom_host_call(|host| {
            host.create_processing_instruction_in(document, &target, &data)
        })?;
        let node = self.dom_wrap(handle)?;
        crate::native::apply_new_target(self, node, new_target)
    }

    /// `ProcessingInstruction.target` (WHATWG DOM §4.15).
    pub(crate) fn dom_pi_target(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_PI {
            return Err(self.type_error("Illegal invocation"));
        }
        let target = self.dom_host_call(|host| host.processing_instruction_target(handle))?;
        self.new_string(&target)
    }

    pub(crate) fn dom_create_document_type(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        public_id: Val<'gc>,
        system_id: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let name = self.to_string(name)?;
        let public_id = self.dom_optional_string(public_id)?;
        let system_id = self.dom_optional_string(system_id)?;
        let handle = self.dom_host_call(|host| {
            host.create_document_type_in(document, &name, &public_id, &system_id)
        })?;
        self.dom_wrap(handle)
    }

    pub(crate) fn dom_doctype(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        match self.dom_host_call(|host| host.doctype_of(document))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_get_element_by_id(
        &mut self,
        this: Val<'gc>,
        id: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let id = self.to_string(id)?;
        match self.dom_host_call(|host| host.get_element_by_id_in(document, &id))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// The receiver's handle, requiring the element node brand.
    pub(crate) fn dom_element_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The receiver's handle for the attribute methods.
    ///
    /// Spec: WICG declarative-partial-updates extends the `Element` attribute
    /// family to `ProcessingInstruction`, whose pseudo-attributes live in its
    /// data. Every other node type is an illegal invocation.
    pub(super) fn dom_attribute_receiver_handle(
        &mut self,
        this: Val<'gc>,
    ) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if !matches!(node_type, NODE_TYPE_ELEMENT | NODE_TYPE_PI) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The receiver's handle for `ParentNode` query methods.
    ///
    /// Spec: WHATWG DOM §4.2.6 — `querySelector`/`querySelectorAll` are on `ParentNode`,
    /// so a Document, Element, or DocumentFragment receiver is valid and a Text, Comment,
    /// or DocumentType receiver is not.
    fn dom_parent_node_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if !matches!(
            node_type,
            NODE_TYPE_ELEMENT | NODE_TYPE_DOCUMENT | NODE_TYPE_FRAGMENT
        ) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The receiver's handle for `Document`/`Element` members that exclude fragments
    /// (`getElementsByTagName`, `getElementsByClassName`, WHATWG DOM §4.2.6).
    fn dom_document_or_element_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if !matches!(node_type, NODE_TYPE_ELEMENT | NODE_TYPE_DOCUMENT) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// A static `NodeList` snapshot over `handles`.
    ///
    /// Spec: WHATWG DOM §4.8 (`NodeList`) and §4.9 (`HTMLCollection`).
    /// `querySelectorAll` is specified as a static collection: the wrappers are
    /// copied into a fixed array, an own non-writable indexed property mirrors
    /// every entry, and the `length` accessor reads the snapshot size. The
    /// runtime's form controls reuse the same snapshot builder.
    pub(crate) fn dom_collection(
        &mut self,
        handles: &[u64],
        proto_root: &str,
        collection_kind: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(proto_root)
            .map_err(fail_gc)?;
        let mut wrappers = Vec::with_capacity(handles.len());
        let items = self.new_array()?;
        for (index, handle) in handles.iter().enumerate() {
            let wrapper = self.dom_wrap(*handle)?;
            self.set_str(items, &index.to_string(), wrapper, false)?;
            wrappers.push(wrapper);
        }
        let Some(items_cell) = items.cell else {
            return Err(host("DOM collection items are not an object"));
        };
        let length = u32::try_from(handles.len()).unwrap_or(u32::MAX);
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_COLLECTION);
            cell.set_proto(token.field(proto));
            cell.set_target(token.field(items_cell));
            cell.set_length(f64::from(length));
            cell.set_primitive_id(collection_kind);
            cell
        })?;
        for (index, wrapper) in wrappers.into_iter().enumerate() {
            let key = PKey::Index(u32::try_from(index).unwrap_or(u32::MAX));
            self.def_val(cell, &key, wrapper, false, true, true)?;
        }
        Ok(Val::from_cell(cell))
    }

    /// A live `NodeList` or `HTMLCollection` over a host query.
    ///
    /// Spec: WHATWG DOM §4.2.6 (`getElementsBy*`), §4.8 (`NodeList`), §4.9
    /// (`HTMLCollection`). The cell stores the scope handle in `text`, the query
    /// kind in `iter_index`, and the query argument in `name`; every `length`,
    /// `item`, indexed read, named lookup, and iteration re-runs the query
    /// against the host, so tree mutations are visible through every path.
    fn dom_live_collection(
        &mut self,
        scope: u64,
        source: u32,
        argument: &str,
        proto_root: &str,
        collection_kind: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(proto_root)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_COLLECTION);
            cell.set_proto(token.field(proto));
            cell.set_text(scope.to_string());
            cell.assign_name(argument);
            cell.set_iter_index(source);
            cell.set_primitive_id(collection_kind);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// One `[SameObject]` live collection per scope handle.
    ///
    /// Spec: WHATWG DOM §4.4 (`Node.childNodes`) and §4.2.6
    /// (`ParentNode.children`) are `[SameObject]` readonly attributes, so
    /// repeated reads return the same object while its contents stay live.
    pub(crate) fn dom_cached_collection(
        &mut self,
        scope: u64,
        key_prefix: char,
        source: u32,
        proto_root: &str,
        collection_kind: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cache_cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("{key_prefix}{scope}");
        let cached = self.get_str(Val::from_cell(cache_cell), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let collection =
            self.dom_live_collection(scope, source, "", proto_root, collection_kind)?;
        self.def_val(
            cache_cell,
            &PKey::Str(key.into()),
            collection,
            true,
            false,
            false,
        )?;
        Ok(collection)
    }

    /// The hidden items array of a snapshot collection, with the Web IDL brand check.
    ///
    /// Only the static `NodeList`/`HTMLCollection` builder above allocates that
    /// array; live collections re-run their host query instead.
    pub(crate) fn dom_collection_items(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_COLLECTION {
            return Err(self.type_error("Illegal invocation"));
        }
        match self
            .scope
            .read_field(cell, |collection| collection.target())
            .map_err(fail_gc)?
        {
            Some(items) => Ok(Val::from_cell(items)),
            None => Err(host("DOM collection lost its items")),
        }
    }

    /// The brand-checked cell of a `NodeList`/`HTMLCollection` receiver.
    fn dom_collection_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_COLLECTION {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// The collection's members in tree order.
    ///
    /// A live collection re-runs its `(scope, query)` host call on every read;
    /// a snapshot collection reads the wrappers captured at creation.
    pub(crate) fn dom_collection_handles(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Vec<u64>, Fail<'gc>> {
        let (source, scope_text, argument, local_name) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (
                object.iter_index(),
                object.text().to_owned(),
                object.name().to_owned(),
                object.keys_slice().first().cloned().unwrap_or_default(),
            )
        };
        if source == COLLECTION_SNAPSHOT {
            let items = match self
                .scope
                .read_field(cell, |collection| collection.target())
                .map_err(fail_gc)?
            {
                Some(items) => Val::from_cell(items),
                None => return Err(host("DOM collection lost its items")),
            };
            let length = self.length_of(items)?;
            let length = if length.is_finite() && length > 0.0 {
                length as usize
            } else {
                0
            };
            let mut handles = Vec::with_capacity(length);
            for index in 0..length {
                let index = u32::try_from(index).unwrap_or(u32::MAX);
                let wrapper = self.get_index(items, index)?;
                let Some(wrapper) = wrapper.cell else {
                    return Err(host("DOM collection lost a wrapper"));
                };
                handles.push(self.dom_cell_handle(wrapper)?);
            }
            return Ok(handles);
        }
        let scope = scope_text
            .parse::<u64>()
            .map_err(|_| host("DOM collection holds a corrupt scope handle"))?;
        let epoch = self
            .dom_host
            .as_ref()
            .map_or(0, |host| host.dom_mutation_epoch());
        if epoch != 0
            && let Some((c_epoch, c_scope, c_source, c_arg, c_local, c_handles)) =
                &self.dom_collection_cache
            && *c_epoch == epoch
            && *c_scope == scope
            && *c_source == source
            && *c_arg == argument
            && *c_local == local_name
        {
            return Ok(c_handles.clone());
        }
        let handles = match source {
            COLLECTION_CHILD_NODES => self.dom_host_call(|host| host.child_nodes(scope)),
            COLLECTION_STYLE_SHEETS => self.dom_host_call(|host| host.style_sheet_owners(scope)),
            COLLECTION_CHILDREN => self.dom_host_call(|host| host.children(scope)),
            COLLECTION_TAG_NAME => {
                self.dom_host_call(|host| host.get_elements_by_tag_name(scope, &argument))
            }
            COLLECTION_CLASS_NAME => {
                self.dom_host_call(|host| host.get_elements_by_class_name(scope, &argument))
            }
            COLLECTION_NAME => {
                self.dom_host_call(|host| host.get_elements_by_name(scope, &argument))
            }
            COLLECTION_TAG_NAME_NS => {
                let namespace = if argument.is_empty() {
                    None
                } else {
                    Some(argument.as_str())
                };
                self.dom_host_call(|host| {
                    host.get_elements_by_tag_name_ns(scope, namespace, &local_name)
                })
            }
            COLLECTION_TABLE_BODIES => self.dom_host_call(|host| host.table_bodies(scope)),
            COLLECTION_TABLE_ROWS => self.dom_host_call(|host| host.table_rows(scope)),
            COLLECTION_SECTION_ROWS => self.dom_host_call(|host| host.table_section_rows(scope)),
            COLLECTION_ROW_CELLS => self.dom_host_call(|host| host.table_row_cells(scope)),
            _ => Err(host("DOM collection has an unknown source")),
        }?;
        if epoch != 0 {
            self.dom_collection_cache =
                Some((epoch, scope, source, argument, local_name, handles.clone()));
        }
        Ok(handles)
    }

    /// Fast-path lookup into `dom_collection_cache` for live collections
    /// without cloning the cached handle vector on `.length` or `[i]`.
    fn dom_live_collection_cached_slice(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Option<&[u64]>, Fail<'gc>> {
        let (source, scope_text, argument, local_name) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            if object.iter_index() == COLLECTION_SNAPSHOT {
                return Ok(None);
            }
            (
                object.iter_index(),
                object.text().to_owned(),
                object.name().to_owned(),
                object.keys_slice().first().cloned().unwrap_or_default(),
            )
        };
        let epoch = self
            .dom_host
            .as_ref()
            .map_or(0, |host| host.dom_mutation_epoch());
        if epoch == 0 {
            return Ok(None);
        }
        let scope = scope_text
            .parse::<u64>()
            .map_err(|_| host("DOM collection holds a corrupt scope handle"))?;
        let hit = self.dom_collection_cache.as_ref().is_some_and(
            |(c_epoch, c_scope, c_source, c_arg, c_local, _)| {
                *c_epoch == epoch
                    && *c_scope == scope
                    && *c_source == source
                    && *c_arg == argument
                    && *c_local == local_name
            },
        );
        if !hit {
            let handles = match source {
                COLLECTION_CHILD_NODES => self.dom_host_call(|host| host.child_nodes(scope)),
                COLLECTION_STYLE_SHEETS => {
                    self.dom_host_call(|host| host.style_sheet_owners(scope))
                }
                COLLECTION_CHILDREN => self.dom_host_call(|host| host.children(scope)),
                COLLECTION_TAG_NAME => {
                    self.dom_host_call(|host| host.get_elements_by_tag_name(scope, &argument))
                }
                COLLECTION_CLASS_NAME => {
                    self.dom_host_call(|host| host.get_elements_by_class_name(scope, &argument))
                }
                COLLECTION_NAME => {
                    self.dom_host_call(|host| host.get_elements_by_name(scope, &argument))
                }
                COLLECTION_TAG_NAME_NS => {
                    let namespace = if argument.is_empty() {
                        None
                    } else {
                        Some(argument.as_str())
                    };
                    self.dom_host_call(|host| {
                        host.get_elements_by_tag_name_ns(scope, namespace, &local_name)
                    })
                }
                COLLECTION_TABLE_BODIES => self.dom_host_call(|host| host.table_bodies(scope)),
                COLLECTION_TABLE_ROWS => self.dom_host_call(|host| host.table_rows(scope)),
                COLLECTION_SECTION_ROWS => {
                    self.dom_host_call(|host| host.table_section_rows(scope))
                }
                COLLECTION_ROW_CELLS => self.dom_host_call(|host| host.table_row_cells(scope)),
                _ => Err(host("DOM collection has an unknown source")),
            }?;
            self.dom_collection_cache = Some((epoch, scope, source, argument, local_name, handles));
        }
        Ok(self
            .dom_collection_cache
            .as_ref()
            .map(|(_, _, _, _, _, h)| h.as_slice()))
    }

    /// Whether a collection cell is host-backed (live) rather than a fixed
    /// `querySelectorAll` snapshot.
    pub(crate) fn dom_collection_is_live(&self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.iter_index() != COLLECTION_SNAPSHOT)
    }

    /// The number of members the collection currently has.
    pub(crate) fn dom_collection_member_count(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<u32, Fail<'gc>> {
        if let Some(slice) = self.dom_live_collection_cached_slice(cell)? {
            return Ok(u32::try_from(slice.len()).unwrap_or(u32::MAX));
        }
        let length = self.dom_collection_handles(cell)?.len();
        Ok(u32::try_from(length).unwrap_or(u32::MAX))
    }

    /// Whether `index` is a supported property index of the collection.
    pub(crate) fn dom_collection_has_index(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<bool, Fail<'gc>> {
        if let Some(slice) = self.dom_live_collection_cached_slice(cell)? {
            return Ok((index as usize) < slice.len());
        }
        let handles = self.dom_collection_handles(cell)?;
        Ok((index as usize) < handles.len())
    }

    /// `NodeList.prototype.length` / `HTMLCollection.prototype.length` getter,
    /// WHATWG DOM §4.8/§4.9. Live collections re-read the host.
    pub(crate) fn dom_collection_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_collection_cell(this)?;
        let length = self.dom_collection_member_count(cell)?;
        Ok(Val::number(f64::from(length)))
    }

    /// The collection's value at `index`, for the indexed property getter and
    /// `item` (WHATWG DOM §4.8/§4.9). An out-of-range index is `None` for the
    /// getter — the ordinary lookup answers `undefined` — and `null` for `item`.
    pub(crate) fn dom_collection_index(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if let Some(slice) = self.dom_live_collection_cached_slice(cell)? {
            let handle = slice.get(index as usize).copied();
            return match handle {
                Some(h) => Ok(Some(self.dom_collection_member(cell, h)?)),
                None => Ok(None),
            };
        }
        let handles = self.dom_collection_handles(cell)?;
        match handles.get(index as usize) {
            Some(handle) => Ok(Some(self.dom_collection_member(cell, *handle)?)),
            None => Ok(None),
        }
    }

    /// `NodeList.prototype.item` / `HTMLCollection.prototype.item`, WHATWG DOM
    /// §4.8/§4.9. `index` is an `unsigned long`; anything outside the collection
    /// answers `null`.
    pub(crate) fn dom_collection_item(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_collection_cell(this)?;
        let index = self.dom_unsigned_long(index)?;
        match self.dom_collection_index(cell, index)? {
            Some(value) => Ok(value),
            None => Ok(Val::null()),
        }
    }

    /// `HTMLCollection.prototype.namedItem`, WHATWG DOM §4.9: the first member
    /// whose ID is `name`, or, failing that, whose `name` attribute is `name`.
    /// The empty string never matches. An element's ID contributes regardless
    /// of namespace; its `name` attribute contributes only for an
    /// HTML-namespace element, matching the supported-names rule.
    pub(crate) fn dom_collection_named_item(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_collection_cell(this)?;
        let name = self.to_string(name)?;
        if name.is_empty() {
            return Ok(Val::null());
        }
        let handles = self.dom_collection_handles(cell)?;
        for handle in &handles {
            let id = self.dom_host_call(|host| host.get_attribute(*handle, "id"))?;
            if id.as_deref() == Some(name.as_str()) {
                return self.dom_wrap(*handle);
            }
        }
        for handle in &handles {
            let namespace = self.dom_host_call(|host| host.namespace_uri(*handle))?;
            if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
                continue;
            }
            let attribute = self.dom_host_call(|host| host.get_attribute(*handle, "name"))?;
            if attribute.as_deref() == Some(name.as_str()) {
                return self.dom_wrap(*handle);
            }
        }
        Ok(Val::null())
    }

    /// The collection's current members as a fresh array of wrapper values.
    ///
    /// `forEach` and the iterators step this stable list, so a callback that
    /// mutates the tree cannot shift the remaining elements mid-iteration.
    fn dom_collection_value_array(&mut self, cell: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let handles = self.dom_collection_handles(cell)?;
        let items = self.new_array()?;
        for (index, handle) in handles.iter().enumerate() {
            let wrapper = self.dom_collection_member(cell, *handle)?;
            self.set_str(items, &index.to_string(), wrapper, false)?;
        }
        Ok(items)
    }

    /// `NodeList.prototype.forEach`, WHATWG DOM §4.8 and Web IDL §3.7.4.
    pub(crate) fn dom_node_list_for_each(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_collection_cell(this)?;
        if !self.is_callable(callback)? {
            return Err(self.type_error("NodeList.forEach callback is not callable"));
        }
        let items = self.dom_collection_value_array(cell)?;
        let length = self.length_of(items)?;
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let callback_root = vm.root_native(callback);
            let this_arg_root = vm.root_native(this_arg);
            let items_root = vm.root_native(items);
            let mut index = 0u32;
            while f64::from(index) < length {
                let list_val = items_root.get(vm);
                let value = vm.get_index(list_val, index)?;
                vm.call_value(
                    callback_root.get(vm),
                    this_arg_root.get(vm),
                    &[value, Val::number(f64::from(index)), this_root.get(vm)],
                    CallMode::Call,
                )?;
                index = index.saturating_add(1);
            }
            Ok(Val::undef())
        })
    }

    /// `NodeList.prototype.values`/`keys`/`entries` and `[Symbol.iterator]`,
    /// WHATWG DOM §4.8. The iterator runs over the members the collection holds
    /// when the iterator is created.
    pub(crate) fn dom_node_list_iterator(
        &mut self,
        this: Val<'gc>,
        method: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_collection_cell(this)?;
        let items = self.dom_collection_value_array(cell)?;
        let next = self.get_str(items, method)?;
        self.call_value(next, items, &[], CallMode::Call)
    }

    pub(crate) fn dom_query_selector(
        &mut self,
        this: Val<'gc>,
        selector: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_parent_node_handle(this)?;
        let selector = self.to_string(selector)?;
        match self.dom_host_call(|host| host.query_selector(scope, &selector))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_query_selector_all(
        &mut self,
        this: Val<'gc>,
        selector: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_parent_node_handle(this)?;
        let selector = self.to_string(selector)?;
        let found = self.dom_host_call(|host| host.query_selector_all(scope, &selector))?;
        self.dom_collection(&found, DOM_NODE_LIST_PROTO_ROOT, 0)
    }

    pub(crate) fn dom_matches(
        &mut self,
        this: Val<'gc>,
        selector: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let selector = self.to_string(selector)?;
        let matched = self.dom_host_call(|host| host.matches_selector(element, &selector))?;
        Ok(Val::bool(matched))
    }

    pub(crate) fn dom_closest(
        &mut self,
        this: Val<'gc>,
        selector: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let selector = self.to_string(selector)?;
        match self.dom_host_call(|host| host.closest(element, &selector))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_get_elements_by_tag_name(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_document_or_element_handle(this)?;
        let name = self.to_string(name)?;
        self.dom_live_collection(
            scope,
            COLLECTION_TAG_NAME,
            &name,
            DOM_HTML_COLLECTION_PROTO_ROOT,
            1,
        )
    }

    /// `getElementsByTagNameNS(namespace, localName)`, WHATWG DOM §4.2.6.
    ///
    /// `namespace` is nullable; the empty string is the null namespace (the
    /// spec normalises it) and `"*"` is the wildcard. Both query strings live on
    /// the collection cell: the namespace in `name` (`""` meaning null) and the
    /// local name in `keys[0]`, so every later read still re-runs the host query.
    pub(crate) fn dom_get_elements_by_tag_name_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_document_or_element_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?.unwrap_or_default();
        let local_name = self.to_string(local_name)?;
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_HTML_COLLECTION_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_COLLECTION);
            cell.set_proto(token.field(proto));
            cell.set_text(scope.to_string());
            cell.assign_name(&namespace);
            cell.extra_mut().set_keys(vec![local_name]);
            cell.set_iter_index(COLLECTION_TAG_NAME_NS);
            cell.set_primitive_id(1);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    pub(crate) fn dom_get_elements_by_class_name(
        &mut self,
        this: Val<'gc>,
        names: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_document_or_element_handle(this)?;
        let names = self.to_string(names)?;
        self.dom_live_collection(
            scope,
            COLLECTION_CLASS_NAME,
            &names,
            DOM_HTML_COLLECTION_PROTO_ROOT,
            1,
        )
    }

    /// `Document.getElementsByName(elementName)` (WHATWG HTML §3.1.1).
    pub(crate) fn dom_get_elements_by_name(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_document_handle(this)?;
        let name = self.to_string(name)?;
        self.dom_live_collection(scope, COLLECTION_NAME, &name, DOM_NODE_LIST_PROTO_ROOT, 0)
    }

    /// `getElementById` restricted to descendants of `scope`.
    ///
    /// Spec: WHATWG DOM §4.2.5 gives Document and DocumentFragment this member;
    /// `Element` receives it here as an engine extension. A DocumentFragment, a
    /// ShadowRoot, and an Element are all valid scopes, so the receiver only has
    /// to satisfy `ParentNode`.
    pub(crate) fn dom_get_element_by_id_in(
        &mut self,
        this: Val<'gc>,
        id: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_parent_node_handle(this)?;
        let id = self.to_string(id)?;
        match self.dom_host_call(|host| host.get_element_by_id_in(scope, &id))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// Rejects an `Attr` where the DOM insertion algorithms take a node.
    ///
    /// Spec: WHATWG DOM §4.2.3 — pre-insert validity throws
    /// `HierarchyRequestError` for a node that is not Document, DocumentType,
    /// DocumentFragment, Element, or CharacterData. The host has no attribute
    /// nodes, so the wrapper is caught here before handle conversion.
    fn dom_reject_attribute_child(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        if let Some(cell) = value.cell
            && self.kind(cell)? == KIND_DOM_ATTR
        {
            return Err(self.dom_host_fail(DomHostError::HierarchyRequest(
                "an attribute cannot be inserted into a node tree".to_owned(),
            )));
        }
        Ok(())
    }

    /// Updates live JS DOM wrappers and event listeners when `adopt_node`
    /// migrates handles across documents (WHATWG DOM §4.2.3 & §4.5).
    fn dom_rebind_adopted_handles(&mut self, pairs: &[(u64, u64)]) -> Result<(), Fail<'gc>> {
        if pairs.is_empty() {
            return Ok(());
        }
        for &(old_handle, new_handle) in pairs {
            if old_handle == new_handle {
                continue;
            }
            self.with_native_roots(|vm| {
                let cache_cell = vm
                    .scope
                    .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
                    .map_err(fail_gc)?;
                let cache_root = vm.root_cell(cache_cell);
                let old_key = format!("n{old_handle}");
                let cached = vm.get_str(Val::from_cell(cache_root.get(vm)), &old_key)?;
                if let Some(cell) = cached.cell
                    && vm.kind(cell)? == KIND_DOM_NODE
                {
                    let cell_root = vm.root_cell(cell);
                    let new_text = new_handle.to_string();
                    vm.scope
                        .mutate_cell(cell_root.get(vm), |object, _| object.set_text(new_text))
                        .map_err(fail_gc)?;
                    let new_key = format!("n{new_handle}");
                    vm.def_val(
                        cache_root.get(vm),
                        &PKey::Str(new_key.into()),
                        Val::from_cell(cell_root.get(vm)),
                        true,
                        false,
                        false,
                    )?;
                    vm.set_str(
                        Val::from_cell(cache_root.get(vm)),
                        &old_key,
                        Val::undef(),
                        true,
                    )?;
                }
                vm.dom_listeners_rebind_target(&old_handle.to_string(), &new_handle.to_string())
            })?;
        }
        Ok(())
    }

    /// Runs `DomHost::adopt_node` and rebinds JS wrapper identity.
    fn dom_adopt_for_doc(&mut self, target_doc: u64, handle: u64) -> Result<u64, Fail<'gc>> {
        let (new_handle, pairs) = self.dom_host_call(|host| host.adopt_node(target_doc, handle))?;
        self.dom_rebind_adopted_handles(&pairs)?;
        Ok(new_handle)
    }

    /// Adopts `node` into `parent`'s node document when they belong to
    /// different documents (WHATWG DOM §4.2.3 pre-insert step 7 / replace step 10).
    pub(crate) fn dom_adopt_into_parent(
        &mut self,
        parent: u64,
        node: u64,
    ) -> Result<u64, Fail<'gc>> {
        let target_doc = self.dom_document_of(parent)?;
        if self.dom_host_call(|host| host.node_type(node))? == NODE_TYPE_DOCUMENT {
            return Ok(node);
        }
        let node_doc = self.dom_document_of(node)?;
        if node_doc == target_doc {
            return Ok(node);
        }
        self.dom_adopt_for_doc(target_doc, node)
    }

    pub(crate) fn dom_append_child(
        &mut self,
        this: Val<'gc>,
        child: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        self.dom_reject_attribute_child(child)?;
        let mut child = self.dom_node_argument(child)?;
        if self.dom_host_call(|host| host.parent(child))?.is_some() {
            self.dom_pre_remove_node(child)?;
        }
        child = self.dom_adopt_into_parent(parent, child)?;
        let roots = self.dom_mutation_inserted_roots(child)?;
        self.dom_host_call(|host| host.append_child(parent, child))?;
        let result = self.dom_wrap(child)?;
        self.ce_after_tree_mutation(result, &roots)
    }

    pub(crate) fn dom_remove_child(
        &mut self,
        this: Val<'gc>,
        child: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let child = self.dom_node_argument(child)?;
        self.dom_pre_remove_child_of(parent, child)?;
        self.dom_host_call(|host| host.remove_child(parent, child))?;
        let result = self.dom_wrap(child)?;
        self.ce_after_tree_mutation(result, &[child])
    }

    pub(crate) fn dom_insert_before(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        child: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Web IDL: `child` is required (`Node?` without `optional`), so a
        // missing second argument is a `TypeError`, not a null append.
        if arg_count < 2 {
            return Err(self.type_error("2 arguments required, but only 1 present"));
        }
        let parent = self.dom_handle(this)?;
        self.dom_reject_attribute_child(node)?;
        let mut node = self.dom_node_argument(node)?;
        let child = self.dom_nullable_node_argument(child)?;
        if self.dom_host_call(|host| host.parent(node))?.is_some() {
            self.dom_pre_remove_node(node)?;
        }
        node = self.dom_adopt_into_parent(parent, node)?;
        let roots = self.dom_mutation_inserted_roots(node)?;
        let inserted = self.dom_host_call(|host| host.insert_before(parent, node, child))?;
        let result = self.dom_wrap(inserted)?;
        self.ce_after_tree_mutation(result, &roots)
    }

    pub(crate) fn dom_replace_child(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        child: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Web IDL: both arguments are required.
        if arg_count < 2 {
            return Err(self.type_error("2 arguments required, but only 1 present"));
        }
        let parent = self.dom_handle(this)?;
        self.dom_reject_attribute_child(node)?;
        let mut node = self.dom_node_argument(node)?;
        let child = self.dom_node_argument(child)?;
        // Spec: WHATWG DOM §4.2.3, replace steps 11–14. The host runs the whole
        // operation and queues one tree mutation record; only a detached or
        // foreign `node` needs the pre-removal here, because `node === child`
        // must stay linked for the host to find the child.
        if node != child && self.dom_host_call(|host| host.parent(node))?.is_some() {
            self.dom_pre_remove_node(node)?;
        }
        node = self.dom_adopt_into_parent(parent, node)?;
        let mut roots = vec![child];
        roots.extend(self.dom_mutation_inserted_roots(node)?);
        self.dom_host_call(|host| host.replace_child(parent, node, child))?;
        let result = self.dom_wrap(child)?;
        self.ce_after_tree_mutation(result, &roots)
    }

    /// Spec: WHATWG HTML §4.12.3, HTMLTemplateElement.content [SameObject].
    pub(crate) fn dom_template_content(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let Some(fragment) = self.dom_host_call(|host| host.template_contents(handle))? else {
            return Err(self.type_error("Illegal invocation"));
        };
        self.dom_wrap(fragment)
    }

    pub(crate) fn dom_clone_node(
        &mut self,
        this: Val<'gc>,
        deep: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let deep = self.to_boolean(deep)?;
        let clone = self.dom_host_call(|host| host.clone_node(handle, deep))?;
        self.dom_wrap(clone)
    }

    /// `Document.prototype.importNode(node, options)` (WHATWG DOM §4.5).
    pub(crate) fn dom_import_node(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let doc = self.dom_document_handle(this)?;
        let handle = self.dom_node_argument(node)?;
        let deep = if options.bits == crate::value::undef() {
            false
        } else if self.is_object(options)? {
            let self_only = self.get_str(options, "selfOnly")?;
            !self.to_boolean(self_only)?
        } else {
            self.to_boolean(options)?
        };
        let imported = self.dom_host_call(|host| host.import_node(doc, handle, deep))?;
        self.dom_wrap(imported)
    }

    /// `Document.prototype.adoptNode(node)` (WHATWG DOM §4.5).
    pub(crate) fn dom_adopt_node(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let doc = self.dom_document_handle(this)?;
        let handle = self.dom_node_argument(node)?;
        if self.dom_host_call(|host| host.parent(handle))?.is_some() {
            self.dom_pre_remove_node(handle)?;
        }
        let adopted = self.dom_adopt_for_doc(doc, handle)?;
        self.dom_wrap(adopted)
    }

    pub(crate) fn dom_contains(
        &mut self,
        this: Val<'gc>,
        other: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let Some(other) = self.dom_nullable_node_argument(other)? else {
            return Ok(Val::bool(false));
        };
        let contains = self.dom_host_call(|host| host.contains(handle, other))?;
        Ok(Val::bool(contains))
    }

    /// `Node.prototype.compareDocumentPosition(other)` (WHATWG DOM §4.4).
    pub(crate) fn dom_compare_document_position(
        &mut self,
        this: Val<'gc>,
        other: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        const DISCONNECTED: u32 = 1;
        const PRECEDING: u32 = 2;
        const FOLLOWING: u32 = 4;
        const CONTAINS: u32 = 8;
        const CONTAINED_BY: u32 = 16;
        const IMPL_SPECIFIC: u32 = 32;

        let a = self.dom_handle(this)?;
        let b = self.dom_node_argument(other)?;
        if a == b {
            return Ok(Val::number(0.0));
        }
        let chain_a = self.dom_host_call(|host| {
            let mut chain = vec![a];
            let mut cur = a;
            while let Some(p) = host.parent(cur)? {
                chain.push(p);
                cur = p;
            }
            Ok(chain)
        })?;
        let chain_b = self.dom_host_call(|host| {
            let mut chain = vec![b];
            let mut cur = b;
            while let Some(p) = host.parent(cur)? {
                chain.push(p);
                cur = p;
            }
            Ok(chain)
        })?;
        if chain_a.last() != chain_b.last() {
            let order = if b < a { PRECEDING } else { FOLLOWING };
            return Ok(Val::number(f64::from(DISCONNECTED | IMPL_SPECIFIC | order)));
        }
        if chain_a.contains(&b) {
            return Ok(Val::number(f64::from(CONTAINS | PRECEDING)));
        }
        if chain_b.contains(&a) {
            return Ok(Val::number(f64::from(CONTAINED_BY | FOLLOWING)));
        }
        let mut ia = chain_a.len();
        let mut ib = chain_b.len();
        let mut lca = *chain_a.last().unwrap_or(&a);
        while ia > 0 && ib > 0 && chain_a[ia - 1] == chain_b[ib - 1] {
            lca = chain_a[ia - 1];
            ia -= 1;
            ib -= 1;
        }
        let child_a = chain_a[ia - 1];
        let child_b = chain_b[ib - 1];
        let b_precedes_a = self.dom_host_call(|host| {
            // Spec: WHATWG DOM §4.4 — sibling order is over child *nodes*, so a
            // doctype between the document element and a later element counts.
            for child in host.child_nodes(lca)? {
                if child == child_b {
                    return Ok(true);
                }
                if child == child_a {
                    return Ok(false);
                }
            }
            Ok(false)
        })?;
        let mask = if b_precedes_a { PRECEDING } else { FOLLOWING };
        Ok(Val::number(f64::from(mask)))
    }

    pub(crate) fn dom_remove(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if let Some(parent) = self.dom_host_call(|host| host.parent(handle))? {
            self.dom_pre_remove_node(handle)?;
            self.dom_host_call(|host| host.remove_child(parent, handle))?;
            return self.ce_after_tree_mutation(Val::undef(), &[handle]);
        }
        Ok(Val::undef())
    }

    pub(crate) fn dom_has_child_nodes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let has_children = self
            .dom_host_call(|host| host.first_child(handle))?
            .is_some();
        Ok(Val::bool(has_children))
    }

    /// `ParentNode.moveBefore(node, child)` (WHATWG DOM §4.2.5).
    ///
    /// The receiver must be a `ParentNode` (document, element, or fragment),
    /// both arguments are required, and `child` is nullable. The node is
    /// detached from its current parent, adopted into the receiver's document,
    /// and inserted before `child` (or appended when `child` is null).
    pub(crate) fn dom_move_before(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        child: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count < 2 {
            return Err(self.type_error("2 arguments required, but only 1 present"));
        }
        let parent = self.dom_parent_node_handle(this)?;
        self.dom_reject_attribute_child(node)?;
        let mut node = self.dom_node_argument(node)?;
        let child = self.dom_nullable_node_argument(child)?;
        if child == Some(node) {
            return Ok(Val::undef());
        }
        let focused = self.dom_host_call(|host| host.focused_element())?;
        if self.dom_host_call(|host| host.parent(node))?.is_some() {
            self.dom_pre_remove_node(node)?;
        }
        node = self.dom_adopt_into_parent(parent, node)?;
        self.dom_host_call(|host| host.insert_before(parent, node, child))?;
        // A move is not a removal: the focused element keeps focus.
        if let Some(focused) = focused
            && self.dom_host_call(|host| host.focused_element())?.is_none()
            && self.is_connected_to_document(focused)?
        {
            self.dom_host_call(|host| host.set_focused_element(Some(focused)))?;
        }
        Ok(Val::undef())
    }

    /// `DocumentOrShadowRoot.customElementRegistry` and
    /// `Element.customElementRegistry` (WHATWG DOM §4.6/§4.8).
    ///
    /// A document or shadow root resolves to the realm's single
    /// `CustomElementRegistry`; an element with no scoped registry answers
    /// `null` (scoped registries are not implemented in this tier).
    pub(crate) fn dom_custom_element_registry(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        match node_type {
            NODE_TYPE_DOCUMENT => {
                let window = self.window_object()?;
                self.get_str(window, "customElements")
            }
            NODE_TYPE_FRAGMENT => {
                if self
                    .dom_host_call(|host| host.shadow_root_info(handle))?
                    .is_some()
                {
                    let window = self.window_object()?;
                    self.get_str(window, "customElements")
                } else {
                    Err(self.type_error("Illegal invocation"))
                }
            }
            NODE_TYPE_ELEMENT => Ok(Val::null()),
            _ => Err(self.type_error("Illegal invocation")),
        }
    }

    pub(crate) fn dom_append(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let document = self.dom_document_of(parent)?;
        let fragment = self.dom_build_fragment(args, document)?;
        let roots = self.dom_host_call(|host| host.child_nodes(fragment))?;
        self.dom_host_call(|host| host.append_child(parent, fragment))?;
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    pub(crate) fn dom_prepend(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let document = self.dom_document_of(parent)?;
        let fragment = self.dom_build_fragment(args, document)?;
        let roots = self.dom_host_call(|host| host.child_nodes(fragment))?;
        let first = self.dom_host_call(|host| host.first_child(parent))?;
        self.dom_host_call(|host| host.insert_before(parent, fragment, first))?;
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    pub(crate) fn dom_replace_children(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let document = self.dom_document_of(parent)?;
        let fragment = self.dom_build_fragment(args, document)?;
        let inserted_roots = self.dom_host_call(|host| host.child_nodes(fragment))?;
        // Spec: WHATWG DOM §4.2.3, replace all — the host suppresses both halves
        // and queues one tree mutation record for the whole operation.
        let removed_roots = self.dom_host_call(|host| host.child_nodes(parent))?;
        for &child in &removed_roots {
            self.dom_pre_remove_node(child)?;
        }
        self.dom_host_call(|host| host.replace_all(parent, Some(fragment)))?;
        let mut roots = removed_roots;
        roots.extend(inserted_roots);
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    pub(crate) fn dom_set_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_attribute_receiver_handle(this)?;
        let name = self.to_string(name)?;
        // A processing instruction's pseudo-attribute value must be XML `Char`,
        // and the host stores text as UTF-8, so an unpaired surrogate — which
        // `to_string` would replace — has to be rejected before the round trip.
        if self.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_PI {
            let units = self.string_units(value)?;
            if has_unpaired_surrogate(&units) {
                return Err(self.dom_exception(
                    "InvalidCharacterError",
                    "the value contains an unpaired surrogate",
                ));
            }
        }
        let value = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute(handle, &name, &value))?;
        // WHATWG HTML §7.4.1: body/frameset event-handler content attributes
        // forward to the window slot.
        let lowered = name.to_ascii_lowercase();
        self.dom_event_handler_invalidate(handle, &lowered)?;
        self.dom_forward_body_handler(handle, &lowered, Some(&value))?;
        Ok(Val::undef())
    }

    pub(crate) fn dom_get_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_attribute_receiver_handle(this)?;
        let name = self.to_string(name)?;
        match self.dom_host_call(|host| host.get_attribute(handle, &name))? {
            Some(value) => self.new_string(&value),
            None => Ok(Val::null()),
        }
    }

    /// `Element.setAttributeNS(namespace, qualifiedName, value)`.
    ///
    /// Spec: WHATWG DOM §4.9. The namespace is `DOMString?`; identity is
    /// `(namespace, local name)`.
    pub(crate) fn dom_set_attribute_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        qualified_name: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let name = self.to_string(qualified_name)?;
        let value = self.to_string(value)?;
        self.dom_host_call(|host| {
            host.set_attribute_ns(element, namespace.as_deref(), &name, &value)
        })?;
        // WHATWG HTML §7.4.1: only a null-namespace content attribute
        // forwards to the window slot.
        if namespace.is_none() {
            self.dom_event_handler_invalidate(element, &name)?;
            self.dom_forward_body_handler(element, &name, Some(&value))?;
        }
        Ok(Val::undef())
    }

    /// `Element.getAttributeNS(namespace, localName)`.
    ///
    /// Spec: WHATWG DOM §4.9. The local name is used verbatim; it is not split
    /// on a colon.
    pub(crate) fn dom_get_attribute_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let local_name = self.to_string(local_name)?;
        match self.dom_host_call(|host| {
            host.get_attribute_ns(element, namespace.as_deref(), &local_name)
        })? {
            Some(value) => self.new_string(&value),
            None => Ok(Val::null()),
        }
    }

    /// `Element.hasAttributeNS(namespace, localName)`.
    ///
    /// Spec: WHATWG DOM §4.9.
    pub(crate) fn dom_has_attribute_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let local_name = self.to_string(local_name)?;
        let present = self.dom_host_call(|host| {
            host.has_attribute_ns(element, namespace.as_deref(), &local_name)
        })?;
        Ok(Val::bool(present))
    }

    /// `Element.removeAttributeNS(namespace, localName)`.
    ///
    /// Spec: WHATWG DOM §4.9. A missing attribute is a successful no-op.
    pub(crate) fn dom_remove_attribute_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let local_name = self.to_string(local_name)?;
        self.dom_remove_attribute_ns_with_wrappers(element, namespace.as_deref(), &local_name)?;
        if namespace.is_none() {
            self.dom_event_handler_invalidate(element, &local_name)?;
            self.dom_forward_body_handler(element, &local_name, None)?;
        }
        Ok(Val::undef())
    }

    pub(crate) fn dom_id(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        // `Element.id` reflects an absent attribute as the empty string.
        match self.dom_host_call(|host| host.get_attribute(handle, "id"))? {
            Some(value) => self.new_string(&value),
            None => self.new_string(""),
        }
    }

    pub(crate) fn dom_set_id(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute(handle, "id", &text))?;
        Ok(Val::undef())
    }

    pub(crate) fn dom_text_content(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if matches!(node_type, NODE_TYPE_DOCUMENT | NODE_TYPE_DOCUMENT_TYPE) {
            // WHATWG DOM §4.4: the Document and DocumentType getters return null.
            return Ok(Val::null());
        }
        let text = self.dom_host_call(|host| host.text_content(handle))?;
        self.new_string(&text)
    }

    pub(crate) fn dom_set_text_content(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if matches!(node_type, NODE_TYPE_DOCUMENT | NODE_TYPE_DOCUMENT_TYPE) {
            // WHATWG DOM §4.4: the Document and DocumentType setters do nothing.
            return Ok(Val::undef());
        }
        let text = self.to_string(value)?;
        let removed_roots = self.dom_host_call(|host| host.child_nodes(handle))?;
        self.dom_pre_remove_children(handle)?;
        self.dom_host_call(|host| host.set_text_content(handle, &text))?;
        self.ce_after_tree_mutation(Val::undef(), &removed_roots)
    }

    pub(crate) fn dom_node_type(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        Ok(Val::number(f64::from(node_type)))
    }

    /// `Element.innerHTML` getter.
    ///
    /// Spec: WHATWG DOM §4.6, `Element.innerHTML`; WHATWG HTML §13.3
    /// (serializing HTML fragments). The host parses and serializes; the VM
    /// enforces the element brand.
    pub(crate) fn dom_inner_html(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let html = self.dom_host_call(|host| host.inner_html(element))?;
        self.new_string(&html)
    }

    /// `Element.innerHTML` setter.
    ///
    /// Spec: WHATWG DOM §4.6, `Element.innerHTML` setter. Reflection-only markup
    /// is not executable here: no handler attributes are compiled, so the setter
    /// only mutates the tree.
    pub(crate) fn dom_set_inner_html(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let html = self.to_string(value)?;
        let mut roots = self.dom_host_call(|host| host.child_nodes(element))?;
        self.dom_pre_remove_children(element)?;
        self.dom_host_call(|host| host.set_inner_html(element, &html))?;
        roots.push(element);
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    /// `Element.outerHTML` getter.
    ///
    /// Spec: WHATWG DOM §4.6; WHATWG HTML §13.3. The setter is not installed:
    /// WHATWG DOM §4.6's setter requires replacing the receiver with a parsed
    /// sibling list in the parent's context, which needs a parse-into-parent host
    /// service this lane does not have. The property is therefore read-only, and
    /// an assignment is a silent no-op in sloppy mode like any accessor without a
    /// setter.
    pub(crate) fn dom_outer_html(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let html = self.dom_host_call(|host| host.outer_html(element))?;
        self.new_string(&html)
    }

    /// `Element.tagName`.
    ///
    /// Spec: WHATWG DOM §4.6: the qualified name, ASCII-uppercased for HTML.
    pub(crate) fn dom_tag_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.dom_host_call(|host| host.tag_name(element))?;
        self.new_string(&name)
    }

    /// `Node.localName`, WHATWG DOM §4.4: the local name for an element and
    /// `null` for every other node kind.
    pub(crate) fn dom_local_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Ok(Val::null());
        }
        let name = self.dom_host_call(|host| host.local_name(handle))?;
        self.new_string(&name)
    }

    /// `Node.namespaceURI`, WHATWG DOM §4.4; `null` for a non-element (and for
    /// an element in the null namespace).
    pub(crate) fn dom_namespace_uri(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Ok(Val::null());
        }
        match self.dom_host_call(|host| host.namespace_uri(handle))? {
            Some(uri) => self.new_string(&uri),
            None => Ok(Val::null()),
        }
    }

    /// `Node.prefix`, WHATWG DOM §4.4: `null` for every non-element node and for
    /// an element created without a namespace prefix.
    pub(crate) fn dom_prefix(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Ok(Val::null());
        }
        match self.dom_host_call(|host| host.prefix(handle))? {
            Some(prefix) => self.new_string(&prefix),
            None => Ok(Val::null()),
        }
    }

    /// `Node.ownerDocument`, WHATWG DOM §4.4. A document reports `null`; every
    /// other node reports its document, and the wrapper cache keeps identity.
    pub(crate) fn dom_owner_document(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_DOCUMENT {
            return Ok(Val::null());
        }
        let document = self.dom_host_call(|host| host.owner_document(handle))?;
        self.dom_wrap(document)
    }

    /// `Element.className` getter, WHATWG DOM §4.6: reflects the `class`
    /// attribute, absent meaning the empty string.
    pub(crate) fn dom_class_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.dom_host_call(|host| host.class_name(element))?;
        self.new_string(&name)
    }

    /// `Element.className` setter, WHATWG DOM §4.6.
    pub(crate) fn dom_set_class_name(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.to_string(value)?;
        self.dom_host_call(|host| host.set_class_name(element, &name))?;
        Ok(Val::undef())
    }

    /// `Element.attributes`, WHATWG DOM §4.6 and §4.9.
    ///
    /// Returns the element's one `[SameObject]` `NamedNodeMap`. `length`, `item`,
    /// and the named lookups read the host attribute list on every call, so the
    /// map is live; the own numeric index properties are refreshed here so
    /// `element.attributes[0]` observes the current list. The `Attr` objects in
    /// it are the live wrappers from [`super::dom_attr`].
    pub(crate) fn dom_attributes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_attributes_map(this)
    }

    /// `Element.hasAttribute(name)`, WHATWG DOM §4.6.
    pub(crate) fn dom_has_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_attribute_receiver_handle(this)?;
        let name = self.to_string(name)?;
        let present = self
            .dom_host_call(|host| host.get_attribute(element, &name))?
            .is_some();
        Ok(Val::bool(present))
    }

    /// `Element.removeAttribute(name)`, WHATWG DOM §4.6. A missing attribute is
    /// a no-op; an `Attr` wrapper that was handed out becomes detached at its
    /// last value (§4.9).
    pub(crate) fn dom_remove_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_attribute_receiver_handle(this)?;
        let name = self.to_string(name)?;
        self.dom_remove_attribute_with_wrappers(element, &name)?;
        let lowered = name.to_ascii_lowercase();
        self.dom_event_handler_invalidate(element, &lowered)?;
        self.dom_forward_body_handler(element, &lowered, None)?;
        Ok(Val::undef())
    }

    /// `Element.getAttributeNames()`, WHATWG DOM §4.6: insertion order.
    pub(crate) fn dom_get_attribute_names(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_attribute_receiver_handle(this)?;
        let names = self.dom_host_call(|host| host.attribute_names(element))?;
        let array = self.new_array()?;
        for (index, name) in names.iter().enumerate() {
            let value = self.new_string(name)?;
            self.set_str(array, &index.to_string(), value, false)?;
        }
        Ok(array)
    }

    /// `Element.toggleAttribute(name, force)`, WHATWG DOM §4.6.
    ///
    /// `force` absent is the three-state `boolean?`: `undefined`/missing toggles,
    /// an explicit boolean forces add (`true`) or remove (`false`). Presence is
    /// read before any mutation, and the name is converted and validated through
    /// the host before the result is computed, so an invalid name throws even
    /// when nothing would change.
    pub(crate) fn dom_toggle_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        force: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_attribute_receiver_handle(this)?;
        let name = self.to_string(name)?;
        let force = if self.is_undefined(force) {
            None
        } else {
            Some(self.to_boolean(force)?)
        };
        let present = self
            .dom_host_call(|host| host.get_attribute(element, &name))?
            .is_some();
        let result = match force {
            Some(true) if present => true,
            Some(true) => {
                self.dom_host_call(|host| host.set_attribute(element, &name, ""))?;
                true
            }
            Some(false) if present => {
                self.dom_remove_attribute_with_wrappers(element, &name)?;
                false
            }
            Some(false) => false,
            None if present => {
                self.dom_remove_attribute_with_wrappers(element, &name)?;
                false
            }
            None => {
                self.dom_host_call(|host| host.set_attribute(element, &name, ""))?;
                true
            }
        };
        Ok(Val::bool(result))
    }

    /// `Node.nodeValue` getter, WHATWG DOM §4.4: character data, or `null`.
    pub(crate) fn dom_node_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.node_value(handle))? {
            Some(data) => self.new_string(&data),
            None => Ok(Val::null()),
        }
    }

    /// `Node.nodeValue` setter, WHATWG DOM §4.4.
    ///
    /// Spec: "On setting, if the given value is null, act as if it was the empty
    /// string instead." A `Text` or `Comment` receiver replaces its data;
    /// element, document, fragment, and doctype receivers ignore the assignment.
    pub(crate) fn dom_set_node_value(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let text = if self.is_null(value) {
            String::new()
        } else {
            self.to_string(value)?
        };
        self.dom_host_call(|host| host.set_node_value(handle, &text))?;
        Ok(Val::undef())
    }

    /// `Document.title` getter, WHATWG HTML (`Document.title`).
    ///
    /// Spec: an SVG `svg` document element reports its descendant text; a
    /// non-HTML document element reports the empty string; otherwise the child
    /// text content of the first `title` element in the document element's
    /// subtree in tree order, or the empty string when there is none. The spec
    /// prefers a title that is a child of `head` and falls back to tree order;
    /// the two differ only when a `title` inside `body` precedes the head's, and
    /// this implementation takes the tree-order answer.
    pub(crate) fn dom_title(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let Some(root) = self.dom_host_call(|host| host.document_element_of(document))? else {
            return self.new_string("");
        };
        let namespace = self.dom_host_call(|host| host.namespace_uri(root))?;
        if namespace.as_deref() == Some(SVG_NAMESPACE_URI)
            && self.dom_host_call(|host| host.local_name(root))? == "svg"
        {
            let text = self.dom_host_call(|host| host.text_content(root))?;
            return self.new_string(&text);
        }
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return self.new_string("");
        }
        match self.dom_title_element(root)? {
            Some(title) => {
                let text = self.dom_host_call(|host| host.text_content(title))?;
                self.new_string(&text)
            }
            None => self.new_string(""),
        }
    }

    /// `Document.title` setter, WHATWG HTML (`Document.title`).
    ///
    /// Spec: an SVG `svg` document element has its children replaced by one text
    /// node carrying the value; a `null` or non-HTML document element makes the
    /// assignment a no-op; otherwise the first `title` element in tree order is
    /// replaced, and when none exists a `head` (created only if absent) receives
    /// a new `title`.
    pub(crate) fn dom_set_title(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let text = self.to_string(value)?;
        let Some(root) = self.dom_host_call(|host| host.document_element_of(document))? else {
            return Ok(Val::undef());
        };
        let namespace = self.dom_host_call(|host| host.namespace_uri(root))?;
        if namespace.as_deref() == Some(SVG_NAMESPACE_URI)
            && self.dom_host_call(|host| host.local_name(root))? == "svg"
        {
            self.dom_host_call(|host| host.set_text_content(root, &text))?;
            return Ok(Val::undef());
        }
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Ok(Val::undef());
        }
        if let Some(title) = self.dom_title_element(root)? {
            self.dom_host_call(|host| host.set_text_content(title, &text))?;
            return Ok(Val::undef());
        }
        let head = match self.dom_head_element(root)? {
            Some(head) => head,
            None => {
                let head = self.dom_host_call(|host| host.create_element_in(document, "head"))?;
                self.dom_host_call(|host| host.append_child(root, head))?;
                head
            }
        };
        let title = self.dom_host_call(|host| host.create_element_in(document, "title"))?;
        self.dom_host_call(|host| host.append_child(head, title))?;
        self.dom_host_call(|host| host.set_text_content(title, &text))?;
        Ok(Val::undef())
    }

    /// The first HTML `title` element in `root`'s subtree, in tree order.
    ///
    /// Spec: WHATWG HTML (`Document.title`). The host performs the tag search;
    /// the namespace and local-name filters keep an SVG `title` out, which is a
    /// different element with a different namespace.
    fn dom_title_element(&mut self, root: u64) -> Result<Option<u64>, Fail<'gc>> {
        for candidate in self.dom_host_call(|host| host.get_elements_by_tag_name(root, "title"))? {
            if self
                .dom_host_call(|host| host.namespace_uri(candidate))?
                .as_deref()
                == Some(HTML_NAMESPACE_URI)
                && self.dom_host_call(|host| host.local_name(candidate))? == "title"
            {
                return Ok(Some(candidate));
            }
        }
        Ok(None)
    }

    /// The HTML `head` child of `root`, if any.
    ///
    /// Spec: WHATWG HTML (`Document.title` setter) only needs a head *child* of
    /// the document element; a nested `head` is not a title container.
    fn dom_head_element(&mut self, root: u64) -> Result<Option<u64>, Fail<'gc>> {
        for child in self.dom_host_call(|host| host.children(root))? {
            if self
                .dom_host_call(|host| host.namespace_uri(child))?
                .as_deref()
                == Some(HTML_NAMESPACE_URI)
                && self.dom_host_call(|host| host.local_name(child))? == "head"
            {
                return Ok(Some(child));
            }
        }
        Ok(None)
    }

    /// `Document.head` (WHATWG HTML §4.2.4). The first HTML `head` child of the
    /// document element, or `null` when the document has no head.
    pub(crate) fn dom_document_head(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let Some(root) = self.dom_host_call(|host| host.document_element_of(document))? else {
            return Ok(Val::null());
        };
        match self.dom_head_element(root)? {
            Some(head) => self.dom_wrap(head),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_node_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let name = self.dom_host_call(|host| host.node_name(handle))?;
        self.new_string(&name)
    }

    pub(crate) fn dom_parent(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.parent(handle))? {
            Some(parent) => self.dom_wrap(parent),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_child_nodes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        self.dom_cached_collection(
            handle,
            'k',
            COLLECTION_CHILD_NODES,
            DOM_NODE_LIST_PROTO_ROOT,
            0,
        )
    }

    pub(crate) fn dom_first_child(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.first_child(handle))? {
            Some(child) => self.dom_wrap(child),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_next_sibling(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.next_sibling(handle))? {
            Some(sibling) => self.dom_wrap(sibling),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_previous_sibling(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.previous_sibling(handle))? {
            Some(sibling) => self.dom_wrap(sibling),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_last_child(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.last_child(handle))? {
            Some(child) => self.dom_wrap(child),
            None => Ok(Val::null()),
        }
    }

    /// `Node.prototype.isConnected` getter (WHATWG DOM §4.2.2, §4.4).
    pub(crate) fn dom_is_connected(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let connected = self.dom_host_call(|host| host.is_connected(handle))?;
        Ok(Val::bool(connected))
    }
}
