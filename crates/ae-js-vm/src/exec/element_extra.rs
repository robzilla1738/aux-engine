//! Additional `Element`, `ShadowRoot`, and `HTMLElement` HTML members:
//! HTML fragment insertion/serialization, `outerText`, editing metadata, and
//! `ShadowRoot.activeElement`.
//!
//! Spec: WHATWG HTML §4.5 (`Element.outerHTML`, HTML fragment serialization
//! and parsing), §13.2.6 (`setHTML`/`appendHTML`/`prependHTML`/`beforeHTML`/
//! `afterHTML`/`replaceWithHTML` and opaque-subtree streaming insertion),
//! §3.2.6–§3.2.7 (`HTMLElement` reflected metadata and `outerText`), §6.1
//! (`popover` state), and §4.8 (`ShadowRoot.activeElement`).

use std::collections::HashSet;

use super::{Fail, Interp, Val, host};
use crate::native::{
    Method, N_DOM_OUTER_HTML, def_dom_accessor, def_dom_attribute, install_enumerable,
};

const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";

pub(crate) const N_EL_GET_HTML: u32 = 6000;
pub(crate) const N_EL_OUTER_HTML_SET: u32 = 6001;
pub(crate) const N_EL_SET_HTML: u32 = 6002;
pub(crate) const N_EL_APPEND_HTML: u32 = 6003;
pub(crate) const N_EL_PREPEND_HTML: u32 = 6004;
pub(crate) const N_EL_BEFORE_HTML: u32 = 6005;
pub(crate) const N_EL_AFTER_HTML: u32 = 6006;
pub(crate) const N_EL_REPLACE_WITH_HTML: u32 = 6007;
pub(crate) const N_EL_APPEND_HTML_UNSAFE: u32 = 6008;
pub(crate) const N_EL_PREPEND_HTML_UNSAFE: u32 = 6009;
pub(crate) const N_EL_BEFORE_HTML_UNSAFE: u32 = 6010;
pub(crate) const N_EL_AFTER_HTML_UNSAFE: u32 = 6011;
pub(crate) const N_EL_REPLACE_WITH_HTML_UNSAFE: u32 = 6012;
pub(crate) const N_EL_SHADOW_ACTIVE_ELEMENT: u32 = 6013;
pub(crate) const N_HTML_TRANSLATE: u32 = 6014;
pub(crate) const N_HTML_TRANSLATE_SET: u32 = 6015;
pub(crate) const N_HTML_ACCESS_KEY_LABEL: u32 = 6016;
pub(crate) const N_HTML_DRAGGABLE: u32 = 6017;
pub(crate) const N_HTML_DRAGGABLE_SET: u32 = 6018;
pub(crate) const N_HTML_SPELLCHECK: u32 = 6019;
pub(crate) const N_HTML_SPELLCHECK_SET: u32 = 6020;
pub(crate) const N_HTML_WRITING_SUGGESTIONS: u32 = 6021;
pub(crate) const N_HTML_WRITING_SUGGESTIONS_SET: u32 = 6022;
pub(crate) const N_HTML_OUTER_TEXT: u32 = 6023;
pub(crate) const N_HTML_OUTER_TEXT_SET: u32 = 6024;
pub(crate) const N_HTML_HEADING_OFFSET: u32 = 6025;
pub(crate) const N_HTML_HEADING_OFFSET_SET: u32 = 6026;
pub(crate) const N_HTML_HEADING_RESET: u32 = 6027;
pub(crate) const N_HTML_HEADING_RESET_SET: u32 = 6028;
pub(crate) const N_HTML_IS_CONTENT_EDITABLE: u32 = 6029;

/// Whether `id` belongs to this element extension module.
pub(crate) fn owns(id: u32) -> bool {
    (N_EL_GET_HTML..=N_HTML_IS_CONTENT_EDITABLE).contains(&id)
}

