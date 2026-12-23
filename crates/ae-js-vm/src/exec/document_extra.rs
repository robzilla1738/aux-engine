//! Additional `Document` members: resource metadata, tree collections,
//! dynamic markup insertion, editing queries, visibility state, legacy colors,
//! and the document-only event handler attributes.
//!
//! Spec: WHATWG HTML §4.5 (`Document`), §3.1.3 / §13.2.7 (readiness and
//! visibility), §4.2.1 (`Document.all` lives in collections_extra), §7.1.2
//! (editing commands), and WHATWG DOM §4.5.

use std::time::{SystemTime, UNIX_EPOCH};

use super::{Fail, Interp, PKey, Val, host};
use crate::native::{
    DOM_HTML_COLLECTION_PROTO_ROOT, Method, def_dom_accessor, def_dom_attribute, def_gc,
    install_enumerable,
};

const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";

pub(crate) const N_DOC_LAST_MODIFIED: u32 = 5900;
pub(crate) const N_DOC_DIR: u32 = 5901;
pub(crate) const N_DOC_DIR_SET: u32 = 5902;
pub(crate) const N_DOC_BODY_SET: u32 = 5903;
pub(crate) const N_DOC_IMAGES: u32 = 5904;
pub(crate) const N_DOC_EMBEDS: u32 = 5905;
pub(crate) const N_DOC_PLUGINS: u32 = 5906;
pub(crate) const N_DOC_LINKS: u32 = 5907;
pub(crate) const N_DOC_SCRIPTS: u32 = 5908;
pub(crate) const N_DOC_CURRENT_SCRIPT: u32 = 5909;
pub(crate) const N_DOC_OPEN: u32 = 5910;
pub(crate) const N_DOC_CLOSE: u32 = 5911;
pub(crate) const N_DOC_WRITE: u32 = 5912;
pub(crate) const N_DOC_WRITELN: u32 = 5913;
pub(crate) const N_DOC_DESIGN_MODE: u32 = 5914;
pub(crate) const N_DOC_DESIGN_MODE_SET: u32 = 5915;
pub(crate) const N_DOC_EXEC_COMMAND: u32 = 5916;
pub(crate) const N_DOC_QUERY_COMMAND_ENABLED: u32 = 5917;
pub(crate) const N_DOC_QUERY_COMMAND_INDETERM: u32 = 5918;
pub(crate) const N_DOC_QUERY_COMMAND_STATE: u32 = 5919;
pub(crate) const N_DOC_QUERY_COMMAND_SUPPORTED: u32 = 5920;
pub(crate) const N_DOC_QUERY_COMMAND_VALUE: u32 = 5921;
pub(crate) const N_DOC_HIDDEN: u32 = 5922;
pub(crate) const N_DOC_VISIBILITY_STATE: u32 = 5923;
pub(crate) const N_DOC_ONREADYSTATECHANGE: u32 = 5924;
pub(crate) const N_DOC_ONREADYSTATECHANGE_SET: u32 = 5925;
pub(crate) const N_DOC_ONVISIBILITYCHANGE: u32 = 5926;
pub(crate) const N_DOC_ONVISIBILITYCHANGE_SET: u32 = 5927;
pub(crate) const N_DOC_FG_COLOR: u32 = 5928;
pub(crate) const N_DOC_FG_COLOR_SET: u32 = 5929;
pub(crate) const N_DOC_LINK_COLOR: u32 = 5930;
pub(crate) const N_DOC_LINK_COLOR_SET: u32 = 5931;
pub(crate) const N_DOC_VLINK_COLOR: u32 = 5932;
pub(crate) const N_DOC_VLINK_COLOR_SET: u32 = 5933;
pub(crate) const N_DOC_ALINK_COLOR: u32 = 5934;
pub(crate) const N_DOC_ALINK_COLOR_SET: u32 = 5935;
pub(crate) const N_DOC_BG_COLOR: u32 = 5936;
pub(crate) const N_DOC_BG_COLOR_SET: u32 = 5937;
pub(crate) const N_DOC_ANCHORS: u32 = 5938;
pub(crate) const N_DOC_APPLETS: u32 = 5939;
pub(crate) const N_DOC_CLEAR: u32 = 5940;
pub(crate) const N_DOC_PARSE_HTML: u32 = 5941;

/// Whether `id` belongs to this document extension module.
pub(crate) fn owns(id: u32) -> bool {
    (N_DOC_LAST_MODIFIED..=N_DOC_PARSE_HTML).contains(&id)
}

