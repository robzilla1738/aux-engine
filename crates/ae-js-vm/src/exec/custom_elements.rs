//! `CustomElementRegistry` and the custom element lifecycle reactions.
//!
//! Spec: WHATWG HTML §4.13 — the `CustomElementRegistry` interface (§4.13.4),
//! *valid custom element name* (§4.13.3), *create an element* (WHATWG DOM §4.2.4),
//! *upgrade an element* (§4.13.5), the `HTMLElement` constructor (WHATWG DOM
//! §4.8 and HTML §4.13.3 *HTML element constructors*), and *custom element
//! reactions* (§4.13.7). Web IDL §3.7.1 supplies the interface-object shape and
//! the brand checks.
//!
//! The registry is a per-realm platform object. The VM owns the definitions
//! (constructor identity, observed attributes), the element states, the
//! construction stack that lets `super()` return the element being upgraded, and
//! the reaction dispatch; the embedder-owned [`DomHost`](crate::DomHost) owns the
//! tree, so connectivity and attribute values are always read through it.
//!
//! ## Storage
//!
//! Every record this module needs is a JavaScript value stored on the hidden
//! `web.dom.cache` object that also backs wrapper identity, under reserved
//! `ce.` keys. Nothing is visible to script:
//!
//! * `ce.defs` — definition records in registration order, each
//!   `{ name, ctor, observed, stack }`.
//! * `ce.elements` — `"n<handle>"` to element record
//!   `{ name, upgraded, connected, failed }`.
//! * `ce.state` — `{ busy, dirty }`, the reentrancy guard for reaction delivery.
//! * `ce.when` — `whenDefined` promises, keyed by name, each `{ resolve, reject }`.
//!
//! Each definition owns a construction stack (§4.13.3). Entries are the
//! decimal handle of the element being upgraded, or the empty string for the
//! *already constructed* marker. It is per definition so a constructor that
//! constructs some other custom element cannot adopt the outer element.
//!
//! ## Reactions
//!
//! Reactions run synchronously when the operation that enqueued them returns:
//! `connectedCallback`/`disconnectedCallback` after a tree mutation, and
//! `attributeChangedCallback` after `setAttribute`-family operations. An
//! exception thrown by a callback is reported (recorded in the DOM error slot)
//! and does not abort the operation, matching §4.13.7 *report the exception*.
//! A mutation performed by a callback is collected in the guard's `dirty` flag
//! and re-scanned before the outermost operation returns, so nested callbacks
//! observe the final tree in a stable order.
//!
//! Tree mutations are detected by comparing each upgraded element's recorded
//! connectivity against the host tree after the mutation. That covers insertion,
//! removal, `innerHTML`, and `textContent` uniformly without teaching each DOM
//! entry point to track the nodes it touched.
//!
//! ## Scope
//!
//! Autonomous custom elements in HTML documents only. Customized built-ins
//! (`define(name, ctor, { extends })`), scoped registries, `getName`,
//! `initialize`, `connectedMoveCallback`, and `ElementInternals` are outside
//! this lane. Unsupported definitions are rejected explicitly (customized
//! built-ins with `NotSupportedError`); a move between connected trees reports
//! the default disconnect/connect pair (§4.13.2.1).

use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_DOM_NODE, KIND_FUNCTION};
use crate::native::{DOM_CACHE_ROOT, DOM_LAST_ERROR_ROOT};
use crate::value;

/// Element node type (WHATWG DOM §4.4).
const NODE_TYPE_ELEMENT: u16 = 1;
/// `Node.PROCESSING_INSTRUCTION_NODE` (WHATWG DOM §4.4).
const NODE_TYPE_PROCESSING_INSTRUCTION: u16 = 7;
/// Document node type (WHATWG DOM §4.4).
const NODE_TYPE_DOCUMENT: u16 = 9;

/// Hidden definition list on the DOM cache object.
const CE_DEFS: &str = "ce.defs";
/// Hidden element-state map on the DOM cache object.
const CE_ELEMENTS: &str = "ce.elements";
/// Hidden reaction-guard object on the DOM cache object.
const CE_STATE: &str = "ce.state";
/// Hidden `whenDefined` promise map on the DOM cache object.
const CE_WHEN: &str = "ce.when";

/// The custom element definition's name.
const DEF_NAME: &str = "name";
/// The custom element definition's constructor.
const DEF_CTOR: &str = "ctor";
/// The custom element definition's observed attributes.
const DEF_OBSERVED: &str = "observed";
/// The definition's construction stack (§4.13.3): per-definition, so a
/// constructor that constructs a different custom element never sees it.
const DEF_STACK: &str = "stack";

/// Element record: whether the element is upgraded to its definition.
const ELEMENT_UPGRADED: &str = "upgraded";
/// Element record: whether the last reaction saw the element connected.
const ELEMENT_CONNECTED: &str = "connected";
/// Element record: a failed upgrade, never retried (§4.13.5).
const ELEMENT_FAILED: &str = "failed";
/// Element record: the definition name the element was upgraded with.
const ELEMENT_NAME: &str = "name";

/// Names that are hyphenated but already defined by SVG or MathML, so they
/// cannot be custom element names (WHATWG HTML §4.13.3).
const RESERVED_NAMES: [&str; 8] = [
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-src",
    "font-face-uri",
    "font-face-format",
    "font-face-name",
    "missing-glyph",
];

/// The reserved keys of the hidden custom element storage.
struct Store<'gc> {
    defs: Val<'gc>,
    elements: Val<'gc>,
    state: Val<'gc>,
    when: Val<'gc>,
}

/// The `PCENChar` production (WHATWG HTML §4.13.3).
fn is_pcen_char(ch: char) -> bool {
    matches!(
        ch,
        '-' | '.'
            | '0'..='9'
            | '_'
            | 'a'..='z'
            | '\u{B7}'
            | '\u{C0}'..='\u{D6}'
            | '\u{D8}'..='\u{F6}'
            | '\u{F8}'..='\u{37D}'
            | '\u{37F}'..='\u{1FFF}'
            | '\u{200C}'..='\u{200D}'
            | '\u{203F}'..='\u{2040}'
            | '\u{2070}'..='\u{218F}'
            | '\u{2C00}'..='\u{2FEF}'
            | '\u{3001}'..='\u{D7FF}'
            | '\u{F900}'..='\u{FDCF}'
            | '\u{FDF0}'..='\u{FFFD}'
            | '\u{10000}'..='\u{EFFFF}'
    )
}

/// Whether `name` is a valid custom element name (WHATWG HTML §4.13.3).
///
/// The first code point is an ASCII lower alpha, at least one U+002D is
/// present, no ASCII upper alpha appears anywhere, every code point is a
/// `PCENChar`, and the name is not one of the reserved hyphenated names.
fn is_valid_custom_element_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && name.contains('-')
        && !name.chars().any(|ch| ch.is_ascii_uppercase())
        && !RESERVED_NAMES.contains(&name)
        && name.chars().all(is_pcen_char)
}

