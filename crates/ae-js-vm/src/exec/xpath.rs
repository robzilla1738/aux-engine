//! Host-backed `XPathEvaluator`, `XPathExpression`, `XPathResult`, and
//! `Document` XPath members.
//!
//! Spec: W3C DOM Level 3 XPath (`XPathEvaluator`, `XPathExpression`,
//! `XPathResult`, `XPathNSResolver`), W3C `XPath` 1.0, and WHATWG DOM §`xpath`
//! (`Document.createExpression`, `Document.createNSResolver`,
//! `Document.evaluate`). The pure expression parser/evaluator lives in
//! [`engine`]; this module owns the bridge to the live DOM, the Web IDL
//! prototypes and constants, JS resolver callbacks, and result object state.
//!
//! A result object keeps its wrapper values in a hidden array in `target`, its
//! scalar fields in `number`/`text`/`iter_done`, its result type in
//! `primitive_id`, its iterator cursor in `iter_index`, and the mutation epoch
//! and node count in `keys`. `XPathExpression` stores the source in `text` and
//! the resolved `(prefix, namespaceURI)` pairs in `keys`.

mod engine;

use std::collections::{HashMap, HashSet};

use ae_gc::{Gc, GcError, GcField, GcScope};

use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, Val, host};
use crate::AttributeName;
use crate::cell::{
    JsCell, KIND_DOM_ATTR, KIND_DOM_NODE, KIND_DOM_XPATH_EVALUATOR, KIND_DOM_XPATH_EXPRESSION,
    KIND_DOM_XPATH_RESULT,
};
use crate::native::{
    apply_new_target, def_brand, def_constructible_interface, def_dom_attribute, def_gc,
    def_interface, def_num, install_enumerable,
};
use crate::value;
use engine::{NodeRecord, Snapshot, Value, XMLNS_NAMESPACE, XNode, XPathError, XPathErrorKind};

/// `XPathResult` interface, constants, and prototype object.
pub(crate) const N_DOM_XPATH_RESULT: u32 = 5037;
pub(crate) const N_DOM_XPATH_RESULT_NUMBER_VALUE: u32 = 5038;
pub(crate) const N_DOM_XPATH_RESULT_STRING_VALUE: u32 = 5039;
pub(crate) const N_DOM_XPATH_RESULT_BOOLEAN_VALUE: u32 = 5040;
pub(crate) const N_DOM_XPATH_RESULT_SINGLE_NODE_VALUE: u32 = 5041;
pub(crate) const N_DOM_XPATH_RESULT_INVALID_ITERATOR_STATE: u32 = 5042;
pub(crate) const N_DOM_XPATH_RESULT_SNAPSHOT_LENGTH: u32 = 5043;
pub(crate) const N_DOM_XPATH_RESULT_ITERATE_NEXT: u32 = 5044;
pub(crate) const N_DOM_XPATH_RESULT_SNAPSHOT_ITEM: u32 = 5045;
/// `XPathExpression.prototype.evaluate`.
pub(crate) const N_DOM_XPATH_EXPRESSION_EVALUATE: u32 = 5046;
/// `new XPathEvaluator()`.
pub(crate) const N_DOM_XPATH_EVALUATOR_CTOR: u32 = 5047;
/// `Document/XPathEvaluator.createExpression`.
pub(crate) const N_DOM_XPATH_CREATE_EXPRESSION: u32 = 5048;
/// `Document/XPathEvaluator.createNSResolver`.
pub(crate) const N_DOM_XPATH_CREATE_NS_RESOLVER: u32 = 5049;
/// `Document/XPathEvaluator.evaluate`.
pub(crate) const N_DOM_XPATH_EVALUATE: u32 = 5050;

const KEY_RESULT_PROTO: &str = "xpath.result.proto";
const KEY_EXPRESSION_PROTO: &str = "xpath.expression.proto";
const KEY_EVALUATOR_PROTO: &str = "xpath.evaluator.proto";

mod result_types {
    pub(super) const ANY_TYPE: u16 = 0;
    pub(super) const NUMBER_TYPE: u16 = 1;
    pub(super) const STRING_TYPE: u16 = 2;
    pub(super) const BOOLEAN_TYPE: u16 = 3;
    pub(super) const UNORDERED_NODE_ITERATOR_TYPE: u16 = 4;
    pub(super) const ORDERED_NODE_ITERATOR_TYPE: u16 = 5;
    pub(super) const UNORDERED_NODE_SNAPSHOT_TYPE: u16 = 6;
    pub(super) const ORDERED_NODE_SNAPSHOT_TYPE: u16 = 7;
    pub(super) const ANY_UNORDERED_NODE_TYPE: u16 = 8;
    pub(super) const FIRST_ORDERED_NODE_TYPE: u16 = 9;
}

use result_types::{
    ANY_TYPE, ANY_UNORDERED_NODE_TYPE, BOOLEAN_TYPE, FIRST_ORDERED_NODE_TYPE, NUMBER_TYPE,
    ORDERED_NODE_ITERATOR_TYPE, ORDERED_NODE_SNAPSHOT_TYPE, STRING_TYPE,
    UNORDERED_NODE_ITERATOR_TYPE, UNORDERED_NODE_SNAPSHOT_TYPE,
};