/// Dispatches the document extension native calls.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_DOC_LAST_MODIFIED => vm.doc_last_modified(this),
        N_DOC_DIR => vm.doc_dir(this),
        N_DOC_DIR_SET => vm.doc_set_dir(this, arg(0)),
        N_DOC_BODY_SET => vm.doc_set_body(this, arg(0)),
        N_DOC_IMAGES => vm.doc_tag_collection(this, "img", None),
        N_DOC_EMBEDS | N_DOC_PLUGINS => vm.doc_tag_collection(this, "embed", None),
        N_DOC_LINKS => vm.doc_tag_collection(this, "a", Some(("href", true))),
        N_DOC_SCRIPTS => vm.doc_tag_collection(this, "script", None),
        N_DOC_ANCHORS => vm.doc_tag_collection(this, "a", Some(("name", true))),
        N_DOC_APPLETS => vm.doc_tag_collection(this, "applet", None),
        N_DOC_CURRENT_SCRIPT => vm.doc_current_script(this),
        N_DOC_OPEN => vm.doc_open(this),
        N_DOC_CLOSE => vm.doc_close(this),
        N_DOC_WRITE => vm.doc_write(this, args, false),
        N_DOC_WRITELN => vm.doc_write(this, args, true),
        N_DOC_DESIGN_MODE => vm.doc_design_mode(this),
        N_DOC_DESIGN_MODE_SET => vm.doc_set_design_mode(this, arg(0)),
        N_DOC_EXEC_COMMAND => vm.doc_exec_command(this, arg(0)),
        N_DOC_QUERY_COMMAND_ENABLED
        | N_DOC_QUERY_COMMAND_INDETERM
        | N_DOC_QUERY_COMMAND_STATE
        | N_DOC_QUERY_COMMAND_SUPPORTED => vm.doc_query_command_bool(this, arg(0)),
        N_DOC_QUERY_COMMAND_VALUE => vm.doc_query_command_value(this, arg(0)),
        N_DOC_HIDDEN => {
            vm.doc_require(this)?;
            Ok(Val::bool(false))
        }
        N_DOC_VISIBILITY_STATE => {
            vm.doc_require(this)?;
            vm.new_string("visible")
        }
        N_DOC_ONREADYSTATECHANGE => vm.doc_special_handler_get(this, "readystatechange", true),
        N_DOC_ONREADYSTATECHANGE_SET => {
            vm.doc_special_handler_set(this, "readystatechange", arg(0), true)
        }
        N_DOC_ONVISIBILITYCHANGE => vm.doc_special_handler_get(this, "visibilitychange", false),
        N_DOC_ONVISIBILITYCHANGE_SET => {
            vm.doc_special_handler_set(this, "visibilitychange", arg(0), false)
        }
        N_DOC_FG_COLOR => vm.doc_legacy_color(this, "text", "#000000"),
        N_DOC_FG_COLOR_SET => vm.doc_set_legacy_color(this, "text", arg(0)),
        N_DOC_LINK_COLOR => vm.doc_legacy_color(this, "link", "#0000ee"),
        N_DOC_LINK_COLOR_SET => vm.doc_set_legacy_color(this, "link", arg(0)),
        N_DOC_VLINK_COLOR => vm.doc_legacy_color(this, "vlink", "#551a8b"),
        N_DOC_VLINK_COLOR_SET => vm.doc_set_legacy_color(this, "vlink", arg(0)),
        N_DOC_ALINK_COLOR => vm.doc_legacy_color(this, "alink", "#ee0000"),
        N_DOC_ALINK_COLOR_SET => vm.doc_set_legacy_color(this, "alink", arg(0)),
        N_DOC_BG_COLOR => vm.doc_legacy_color(this, "bgcolor", "#ffffff"),
        N_DOC_BG_COLOR_SET => vm.doc_set_legacy_color(this, "bgcolor", arg(0)),
        N_DOC_CLEAR => {
            vm.doc_require(this)?;
            Ok(Val::undef())
        }
        N_DOC_PARSE_HTML => vm.doc_parse_html(arg(0), arg(1), args.len()),
        _ => Err(host("unknown document extension native id")),
    }
}