/// Dispatches the element-extension native calls.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_EL_GET_HTML => vm.element_get_html(this, arg(0), args.len()),
        N_EL_OUTER_HTML_SET => vm.element_set_outer_html(this, arg(0), args.len()),
        N_EL_SET_HTML => vm.element_set_html(this, arg(0), arg(1), args.len(), true),
        N_EL_APPEND_HTML => {
            vm.element_insert_html(this, arg(0), arg(1), args.len(), Insert::Append, true)
        }
        N_EL_PREPEND_HTML => {
            vm.element_insert_html(this, arg(0), arg(1), args.len(), Insert::Prepend, true)
        }
        N_EL_BEFORE_HTML => {
            vm.element_insert_html(this, arg(0), arg(1), args.len(), Insert::Before, true)
        }
        N_EL_AFTER_HTML => {
            vm.element_insert_html(this, arg(0), arg(1), args.len(), Insert::After, true)
        }
        N_EL_REPLACE_WITH_HTML => {
            vm.element_insert_html(this, arg(0), arg(1), args.len(), Insert::Replace, true)
        }
        N_EL_APPEND_HTML_UNSAFE => {
            vm.element_insert_html(this, arg(0), arg(1), args.len(), Insert::Append, false)
        }
        N_EL_PREPEND_HTML_UNSAFE => {
            vm.element_insert_html(this, arg(0), arg(1), args.len(), Insert::Prepend, false)
        }
        N_EL_BEFORE_HTML_UNSAFE => {
            vm.element_insert_html(this, arg(0), arg(1), args.len(), Insert::Before, false)
        }
        N_EL_AFTER_HTML_UNSAFE => {
            vm.element_insert_html(this, arg(0), arg(1), args.len(), Insert::After, false)
        }
        N_EL_REPLACE_WITH_HTML_UNSAFE => {
            vm.element_insert_html(this, arg(0), arg(1), args.len(), Insert::Replace, false)
        }
        N_EL_SHADOW_ACTIVE_ELEMENT => vm.shadow_active_element(this),
        N_HTML_TRANSLATE => vm.html_translate(this),
        N_HTML_TRANSLATE_SET => vm.html_set_translate(this, arg(0)),
        N_HTML_ACCESS_KEY_LABEL => vm.html_access_key_label(this),
        N_HTML_DRAGGABLE => vm.html_draggable(this),
        N_HTML_DRAGGABLE_SET => vm.html_set_draggable(this, arg(0)),
        N_HTML_SPELLCHECK => vm.html_spellcheck(this),
        N_HTML_SPELLCHECK_SET => vm.html_set_spellcheck(this, arg(0)),
        N_HTML_WRITING_SUGGESTIONS => vm.html_writing_suggestions(this),
        N_HTML_WRITING_SUGGESTIONS_SET => vm.html_set_writing_suggestions(this, arg(0)),
        N_HTML_OUTER_TEXT => vm.html_outer_text(this),
        N_HTML_OUTER_TEXT_SET => vm.html_set_outer_text(this, arg(0)),
        N_HTML_HEADING_OFFSET => vm.html_heading_offset(this),
        N_HTML_HEADING_OFFSET_SET => vm.html_set_heading_offset(this, arg(0)),
        N_HTML_HEADING_RESET => vm.html_heading_reset(this),
        N_HTML_HEADING_RESET_SET => vm.html_set_heading_reset(this, arg(0)),
        N_HTML_IS_CONTENT_EDITABLE => vm.html_is_content_editable(this),
        _ => Err(host("unknown element extension native id")),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Insert {
    Append,
    Prepend,
    Before,
    After,
    Replace,
}