/// Whether `id` belongs to the XPath natives.
pub(crate) fn owns(id: u32) -> bool {
    (N_DOM_XPATH_RESULT..=N_DOM_XPATH_EVALUATE).contains(&id)
}

/// Dispatches XPath native calls.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_DOM_XPATH_RESULT => vm.xpath_result_result_type(this),
        N_DOM_XPATH_RESULT_NUMBER_VALUE => vm.xpath_result_number_value(this),
        N_DOM_XPATH_RESULT_STRING_VALUE => vm.xpath_result_string_value(this),
        N_DOM_XPATH_RESULT_BOOLEAN_VALUE => vm.xpath_result_boolean_value(this),
        N_DOM_XPATH_RESULT_SINGLE_NODE_VALUE => vm.xpath_result_single_node_value(this),
        N_DOM_XPATH_RESULT_INVALID_ITERATOR_STATE => vm.xpath_result_invalid_iterator_state(this),
        N_DOM_XPATH_RESULT_SNAPSHOT_LENGTH => vm.xpath_result_snapshot_length(this),
        N_DOM_XPATH_RESULT_ITERATE_NEXT => vm.xpath_result_iterate_next(this),
        N_DOM_XPATH_RESULT_SNAPSHOT_ITEM => vm.xpath_result_snapshot_item(this, arg(0)),
        N_DOM_XPATH_EXPRESSION_EVALUATE => {
            vm.xpath_expression_evaluate(this, arg(0), arg(1), arg(2))
        }
        N_DOM_XPATH_EVALUATOR_CTOR => vm.xpath_evaluator_constructor(new_target, construct),
        N_DOM_XPATH_CREATE_EXPRESSION => {
            vm.xpath_create_expression(this, arg(0), arg(1), args.len())
        }
        N_DOM_XPATH_CREATE_NS_RESOLVER => vm.xpath_create_ns_resolver(this, arg(0)),
        N_DOM_XPATH_EVALUATE => {
            vm.xpath_evaluate_operation(this, arg(0), arg(1), arg(2), arg(3), arg(4), args.len())
        }
        _ => Err(host("unknown XPath native id")),
    }
}

/// Installs the `XPathResult`, `XPathExpression`, and `XPathEvaluator`
/// interfaces and the `XPathEvaluatorBase` members on `Document.prototype`.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    document_proto: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let result_proto = crate::native::ordinary(scope)?;
    crate::native::set_proto(scope, result_proto, object_proto)?;
    def_brand(scope, result_proto, string_proto, "XPathResult")?;
    install_enumerable(
        scope,
        result_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            crate::native::Method {
                name: "iterateNext",
                id: N_DOM_XPATH_RESULT_ITERATE_NEXT,
                length: 0,
            },
            crate::native::Method {
                name: "snapshotItem",
                id: N_DOM_XPATH_RESULT_SNAPSHOT_ITEM,
                length: 1,
            },
        ],
    )?;
    let result_ctor = def_interface(scope, "XPathResult", result_proto, function_proto, None)?;
    for (name, value) in [
        ("ANY_TYPE", 0.0),
        ("NUMBER_TYPE", 1.0),
        ("STRING_TYPE", 2.0),
        ("BOOLEAN_TYPE", 3.0),
        ("UNORDERED_NODE_ITERATOR_TYPE", 4.0),
        ("ORDERED_NODE_ITERATOR_TYPE", 5.0),
        ("UNORDERED_NODE_SNAPSHOT_TYPE", 6.0),
        ("ORDERED_NODE_SNAPSHOT_TYPE", 7.0),
        ("ANY_UNORDERED_NODE_TYPE", 8.0),
        ("FIRST_ORDERED_NODE_TYPE", 9.0),
    ] {
        let bits = value::float_bits(value);
        def_num(scope, result_ctor, name, bits, false, true, false)?;
        def_num(scope, result_proto, name, bits, false, true, false)?;
    }
    def_dom_attribute(
        scope,
        result_proto,
        "resultType",
        N_DOM_XPATH_RESULT,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        result_proto,
        "numberValue",
        N_DOM_XPATH_RESULT_NUMBER_VALUE,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        result_proto,
        "stringValue",
        N_DOM_XPATH_RESULT_STRING_VALUE,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        result_proto,
        "booleanValue",
        N_DOM_XPATH_RESULT_BOOLEAN_VALUE,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        result_proto,
        "singleNodeValue",
        N_DOM_XPATH_RESULT_SINGLE_NODE_VALUE,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        result_proto,
        "invalidIteratorState",
        N_DOM_XPATH_RESULT_INVALID_ITERATOR_STATE,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        result_proto,
        "snapshotLength",
        N_DOM_XPATH_RESULT_SNAPSHOT_LENGTH,
        function_proto,
    )?;
    def_gc(
        scope,
        cache,
        KEY_RESULT_PROTO,
        result_proto,
        false,
        false,
        false,
    )?;
    def_gc(scope, global, "XPathResult", result_ctor, true, false, true)?;

    let expression_proto = crate::native::ordinary(scope)?;
    crate::native::set_proto(scope, expression_proto, object_proto)?;
    def_brand(scope, expression_proto, string_proto, "XPathExpression")?;
    install_enumerable(
        scope,
        expression_proto,
        object_proto,
        string_proto,
        function_proto,
        &[crate::native::Method {
            name: "evaluate",
            id: N_DOM_XPATH_EXPRESSION_EVALUATE,
            length: 1,
        }],
    )?;
    let expression_ctor = def_interface(
        scope,
        "XPathExpression",
        expression_proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        cache,
        KEY_EXPRESSION_PROTO,
        expression_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        global,
        "XPathExpression",
        expression_ctor,
        true,
        false,
        true,
    )?;

    let evaluator_proto = crate::native::ordinary(scope)?;
    crate::native::set_proto(scope, evaluator_proto, object_proto)?;
    def_brand(scope, evaluator_proto, string_proto, "XPathEvaluator")?;
    let base_methods = [
        crate::native::Method {
            name: "createExpression",
            id: N_DOM_XPATH_CREATE_EXPRESSION,
            length: 1,
        },
        crate::native::Method {
            name: "createNSResolver",
            id: N_DOM_XPATH_CREATE_NS_RESOLVER,
            length: 1,
        },
        crate::native::Method {
            name: "evaluate",
            id: N_DOM_XPATH_EVALUATE,
            length: 2,
        },
    ];
    install_enumerable(
        scope,
        evaluator_proto,
        object_proto,
        string_proto,
        function_proto,
        &base_methods,
    )?;
    install_enumerable(
        scope,
        document_proto,
        object_proto,
        string_proto,
        function_proto,
        &base_methods,
    )?;
    let evaluator_ctor = def_constructible_interface(
        scope,
        "XPathEvaluator",
        0,
        N_DOM_XPATH_EVALUATOR_CTOR,
        evaluator_proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        cache,
        KEY_EVALUATOR_PROTO,
        evaluator_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        global,
        "XPathEvaluator",
        evaluator_ctor,
        true,
        false,
        true,
    )?;
    Ok(())
}