/// Installs the additional `Document.prototype` members.
pub(crate) fn install<'gc>(
    scope: &mut ae_gc::GcScope<'gc>,
    document_proto: ae_gc::Gc<'gc, crate::cell::JsCell>,
    document_ctor: ae_gc::Gc<'gc, crate::cell::JsCell>,
    object_proto: ae_gc::Gc<'gc, crate::cell::JsCell>,
    string_proto: ae_gc::Gc<'gc, crate::cell::JsCell>,
    function_proto: ae_gc::Gc<'gc, crate::cell::JsCell>,
) -> Result<(), ae_gc::GcError> {
    for (name, id) in [
        ("lastModified", N_DOC_LAST_MODIFIED),
        ("images", N_DOC_IMAGES),
        ("embeds", N_DOC_EMBEDS),
        ("plugins", N_DOC_PLUGINS),
        ("links", N_DOC_LINKS),
        ("scripts", N_DOC_SCRIPTS),
        ("currentScript", N_DOC_CURRENT_SCRIPT),
        ("hidden", N_DOC_HIDDEN),
        ("visibilityState", N_DOC_VISIBILITY_STATE),
        ("anchors", N_DOC_ANCHORS),
        ("applets", N_DOC_APPLETS),
    ] {
        def_dom_attribute(scope, document_proto, name, id, function_proto)?;
    }
    // `dir` and `designMode` are writable reflected/state attributes.
    def_dom_accessor(
        scope,
        document_proto,
        "dir",
        N_DOC_DIR,
        Some(N_DOC_DIR_SET),
        function_proto,
    )?;
    def_dom_accessor(
        scope,
        document_proto,
        "designMode",
        N_DOC_DESIGN_MODE,
        Some(N_DOC_DESIGN_MODE_SET),
        function_proto,
    )?;
    // `body` already has the getter installed by the core Document wiring; add
    // its missing setter (WHATWG HTML §4.5, body is a mutable string/Element
    // accessor).
    def_dom_accessor(
        scope,
        document_proto,
        "body",
        crate::native::N_DOM_BODY,
        Some(N_DOC_BODY_SET),
        function_proto,
    )?;
    // Legacy color attributes.
    for (name, get, set) in [
        ("fgColor", N_DOC_FG_COLOR, N_DOC_FG_COLOR_SET),
        ("linkColor", N_DOC_LINK_COLOR, N_DOC_LINK_COLOR_SET),
        ("vlinkColor", N_DOC_VLINK_COLOR, N_DOC_VLINK_COLOR_SET),
        ("alinkColor", N_DOC_ALINK_COLOR, N_DOC_ALINK_COLOR_SET),
        ("bgColor", N_DOC_BG_COLOR, N_DOC_BG_COLOR_SET),
    ] {
        def_dom_accessor(scope, document_proto, name, get, Some(set), function_proto)?;
    }
    // Document-only special event handler IDL attributes.
    def_dom_accessor(
        scope,
        document_proto,
        "onreadystatechange",
        N_DOC_ONREADYSTATECHANGE,
        Some(N_DOC_ONREADYSTATECHANGE_SET),
        function_proto,
    )?;
    def_dom_accessor(
        scope,
        document_proto,
        "onvisibilitychange",
        N_DOC_ONVISIBILITYCHANGE,
        Some(N_DOC_ONVISIBILITYCHANGE_SET),
        function_proto,
    )?;
    install_enumerable(
        scope,
        document_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "open",
                id: N_DOC_OPEN,
                length: 0,
            },
            Method {
                name: "close",
                id: N_DOC_CLOSE,
                length: 0,
            },
            Method {
                name: "write",
                id: N_DOC_WRITE,
                length: 0,
            },
            Method {
                name: "writeln",
                id: N_DOC_WRITELN,
                length: 0,
            },
            Method {
                name: "execCommand",
                id: N_DOC_EXEC_COMMAND,
                length: 1,
            },
            Method {
                name: "queryCommandEnabled",
                id: N_DOC_QUERY_COMMAND_ENABLED,
                length: 1,
            },
            Method {
                name: "queryCommandIndeterm",
                id: N_DOC_QUERY_COMMAND_INDETERM,
                length: 1,
            },
            Method {
                name: "queryCommandState",
                id: N_DOC_QUERY_COMMAND_STATE,
                length: 1,
            },
            Method {
                name: "queryCommandSupported",
                id: N_DOC_QUERY_COMMAND_SUPPORTED,
                length: 1,
            },
            Method {
                name: "queryCommandValue",
                id: N_DOC_QUERY_COMMAND_VALUE,
                length: 1,
            },
            Method {
                name: "clear",
                id: N_DOC_CLEAR,
                length: 0,
            },
        ],
    )?;
    // Static `Document.parseHTML(html, options)` (WHATWG HTML §13.2.6.3).
    let parse_html = crate::native::make_fn(
        scope,
        "parseHTML",
        1,
        N_DOC_PARSE_HTML,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        document_ctor,
        "parseHTML",
        parse_html,
        true,
        true,
        true,
    )?;
    Ok(())
}