impl<'gc> Interp<'gc> {
    /// Fetches the hidden custom element storage.
    fn ce_store(&mut self) -> Result<Store<'gc>, Fail<'gc>> {
        let cache = Val::from_cell(
            self.scope
                .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
                .map_err(fail_gc)?,
        );
        Ok(Store {
            defs: self.get_str(cache, CE_DEFS)?,
            elements: self.get_str(cache, CE_ELEMENTS)?,
            state: self.get_str(cache, CE_STATE)?,
            when: self.get_str(cache, CE_WHEN)?,
        })
    }

    /// The `CustomElementRegistry` brand check: only the realm's own registry
    /// object may be the receiver (Web IDL §3.7.1).
    fn ce_registry_this(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let global = Val::from_cell(self.global);
        let registry = self.get_str(global, "customElements")?;
        if registry.cell.is_none() || registry.cell != this.cell {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(())
    }

    /// A definition by its registered name, in registration order.
    fn ce_definition_by_name(
        &mut self,
        store: &Store<'gc>,
        name: &str,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let length = value::to_uint32(self.length_of(store.defs)?);
        for index in 0..length {
            let definition = self.read_index(store.defs, index)?;
            let candidate = self.get_str(definition, DEF_NAME)?;
            if self.primitive_string(candidate)?.as_deref() == Some(name) {
                return Ok(Some(definition));
            }
        }
        Ok(None)
    }

    /// A definition by constructor identity, for the `HTMLElement` constructor's
    /// step 2 lookup (WHATWG HTML §4.13.3 *HTML element constructors*).
    fn ce_definition_by_constructor(
        &mut self,
        store: &Store<'gc>,
        constructor: Val<'gc>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let Some(constructor_cell) = constructor.cell else {
            return Ok(None);
        };
        let length = value::to_uint32(self.length_of(store.defs)?);
        for index in 0..length {
            let definition = self.read_index(store.defs, index)?;
            let candidate = self.get_str(definition, DEF_CTOR)?;
            if candidate.cell.is_some_and(|cell| cell == constructor_cell) {
                return Ok(Some(definition));
            }
        }
        Ok(None)
    }

    /// Whether `name` appears in a definition's observed attribute list.
    fn ce_observes(&mut self, definition: Val<'gc>, name: &str) -> Result<bool, Fail<'gc>> {
        let observed = self.get_str(definition, DEF_OBSERVED)?;
        let length = value::to_uint32(self.length_of(observed)?);
        for index in 0..length {
            let attribute = self.read_index(observed, index)?;
            if self.to_string(attribute)? == name {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The element record for `handle`, when the element is a custom element.
    fn ce_record(
        &mut self,
        store: &Store<'gc>,
        handle: u64,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let record = self.get_str(store.elements, &format!("n{handle}"))?;
        Ok((!self.is_undefined(record)).then_some(record))
    }

    /// Reads a boolean field of an element record.
    fn ce_record_flag(&mut self, record: Val<'gc>, field: &str) -> Result<bool, Fail<'gc>> {
        let value = self.get_str(record, field)?;
        self.to_boolean(value)
    }

    /// Writes a field of an element record.
    fn ce_set_record(
        &mut self,
        record: Val<'gc>,
        field: &str,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let Some(cell) = record.cell else {
            return Err(host("custom element record is not an object"));
        };
        self.def_val(cell, &PKey::Str(field.into()), value, true, false, true)
    }

    /// Records a custom element and its upgrade state.
    fn ce_register(
        &mut self,
        handle: u64,
        name: &str,
        upgraded: bool,
        connected: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let record_val = vm.new_object()?;
            let record = vm.root_native(record_val);
            let name_val = vm.new_string(name)?;
            vm.ce_set_record(record.get(vm), ELEMENT_NAME, name_val)?;
            vm.ce_set_record(record.get(vm), ELEMENT_UPGRADED, Val::bool(upgraded))?;
            vm.ce_set_record(record.get(vm), ELEMENT_CONNECTED, Val::bool(connected))?;
            vm.ce_set_record(record.get(vm), ELEMENT_FAILED, Val::bool(false))?;
            let store = vm.ce_store()?;
            let Some(elements) = store.elements.cell else {
                return Err(host("custom element state is not installed"));
            };
            vm.def_val(
                elements,
                &PKey::Str(format!("n{handle}").into()),
                record.get(vm),
                true,
                false,
                true,
            )?;
            Ok(record.get(vm))
        })
    }

    /// The cached wrapper for `handle`, when one already exists.
    fn ce_cached_wrapper(&mut self, handle: u64) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let cache = Val::from_cell(
            self.scope
                .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
                .map_err(fail_gc)?,
        );
        let wrapper = self.get_str(cache, &format!("n{handle}"))?;
        Ok((!self.is_undefined(wrapper)).then_some(wrapper))
    }

    /// The wrapper for `handle`, created with `new_target.prototype` when the
    /// element does not have one yet.
    ///
    /// `document.createElement` and the parser create wrappers lazily, so an
    /// upgrade can be the first observation of an element. The wrapper's `text`
    /// holds the opaque host handle exactly as [`super::dom::Interp::dom_wrap`]
    /// does, and the class prototype becomes the wrapper's prototype so
    /// `instanceof` and the author's methods work after the upgrade.
    fn ce_wrapper_for(&mut self, handle: u64, new_target: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let new_target = vm.root_native(new_target);
            let cache_cell = vm
                .scope
                .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
                .map_err(fail_gc)?;
            let cache = Val::from_cell(cache_cell);
            let key = format!("n{handle}");
            let cached = vm.get_str(cache, &key)?;
            let wrapper_val = if vm.is_undefined(cached) {
                let prototype = vm.get_str(new_target.get(vm), "prototype")?;
                let proto = if vm.is_object(prototype)? {
                    prototype.cell
                } else {
                    None
                };
                let proto = match proto {
                    Some(proto) => proto,
                    None => vm
                        .scope
                        .handle_from_named_root::<JsCell>(
                            crate::native::DOM_HTML_ELEMENT_PROTO_ROOT,
                        )
                        .map_err(fail_gc)?,
                };
                let cell = vm.alloc_with(|token| {
                    let mut cell = JsCell::blank(KIND_DOM_NODE);
                    cell.set_proto(token.field(proto));
                    cell.set_text(handle.to_string());
                    cell
                })?;
                let wrapper = Val::from_cell(cell);
                let cache_cell = vm
                    .scope
                    .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
                    .map_err(fail_gc)?;
                vm.def_val(
                    cache_cell,
                    &PKey::Str(key.into()),
                    wrapper,
                    true,
                    false,
                    false,
                )?;
                wrapper
            } else {
                cached
            };
            let wrapper = vm.root_native(wrapper_val);
            let prototype = vm.get_str(new_target.get(vm), "prototype")?;
            if vm.is_object(prototype)? {
                vm.set_prototype(wrapper.get(vm), prototype, true)?;
            }
            Ok(wrapper.get(vm))
        })
    }