/// A detached `Attr` context node: its value and identity come from the
/// wrapper because the DOM host has no attribute node handle.
struct DetachedNode<'gc> {
    value: String,
    name: String,
    local_name: String,
    prefix: Option<String>,
    namespace: Option<String>,
    document: Option<u64>,
    wrapper: Val<'gc>,
}

struct XPathOutput {
    result_type: u32,
    number: f64,
    string: String,
    boolean: bool,
    nodes: Vec<XNode>,
}

impl<'gc> Interp<'gc> {
    fn xpath_proto(&mut self, key: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let value = self.get_str(cache, key)?;
        value
            .cell
            .ok_or_else(|| host(format!("XPath prototype {key} is missing")))
    }

    fn xpath_error(&mut self, error: XPathError) -> Fail<'gc> {
        match error.kind {
            XPathErrorKind::Syntax => self.dom_exception("SyntaxError", &error.message),
            XPathErrorKind::Type => self.type_error(&error.message),
            XPathErrorKind::StackExhausted => self.stack_exhausted(),
        }
    }

    fn xpath_current_epoch(&self) -> u64 {
        self.dom_host
            .as_ref()
            .map_or(0, |host| host.dom_mutation_epoch())
    }

    fn xpath_evaluator_brand(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        match self.kind(cell)? {
            KIND_DOM_XPATH_EVALUATOR => Ok(()),
            KIND_DOM_NODE => {
                let handle = self.dom_cell_handle(cell)?;
                if self.dom_host_call(|host| host.node_type(handle))? == 9 {
                    Ok(())
                } else {
                    Err(self.type_error("Illegal invocation"))
                }
            }
            _ => Err(self.type_error("Illegal invocation")),
        }
    }

    fn xpath_result_brand(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_XPATH_RESULT {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn xpath_expression_brand(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_XPATH_EXPRESSION {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn xpath_is_node_value(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(false);
        };
        let kind = self.kind(cell)?;
        Ok(kind == KIND_DOM_NODE || kind == KIND_DOM_ATTR)
    }

    fn xpath_resolver_argument(&mut self, value: Val<'gc>) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if self.is_nullish(value) {
            return Ok(None);
        }
        if self.is_object(value)? {
            return Ok(Some(value));
        }
        Err(self.type_error("parameter is not of type 'XPathNSResolver'"))
    }

    fn xpath_result_argument(&mut self, value: Val<'gc>) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if self.is_nullish(value) {
            return Ok(None);
        }
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter is not of type 'XPathResult'"));
        };
        if self.kind(cell)? != KIND_DOM_XPATH_RESULT {
            return Err(self.type_error("parameter is not of type 'XPathResult'"));
        }
        Ok(Some(value))
    }

    fn xpath_result_type_argument(&mut self, value: Val<'gc>) -> Result<u16, Fail<'gc>> {
        if self.is_undefined(value) {
            return Ok(0);
        }
        let number = self.to_number(value)?;
        let converted = value::to_uint32(number) & 0xFFFF;
        u16::try_from(converted).map_err(|_| host("XPath result type is out of range"))
    }

    fn xpath_call_resolver(
        &mut self,
        resolver: Val<'gc>,
        prefix: &str,
    ) -> Result<Option<String>, Fail<'gc>> {
        let prefix_arg = self.new_string(prefix)?;
        let result = if self.is_callable(resolver)? {
            self.call_value(resolver, Val::undef(), &[prefix_arg], CallMode::Call)?
        } else {
            let method = self.get_str(resolver, "lookupNamespaceURI")?;
            if !self.is_callable(method)? {
                return Err(self.type_error("XPathNSResolver.lookupNamespaceURI is not a function"));
            }
            self.call_value(method, resolver, &[prefix_arg], CallMode::Call)?
        };
        if self.is_nullish(result) {
            return Ok(None);
        }
        Ok(Some(self.to_string(result)?))
    }

    fn xpath_compile_expression(
        &mut self,
        source: &str,
        resolver: Option<Val<'gc>>,
    ) -> Result<(engine::Expr, Vec<(String, String)>), Fail<'gc>> {
        let expr = engine::parse(source).map_err(|error| self.xpath_error(error))?;
        let prefixes = engine::collect_prefixes(&expr);
        let mut resolved = Vec::with_capacity(prefixes.len());
        for prefix in prefixes {
            let Some(resolver) = resolver else {
                return Err(self.dom_exception(
                    "NamespaceError",
                    &format!("The namespace prefix '{prefix}' has no resolver"),
                ));
            };
            let Some(uri) = self.xpath_call_resolver(resolver, &prefix)? else {
                return Err(self.dom_exception(
                    "NamespaceError",
                    &format!("The namespace prefix '{prefix}' is not defined"),
                ));
            };
            resolved.push((prefix, uri));
        }
        Ok((expr, resolved))
    }

    fn xpath_allocate_expression(
        &mut self,
        source: &str,
        resolved: &[(String, String)],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.xpath_proto(KEY_EXPRESSION_PROTO)?;
        let mut keys = Vec::with_capacity(resolved.len() * 2);
        for (prefix, uri) in resolved {
            keys.push(prefix.clone());
            keys.push(uri.clone());
        }
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_XPATH_EXPRESSION);
            cell.set_proto(token.field(proto));
            cell.assign_text(source);
            cell.extra_mut().set_keys(keys);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    fn xpath_context_argument(
        &mut self,
        value: Val<'gc>,
    ) -> Result<(XNode, Option<DetachedNode<'gc>>), Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter is not of type 'Node'"));
        };
        match self.kind(cell)? {
            KIND_DOM_NODE => {
                let handle = self.dom_cell_handle(cell)?;
                Ok((XNode::Dom(handle), None))
            }
            KIND_DOM_ATTR => {
                let parts = self.dom_attr_parts(cell)?;
                if let Some(owner) = self.dom_attr_element(&parts) {
                    if self.dom_attr_present(&parts)? {
                        return Ok((
                            XNode::Attr {
                                owner,
                                namespace: parts.namespace,
                                local_name: parts.local_name,
                            },
                            None,
                        ));
                    }
                }
                let value_text = self.dom_attr_current_value(&parts)?;
                let document = if let Some(document) = parts.document {
                    Some(document)
                } else if let Some(owner) = self.dom_attr_element(&parts) {
                    Some(self.dom_host_call(|host| host.owner_document(owner))?)
                } else {
                    None
                };
                let info = DetachedNode {
                    value: value_text,
                    name: parts.name,
                    local_name: parts.local_name,
                    prefix: parts.prefix,
                    namespace: parts.namespace,
                    document,
                    wrapper: value,
                };
                Ok((XNode::DetachedAttr(1), Some(info)))
            }
            _ => Err(self.type_error("parameter is not of type 'Node'")),
        }
    }

    fn xpath_tree_root_handle(&mut self, start: u64) -> Result<Option<u64>, Fail<'gc>> {
        let mut current = start;
        let mut seen = HashSet::new();
        while seen.insert(current) {
            match self.dom_host_call(|host| host.parent(current))? {
                Some(parent) => current = parent,
                None => return Ok(Some(current)),
            }
        }
        Err(host("DOM parent chain contains a cycle"))
    }

    fn xpath_build_snapshot(
        &mut self,
        node: &XNode,
        detached: Option<&DetachedNode<'gc>>,
    ) -> Result<Snapshot, Fail<'gc>> {
        let mut root_handle = None;
        let owner_doc;
        match node {
            XNode::Dom(handle) => {
                root_handle = self.xpath_tree_root_handle(*handle)?;
                let node_type = self.dom_host_call(|host| host.node_type(*handle))?;
                owner_doc = if node_type == 9 {
                    Some(*handle)
                } else {
                    self.dom_host_call(|host| host.owner_document(*handle)).ok()
                };
            }
            XNode::Attr { owner, .. } => {
                root_handle = self.xpath_tree_root_handle(*owner)?;
                owner_doc = self.dom_host_call(|host| host.owner_document(*owner)).ok();
            }
            XNode::DetachedAttr(_) => {
                owner_doc = detached.and_then(|info| info.document);
            }
        }
        let is_html = if let Some(document) = owner_doc {
            self.dom_host_call(|host| host.document_is_html(document))
                .unwrap_or_default()
        } else {
            false
        };
        let mut snapshot = Snapshot::new(is_html);
        if let Some(root) = root_handle {
            let root_is_doc = self.dom_host_call(|host| host.node_type(root))? == 9;
            self.xpath_add_tree(&mut snapshot, root, root_is_doc)?;
        }
        if let Some(document) = owner_doc {
            let doc_node = XNode::Dom(document);
            if !snapshot.order.contains_key(&doc_node) {
                if let Ok(node_type) = self.dom_host_call(|host| host.node_type(document)) {
                    if node_type == 9 {
                        self.xpath_add_tree(&mut snapshot, document, true)?;
                    }
                }
            }
        }
        if let (XNode::DetachedAttr(_), Some(info)) = (node, detached) {
            snapshot.reserve_order(node);
            snapshot.insert_record(
                node.clone(),
                NodeRecord {
                    kind: 2,
                    name: info.name.clone(),
                    local_name: info.local_name.clone(),
                    prefix: info.prefix.clone(),
                    namespace: info.namespace.clone(),
                    value: info.value.clone(),
                    parent: None,
                    children: Vec::new(),
                    attributes: Vec::new(),
                },
            );
        }
        Ok(snapshot)
    }

    fn xpath_add_tree(
        &mut self,
        snapshot: &mut Snapshot,
        root: u64,
        collect_ids: bool,
    ) -> Result<(), Fail<'gc>> {
        let mut stack: Vec<(u64, Option<XNode>)> = vec![(root, None)];
        let mut seen = HashSet::new();
        while let Some((handle, parent)) = stack.pop() {
            if !seen.insert(handle) {
                continue;
            }
            let node = XNode::Dom(handle);
            let kind = self.dom_host_call(|host| host.node_type(handle))?;
            if kind == 10 {
                continue;
            }
            snapshot.reserve_order(&node);
            if let Some(parent) = &parent {
                if let Some(record) = snapshot.records.get_mut(parent) {
                    record.children.push(node.clone());
                }
            }
            match kind {
                1 => {
                    let local_name = self.dom_host_call(|host| host.local_name(handle))?;
                    let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
                    let prefix = self.dom_host_call(|host| host.prefix(handle))?;
                    let name = match &prefix {
                        Some(prefix) => format!("{prefix}:{local_name}"),
                        None => local_name.clone(),
                    };
                    let attributes = self.dom_host_call(|host| host.attribute_names_ns(handle))?;
                    let mut attr_nodes = Vec::new();
                    let mut attr_records = Vec::new();
                    for attribute in attributes {
                        if is_namespace_declaration(&attribute) {
                            continue;
                        }
                        let value = self
                            .dom_host_call(|host| {
                                host.get_attribute_ns(
                                    handle,
                                    attribute.namespace.as_deref(),
                                    &attribute.local_name,
                                )
                            })?
                            .unwrap_or_default();
                        let attr_node = XNode::Attr {
                            owner: handle,
                            namespace: attribute.namespace.clone(),
                            local_name: attribute.local_name.clone(),
                        };
                        snapshot.reserve_order(&attr_node);
                        if collect_ids
                            && attribute.namespace.is_none()
                            && attribute.local_name == "id"
                            && !value.is_empty()
                        {
                            snapshot
                                .ids
                                .entry(value.clone())
                                .or_insert_with(|| node.clone());
                        }
                        attr_nodes.push(attr_node.clone());
                        attr_records.push((
                            attr_node,
                            NodeRecord {
                                kind: 2,
                                name: attribute.name,
                                local_name: attribute.local_name,
                                prefix: attribute.prefix,
                                namespace: attribute.namespace,
                                value,
                                parent: Some(node.clone()),
                                children: Vec::new(),
                                attributes: Vec::new(),
                            },
                        ));
                    }
                    let children = self.dom_host_call(|host| host.child_nodes(handle))?;
                    snapshot.insert_record(
                        node.clone(),
                        NodeRecord {
                            kind: 1,
                            name,
                            local_name,
                            prefix,
                            namespace,
                            value: String::new(),
                            parent,
                            children: Vec::new(),
                            attributes: attr_nodes,
                        },
                    );
                    for (attr_node, attr_record) in attr_records {
                        snapshot.insert_record(attr_node, attr_record);
                    }
                    for child in children.into_iter().rev() {
                        stack.push((child, Some(node.clone())));
                    }
                }
                3 | 4 | 7 | 8 => {
                    let value = self.dom_host_call(|host| host.text_content(handle))?;
                    let (name, local_name) = if kind == 7 {
                        let target = self.dom_host_call(|host| host.node_name(handle))?;
                        (target.clone(), target)
                    } else {
                        (String::new(), String::new())
                    };
                    snapshot.insert_record(
                        node,
                        NodeRecord {
                            kind,
                            name,
                            local_name,
                            prefix: None,
                            namespace: None,
                            value,
                            parent,
                            children: Vec::new(),
                            attributes: Vec::new(),
                        },
                    );
                }
                9 | 11 => {
                    let children = self.dom_host_call(|host| host.child_nodes(handle))?;
                    snapshot.insert_record(
                        node.clone(),
                        NodeRecord {
                            kind,
                            name: String::new(),
                            local_name: String::new(),
                            prefix: None,
                            namespace: None,
                            value: String::new(),
                            parent,
                            children: Vec::new(),
                            attributes: Vec::new(),
                        },
                    );
                    for child in children.into_iter().rev() {
                        stack.push((child, Some(node.clone())));
                    }
                }
                _ => {
                    snapshot.insert_record(
                        node,
                        NodeRecord {
                            kind,
                            name: String::new(),
                            local_name: String::new(),
                            prefix: None,
                            namespace: None,
                            value: String::new(),
                            parent,
                            children: Vec::new(),
                            attributes: Vec::new(),
                        },
                    );
                }
            }
        }
        Ok(())
    }

    fn xpath_wrap_node(
        &mut self,
        snapshot: &Snapshot,
        node: &XNode,
        detached_wrapper: Option<Val<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        match node {
            XNode::Dom(handle) => self.dom_wrap(*handle),
            XNode::Attr { owner, .. } => {
                let record = snapshot
                    .records
                    .get(node)
                    .ok_or_else(|| host("XPath attribute is missing from the snapshot"))?;
                let attribute = AttributeName {
                    name: record.name.clone(),
                    local_name: record.local_name.clone(),
                    prefix: record.prefix.clone(),
                    namespace: record.namespace.clone(),
                };
                self.dom_wrap_attribute(*owner, &attribute)
            }
            XNode::DetachedAttr(_) => {
                detached_wrapper.ok_or_else(|| host("XPath detached attribute lost its wrapper"))
            }
        }
    }

    fn xpath_run_compiled(
        &mut self,
        expr: &engine::Expr,
        namespaces: &HashMap<String, String>,
        context_node: XNode,
        detached: Option<DetachedNode<'gc>>,
        requested: u16,
        reuse: Option<Val<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let snapshot = self.xpath_build_snapshot(&context_node, detached.as_ref())?;
        let value = engine::evaluate(&snapshot, namespaces, expr, context_node)
            .map_err(|error| self.xpath_error(error))?;
        let output = convert_result(&snapshot, &value, requested)
            .map_err(|error| self.xpath_error(error))?;
        let reuse_cell = if let Some(reuse) = reuse {
            let cell = self.xpath_result_brand(reuse)?;
            let existing_type = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
            if requested != 0 && u32::from(requested) != existing_type {
                return Err(self.type_error("The existing XPathResult has a different result type"));
            }
            Some(cell)
        } else {
            None
        };
        let detached_wrapper = detached.as_ref().map(|info| info.wrapper);
        let node_result = matches!(output.result_type, 4..=9);
        let mut array = None;
        let mut count = 0u32;
        if node_result {
            let array_value = self.new_array()?;
            for (index, node) in output.nodes.iter().enumerate() {
                let wrapper = self.xpath_wrap_node(&snapshot, node, detached_wrapper)?;
                let index =
                    u32::try_from(index).map_err(|_| host("XPath result has too many nodes"))?;
                self.set_str(array_value, &index.to_string(), wrapper, false)?;
            }
            count = u32::try_from(output.nodes.len())
                .map_err(|_| host("XPath result has too many nodes"))?;
            array = Some(array_value);
        }
        let epoch = if matches!(output.result_type, 4 | 5) {
            self.xpath_current_epoch()
        } else {
            0
        };
        let keys = vec![epoch.to_string(), count.to_string()];
        let target_cell = array.as_ref().and_then(|value| value.cell);
        let result_type = output.result_type;
        let number = output.number;
        let string = output.string;
        let boolean = output.boolean;
        if let (Some(reuse), Some(cell)) = (reuse, reuse_cell) {
            self.scope
                .mutate_cell(cell, |object, token| {
                    object.set_primitive_id(result_type);
                    object.set_number(number);
                    object.set_text(string);
                    object.set_iter_done(boolean);
                    object.set_iter_index(0);
                    object.extra_mut().set_keys(keys);
                    object.set_target(match target_cell {
                        Some(target) => token.field(target),
                        None => GcField::null(),
                    });
                })
                .map_err(fail_gc)?;
            return Ok(reuse);
        }
        let proto = self.xpath_proto(KEY_RESULT_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_XPATH_RESULT);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(result_type);
            cell.set_number(number);
            cell.set_text(string);
            cell.set_iter_done(boolean);
            cell.set_iter_index(0);
            cell.extra_mut().set_keys(keys);
            if let Some(target) = target_cell {
                cell.set_target(token.field(target));
            }
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    fn xpath_evaluator_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor XPathEvaluator requires 'new'"));
        }
        let proto = self.xpath_proto(KEY_EVALUATOR_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_XPATH_EVALUATOR);
            cell.set_proto(token.field(proto));
            cell
        })?;
        apply_new_target(self, Val::from_cell(cell), new_target)
    }

    fn xpath_create_expression(
        &mut self,
        this: Val<'gc>,
        expression: Val<'gc>,
        resolver: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.xpath_evaluator_brand(this)?;
        if arg_count < 1 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let source = self.to_string(expression)?;
        let resolver = self.xpath_resolver_argument(resolver)?;
        let (_expr, resolved) = self.xpath_compile_expression(&source, resolver)?;
        self.xpath_allocate_expression(&source, &resolved)
    }

    fn xpath_create_ns_resolver(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.xpath_evaluator_brand(this)?;
        if !self.xpath_is_node_value(node)? {
            return Err(self.type_error("parameter is not of type 'Node'"));
        }
        Ok(node)
    }

    fn xpath_evaluate_operation(
        &mut self,
        this: Val<'gc>,
        expression: Val<'gc>,
        context: Val<'gc>,
        resolver: Val<'gc>,
        result_type: Val<'gc>,
        result: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.xpath_evaluator_brand(this)?;
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let source = self.to_string(expression)?;
        let (context_node, detached) = self.xpath_context_argument(context)?;
        let resolver = self.xpath_resolver_argument(resolver)?;
        let (expr, resolved) = self.xpath_compile_expression(&source, resolver)?;
        let requested = self.xpath_result_type_argument(result_type)?;
        let reuse = self.xpath_result_argument(result)?;
        let mut namespaces = HashMap::new();
        for (prefix, uri) in resolved {
            namespaces.insert(prefix, uri);
        }
        self.xpath_run_compiled(&expr, &namespaces, context_node, detached, requested, reuse)
    }

    fn xpath_expression_evaluate(
        &mut self,
        this: Val<'gc>,
        context: Val<'gc>,
        result_type: Val<'gc>,
        result: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xpath_expression_brand(this)?;
        let (source, keys) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (object.text().to_owned(), object.keys_slice().to_vec())
        };
        if keys.len() % 2 != 0 {
            return Err(host("XPathExpression lost its namespace table"));
        }
        let mut namespaces = HashMap::new();
        for pair in keys.as_chunks::<2>().0 {
            namespaces.insert(pair[0].clone(), pair[1].clone());
        }
        let expr = engine::parse(&source).map_err(|error| self.xpath_error(error))?;
        let (context_node, detached) = self.xpath_context_argument(context)?;
        let requested = self.xpath_result_type_argument(result_type)?;
        let reuse = self.xpath_result_argument(result)?;
        self.xpath_run_compiled(&expr, &namespaces, context_node, detached, requested, reuse)
    }

    fn xpath_result_count(&mut self, cell: Gc<'gc, JsCell>) -> Result<u32, Fail<'gc>> {
        let text = self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .keys_slice()
            .get(1)
            .cloned()
            .ok_or_else(|| host("XPathResult lost its node count"))?;
        text.parse::<u32>()
            .map_err(|_| host("XPathResult has a corrupt node count"))
    }

    fn xpath_result_result_type(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xpath_result_brand(this)?;
        let result_type = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        Ok(Val::number(f64::from(result_type)))
    }

    fn xpath_result_number_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xpath_result_brand(this)?;
        let object = self.scope.get(cell).map_err(fail_gc)?;
        if object.primitive_id() != u32::from(NUMBER_TYPE) {
            return Err(self.type_error("XPathResult is not a NUMBER_TYPE result"));
        }
        Ok(Val::number(object.number()))
    }

    fn xpath_result_string_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xpath_result_brand(this)?;
        let text = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            if object.primitive_id() != u32::from(STRING_TYPE) {
                return Err(self.type_error("XPathResult is not a STRING_TYPE result"));
            }
            object.text().to_owned()
        };
        self.new_string(&text)
    }

    fn xpath_result_boolean_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xpath_result_brand(this)?;
        let object = self.scope.get(cell).map_err(fail_gc)?;
        if object.primitive_id() != u32::from(BOOLEAN_TYPE) {
            return Err(self.type_error("XPathResult is not a BOOLEAN_TYPE result"));
        }
        Ok(Val::bool(object.iter_done()))
    }

    fn xpath_result_single_node_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xpath_result_brand(this)?;
        let result_type = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        if result_type != u32::from(ANY_UNORDERED_NODE_TYPE)
            && result_type != u32::from(FIRST_ORDERED_NODE_TYPE)
        {
            return Err(self.type_error("XPathResult is not a single-node result"));
        }
        if self.xpath_result_count(cell)? == 0 {
            return Ok(Val::null());
        }
        let Some(array) = self
            .scope
            .read_field(cell, |object| object.target())
            .map_err(fail_gc)?
        else {
            return Ok(Val::null());
        };
        let value = self.get_index(Val::from_cell(array), 0)?;
        if self.is_undefined(value) {
            Ok(Val::null())
        } else {
            Ok(value)
        }
    }

    fn xpath_result_invalid_iterator_state(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xpath_result_brand(this)?;
        let (result_type, epoch_text) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (
                object.primitive_id(),
                object.keys_slice().first().cloned().unwrap_or_default(),
            )
        };
        if result_type != u32::from(UNORDERED_NODE_ITERATOR_TYPE)
            && result_type != u32::from(ORDERED_NODE_ITERATOR_TYPE)
        {
            return Ok(Val::bool(false));
        }
        let stored = epoch_text
            .parse::<u64>()
            .map_err(|_| host("XPathResult has a corrupt mutation epoch"))?;
        Ok(Val::bool(stored != self.xpath_current_epoch()))
    }

    fn xpath_result_snapshot_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xpath_result_brand(this)?;
        let result_type = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        if result_type != u32::from(UNORDERED_NODE_SNAPSHOT_TYPE)
            && result_type != u32::from(ORDERED_NODE_SNAPSHOT_TYPE)
        {
            return Err(self.type_error("XPathResult is not a snapshot result"));
        }
        let count = self.xpath_result_count(cell)?;
        Ok(Val::number(f64::from(count)))
    }

    fn xpath_result_iterate_next(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xpath_result_brand(this)?;
        let (result_type, cursor, epoch_text) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (
                object.primitive_id(),
                object.iter_index(),
                object.keys_slice().first().cloned().unwrap_or_default(),
            )
        };
        if result_type != u32::from(UNORDERED_NODE_ITERATOR_TYPE)
            && result_type != u32::from(ORDERED_NODE_ITERATOR_TYPE)
        {
            return Err(self.type_error("XPathResult is not an iterator result"));
        }
        let stored = epoch_text
            .parse::<u64>()
            .map_err(|_| host("XPathResult has a corrupt mutation epoch"))?;
        if stored != self.xpath_current_epoch() {
            return Err(self.dom_exception("InvalidStateError", "The document has been mutated"));
        }
        let count = self.xpath_result_count(cell)?;
        if cursor >= count {
            return Ok(Val::null());
        }
        let Some(array) = self
            .scope
            .read_field(cell, |object| object.target())
            .map_err(fail_gc)?
        else {
            return Err(host("XPathResult lost its node array"));
        };
        let value = self.get_index(Val::from_cell(array), cursor)?;
        if self.is_undefined(value) {
            return Ok(Val::null());
        }
        self.scope
            .mutate_cell(cell, |object, _| {
                object.set_iter_index(cursor.saturating_add(1));
            })
            .map_err(fail_gc)?;
        Ok(value)
    }

    fn xpath_result_snapshot_item(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.xpath_result_brand(this)?;
        let result_type = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        if result_type != u32::from(UNORDERED_NODE_SNAPSHOT_TYPE)
            && result_type != u32::from(ORDERED_NODE_SNAPSHOT_TYPE)
        {
            return Err(self.type_error("XPathResult is not a snapshot result"));
        }
        let number = self.to_number(index)?;
        let index = value::to_uint32(number);
        let count = self.xpath_result_count(cell)?;
        if index >= count {
            return Ok(Val::null());
        }
        let Some(array) = self
            .scope
            .read_field(cell, |object| object.target())
            .map_err(fail_gc)?
        else {
            return Err(host("XPathResult lost its node array"));
        };
        let value = self.get_index(Val::from_cell(array), index)?;
        if self.is_undefined(value) {
            Ok(Val::null())
        } else {
            Ok(value)
        }
    }
}