/// Installs the additional Element, ShadowRoot, and HTMLElement members.
pub(crate) fn install<'gc>(
    scope: &mut ae_gc::GcScope<'gc>,
    element_proto: ae_gc::Gc<'gc, crate::cell::JsCell>,
    character_data_proto: ae_gc::Gc<'gc, crate::cell::JsCell>,
    shadow_root_proto: ae_gc::Gc<'gc, crate::cell::JsCell>,
    html_element_proto: ae_gc::Gc<'gc, crate::cell::JsCell>,
    object_proto: ae_gc::Gc<'gc, crate::cell::JsCell>,
    string_proto: ae_gc::Gc<'gc, crate::cell::JsCell>,
    function_proto: ae_gc::Gc<'gc, crate::cell::JsCell>,
) -> Result<(), ae_gc::GcError> {
    def_dom_accessor(
        scope,
        element_proto,
        "outerHTML",
        N_DOM_OUTER_HTML,
        Some(N_EL_OUTER_HTML_SET),
        function_proto,
    )?;
    for proto in [element_proto, shadow_root_proto] {
        install_enumerable(
            scope,
            proto,
            object_proto,
            string_proto,
            function_proto,
            &[
                Method {
                    name: "getHTML",
                    id: N_EL_GET_HTML,
                    length: 0,
                },
                Method {
                    name: "setHTML",
                    id: N_EL_SET_HTML,
                    length: 1,
                },
                Method {
                    name: "appendHTML",
                    id: N_EL_APPEND_HTML,
                    length: 1,
                },
                Method {
                    name: "prependHTML",
                    id: N_EL_PREPEND_HTML,
                    length: 1,
                },
            ],
        )?;
    }
    install_enumerable(
        scope,
        element_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "beforeHTML",
                id: N_EL_BEFORE_HTML,
                length: 1,
            },
            Method {
                name: "afterHTML",
                id: N_EL_AFTER_HTML,
                length: 1,
            },
            Method {
                name: "replaceWithHTML",
                id: N_EL_REPLACE_WITH_HTML,
                length: 1,
            },
            Method {
                name: "appendHTMLUnsafe",
                id: N_EL_APPEND_HTML_UNSAFE,
                length: 1,
            },
            Method {
                name: "prependHTMLUnsafe",
                id: N_EL_PREPEND_HTML_UNSAFE,
                length: 1,
            },
            Method {
                name: "beforeHTMLUnsafe",
                id: N_EL_BEFORE_HTML_UNSAFE,
                length: 1,
            },
            Method {
                name: "afterHTMLUnsafe",
                id: N_EL_AFTER_HTML_UNSAFE,
                length: 1,
            },
            Method {
                name: "replaceWithHTMLUnsafe",
                id: N_EL_REPLACE_WITH_HTML_UNSAFE,
                length: 1,
            },
        ],
    )?;
    install_enumerable(
        scope,
        shadow_root_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "appendHTMLUnsafe",
                id: N_EL_APPEND_HTML_UNSAFE,
                length: 1,
            },
            Method {
                name: "prependHTMLUnsafe",
                id: N_EL_PREPEND_HTML_UNSAFE,
                length: 1,
            },
        ],
    )?;
    install_enumerable(
        scope,
        character_data_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "beforeHTML",
                id: N_EL_BEFORE_HTML,
                length: 1,
            },
            Method {
                name: "afterHTML",
                id: N_EL_AFTER_HTML,
                length: 1,
            },
            Method {
                name: "replaceWithHTML",
                id: N_EL_REPLACE_WITH_HTML,
                length: 1,
            },
            Method {
                name: "beforeHTMLUnsafe",
                id: N_EL_BEFORE_HTML_UNSAFE,
                length: 1,
            },
            Method {
                name: "afterHTMLUnsafe",
                id: N_EL_AFTER_HTML_UNSAFE,
                length: 1,
            },
            Method {
                name: "replaceWithHTMLUnsafe",
                id: N_EL_REPLACE_WITH_HTML_UNSAFE,
                length: 1,
            },
        ],
    )?;
    def_dom_attribute(
        scope,
        shadow_root_proto,
        "activeElement",
        N_EL_SHADOW_ACTIVE_ELEMENT,
        function_proto,
    )?;

    for (name, getter, setter) in [
        ("translate", N_HTML_TRANSLATE, Some(N_HTML_TRANSLATE_SET)),
        ("accessKeyLabel", N_HTML_ACCESS_KEY_LABEL, None),
        ("draggable", N_HTML_DRAGGABLE, Some(N_HTML_DRAGGABLE_SET)),
        ("spellcheck", N_HTML_SPELLCHECK, Some(N_HTML_SPELLCHECK_SET)),
        (
            "writingSuggestions",
            N_HTML_WRITING_SUGGESTIONS,
            Some(N_HTML_WRITING_SUGGESTIONS_SET),
        ),
        ("outerText", N_HTML_OUTER_TEXT, Some(N_HTML_OUTER_TEXT_SET)),
        (
            "headingOffset",
            N_HTML_HEADING_OFFSET,
            Some(N_HTML_HEADING_OFFSET_SET),
        ),
        (
            "headingReset",
            N_HTML_HEADING_RESET,
            Some(N_HTML_HEADING_RESET_SET),
        ),
        ("isContentEditable", N_HTML_IS_CONTENT_EDITABLE, None),
    ] {
        if setter.is_some() {
            def_dom_accessor(
                scope,
                html_element_proto,
                name,
                getter,
                setter,
                function_proto,
            )?;
        } else {
            def_dom_attribute(scope, html_element_proto, name, getter, function_proto)?;
        }
    }
    Ok(())
}