    /// Whether `handle` is in the host's document tree (WHATWG DOM §4.4
    /// *connected*).
    ///
    /// A handle the host no longer knows cannot be connected, so a host
    /// rejection is treated as "not connected" here: the reaction pass reads
    /// connectivity for every remembered element, and one reaped slot must not
    /// turn an unrelated script operation into a `NotFoundError`.
    fn ce_is_connected(&mut self, handle: u64) -> Result<bool, Fail<'gc>> {
        match self.dom_host_call(|host| {
            let document = host.handle_of_document();
            if host.owner_document(handle)? != document {
                return Ok(false);
            }
            host.is_connected(handle)
        }) {
            Ok(connected) => Ok(connected),
            Err(Fail::Throw(_)) => Ok(false),
            Err(failure) => Err(failure),
        }
    }

    /// The host element names for a node.
    fn ce_local_name(&mut self, handle: u64) -> Result<String, Fail<'gc>> {
        self.dom_host_call(|host| host.local_name(handle))
    }

    /// Records a callback exception in the DOM error slot (§4.13.7 *report the
    /// exception*).
    fn ce_report_exception(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_LAST_ERROR_ROOT)
            .map_err(fail_gc)?;
        self.set_str(Val::from_cell(root), "0", value, true)
    }

    /// Invokes one lifecycle callback on `target`.
    fn ce_invoke(
        &mut self,
        target: Val<'gc>,
        callback: &str,
        args: &[Val<'gc>],
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let target = vm.root_native(target);
            let rooted_args: Vec<_> = args.iter().map(|v| vm.root_native(*v)).collect();
            let method = vm.get_str(target.get(vm), callback)?;
            if !vm.is_callable(method)? {
                return Ok(());
            }
            let call_args: Vec<Val<'gc>> = rooted_args.iter().map(|r| r.get(vm)).collect();
            match vm.call_value(method, target.get(vm), &call_args, CallMode::Call) {
                Ok(_) => Ok(()),
                Err(Fail::Throw(value)) => vm.ce_report_exception(value),
                Err(failure) => Err(failure),
            }
        })
    }

    /// Fires `attributeChangedCallback` for an observed attribute change.
    fn ce_attribute_changed(
        &mut self,
        handle: u64,
        name: &str,
        old: Option<&str>,
        new: Option<&str>,
    ) -> Result<(), Fail<'gc>> {
        let store = self.ce_store()?;
        let Some(record) = self.ce_record(&store, handle)? else {
            return Ok(());
        };
        if !self.ce_record_flag(record, ELEMENT_UPGRADED)? {
            // The element is still under construction or failed its upgrade:
            // its attributes are reported by the upgrade algorithm's post-
            // construction pass, never one at a time (§4.13.5).
            return Ok(());
        }
        let definition_name = self.get_str(record, ELEMENT_NAME)?;
        let definition_name = self.to_string(definition_name)?;
        let Some(definition) = self.ce_definition_by_name(&store, &definition_name)? else {
            return Ok(());
        };
        if !self.ce_observes(definition, name)? {
            return Ok(());
        }
        self.with_native_roots(|vm| {
            let Some(wrapper) = vm.ce_cached_wrapper(handle)? else {
                return Ok(());
            };
            let wrapper = vm.root_native(wrapper);
            let name_raw = vm.new_string(name)?;
            let name_val = vm.root_native(name_raw);
            let old_raw = match old {
                Some(text) => vm.new_string(text)?,
                None => Val::null(),
            };
            let old_val = vm.root_native(old_raw);
            let new_raw = match new {
                Some(text) => vm.new_string(text)?,
                None => Val::null(),
            };
            let new_val = vm.root_native(new_raw);
            let args = [name_val.get(vm), old_val.get(vm), new_val.get(vm)];
            vm.ce_invoke(wrapper.get(vm), "attributeChangedCallback", &args)
        })
    }

    /// The attribute-change path shared by the `setAttribute`-family entry
    /// points: no definition means no work.
    fn ce_attribute_mutation(
        &mut self,
        handle: u64,
        name: &str,
        old: Option<&str>,
        new: Option<&str>,
    ) -> Result<(), Fail<'gc>> {
        let store = self.ce_store()?;
        if value::to_uint32(self.length_of(store.defs)?) == 0 {
            return Ok(());
        }
        self.ce_attribute_changed(handle, name, old, new)
    }

    /// `Document.createElement(name)`, WHATWG DOM §4.5.
    ///
    /// With a definition registered for the local name the creation is
    /// synchronous: the constructor runs with an empty construction stack and
    /// the `HTMLElement` constructor creates the element (§4.13.3).
    pub(crate) fn dom_create_element_observed(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let document = vm.dom_handle(this.get(vm))?;
            if vm.dom_host_call(|host| host.node_type(document))? != NODE_TYPE_DOCUMENT {
                return Err(vm.type_error("Illegal invocation"));
            }
            let name = vm.to_string(name)?;
            let store = vm.ce_store()?;
            let local_name = name.to_ascii_lowercase();
            if let Some(definition) = vm.ce_definition_by_name(&store, &local_name)? {
                let constructor = vm.get_str(definition, DEF_CTOR)?;
                let constructed =
                    vm.construct_with_new_target(constructor, Vec::new(), constructor)?;
                let Some(cell) = constructed.cell else {
                    return Err(
                        vm.type_error("The custom element constructor did not produce an element")
                    );
                };
                if vm.kind(cell)? != KIND_DOM_NODE {
                    return Err(
                        vm.type_error("The custom element constructor did not produce an element")
                    );
                }
                return Ok(constructed);
            }
            let name_value = vm.new_string(&name)?;
            vm.dom_create_element(this.get(vm), name_value)
        })
    }

    /// `Element.setAttribute(name, value)`, WHATWG DOM §4.6, plus the observed
    /// attribute reaction.
    pub(crate) fn dom_set_attribute_observed(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let value_arg = vm.root_native(value);
            let handle = vm.dom_handle(this.get(vm))?;
            if vm.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_PROCESSING_INSTRUCTION
                && crate::exec::dom::value_has_unpaired_surrogate(vm, name)?
            {
                return Err(vm.dom_exception(
                    "InvalidCharacterError",
                    "the name contains an unpaired surrogate",
                ));
            }
            let name = vm.to_string(name)?;
            // A processing instruction's pseudo-attribute value must be XML
            // `Char`, and the host stores UTF-8, so an unpaired surrogate has to
            // be rejected before `to_string` would replace it.
            let value_val = value_arg.get(vm);
            if vm.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_PROCESSING_INSTRUCTION
                && crate::exec::dom::value_has_unpaired_surrogate(vm, value_val)?
            {
                return Err(vm.dom_exception(
                    "InvalidCharacterError",
                    "the value contains an unpaired surrogate",
                ));
            }
            let value = vm.to_string(value_val)?;
            let old = vm.dom_host_call(|host| host.get_attribute(handle, &name))?;
            let name_raw = vm.new_string(&name)?;
            let name_value = vm.root_native(name_raw);
            let value_value = vm.new_string(&value)?;
            vm.dom_set_attribute(this.get(vm), name_value.get(vm), value_value)?;
            vm.ce_attribute_mutation(handle, &name, old.as_deref(), Some(&value))?;
            Ok(Val::undef())
        })
    }

    /// `Element.setAttributeNS(namespace, qualifiedName, value)`, §4.6.
    pub(crate) fn dom_set_attribute_ns_observed(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        qualified_name: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let qualified_name_arg = vm.root_native(qualified_name);
            let value_arg = vm.root_native(value);
            let element = vm.dom_element_handle_checked(this.get(vm))?;
            let namespace = vm.ce_namespace_argument(namespace)?;
            let name = vm.to_string(qualified_name_arg.get(vm))?;
            let value = vm.to_string(value_arg.get(vm))?;
            let local_name = name
                .rsplit_once(':')
                .map_or(name.as_str(), |(_, local)| local)
                .to_owned();
            let old = vm.dom_host_call(|host| {
                host.get_attribute_ns(element, namespace.as_deref(), &local_name)
            })?;
            let ns_raw = match namespace.as_deref() {
                Some(text) => vm.new_string(text)?,
                None => Val::null(),
            };
            let namespace_value = vm.root_native(ns_raw);
            let name_raw = vm.new_string(&name)?;
            let name_value = vm.root_native(name_raw);
            let value_value = vm.new_string(&value)?;
            vm.dom_set_attribute_ns(
                this.get(vm),
                namespace_value.get(vm),
                name_value.get(vm),
                value_value,
            )?;
            vm.ce_attribute_mutation(element, &local_name, old.as_deref(), Some(&value))?;
            Ok(Val::undef())
        })
    }

    /// `Element.removeAttribute(name)`, §4.6.
    pub(crate) fn dom_remove_attribute_observed(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let element = vm.dom_element_handle_checked(this.get(vm))?;
            let name = vm.to_string(name)?;
            let old = vm.dom_host_call(|host| host.get_attribute(element, &name))?;
            let name_value = vm.new_string(&name)?;
            vm.dom_remove_attribute(this.get(vm), name_value)?;
            vm.ce_attribute_mutation(element, &name, old.as_deref(), None)?;
            Ok(Val::undef())
        })
    }

    /// `Element.removeAttributeNS(namespace, localName)`, §4.6.
    pub(crate) fn dom_remove_attribute_ns_observed(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let local_name_arg = vm.root_native(local_name);
            let element = vm.dom_element_handle_checked(this.get(vm))?;
            let namespace = vm.ce_namespace_argument(namespace)?;
            let local_name = vm.to_string(local_name_arg.get(vm))?;
            let old = vm.dom_host_call(|host| {
                host.get_attribute_ns(element, namespace.as_deref(), &local_name)
            })?;
            let ns_raw = match namespace.as_deref() {
                Some(text) => vm.new_string(text)?,
                None => Val::null(),
            };
            let namespace_value = vm.root_native(ns_raw);
            let local_name_value = vm.new_string(&local_name)?;
            vm.dom_remove_attribute_ns(this.get(vm), namespace_value.get(vm), local_name_value)?;
            vm.ce_attribute_mutation(element, &local_name, old.as_deref(), None)?;
            Ok(Val::undef())
        })
    }

    /// `Element.toggleAttribute(name, force)`, §4.6.
    pub(crate) fn dom_toggle_attribute_observed(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        force: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let force_arg = vm.root_native(force);
            let element = vm.dom_element_handle_checked(this.get(vm))?;
            let name = vm.to_string(name)?;
            let force_val = force_arg.get(vm);
            let force = if vm.is_undefined(force_val) {
                Val::undef()
            } else {
                Val::bool(vm.to_boolean(force_val)?)
            };
            let old = vm.dom_host_call(|host| host.get_attribute(element, &name))?;
            let name_value = vm.new_string(&name)?;
            let toggled = vm.dom_toggle_attribute(this.get(vm), name_value, force)?;
            let present = vm.to_boolean(toggled)?;
            let new = if present { Some("") } else { None };
            vm.ce_attribute_mutation(element, &name, old.as_deref(), new)?;
            Ok(Val::bool(present))
        })
    }

    /// `Element.className` setter, §4.6 (the `class` attribute).
    pub(crate) fn dom_set_class_name_observed(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let element = vm.dom_element_handle_checked(this.get(vm))?;
            let name = vm.to_string(value)?;
            let old = vm.dom_host_call(|host| host.get_attribute(element, "class"))?;
            let value = vm.new_string(&name)?;
            vm.dom_set_class_name(this.get(vm), value)?;
            vm.ce_attribute_mutation(element, "class", old.as_deref(), Some(&name))?;
            Ok(Val::undef())
        })
    }

    /// `Element.id` setter, §4.6 (the `id` attribute).
    pub(crate) fn dom_set_id_observed(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let element = vm.dom_element_handle_checked(this.get(vm))?;
            let text = vm.to_string(value)?;
            let old = vm.dom_host_call(|host| host.get_attribute(element, "id"))?;
            let value = vm.new_string(&text)?;
            vm.dom_set_id(this.get(vm), value)?;
            vm.ce_attribute_mutation(element, "id", old.as_deref(), Some(&text))?;
            Ok(Val::undef())
        })
    }

    /// The element brand check used by the reflection setters.
    fn dom_element_handle_checked(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        // WICG declarative-partial-updates gives `ProcessingInstruction` the
        // attribute family too; a processing instruction is never a custom
        // element, so the reaction lookups below simply find nothing.
        if !matches!(
            self.dom_host_call(|host| host.node_type(handle))?,
            NODE_TYPE_ELEMENT | NODE_TYPE_PROCESSING_INSTRUCTION
        ) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The nullable namespace argument conversion (WHATWG DOM §4.5).
    fn ce_namespace_argument(&mut self, value: Val<'gc>) -> Result<Option<String>, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(None);
        }
        let text = self.to_string(value)?;
        Ok(if text.is_empty() { None } else { Some(text) })
    }

    /// Queues the roots of a tree mutation and delivers the reactions it may
    /// have caused, then returns the mutation's result unchanged.
    ///
    /// A tree mutation only changes connectivity and upgrade candidacy inside
    /// the inserted and removed subtrees, so the reaction pass visits those
    /// subtrees instead of scanning the whole document for every append,
    /// remove, or markup write. Mutations performed by a lifecycle callback
    /// while the reaction pass is busy append their roots to the pending queue
    /// and set the dirty flag; the outer pass drains them on its next round.
    ///
    /// Moving-GC safety: `result` must be rooted across `ce_process()`, because
    /// lifecycle callbacks (`connectedCallback`/`disconnectedCallback`/upgrades)
    /// can allocate and relocate the nursery before `result` is returned.
    pub(crate) fn ce_after_tree_mutation(
        &mut self,
        result: Val<'gc>,
        roots: &[u64],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if roots.is_empty() {
            return Ok(result);
        }
        self.with_native_roots(|vm| {
            let result = vm.root_native(result);
            vm.ce_pending_roots.extend_from_slice(roots);
            vm.ce_process()?;
            Ok(result.get(vm))
        })
    }

    /// Whether a definition exists, so the common no-custom-elements document
    /// pays only one fetch.
    fn ce_has_definitions(&mut self, store: &Store<'gc>) -> Result<bool, Fail<'gc>> {
        Ok(value::to_uint32(self.length_of(store.defs)?) != 0)
    }

    /// Flushes queued custom element reactions if any roots are pending.
    ///
    /// Spec: WHATWG HTML §4.13.6 (`[CEReactions]`).
    pub(crate) fn ce_flush_if_pending(&mut self) -> Result<(), Fail<'gc>> {
        if self.ce_pending_roots.is_empty() {
            return Ok(());
        }
        self.ce_process()
    }

    /// Runs the custom element reaction pass for the queued mutation roots.
    fn ce_process(&mut self) -> Result<(), Fail<'gc>> {
        let store = self.ce_store()?;
        if !self.ce_has_definitions(&store)? {
            self.ce_pending_roots.clear();
            return Ok(());
        }
        let busy = self.get_str(store.state, "busy")?;
        if self.to_boolean(busy)? {
            self.set_str(store.state, "dirty", Val::bool(true), true)?;
            return Ok(());
        }
        self.set_str(store.state, "busy", Val::bool(true), true)?;
        let outcome = self.ce_process_loop();
        if outcome.is_err() {
            self.ce_pending_roots.clear();
        }
        let store = self.ce_store()?;
        let cleared = self.set_str(store.state, "busy", Val::bool(false), true);
        match (outcome, cleared) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(failure), _) => Err(failure),
            (Ok(()), Err(failure)) => Err(failure),
        }
    }

    /// Repeats the transition/upgrade pass for mutation roots queued by the
    /// page and by its lifecycle callbacks until the tree stops changing.
    ///
    /// A callback that removes and re-inserts itself on every pass would keep
    /// the queue non-empty forever, so the pass count is bounded: the reaction
    /// set is already deterministic, and the bound is a progress guarantee, not
    /// an observable semantic.
    fn ce_process_loop(&mut self) -> Result<(), Fail<'gc>> {
        for _ in 0..100 {
            let store = self.ce_store()?;
            self.set_str(store.state, "dirty", Val::bool(false), true)?;
            let roots = std::mem::take(&mut self.ce_pending_roots);
            if !roots.is_empty() {
                let elements = self.ce_scope_elements(&roots)?;
                self.ce_fire_connection_transitions_scoped(&elements)?;
                self.ce_upgrade_connected_scoped(&elements)?;
            }
            let store = self.ce_store()?;
            let dirty = self.get_str(store.state, "dirty")?;
            if !self.to_boolean(dirty)? && self.ce_pending_roots.is_empty() {
                return Ok(());
            }
            if self.ce_pending_roots.is_empty() {
                // Defensive: a dirty flag without roots scans the document.
                let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
                self.ce_pending_roots.push(document);
            }
        }
        Ok(())
    }

    /// Collects the hyphenated element candidates inside the queued mutation
    /// subtrees, in traversal order and without duplicates. Only a custom
    /// element name can contain a hyphen (§4.13.3), so ordinary elements pay
    /// one host local-name read and no JS property lookups at all.
    fn ce_scope_elements(&mut self, roots: &[u64]) -> Result<Vec<(u64, String)>, Fail<'gc>> {
        let mut seen = std::collections::HashSet::new();
        let mut elements = Vec::new();
        for &root in roots {
            let candidates = self.dom_host_call(|host| host.shadow_including_elements(root))?;
            for handle in candidates {
                if !seen.insert(handle) {
                    continue;
                }
                let local_name = self.ce_local_name(handle)?;
                if local_name.contains('-') {
                    elements.push((handle, local_name));
                }
            }
        }
        Ok(elements)
    }

    /// Fires `connectedCallback`/`disconnectedCallback` for every upgraded
    /// element in the affected subtrees whose connectivity changed (§4.13.7).
    fn ce_fire_connection_transitions_scoped(
        &mut self,
        elements: &[(u64, String)],
    ) -> Result<(), Fail<'gc>> {
        let has_definitions = {
            let store = self.ce_store()?;
            self.ce_has_definitions(&store)?
        };
        if !has_definitions {
            return Ok(());
        }
        for &(handle, _) in elements {
            let upgraded = {
                let store = self.ce_store()?;
                let Some(record) = self.ce_record(&store, handle)? else {
                    continue;
                };
                if !self.ce_record_flag(record, ELEMENT_UPGRADED)? {
                    continue;
                }
                self.ce_record_flag(record, ELEMENT_CONNECTED)?
            };
            let now = self.ce_is_connected(handle)?;
            if now == upgraded {
                continue;
            }
            // No bare Val may survive the connectivity query, and the record
            // and wrapper must stay rooted across the callback's allocations.
            self.with_native_roots(|vm| {
                let store = vm.ce_store()?;
                let Some(record) = vm.ce_record(&store, handle)? else {
                    return Ok(());
                };
                let record = vm.root_native(record);
                vm.ce_set_record(record.get(vm), ELEMENT_CONNECTED, Val::bool(now))?;
                let Some(wrapper) = vm.ce_cached_wrapper(handle)? else {
                    return Ok(());
                };
                let wrapper = vm.root_native(wrapper);
                if now {
                    vm.ce_invoke(wrapper.get(vm), "connectedCallback", &[])?;
                } else {
                    vm.ce_invoke(wrapper.get(vm), "disconnectedCallback", &[])?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Upgrades every connected element in the affected subtrees whose
    /// definition exists and whose state is still undefined (§4.13.5).
    fn ce_upgrade_connected_scoped(&mut self, elements: &[(u64, String)]) -> Result<(), Fail<'gc>> {
        for &(handle, ref local_name) in elements {
            let already_recorded = {
                let store = self.ce_store()?;
                self.ce_record(&store, handle)?.is_some()
            };
            if already_recorded {
                continue;
            }
            if !self.ce_is_connected(handle)? {
                continue;
            }
            self.with_native_roots(|vm| {
                let store = vm.ce_store()?;
                let Some(definition) = vm.ce_definition_by_name(&store, local_name)? else {
                    return Ok(());
                };
                let definition = vm.root_native(definition);
                vm.ce_upgrade_element(handle, definition.get(vm), local_name)
            })?;
        }
        Ok(())
    }

    /// Upgrades `handle` when it has a definition and no element state yet.
    fn ce_try_upgrade(&mut self, handle: u64) -> Result<(), Fail<'gc>> {
        let local_name = self.ce_local_name(handle)?;
        if !local_name.contains('-') {
            return Ok(());
        }
        let store = self.ce_store()?;
        if self.ce_record(&store, handle)?.is_some() {
            return Ok(());
        }
        self.with_native_roots(|vm| {
            let store = vm.ce_store()?;
            let Some(definition) = vm.ce_definition_by_name(&store, &local_name)? else {
                return Ok(());
            };
            let definition = vm.root_native(definition);
            vm.ce_upgrade_element(handle, definition.get(vm), &local_name)
        })
    }

    /// *Upgrade an element* (WHATWG HTML §4.13.5).
    fn ce_upgrade_element(
        &mut self,
        handle: u64,
        definition: Val<'gc>,
        local_name: &str,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let def_root = vm.root_native(definition);
            // Attributes and connectivity are captured before construction: the
            // algorithm enqueues the reactions first and runs them after the
            // constructor completes.
            let attribute_names = vm.dom_host_call(|host| host.attribute_names(handle))?;
            let mut attributes = Vec::with_capacity(attribute_names.len());
            for name in attribute_names {
                let value = vm.dom_host_call(|host| host.get_attribute(handle, &name))?;
                if let Some(value) = value {
                    attributes.push((name, value));
                }
            }
            let connected = vm.ce_is_connected(handle)?;
            // The record marks the element "precustomized"/"failed" so a reentrant
            // upgrade attempt bails out at step 1 of the algorithm.
            let record_val = vm.ce_register(handle, local_name, false, false)?;
            let record_root = vm.root_native(record_val);
            let stack_val = vm.get_str(def_root.get(vm), DEF_STACK)?;
            let stack_root = vm.root_native(stack_val);
            let entry = vm.new_string(&handle.to_string())?;
            vm.array_push_val(stack_root.get(vm), entry)?;
            let constructor = vm.get_str(def_root.get(vm), DEF_CTOR)?;
            let constructed =
                vm.construct_with_new_target(constructor, Vec::new(), constructor);
            // Root any GC payload produced by constructor across ce_stack_pop and error allocation.
            let constructed_root = match &constructed {
                Ok(val) => Some(vm.root_native(*val)),
                Err(Fail::Throw(val)) => Some(vm.root_native(*val)),
                Err(_) => None,
            };
            // Step "remove the last entry from the end of the construction stack":
            // super() replaced the element with the already-constructed marker.
            let mut failure = None;
            match &constructed {
                Ok(_) => {
                    let wrapper = vm.ce_cached_wrapper(handle)?;
                    let matches = wrapper.is_some_and(|w| {
                        constructed_root
                            .as_ref()
                            .is_some_and(|r| w.cell == r.get(vm).cell)
                    });
                    if !matches {
                        failure = Some(vm.type_error(
                            "The custom element constructor did not produce the element being upgraded",
                        ));
                    }
                }
                Err(Fail::Throw(_)) => {}
                Err(_) => {}
            }
            vm.ce_stack_pop(stack_root.get(vm))?;
            let failure = match (failure, constructed) {
                (Some(f), _) => Some(f),
                (None, Ok(_)) => None,
                (None, Err(Fail::Throw(_))) => Some(Fail::Throw(
                    constructed_root
                        .as_ref()
                        .map_or_else(Val::undef, |r| r.get(vm)),
                )),
                (None, Err(failure_value)) => {
                    vm.ce_mark_failed(record_root.get(vm))?;
                    return Err(failure_value);
                }
            };
            if let Some(failure) = failure {
                let err_root = match &failure {
                    Fail::Throw(v) => Some(vm.root_native(*v)),
                    Fail::Host(_) => None,
                };
                vm.ce_mark_failed(record_root.get(vm))?;
                match (failure, err_root) {
                    (Fail::Throw(_), Some(r)) => vm.ce_report_exception(r.get(vm))?,
                    (Fail::Host(message), _) => return Err(Fail::Host(message)),
                    _ => {}
                }
                return Ok(());
            }
            vm.ce_set_record(record_root.get(vm), ELEMENT_UPGRADED, Val::bool(true))?;
            for (name, value) in attributes {
                vm.ce_attribute_changed(handle, &name, None, Some(&value))?;
            }
            if connected {
                vm.ce_set_record(record_root.get(vm), ELEMENT_CONNECTED, Val::bool(true))?;
                if let Some(wrapper) = vm.ce_cached_wrapper(handle)? {
                    vm.ce_invoke(wrapper, "connectedCallback", &[])?;
                }
            }
            Ok(())
        })
    }

    /// Marks a failed upgrade so the element is never upgraded again.
    fn ce_mark_failed(&mut self, record: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.ce_set_record(record, ELEMENT_FAILED, Val::bool(true))
    }

    /// Removes the last construction-stack entry, if any.
    fn ce_stack_pop(&mut self, stack: Val<'gc>) -> Result<(), Fail<'gc>> {
        let length = value::to_uint32(self.length_of(stack)?);
        if length == 0 {
            return Ok(());
        }
        self.set_str(stack, "length", Val::number(f64::from(length - 1)), true)
    }

    /// The last construction-stack entry, without removing it.
    fn ce_stack_last(&mut self, stack: Val<'gc>) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let length = value::to_uint32(self.length_of(stack)?);
        if length == 0 {
            return Ok(None);
        }
        Ok(Some(self.read_index(stack, length - 1)?))
    }

    /// Replaces the last construction-stack entry with the already-constructed marker.
    fn ce_stack_mark(&mut self, stack: Val<'gc>) -> Result<(), Fail<'gc>> {
        let length = value::to_uint32(self.length_of(stack)?);
        if length == 0 {
            return Ok(());
        }
        let key = (length - 1).to_string();
        let marker = self.new_string("")?;
        self.set_str(stack, &key, marker, true)
    }

    /// The `HTMLElement` constructor (WHATWG DOM §4.8, HTML §4.13.3).
    ///
    /// `super()` reaches this native with the derived class as `new_target` and
    /// an *uninitialized* `this`. The two spec paths are:
    ///
    /// * a non-empty definition construction stack — the element being upgraded
    ///   adopts the wrapper of the stacked handle; or
    /// * an empty stack — a new element is created synchronously, which is how
    ///   `new MyElement()` and `document.createElement("my-element")` work.
    pub(crate) fn ce_html_element_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Illegal constructor"));
        }
        self.with_native_roots(|vm| {
            let new_target = vm.root_native(new_target);
            let store = vm.ce_store()?;
            let Some(definition) = vm.ce_definition_by_constructor(&store, new_target.get(vm))?
            else {
                return Err(vm.type_error("Illegal constructor"));
            };
            let def_root = vm.root_native(definition);
            let local_name = vm.get_str(def_root.get(vm), DEF_NAME)?;
            let local_name = vm.to_string(local_name)?;
            let stack = vm.get_str(def_root.get(vm), DEF_STACK)?;
            let stack_root = vm.root_native(stack);
            if let Some(entry) = vm.ce_stack_last(stack_root.get(vm))? {
                let handle = vm.to_string(entry)?;
                if handle.is_empty() {
                    return Err(vm.dom_exception(
                        "InvalidStateError",
                        "the custom element is already constructed",
                    ));
                }
                let handle = handle
                    .parse::<u64>()
                    .map_err(|_| host("custom element construction stack entry is corrupt"))?;
                // Mark the entry: the upgrade algorithm removes it after the
                // constructor returns (§4.13.5).
                vm.ce_stack_mark(stack_root.get(vm))?;
                return vm.ce_wrapper_for(handle, new_target.get(vm));
            }
            let handle = vm.dom_host_call(|host| host.create_element(&local_name))?;
            let wrapper_val = vm.ce_wrapper_for(handle, new_target.get(vm))?;
            let wrapper = vm.root_native(wrapper_val);
            // A synchronously created element is "custom" immediately, so
            // attributes the constructor sets already notify (§4.13.5).
            vm.ce_register(handle, &local_name, true, false)?;
            Ok(wrapper.get(vm))
        })
    }

    /// `CustomElementRegistry.define(name, constructor, options)`, §4.13.4.
    pub(crate) fn ce_define(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        constructor: Val<'gc>,
        options: Val<'gc>,
        argc: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.ce_registry_this(this)?;
        self.with_native_roots(|vm| {
            let ctor_root = vm.root_native(constructor);
            let options_root = vm.root_native(options);
            let name = vm.to_string(name)?;
            if !is_valid_custom_element_name(&name) {
                return Err(
                    vm.dom_exception("SyntaxError", "the name is not a valid custom element name")
                );
            }
            if !vm.is_constructor(ctor_root.get(vm))? {
                return Err(vm.type_error("The custom element constructor is not a constructor"));
            }
            let opts = options_root.get(vm);
            if argc >= 3 && !vm.is_undefined(opts) && !vm.is_null(opts) {
                let extends = vm.get_str(opts, "extends")?;
                if !vm.is_undefined(extends) {
                    let local = vm.to_string(extends)?;
                    if !local.is_empty() {
                        return Err(vm.dom_exception(
                            "NotSupportedError",
                            "customized built-in elements are not supported by this tier",
                        ));
                    }
                }
            }
            let store = vm.ce_store()?;
            if vm.ce_definition_by_name(&store, &name)?.is_some() {
                return Err(vm.dom_exception(
                    "NotSupportedError",
                    "the name has already been used with this registry",
                ));
            }
            if vm
                .ce_definition_by_constructor(&store, ctor_root.get(vm))?
                .is_some()
            {
                return Err(vm.dom_exception(
                    "NotSupportedError",
                    "the constructor has already been used with this registry",
                ));
            }
            let observed_val = vm.ce_observed_attributes(ctor_root.get(vm))?;
            let observed = vm.root_native(observed_val);
            let def_val = vm.new_object()?;
            let definition = vm.root_native(def_val);
            let name_value = vm.new_string(&name)?;
            vm.ce_set_record(definition.get(vm), DEF_NAME, name_value)?;
            vm.ce_set_record(definition.get(vm), DEF_CTOR, ctor_root.get(vm))?;
            vm.ce_set_record(definition.get(vm), DEF_OBSERVED, observed.get(vm))?;
            let stack = vm.new_array()?;
            vm.ce_set_record(definition.get(vm), DEF_STACK, stack)?;
            let store = vm.ce_store()?;
            vm.array_push_val(store.defs, definition.get(vm))?;
            let store = vm.ce_store()?;
            vm.ce_resolve_when_defined(&store, &name, ctor_root.get(vm))?;
            // §4.13.4: upgrade all elements in the document. Enqueue the document
            // as the mutation root: the scoped pass visits every document element
            // once and applies the reentrancy guard a constructor can re-enter.
            let document = vm.dom_host_call(|host| Ok(host.handle_of_document()))?;
            vm.ce_pending_roots.push(document);
            vm.ce_process()?;
            Ok(Val::undef())
        })
    }

    /// Reads and converts `constructor.observedAttributes` to a `sequence<DOMString>`
    /// (§4.13.4 define step 7, Web IDL §3.2.20).
    fn ce_observed_attributes(&mut self, constructor: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let ctor_root = vm.root_native(constructor);
            let obs_val = vm.new_array()?;
            let observed = vm.root_native(obs_val);
            let value = vm.get_str(ctor_root.get(vm), "observedAttributes")?;
            if vm.is_undefined(value) {
                return Ok(observed.get(vm));
            }
            let names = if let Some(text) = vm.primitive_string(value)? {
                text.chars().map(|ch| ch.to_string()).collect::<Vec<_>>()
            } else if vm.is_object(value)? {
                let value_root = vm.root_native(value);
                let length = vm.get_str(value_root.get(vm), "length")?;
                if vm.is_undefined(length) {
                    return Err(vm.type_error("The observedAttributes property is not iterable"));
                }
                let length = value::to_uint32(vm.to_number(length)?);
                let mut names = Vec::with_capacity(value::u32_as_usize(length));
                for index in 0..length {
                    let v = value_root.get(vm);
                    let item = vm.get(v, PKey::Index(index), v)?;
                    names.push(vm.to_string(item)?);
                }
                names
            } else {
                return Err(vm.type_error("The observedAttributes property is not iterable"));
            };
            for name in names {
                let obs = observed.get(vm);
                if vm.ce_observed_contains(&obs, &name)? {
                    continue;
                }
                let text = vm.new_string(&name)?;
                vm.array_push_val(observed.get(vm), text)?;
            }
            Ok(observed.get(vm))
        })
    }

    /// Whether a built observed attribute array already contains `name`.
    fn ce_observed_contains(&mut self, observed: &Val<'gc>, name: &str) -> Result<bool, Fail<'gc>> {
        let length = value::to_uint32(self.length_of(*observed)?);
        for index in 0..length {
            let item = self.read_index(*observed, index)?;
            if self.to_string(item)? == name {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `CustomElementRegistry.get(name)`, §4.13.4.
    pub(crate) fn ce_get(&mut self, this: Val<'gc>, name: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.ce_registry_this(this)?;
        let name = self.to_string(name)?;
        let store = self.ce_store()?;
        match self.ce_definition_by_name(&store, &name)? {
            Some(definition) => self.get_str(definition, DEF_CTOR),
            None => Ok(Val::undef()),
        }
    }

    /// `CustomElementRegistry.whenDefined(name)`, §4.13.4.
    pub(crate) fn ce_when_defined(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.ce_registry_this(this)?;
        let name = self.to_string(name)?;
        self.with_native_roots(|vm| {
            let (promise, state) = vm.ce_new_promise()?;
            let promise_root = vm.root_native(promise);
            let state_root = vm.root_native(state);
            if !is_valid_custom_element_name(&name) {
                let reason =
                    vm.dom_throwable("SyntaxError", "the name is not a valid custom element name")?;
                vm.ce_settle(state_root.get(vm), "reject", reason)?;
                return Ok(promise_root.get(vm));
            }
            let store = vm.ce_store()?;
            if let Some(definition) = vm.ce_definition_by_name(&store, &name)? {
                let constructor = vm.get_str(definition, DEF_CTOR)?;
                vm.ce_settle(state_root.get(vm), "resolve", constructor)?;
                return Ok(promise_root.get(vm));
            }
            let Some(when) = store.when.cell else {
                return Err(host("custom element state is not installed"));
            };
            vm.def_val(
                when,
                &PKey::Str(name.into()),
                state_root.get(vm),
                true,
                false,
                true,
            )?;
            Ok(promise_root.get(vm))
        })
    }

    /// Creates a realm `%Promise%` plus the record its executor stores the
    /// resolving functions in.
    fn ce_new_promise(&mut self) -> Result<(Val<'gc>, Val<'gc>), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let state_val = vm.new_object()?;
            let state = vm.root_native(state_val);
            let Some(state_cell) = state.get(vm).cell else {
                return Err(host("promise state is not an object"));
            };
            let proto = vm.function_proto;
            let executor = vm.alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_FUNCTION);
                cell.set_proto(token.field(proto));
                cell.set_native_id(crate::native::N_CE_WHEN_DEFINED_EXECUTOR);
                cell.set_length(2.0);
                cell.set_target(token.field(state_cell));
                cell
            })?;
            let constructor = Val::from_cell(vm.promise_ctor);
            let promise = vm.construct(constructor, vec![Val::from_cell(executor)])?;
            Ok((promise, state.get(vm)))
        })
    }

    /// The executor `whenDefined` hands to `new Promise`: its resolve and reject
    /// functions are parked on the state record.
    pub(crate) fn ce_when_defined_executor(
        &mut self,
        callee: Val<'gc>,
        resolve: Val<'gc>,
        reject: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("A promise executor is not a constructor"));
        }
        let Some(cell) = callee.cell else {
            return Err(host("promise executor has no function cell"));
        };
        let state = self
            .scope
            .read_field(cell, |object| object.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("promise executor has no state"))?;
        let state = Val::from_cell(state);
        self.set_str(state, "resolve", resolve, true)?;
        self.set_str(state, "reject", reject, true)?;
        Ok(Val::undef())
    }

    /// Calls one of the parked resolving functions.
    fn ce_settle(
        &mut self,
        state: Val<'gc>,
        method: &str,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let value = vm.root_native(value);
            let function = vm.get_str(state, method)?;
            if !vm.is_callable(function)? {
                return Ok(());
            }
            vm.call_value(function, Val::undef(), &[value.get(vm)], CallMode::Call)?;
            Ok(())
        })
    }

    /// Resolves a pending `whenDefined(name)` promise with the new definition.
    fn ce_resolve_when_defined(
        &mut self,
        store: &Store<'gc>,
        name: &str,
        constructor: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let constructor = vm.root_native(constructor);
            let state = vm.get_str(store.when, name)?;
            if vm.is_undefined(state) {
                return Ok(());
            }
            let state = vm.root_native(state);
            let store = vm.ce_store()?;
            let Some(when) = store.when.cell else {
                return Ok(());
            };
            vm.def_val(
                when,
                &PKey::Str(name.into()),
                Val::undef(),
                true,
                false,
                true,
            )?;
            vm.ce_settle(state.get(vm), "resolve", constructor.get(vm))
        })
    }

    /// `CustomElementRegistry.upgrade(root)`, §4.13.4: upgrade every inclusive
    /// descendant of `root`, connected or not.
    pub(crate) fn ce_upgrade(
        &mut self,
        this: Val<'gc>,
        root: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.ce_registry_this(this)?;
        let Some(root_cell) = root.cell else {
            return Err(self.type_error("parameter 1 is not of type 'Node'"));
        };
        if self.kind(root_cell)? != KIND_DOM_NODE {
            return Err(self.type_error("parameter 1 is not of type 'Node'"));
        }
        let handle = self.dom_handle(root)?;
        let store = self.ce_store()?;
        if !self.ce_has_definitions(&store)? {
            return Ok(Val::undef());
        }
        let mut candidates = match self.dom_host_call(|host| host.node_type(handle))? {
            NODE_TYPE_ELEMENT | NODE_TYPE_DOCUMENT | 11 => {
                self.dom_host_call(|host| host.shadow_including_elements(handle))?
            }
            _ => Vec::new(),
        };
        if self.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_ELEMENT {
            candidates.insert(0, handle);
        }
        for candidate in candidates {
            self.ce_try_upgrade(candidate)?;
        }
        Ok(Val::undef())
    }

    /// A `DOMException` value without throwing it, for promise rejection.
    fn dom_throwable(&mut self, name: &str, message: &str) -> Result<Val<'gc>, Fail<'gc>> {
        match self.dom_exception(name, message) {
            Fail::Throw(value) => Ok(value),
            Fail::Host(message) => Err(Fail::Host(message)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_valid_custom_element_name;

    #[test]
    fn custom_element_names_follow_the_pcen_production() {
        for name in [
            "x-a",
            "my-element",
            "a-",
            "x-1",
            "x-a.b_c",
            "math-\u{3B1}",
            "emotion-\u{1F60D}",
        ] {
            assert!(is_valid_custom_element_name(name), "{name} should be valid");
        }
        for name in [
            "",
            "a",
            "-a",
            "1-a",
            "x-aB",
            "X-a",
            "annotation-xml",
            "color-profile",
            "font-face",
            "font-face-src",
            "missing-glyph",
            "x- a",
            "x-a>",
            "x-a\u{A0}",
        ] {
            assert!(
                !is_valid_custom_element_name(name),
                "{name} should be invalid"
            );
        }
    }
}