fn last_modified_string() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0_i64, |duration| {
            i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
        });
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let hour = seconds_of_day / 3600;
    let minute = (seconds_of_day % 3600) / 60;
    let second = seconds_of_day % 60;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{month:02}/{day:02}/{year:04} {hour:02}:{minute:02}:{second:02}")
}

impl<'gc> Interp<'gc> {
    fn doc_require(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        self.dom_document_handle(this)
    }

    fn doc_last_modified(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.doc_require(this)?;
        let value = last_modified_string();
        self.new_string(&value)
    }

    fn doc_dir(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.doc_require(this)?;
        let Some(root) = self.dom_host_call(|host| host.document_element_of(document))? else {
            return self.new_string("");
        };
        let value = self
            .dom_host_call(|host| host.get_attribute(root, "dir"))?
            .unwrap_or_default();
        self.new_string(&value)
    }

    fn doc_set_dir(&mut self, this: Val<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.doc_require(this)?;
        let text = self.to_string(value)?;
        if let Some(root) = self.dom_host_call(|host| host.document_element_of(document))? {
            self.dom_host_call(|host| host.set_attribute_ns(root, None, "dir", &text))?;
        }
        Ok(Val::undef())
    }

    fn doc_set_body(&mut self, this: Val<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.doc_require(this)?;
        let root = self.dom_host_call(|host| host.document_element_of(document))?;
        if self.is_null(value) || self.is_undefined(value) {
            if let Some(old) = self.dom_host_call(|host| host.body_of(document))? {
                if let Some(parent) = self.dom_host_call(|host| host.parent(old))? {
                    self.dom_host_call(|host| host.remove_child(parent, old))?;
                }
            }
            return Ok(Val::undef());
        }
        let element = self.dom_node_argument(value)?;
        let node_type = self.dom_host_call(|host| host.node_type(element))?;
        if node_type != 1 {
            return Err(self.dom_exception(
                "HierarchyRequestError",
                "Document.body must be an HTMLElement or null",
            ));
        }
        let namespace = self.dom_host_call(|host| host.namespace_uri(element))?;
        let local = self.dom_host_call(|host| host.local_name(element))?;
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI)
            || !matches!(local.as_str(), "body" | "frameset")
        {
            return Err(self.dom_exception(
                "HierarchyRequestError",
                "Document.body must be an HTML body or frameset element",
            ));
        }
        let Some(root) = root else {
            return Err(self.dom_exception(
                "HierarchyRequestError",
                "the document has no document element",
            ));
        };
        let current = self.dom_host_call(|host| host.body_of(document))?;
        if current == Some(element) {
            return Ok(Val::undef());
        }
        if let Some(old) = current {
            self.dom_host_call(|host| host.replace_child(root, element, old))?;
        } else {
            self.dom_host_call(|host| host.append_child(root, element))?;
        }
        Ok(Val::undef())
    }

    fn doc_tag_collection(
        &mut self,
        this: Val<'gc>,
        tag: &str,
        attribute: Option<(&str, bool)>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.doc_require(this)?;
        let kind = format!("{tag}[{}]", attribute.map_or("", |(name, _)| name));
        self.dom_versioned_collection(document, &kind, |vm| {
            vm.doc_tag_members(document, tag, attribute)
        })
    }

    fn doc_tag_members(
        &mut self,
        document: u64,
        tag: &str,
        attribute: Option<(&str, bool)>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let mut found = Vec::new();
        let mut stack = self.dom_host_call(|host| host.child_nodes(document))?;
        stack.reverse();
        let mut seen = std::collections::HashSet::new();
        while let Some(node) = stack.pop() {
            if !seen.insert(node) {
                continue;
            }
            if self.dom_host_call(|host| host.node_type(node))? == 1 {
                let namespace = self.dom_host_call(|host| host.namespace_uri(node))?;
                let local = self.dom_host_call(|host| host.local_name(node))?;
                if namespace.as_deref() == Some(HTML_NAMESPACE_URI)
                    && (local == tag
                        || (tag == "a"
                            && local == "area"
                            && attribute.is_some_and(|(name, _)| name == "href")))
                {
                    let include = match attribute {
                        None => true,
                        Some((name, want_present)) => {
                            let present = self
                                .dom_host_call(|host| host.get_attribute(node, name))?
                                .is_some();
                            present == want_present
                        }
                    };
                    if include {
                        found.push(node);
                    }
                }
            }
            let mut children = self.dom_host_call(|host| host.child_nodes(node))?;
            children.reverse();
            stack.extend(children);
        }
        self.dom_collection(&found, DOM_HTML_COLLECTION_PROTO_ROOT, 1)
    }

    fn doc_current_script(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.doc_require(this)?;
        let cache = self.dom_cache_value()?;
        let stack = self.get_str(cache, "classic_script_stack")?;
        if self.is_undefined(stack) || self.is_null(stack) {
            return Ok(Val::null());
        }
        let length = self.length_of(stack)?;
        if length <= 0.0 {
            return Ok(Val::null());
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let index = (length.floor() as u32).saturating_sub(1);
        let value = self.get_index(stack, index)?;
        if self.is_undefined(value) {
            Ok(Val::null())
        } else {
            Ok(value)
        }
    }

    fn doc_ensure_body(&mut self, document: u64) -> Result<u64, Fail<'gc>> {
        if let Some(body) = self.dom_host_call(|host| host.body_of(document))? {
            return Ok(body);
        }
        let root = match self.dom_host_call(|host| host.document_element_of(document))? {
            Some(root) => root,
            None => {
                let html = self.dom_host_call(|host| host.create_element_in(document, "html"))?;
                let head = self.dom_host_call(|host| host.create_element_in(document, "head"))?;
                let body = self.dom_host_call(|host| host.create_element_in(document, "body"))?;
                self.dom_host_call(|host| host.append_child(html, head))?;
                self.dom_host_call(|host| host.append_child(html, body))?;
                self.dom_host_call(|host| host.append_child(document, html))?;
                return Ok(body);
            }
        };
        let body = self.dom_host_call(|host| host.create_element_in(document, "body"))?;
        self.dom_host_call(|host| host.append_child(root, body))?;
        Ok(body)
    }

    fn doc_open(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.doc_require(this)?;
        let children = self.dom_host_call(|host| host.child_nodes(document))?;
        for child in children {
            self.dom_host_call(|host| host.remove_child(document, child))?;
        }
        let html = self.dom_host_call(|host| host.create_element_in(document, "html"))?;
        let head = self.dom_host_call(|host| host.create_element_in(document, "head"))?;
        let body = self.dom_host_call(|host| host.create_element_in(document, "body"))?;
        self.dom_host_call(|host| host.append_child(html, head))?;
        self.dom_host_call(|host| host.append_child(html, body))?;
        self.dom_host_call(|host| host.append_child(document, html))?;
        self.document_ready_state = "loading";
        Ok(this)
    }

    fn doc_close(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.doc_require(this)?;
        self.document_ready_state = "complete";
        Ok(Val::undef())
    }

    fn doc_write(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        newline: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.doc_require(this)?;
        let mut text = String::new();
        for value in args {
            text.push_str(&self.to_string(*value)?);
        }
        if newline {
            text.push('\n');
        }
        if text.is_empty() {
            return Ok(Val::undef());
        }
        let body = self.doc_ensure_body(document)?;
        let scratch = self.dom_host_call(|host| host.create_element_in(document, "body"))?;
        self.dom_host_call(|host| host.set_inner_html(scratch, &text))?;
        let children = self.dom_host_call(|host| host.child_nodes(scratch))?;
        for child in children {
            self.dom_host_call(|host| host.append_child(body, child))?;
        }
        Ok(Val::undef())
    }

    fn doc_design_mode(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.doc_require(this)?;
        let stored = self.get_str(this, "\0document.designMode")?;
        if self.is_undefined(stored) {
            self.new_string("off")
        } else {
            let text = self.to_string(stored)?;
            self.new_string(&text)
        }
    }

    fn doc_set_design_mode(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.doc_require(this)?;
        let text = self.to_string(value)?;
        let mode = if text.eq_ignore_ascii_case("on") {
            "on"
        } else {
            "off"
        };
        let stored = self.new_string(mode)?;
        let Some(cell) = this.cell else {
            return Ok(Val::undef());
        };
        self.def_val(
            cell,
            &PKey::Str("\0document.designMode".into()),
            stored,
            true,
            false,
            true,
        )?;
        Ok(Val::undef())
    }

    fn doc_exec_command(
        &mut self,
        this: Val<'gc>,
        command: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.doc_require(this)?;
        let _ = self.to_string(command)?;
        // No editing command engine is wired into this host; the spec answers
        // false for an unsupported command.
        Ok(Val::bool(false))
    }

    fn doc_query_command_bool(
        &mut self,
        this: Val<'gc>,
        command: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.doc_require(this)?;
        let _ = self.to_string(command)?;
        Ok(Val::bool(false))
    }

    fn doc_query_command_value(
        &mut self,
        this: Val<'gc>,
        command: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.doc_require(this)?;
        let _ = self.to_string(command)?;
        self.new_string("")
    }

    fn doc_special_handler_get(
        &mut self,
        this: Val<'gc>,
        type_name: &str,
        lenient: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        match self.dom_document_handle(this) {
            Ok(_) => self.dom_document_special_handler_get(this, type_name),
            Err(fail) if lenient => {
                let _ = fail;
                Ok(Val::null())
            }
            Err(fail) => Err(fail),
        }
    }

    fn doc_special_handler_set(
        &mut self,
        this: Val<'gc>,
        type_name: &str,
        value: Val<'gc>,
        lenient: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        match self.dom_document_handle(this) {
            Ok(_) => self.dom_document_special_handler_set(this, type_name, value),
            Err(fail) if lenient => {
                let _ = fail;
                Ok(Val::undef())
            }
            Err(fail) => Err(fail),
        }
    }

    fn doc_legacy_color(
        &mut self,
        this: Val<'gc>,
        attribute: &str,
        default: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.doc_require(this)?;
        let value = match self.dom_host_call(|host| host.body_of(document))? {
            Some(body) => self
                .dom_host_call(|host| host.get_attribute(body, attribute))?
                .unwrap_or_else(|| default.to_owned()),
            None => default.to_owned(),
        };
        self.new_string(&value)
    }

    fn doc_set_legacy_color(
        &mut self,
        this: Val<'gc>,
        attribute: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.doc_require(this)?;
        let text = self.to_string(value)?;
        if let Some(body) = self.dom_host_call(|host| host.body_of(document))? {
            self.dom_host_call(|host| host.set_attribute_ns(body, None, attribute, &text))?;
        }
        Ok(Val::undef())
    }

    fn doc_parse_html(
        &mut self,
        html: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let markup = self.to_string(html)?;
        let _ = options;
        let handle = self.dom_host_call(|host| host.parse_html_document(&markup))?;
        self.dom_wrap(handle)
    }
}