impl<'gc> Interp<'gc> {
    fn element_handle_only(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        self.dom_element_handle(this)
    }

    fn html_element_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    fn html_target_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        if let Ok((root, _)) = self.dom_shadow_receiver(this) {
            Ok(root)
        } else {
            self.dom_element_handle(this)
        }
    }

    fn parse_fragment_scratch(&mut self, document: u64, markup: &str) -> Result<u64, Fail<'gc>> {
        let scratch = self.dom_host_call(|host| host.create_element_in(document, "body"))?;
        self.dom_host_call(|host| host.set_inner_html(scratch, markup))?;
        Ok(scratch)
    }

    fn sanitize_tree(&mut self, root: u64) -> Result<(), Fail<'gc>> {
        let children = self.dom_host_call(|host| host.child_nodes(root))?;
        for child in children {
            self.sanitize_node(child)?;
        }
        Ok(())
    }

    fn sanitize_node(&mut self, node: u64) -> Result<(), Fail<'gc>> {
        let node_type = self.dom_host_call(|host| host.node_type(node))?;
        if node_type == 8 {
            if let Some(parent) = self.dom_host_call(|host| host.parent(node))? {
                self.dom_host_call(|host| host.remove_child(parent, node))?;
            }
            return Ok(());
        }
        if node_type != 1 {
            return Ok(());
        }
        let namespace = self.dom_host_call(|host| host.namespace_uri(node))?;
        let local = self.dom_host_call(|host| host.local_name(node))?;
        if namespace.as_deref() == Some(HTML_NAMESPACE_URI)
            && matches!(
                local.to_ascii_lowercase().as_str(),
                "script"
                    | "object"
                    | "embed"
                    | "iframe"
                    | "frame"
                    | "frameset"
                    | "applet"
                    | "base"
                    | "link"
                    | "meta"
                    | "param"
            )
        {
            if let Some(parent) = self.dom_host_call(|host| host.parent(node))? {
                self.dom_host_call(|host| host.remove_child(parent, node))?;
            }
            return Ok(());
        }
        let names = self.dom_host_call(|host| host.attribute_names(node))?;
        for name in names {
            let lower = name.to_ascii_lowercase();
            let mut remove = lower.starts_with("on") || lower == "srcdoc";
            if !remove
                && matches!(
                    lower.as_str(),
                    "href" | "src" | "action" | "formaction" | "xlink:href" | "poster" | "data"
                )
                && let Some(value) = self.dom_host_call(|host| host.get_attribute(node, &name))?
            {
                let normalized = value.trim_start().to_ascii_lowercase();
                if normalized.starts_with("javascript:")
                    || normalized.starts_with("vbscript:")
                    || normalized.starts_with("data:text/html")
                {
                    remove = true;
                }
            }
            if remove {
                self.dom_host_call(|host| host.remove_attribute(node, &name))?;
            }
        }
        let children = self.dom_host_call(|host| host.child_nodes(node))?;
        for child in children {
            self.sanitize_node(child)?;
        }
        Ok(())
    }

    pub(crate) fn parsed_children(
        &mut self,
        document: u64,
        markup: &str,
        sanitize: bool,
    ) -> Result<Vec<u64>, Fail<'gc>> {
        let scratch = self.parse_fragment_scratch(document, markup)?;
        if sanitize {
            self.sanitize_tree(scratch)?;
        }
        self.dom_host_call(|host| host.child_nodes(scratch))
    }

    fn element_get_html(
        &mut self,
        this: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count > 0 && !self.is_undefined(options) && !self.is_null(options) {
            if !self.is_object(options)? {
                return Err(self.type_error("GetHTMLOptions must be an object"));
            }
        }
        let markup = if let Ok((root, _)) = self.dom_shadow_receiver(this) {
            self.dom_host_call(|host| host.shadow_inner_html(root))?
        } else {
            let element = self.element_handle_only(this)?;
            self.dom_host_call(|host| host.inner_html(element))?
        };
        self.new_string(&markup)
    }

    pub(crate) fn element_non_doctype_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if matches!(node_type, 1 | 3 | 4 | 7 | 8) {
            Ok(handle)
        } else {
            Err(self.type_error("Illegal invocation"))
        }
    }

    /// Applies parsed fragment children to `target` in one of the six HTML
    /// insertion positions (0 set, 1 append, 2 prepend, 3 before, 4 after,
    /// 5 replace).
    pub(crate) fn element_apply_children(
        &mut self,
        target: u64,
        mode: u32,
        children: Vec<u64>,
    ) -> Result<(), Fail<'gc>> {
        match mode {
            0 => {
                let existing = self.dom_host_call(|host| host.child_nodes(target))?;
                for child in existing {
                    self.dom_host_call(|host| host.remove_child(target, child))?;
                }
                for child in children {
                    self.dom_host_call(|host| host.append_child(target, child))?;
                }
            }
            1 => {
                for child in children {
                    self.dom_host_call(|host| host.append_child(target, child))?;
                }
            }
            2 => {
                let existing = self.dom_host_call(|host| host.child_nodes(target))?;
                let first = existing.first().copied();
                for child in children {
                    self.dom_host_call(|host| host.insert_before(target, child, first))?;
                }
            }
            3..=5 => {
                let Some(parent) = self.dom_host_call(|host| host.parent(target))? else {
                    return Ok(());
                };
                let reference = match mode {
                    3 | 5 => Some(target),
                    _ => {
                        let siblings = self.dom_host_call(|host| host.child_nodes(parent))?;
                        siblings
                            .iter()
                            .position(|node| *node == target)
                            .and_then(|index| siblings.get(index + 1).copied())
                    }
                };
                for child in children {
                    self.dom_host_call(|host| host.insert_before(parent, child, reference))?;
                }
                if mode == 5 {
                    self.dom_host_call(|host| host.remove_child(parent, target))?;
                }
            }
            _ => return Err(host("invalid HTML insertion mode")),
        }
        Ok(())
    }

    pub(crate) fn element_stream_target(
        &mut self,
        this: Val<'gc>,
        mode: u32,
    ) -> Result<u64, Fail<'gc>> {
        match mode {
            3..=5 => self.element_non_doctype_handle(this),
            _ => {
                if let Ok((root, _)) = self.dom_shadow_receiver(this) {
                    Ok(root)
                } else {
                    self.dom_element_handle(this)
                }
            }
        }
    }

    fn element_set_outer_html(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.element_handle_only(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let markup = self.to_string(value)?;
        let Some(parent) = self.dom_host_call(|host| host.parent(element))? else {
            return Err(
                self.dom_exception("NoModificationAllowedError", "the element has no parent")
            );
        };
        if self.dom_host_call(|host| host.node_type(parent))? == 9 {
            return Err(
                self.dom_exception("NoModificationAllowedError", "the parent is a Document")
            );
        }
        let document = self.dom_host_call(|host| host.owner_document(element))?;
        let children = self.parsed_children(document, &markup, false)?;
        for child in children {
            self.dom_host_call(|host| host.insert_before(parent, child, Some(element)))?;
        }
        self.dom_host_call(|host| host.remove_child(parent, element))?;
        Ok(Val::undef())
    }

    fn element_set_html(
        &mut self,
        this: Val<'gc>,
        html: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
        sanitize: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !self.is_undefined(options) && !self.is_null(options) && !self.is_object(options)? {
            return Err(self.type_error("SetHTMLOptions must be an object"));
        }
        let target = self.html_target_handle(this)?;
        let markup = self.to_string(html)?;
        let document = self.dom_host_call(|host| host.owner_document(target))?;
        let children = self.parsed_children(document, &markup, sanitize)?;
        let existing = self.dom_host_call(|host| host.child_nodes(target))?;
        for child in existing {
            self.dom_host_call(|host| host.remove_child(target, child))?;
        }
        for child in children {
            self.dom_host_call(|host| host.append_child(target, child))?;
        }
        Ok(Val::undef())
    }

    fn element_insert_html(
        &mut self,
        this: Val<'gc>,
        html: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
        position: Insert,
        sanitize: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !self.is_undefined(options) && !self.is_null(options) && !self.is_object(options)? {
            return Err(self.type_error("SetHTMLOptions must be an object"));
        }
        let mode = match position {
            Insert::Append => 1,
            Insert::Prepend => 2,
            Insert::Before => 3,
            Insert::After => 4,
            Insert::Replace => 5,
        };
        let target = self.element_stream_target(this, mode)?;
        let markup = self.to_string(html)?;
        let document = self.dom_host_call(|host| host.owner_document(target))?;
        let children = self.parsed_children(document, &markup, sanitize)?;
        self.element_apply_children(target, mode, children)?;
        Ok(Val::undef())
    }

    fn shadow_active_element(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (root, _) = self.dom_shadow_receiver(this)?;
        let Some(active) = self.dom_host_call(|host| host.focused_element())? else {
            return Ok(Val::null());
        };
        // Focus deeper in a nested shadow tree is reported as that tree's host.
        let active = self.dom_retarget_handle(active, Some(&root.to_string()))?;
        let mut seen = HashSet::new();
        let mut current = Some(active);
        while let Some(node) = current {
            if !seen.insert(node) {
                break;
            }
            if node == root {
                return self.dom_wrap(active);
            }
            current = self.dom_host_call(|host| host.parent(node))?;
        }
        Ok(Val::null())
    }

    fn html_translate(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_element_handle(this)?;
        let value = self
            .dom_host_call(|host| host.get_attribute(handle, "translate"))?
            .unwrap_or_default()
            .to_ascii_lowercase();
        Ok(Val::bool(value != "no"))
    }

    fn html_set_translate(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_element_handle(this)?;
        let enabled = self.to_boolean(value)?;
        let attr = if enabled { "" } else { "no" };
        self.dom_host_call(|host| host.set_attribute_ns(handle, None, "translate", attr))?;
        Ok(Val::undef())
    }

    fn html_access_key_label(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_element_handle(this)?;
        let key = self
            .dom_host_call(|host| host.get_attribute(handle, "accesskey"))?
            .unwrap_or_default();
        let label = match key.chars().next() {
            Some(first) => format!("Alt+{}", first.to_ascii_uppercase()),
            None => String::new(),
        };
        self.new_string(&label)
    }

    fn html_draggable(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_element_handle(this)?;
        let local = self.dom_host_call(|host| host.local_name(handle))?;
        if let Some(value) = self.dom_host_call(|host| host.get_attribute(handle, "draggable"))? {
            let lower = value.to_ascii_lowercase();
            if lower == "true" {
                return Ok(Val::bool(true));
            }
            if lower == "false" {
                return Ok(Val::bool(false));
            }
        }
        let default_true = local.eq_ignore_ascii_case("img")
            || (local.eq_ignore_ascii_case("a")
                && self
                    .dom_host_call(|host| host.get_attribute(handle, "href"))?
                    .is_some());
        Ok(Val::bool(default_true))
    }

    fn html_set_draggable(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_element_handle(this)?;
        let enabled = self.to_boolean(value)?;
        let attr = if enabled { "true" } else { "false" };
        self.dom_host_call(|host| host.set_attribute_ns(handle, None, "draggable", attr))?;
        Ok(Val::undef())
    }

    fn html_spellcheck(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let mut handle = self.html_element_handle(this)?;
        let mut seen = HashSet::new();
        loop {
            if !seen.insert(handle) {
                break;
            }
            if let Some(value) =
                self.dom_host_call(|host| host.get_attribute(handle, "spellcheck"))?
            {
                let lower = value.to_ascii_lowercase();
                if lower.is_empty() || lower == "true" {
                    return Ok(Val::bool(true));
                }
                if lower == "false" {
                    return Ok(Val::bool(false));
                }
            }
            let Some(parent) = self.dom_host_call(|host| host.parent(handle))? else {
                break;
            };
            if self.dom_host_call(|host| host.node_type(parent))? != 1 {
                break;
            }
            let namespace = self.dom_host_call(|host| host.namespace_uri(parent))?;
            if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
                break;
            }
            handle = parent;
        }
        Ok(Val::bool(true))
    }

    fn html_set_spellcheck(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_element_handle(this)?;
        let enabled = self.to_boolean(value)?;
        let attr = if enabled { "true" } else { "false" };
        self.dom_host_call(|host| host.set_attribute_ns(handle, None, "spellcheck", attr))?;
        Ok(Val::undef())
    }

    fn html_writing_suggestions(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_element_handle(this)?;
        let value = self
            .dom_host_call(|host| host.get_attribute(handle, "writingsuggestions"))?
            .unwrap_or_default();
        self.new_string(&value)
    }

    fn html_set_writing_suggestions(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_element_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| {
            host.set_attribute_ns(handle, None, "writingsuggestions", &text)
        })?;
        Ok(Val::undef())
    }

    fn html_outer_text(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_html_inner_text(this)
    }

    fn html_set_outer_text(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_element_handle(this)?;
        let text = if self.is_null(value) {
            String::new()
        } else {
            self.to_string(value)?
        };
        let Some(parent) = self.dom_host_call(|host| host.parent(handle))? else {
            return Ok(Val::undef());
        };
        let document = self.dom_host_call(|host| host.owner_document(handle))?;
        let text_node = self.dom_host_call(|host| host.create_text_in(document, &text))?;
        self.dom_host_call(|host| host.replace_child(parent, text_node, handle))?;
        Ok(Val::undef())
    }

    fn html_heading_offset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_element_handle(this)?;
        let value = self
            .dom_host_call(|host| host.get_attribute(handle, "headingoffset"))?
            .and_then(|text| text.trim().parse::<u32>().ok())
            .map_or(0, |value| value.min(8));
        Ok(Val::number(f64::from(value)))
    }

    fn html_set_heading_offset(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_element_handle(this)?;
        let parsed = self.dom_unsigned_long(value)?;
        let clamped = parsed.min(8);
        let text = clamped.to_string();
        self.dom_host_call(|host| host.set_attribute_ns(handle, None, "headingoffset", &text))?;
        Ok(Val::undef())
    }

    fn html_heading_reset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_element_handle(this)?;
        let present = self
            .dom_host_call(|host| host.get_attribute(handle, "headingreset"))?
            .is_some();
        Ok(Val::bool(present))
    }

    fn html_set_heading_reset(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_element_handle(this)?;
        if self.to_boolean(value)? {
            self.dom_host_call(|host| host.set_attribute_ns(handle, None, "headingreset", ""))?;
        } else {
            self.dom_host_call(|host| host.remove_attribute_ns(handle, None, "headingreset"))?;
        }
        Ok(Val::undef())
    }

    fn html_is_content_editable(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let mut handle = self.html_element_handle(this)?;
        let mut seen = HashSet::new();
        loop {
            if !seen.insert(handle) {
                break;
            }
            let node_type = self.dom_host_call(|host| host.node_type(handle))?;
            if node_type == 9 {
                let wrapper = self.dom_wrap(handle)?;
                let stored = self.get_str(wrapper, "\0document.designMode")?;
                let enabled = !self.is_undefined(stored)
                    && self.to_string(stored)?.eq_ignore_ascii_case("on");
                return Ok(Val::bool(enabled));
            }
            if node_type == 1 {
                let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
                if namespace.as_deref() == Some(HTML_NAMESPACE_URI)
                    && let Some(value) =
                        self.dom_host_call(|host| host.get_attribute(handle, "contenteditable"))?
                {
                    let lower = value.to_ascii_lowercase();
                    if lower.is_empty() || lower == "true" || lower == "plaintext-only" {
                        return Ok(Val::bool(true));
                    }
                    if lower == "false" {
                        return Ok(Val::bool(false));
                    }
                }
            }
            let Some(parent) = self.dom_host_call(|host| host.parent(handle))? else {
                break;
            };
            handle = parent;
        }
        Ok(Val::bool(false))
    }
}