fn is_namespace_declaration(attribute: &AttributeName) -> bool {
    attribute.namespace.as_deref() == Some(XMLNS_NAMESPACE)
        || attribute.name == "xmlns"
        || attribute.name.starts_with("xmlns:")
}

fn convert_result(
    snapshot: &Snapshot,
    value: &Value,
    requested: u16,
) -> Result<XPathOutput, XPathError> {
    let scalar = |result_type: u32, snapshot: &Snapshot| XPathOutput {
        result_type,
        number: if result_type == u32::from(NUMBER_TYPE) {
            value.to_number(snapshot)
        } else {
            0.0
        },
        string: if result_type == u32::from(STRING_TYPE) {
            value.to_string(snapshot)
        } else {
            String::new()
        },
        boolean: if result_type == u32::from(BOOLEAN_TYPE) {
            value.to_boolean()
        } else {
            false
        },
        nodes: Vec::new(),
    };
    match requested {
        ANY_TYPE => match value {
            Value::Nodes(nodes) => {
                let mut nodes = nodes.clone();
                nodes.sort_by_key(|node| snapshot.order.get(node).copied().unwrap_or(usize::MAX));
                nodes.dedup();
                Ok(XPathOutput {
                    result_type: u32::from(UNORDERED_NODE_ITERATOR_TYPE),
                    number: 0.0,
                    string: String::new(),
                    boolean: false,
                    nodes,
                })
            }
            Value::Number(_) => Ok(scalar(u32::from(NUMBER_TYPE), snapshot)),
            Value::String(_) => Ok(scalar(u32::from(STRING_TYPE), snapshot)),
            Value::Boolean(_) => Ok(scalar(u32::from(BOOLEAN_TYPE), snapshot)),
        },
        NUMBER_TYPE => Ok(scalar(u32::from(NUMBER_TYPE), snapshot)),
        STRING_TYPE => Ok(scalar(u32::from(STRING_TYPE), snapshot)),
        BOOLEAN_TYPE => Ok(scalar(u32::from(BOOLEAN_TYPE), snapshot)),
        UNORDERED_NODE_ITERATOR_TYPE
        | ORDERED_NODE_ITERATOR_TYPE
        | UNORDERED_NODE_SNAPSHOT_TYPE
        | ORDERED_NODE_SNAPSHOT_TYPE
        | ANY_UNORDERED_NODE_TYPE
        | FIRST_ORDERED_NODE_TYPE => {
            let Value::Nodes(nodes) = value else {
                return Err(XPathError::type_error(
                    "The result type is a node-set type but the expression is not a node-set",
                ));
            };
            let mut nodes = nodes.clone();
            nodes.sort_by_key(|node| snapshot.order.get(node).copied().unwrap_or(usize::MAX));
            nodes.dedup();
            if requested == ANY_UNORDERED_NODE_TYPE || requested == FIRST_ORDERED_NODE_TYPE {
                nodes.truncate(1);
            }
            Ok(XPathOutput {
                result_type: u32::from(requested),
                number: 0.0,
                string: String::new(),
                boolean: false,
                nodes,
            })
        }
        _ => Err(XPathError::type_error("Invalid XPathResult type")),
    }
}