impl crate::Realm {
    /// Pushes a classic `<script>` wrapper onto the hidden evaluation stack read
    /// by `document.currentScript` (WHATWG HTML §4.12.1), keeping `window` clean.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when the realm cannot allocate or update the stack.
    pub fn push_classic_script(&mut self, handle: Option<u64>) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.with_native_roots(|vm| {
                let cache = vm.dom_cache_value()?;
                let existing = vm.get_str(cache, "classic_script_stack")?;
                let stack = if existing.cell().is_some() {
                    existing
                } else {
                    let array = vm.new_array()?;
                    let Some(cache_cell) = cache.cell() else {
                        return Err(super::host("DOM cache lost its object cell"));
                    };
                    vm.def_val(
                        cache_cell,
                        &crate::exec::PKey::Str("classic_script_stack".into()),
                        array,
                        true,
                        false,
                        true,
                    )?;
                    array
                };
                let stack_root = vm.root_native(stack);
                let value = match handle {
                    Some(id) => vm.dom_wrap(id)?,
                    None => Val::null(),
                };
                let len = vm.length_of(stack_root.get(vm))?;
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let index = len.max(0.0) as u32;
                vm.set_index(stack_root.get(vm), index, value)?;
                Ok(())
            })
            .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Pops the top entry pushed by [`Self::push_classic_script`].
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when the realm cannot update the stack.
    pub fn pop_classic_script(&mut self) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            let cache = vm.dom_cache_value().map_err(|fail| vm.fail_to_vm(fail))?;
            let stack = vm
                .get_str(cache, "classic_script_stack")
                .map_err(|fail| vm.fail_to_vm(fail))?;
            if stack.cell().is_some() {
                let len = vm.length_of(stack).map_err(|fail| vm.fail_to_vm(fail))?;
                if len > 0.0 {
                    vm.set_length(stack, len - 1.0)
                        .map_err(|fail| vm.fail_to_vm(fail))?;
                }
            }
            Ok(())
        })
    }
}
