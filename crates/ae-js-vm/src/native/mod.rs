//! Core builtins (ECMA-262 §19–§22, §23.2 typed arrays, §24.1 `Map`, §24.2 `Set`, §24.3 `WeakMap`, §24.4 `WeakSet`, §25.1 `ArrayBuffer`, §25.3 `DataView`, §25.4 `JSON`, §27.2 `Promise`, Annex B.2.1–B.2.2).
//!
//! Native ids are stable: they are stored on function cells and restored with the heap.
//! `0` is a bytecode function. Class `[[Call]]` for a base constructor is the one gap
//! represented on the function object.

use crate::bigint::BigInt;
use crate::cell::{
    ITER_MAP_ENTRY, ITER_MAP_KEY, ITER_MAP_VALUE, ITER_SET_ENTRY, ITER_SET_VALUE, JsCell,
    KIND_ARRAY, KIND_BOOL, KIND_DATE, KIND_DOM_IMPLEMENTATION, KIND_DOM_NODE, KIND_ENV, KIND_ERROR,
    KIND_FUNCTION, KIND_NUMBER, KIND_ORDINARY, KIND_STRING, KIND_WEB_STORAGE, Key, Prop,
};
use crate::date;
use crate::exec::NativeRoot;
use crate::exec::dom_nodes_interfaces::HTML_INTERFACES;
use crate::exec::web_url::UrlPart;
use crate::exec::{
    CallMode, CombinatorKind, ConsoleLevel, DomConstructor, Fail, Hint, Interp, PKey, Val, host,
};
use crate::value;
use ae_gc::{Gc, GcBarrierToken, GcError, GcScope, Root};

mod array;
mod bigint;
mod boolean;
mod bootstrap;
mod buffers;
mod collections;
mod date_builtin;
mod define;
mod dispatch;
mod dom_ids;
mod dom_install;
mod dom_install_events;
mod dom_install_nodes;
mod error;
mod function;
mod global;
mod ids;
mod iterators;
mod json;
mod math;
mod number;
mod object;
mod promise;
mod reflect;
mod regexp;
mod shadow_realm;
mod string;
mod symbol;
mod temporal;
mod web_apis;

use self::array::*;
pub(crate) use self::bigint::*;
use self::boolean::*;
pub(crate) use self::bootstrap::*;
use self::buffers::*;
pub(crate) use self::collections::*;
use self::date_builtin::*;
pub(crate) use self::define::*;
pub(crate) use self::dispatch::*;
pub(crate) use self::dom_ids::*;
pub(crate) use self::dom_install::*;
use self::error::*;
use self::function::*;
use self::global::*;
pub(crate) use self::ids::*;
pub(crate) use self::iterators::*;
pub(crate) use self::json::*;
pub(crate) use self::math::*;
use self::number::*;
use self::object::*;
pub(crate) use self::promise::*;
use self::reflect::*;
use self::regexp::*;
use self::shadow_realm::*;
use self::string::*;
pub(crate) use self::symbol::*;
use self::temporal::*;
pub(crate) use self::web_apis::*;

pub(crate) struct Method {
    pub(crate) name: &'static str,
    pub(crate) id: u32,
    pub(crate) length: u32,
}

pub(crate) struct Boot {
    pub global: Root<JsCell>,
    pub lexical: Root<JsCell>,
    pub object_proto: Root<JsCell>,
    pub function_proto: Root<JsCell>,
    pub async_function_proto: Root<JsCell>,
    pub generator_proto: Root<JsCell>,
    pub iterator_helper_proto: Root<JsCell>,
    pub generator_function_proto: Root<JsCell>,
    pub generator_function_ctor: Root<JsCell>,
    pub iterator_proto: Root<JsCell>,
    pub async_generator_proto: Root<JsCell>,
    pub async_generator_function_proto: Root<JsCell>,
    pub async_generator_function_ctor: Root<JsCell>,
    pub async_function_ctor: Root<JsCell>,
    pub array_proto: Root<JsCell>,
    pub string_proto: Root<JsCell>,
    pub number_proto: Root<JsCell>,
    pub boolean_proto: Root<JsCell>,
    pub symbol_proto: Root<JsCell>,
    pub bigint_proto: Root<JsCell>,
    pub error_proto: Root<JsCell>,
    pub type_error_proto: Root<JsCell>,
    pub reference_error_proto: Root<JsCell>,
    pub syntax_error_proto: Root<JsCell>,
    pub range_error_proto: Root<JsCell>,
    pub eval_error_proto: Root<JsCell>,
    pub uri_error_proto: Root<JsCell>,
    pub regexp_proto: Root<JsCell>,
    pub iter_proto: Root<JsCell>,
    pub map_proto: Root<JsCell>,
    pub set_proto: Root<JsCell>,
    pub weak_map_proto: Root<JsCell>,
    pub weak_ref_proto: Root<JsCell>,
    pub disposable_proto: Root<JsCell>,
    pub async_disposable_proto: Root<JsCell>,
    pub final_reg_proto: Root<JsCell>,
    pub weak_set_proto: Root<JsCell>,
    pub array_buffer_proto: Root<JsCell>,
    pub shared_array_buffer_proto: Root<JsCell>,
    pub data_view_proto: Root<JsCell>,
    pub promise_proto: Root<JsCell>,
    pub date_proto: Root<JsCell>,
    pub promise_ctor: Root<JsCell>,
    pub error_ctor: Root<JsCell>,
    pub object_ctor: Root<JsCell>,
    pub aggregate_error_proto: Root<JsCell>,
    pub suppressed_error_proto: Root<JsCell>,
    pub typed_array_proto: Root<JsCell>,
    pub typed_protos: [Root<JsCell>; 12],
    pub symbol_keys: Root<JsCell>,
    pub url_proto: Root<JsCell>,
    pub url_search_params_proto: Root<JsCell>,
    pub url_base: Root<JsCell>,
    /// The realm's `performance` object (WHATWG HTML §8.6).
    pub performance: Root<JsCell>,
    /// The realm's `[SameObject]` `performance.timing` object.
    pub performance_timing: Root<JsCell>,
    /// One-element array retaining the most recent `queueMicrotask` exception.
    pub performance_last_error: Root<JsCell>,
    pub console_counters: Root<JsCell>,
    pub console_timers: Root<JsCell>,
    /// The timer queue root (WHATWG HTML §8.6).
    pub timers: Root<JsCell>,
    /// The `Window`'s animation-frame callback registry.
    pub animation_frames: Root<JsCell>,
}

/// The realm's intrinsic slot order: the canonical list `$262.createRealm`'s
/// eval entry reads to swap a child realm's intrinsics, followed by the typed
/// array prototypes. Expansion must stay in lockstep with
/// `Interp::realm_eval`'s field mapping.
fn intrinsic_slot_handles<'gc>(
    scope: &mut GcScope<'gc>,
    boot: &Boot,
) -> Result<Vec<Gc<'gc, JsCell>>, GcError> {
    let roots = [
        &boot.global,
        &boot.lexical,
        &boot.object_proto,
        &boot.function_proto,
        &boot.async_function_proto,
        &boot.generator_proto,
        &boot.iterator_helper_proto,
        &boot.generator_function_proto,
        &boot.generator_function_ctor,
        &boot.iterator_proto,
        &boot.async_generator_proto,
        &boot.async_generator_function_proto,
        &boot.async_generator_function_ctor,
        &boot.async_function_ctor,
        &boot.array_proto,
        &boot.string_proto,
        &boot.number_proto,
        &boot.boolean_proto,
        &boot.symbol_proto,
        &boot.bigint_proto,
        &boot.error_proto,
        &boot.type_error_proto,
        &boot.reference_error_proto,
        &boot.syntax_error_proto,
        &boot.range_error_proto,
        &boot.eval_error_proto,
        &boot.uri_error_proto,
        &boot.regexp_proto,
        &boot.iter_proto,
        &boot.map_proto,
        &boot.set_proto,
        &boot.weak_map_proto,
        &boot.weak_set_proto,
        &boot.array_buffer_proto,
        &boot.data_view_proto,
        &boot.promise_proto,
        &boot.date_proto,
        &boot.promise_ctor,
        &boot.aggregate_error_proto,
        &boot.typed_array_proto,
    ];
    let mut handles = Vec::with_capacity(REALM_INTRINSIC_SLOTS as usize);
    for root in roots {
        handles.push(scope.handle_from_root::<JsCell>(root)?);
    }
    for typed in &boot.typed_protos {
        handles.push(scope.handle_from_root::<JsCell>(typed)?);
    }
    Ok(handles)
}

/// Number of required arguments for a Web IDL operation.
///
/// Spec: WHATWG Web IDL §3.7.4: the value of an operation's `length` property
/// is the length of the shortest argument list in its effective overload set
/// (its count of required arguments). Calling an operation with fewer than
/// that many arguments throws a `TypeError` before any argument conversion
/// starts (Web IDL §3.7.4 "invoke").
///
/// The DOM, Range, Selection, Storage and URL entry points whose native
/// handlers previously let missing arguments arrive as `undefined` are listed
/// here so the check happens once, before receiver branding or conversions.
fn webidl_required_args(id: u32) -> Option<usize> {
    match id {
        // WHATWG DOM §4.4 Node, §4.5 Document, §4.6 Element, §4.2.5 ParentNode,
        // §4.2.6 ChildNode, §4.10 CharacterData, §4.11 Text.
        N_DOM_APPEND_CHILD
        | N_DOM_REMOVE_CHILD
        | N_DOM_CONTAINS
        | N_DOM_COMPARE_DOCUMENT_POSITION
        | N_DOM_IS_SAME_NODE
        | N_DOM_IS_EQUAL_NODE
        | N_DOM_LOOKUP_NAMESPACE_URI
        | N_DOM_LOOKUP_PREFIX
        | N_DOM_IS_DEFAULT_NAMESPACE
        | N_DOM_ADOPT_NODE
        | N_DOM_IMPORT_NODE
        | N_DOM_GET_ATTRIBUTE
        | N_DOM_HAS_ATTRIBUTE
        | N_DOM_REMOVE_ATTRIBUTE
        | N_DOM_GET_ATTRIBUTE_NODE
        | N_DOM_SET_ATTRIBUTE_NODE
        | N_DOM_SET_ATTRIBUTE_NODE_NS
        | N_DOM_REMOVE_ATTRIBUTE_NODE
        | N_DOM_TOGGLE_ATTRIBUTE
        | N_DOM_GET_BY_ID
        | N_DOM_GET_BY_ID_IN
        | N_DOM_QUERY_SELECTOR
        | N_DOM_QUERY_SELECTOR_ALL
        | N_DOM_MATCHES
        | N_DOM_CLOSEST
        | N_DOM_GET_BY_TAG_NAME
        | N_DOM_GET_BY_CLASS_NAME
        | N_DOM_GET_BY_NAME
        | N_DOM_CREATE_ELEMENT
        | N_DOM_CREATE_TEXT
        | N_DOM_CREATE_COMMENT
        | N_DOM_CREATE_CDATA_SECTION
        | N_DOM_CREATE_ATTRIBUTE
        | N_DOM_CREATE_TREE_WALKER
        | N_DOM_CREATE_NODE_ITERATOR
        | N_DOM_SPLIT_TEXT
        | N_DOM_APPEND_DATA
        // WHATWG DOM §5.6 Range and Selection API §5.2.
        | N_DOM_RANGE_SET_START_BEFORE
        | N_DOM_RANGE_SET_START_AFTER
        | N_DOM_RANGE_SET_END_BEFORE
        | N_DOM_RANGE_SET_END_AFTER
        | N_DOM_RANGE_SELECT_NODE
        | N_DOM_RANGE_SELECT_NODE_CONTENTS
        | N_DOM_RANGE_CREATE_CONTEXTUAL_FRAGMENT
        | N_DOM_RANGE_INSERT_NODE
        | N_DOM_RANGE_SURROUND_CONTENTS
        | N_DOM_RANGE_INTERSECTS_NODE
        | N_DOM_SELECTION_GET_RANGE_AT
        | N_DOM_SELECTION_ADD_RANGE
        | N_DOM_SELECTION_REMOVE_RANGE
        | N_DOM_SELECTION_COLLAPSE
        | N_DOM_SELECTION_SELECT_ALL_CHILDREN
        // WHATWG URL §6.1–§6.2 and WHATWG HTML §12.2 Storage.
        | N_URL_CAN_PARSE
        | N_URL_PARSE
        | N_URL_PARAMS_DELETE
        | N_URL_PARAMS_GET
        | N_URL_PARAMS_GET_ALL
        | N_URL_PARAMS_HAS
        | N_STORAGE_KEY
        | N_STORAGE_GET
        | N_STORAGE_REMOVE
        | crate::exec::xpath::N_DOM_XPATH_CREATE_EXPRESSION
        | crate::exec::xpath::N_DOM_XPATH_CREATE_NS_RESOLVER
        | crate::exec::xpath::N_DOM_XPATH_EXPRESSION_EVALUATE
        | crate::exec::xpath::N_DOM_XPATH_RESULT_SNAPSHOT_ITEM
        | crate::exec::xslt::N_DOM_XSLT_PROCESSOR_IMPORT_STYLESHEET
        | crate::exec::xslt::N_DOM_XSLT_PROCESSOR_TRANSFORM_TO_DOCUMENT
        | crate::exec::validation::N_DOM_CONTROL_SET_CUSTOM_VALIDITY
        | crate::exec::origin::N_ORIGIN_FROM
        | crate::exec::origin::N_ORIGIN_IS_SAME_ORIGIN
        | crate::exec::origin::N_ORIGIN_IS_SAME_SITE
        | crate::exec::events::N_TOGGLE_EVENT_CTOR
        | crate::exec::events::N_SUBMIT_EVENT_CTOR
        | crate::exec::events::N_COMMAND_EVENT_CTOR
        | crate::exec::events::N_PAGE_TRANSITION_EVENT_CTOR
        | crate::exec::events::N_PAGE_REVEAL_EVENT_CTOR
        | crate::exec::events::N_PAGE_SWAP_EVENT_CTOR
        | crate::exec::events::N_TRACK_EVENT_CTOR
        | crate::exec::events::N_STORAGE_EVENT_CTOR
        | crate::exec::events::N_STORAGE_EVENT_INIT
        | crate::exec::events::N_MESSAGE_EVENT_INIT
        | crate::exec::canvas2d::N_CANVAS_DRAW_FOCUS_IF_NEEDED
        | crate::exec::canvas2d::N_CANVAS_TO_BLOB
        | crate::exec::canvas2d::N_OFFSCREEN_GET_CONTEXT
        | crate::exec::canvas2d::N_IBR_TRANSFER_FROM_IMAGE_BITMAP
        | crate::exec::forms_extra::N_FORMS_SET_RANGE_TEXT
        | crate::exec::media_extra::N_MEDIA_TIME_RANGES_START
        | crate::exec::media_extra::N_MEDIA_TIME_RANGES_END
        | crate::exec::media_extra::N_MEDIA_ELEMENT_CAN_PLAY_TYPE
        | crate::exec::media_extra::N_MEDIA_ELEMENT_FAST_SEEK
        | crate::exec::media_extra::N_MEDIA_ELEMENT_ADD_TEXT_TRACK
        | crate::exec::media_extra::N_MEDIA_TRACK_LIST_GET_BY_ID
        | crate::exec::media_extra::N_MEDIA_TEXT_TRACK_ADD_CUE
        | crate::exec::media_extra::N_MEDIA_TEXT_TRACK_REMOVE_CUE
        | crate::exec::media_extra::N_MEDIA_CUE_LIST_GET_BY_ID => Some(1),
        crate::exec::media_extra::N_MEDIA_VTT_CUE_CTOR => Some(3),
        crate::exec::collections_extra::N_COLL_OPTIONS_ADD
        | crate::exec::collections_extra::N_COLL_OPTIONS_REMOVE
        | crate::exec::collections_extra::N_COLL_ALL_NAMED_ITEM
        | crate::exec::collections_extra::N_COLL_STRING_ITEM
        | crate::exec::collections_extra::N_COLL_STRING_CONTAINS
        | crate::exec::navigator_extra::N_PLUGIN_ARRAY_ITEM
        | crate::exec::navigator_extra::N_PLUGIN_ARRAY_NAMED_ITEM
        | crate::exec::navigator_extra::N_PLUGIN_ITEM
        | crate::exec::navigator_extra::N_PLUGIN_NAMED_ITEM
        | crate::exec::navigator_extra::N_MIME_TYPE_ARRAY_ITEM
        | crate::exec::navigator_extra::N_MIME_TYPE_ARRAY_NAMED_ITEM => Some(1),
        crate::exec::navigator_extra::N_NAV_REGISTER_PROTOCOL
        | crate::exec::navigator_extra::N_NAV_UNREGISTER_PROTOCOL => Some(2),
        crate::exec::document_extra::N_DOC_EXEC_COMMAND
        | crate::exec::document_extra::N_DOC_QUERY_COMMAND_ENABLED
        | crate::exec::document_extra::N_DOC_QUERY_COMMAND_INDETERM
        | crate::exec::document_extra::N_DOC_QUERY_COMMAND_STATE
        | crate::exec::document_extra::N_DOC_QUERY_COMMAND_SUPPORTED
        | crate::exec::document_extra::N_DOC_QUERY_COMMAND_VALUE
        | crate::exec::element_extra::N_EL_SET_HTML
        | crate::exec::element_extra::N_EL_APPEND_HTML
        | crate::exec::element_extra::N_EL_PREPEND_HTML
        | crate::exec::element_extra::N_EL_BEFORE_HTML
        | crate::exec::element_extra::N_EL_AFTER_HTML
        | crate::exec::element_extra::N_EL_REPLACE_WITH_HTML
        | crate::exec::element_extra::N_EL_APPEND_HTML_UNSAFE
        | crate::exec::element_extra::N_EL_PREPEND_HTML_UNSAFE
        | crate::exec::element_extra::N_EL_BEFORE_HTML_UNSAFE
        | crate::exec::element_extra::N_EL_AFTER_HTML_UNSAFE
        | crate::exec::element_extra::N_EL_REPLACE_WITH_HTML_UNSAFE => Some(1),
        crate::exec::misc_extra::N_MISC_SCRIPT_SUPPORTS => Some(1),
        crate::exec::data_transfer::N_DT_LIST_ADD
        | crate::exec::data_transfer::N_DT_LIST_REMOVE
        | crate::exec::data_transfer::N_DT_GET_DATA
        | crate::exec::data_transfer::N_DT_ITEM_GET_AS_STRING => Some(1),
        crate::exec::data_transfer::N_DT_SET_DATA => Some(2),
        crate::exec::data_transfer::N_DT_SET_DRAG_IMAGE => Some(3),
        crate::exec::events::N_FORMDATA_EVENT_CTOR
        | crate::exec::canvas2d::N_OFFSCREEN_CANVAS_CTOR
        | crate::exec::canvas2d::N_CANVAS_CREATE_PATTERN
        | crate::exec::canvas2d::N_CANVAS_GRADIENT_ADD_COLOR_STOP
        | crate::exec::canvas2d::N_CANVAS_IS_POINT_IN_PATH
        | crate::exec::canvas2d::N_CANVAS_IS_POINT_IN_STROKE
        | crate::exec::forms_extra::N_FORMS_SET_SELECTION_RANGE => Some(2),
        // Two required arguments.
        N_DOM_INSERT_BEFORE
        | N_DOM_MOVE_BEFORE
        | N_DOM_REPLACE_CHILD
        | N_DOM_CREATE_ELEMENT_NS
        | N_DOM_CREATE_ATTRIBUTE_NS
        | N_DOM_CREATE_PROCESSING_INSTRUCTION
        | N_DOM_PI_CTOR
        | N_DOM_SET_ATTRIBUTE
        | N_DOM_GET_ATTRIBUTE_NS
        | N_DOM_REMOVE_ATTRIBUTE_NS
        | N_DOM_HAS_ATTRIBUTE_NS
        | N_DOM_GET_ATTRIBUTE_NODE_NS
        | N_DOM_INSERT_ADJACENT_ELEMENT
        | N_DOM_INSERT_ADJACENT_TEXT
        | N_DOM_INSERT_ADJACENT_HTML
        | N_DOM_GET_BY_TAG_NAME_NS
        | N_DOM_INSERT_DATA
        | N_DOM_DELETE_DATA
        | N_DOM_SUBSTRING_DATA
        | N_DOM_OBSERVE
        | N_DOM_SELECTION_EXTEND
        | N_DOM_RANGE_SET_START
        | N_DOM_RANGE_SET_END
        | N_DOM_RANGE_COMPARE_POINT
        | N_DOM_RANGE_COMPARE_BOUNDARY_POINTS
        | N_DOM_RANGE_IS_POINT_IN_RANGE
        | N_DOM_IMPL_CREATE_DOCUMENT
        | N_URL_PARAMS_APPEND
        | N_URL_PARAMS_SET
        | N_STORAGE_SET
        | crate::exec::xpath::N_DOM_XPATH_EVALUATE
        | crate::exec::xslt::N_DOM_XSLT_PROCESSOR_TRANSFORM_TO_FRAGMENT
        | crate::exec::xslt::N_DOM_XSLT_PROCESSOR_GET_PARAMETER
        | crate::exec::xslt::N_DOM_XSLT_PROCESSOR_REMOVE_PARAMETER => Some(2),
        // Four required arguments.
        crate::exec::canvas2d::N_CANVAS_CREATE_LINEAR_GRADIENT => Some(4),
        // Six required arguments.
        crate::exec::canvas2d::N_CANVAS_CREATE_RADIAL_GRADIENT => Some(6),
        // Three required arguments.
        N_DOM_SET_ATTRIBUTE_NS
        | N_DOM_REPLACE_DATA
        | N_DOM_CREATE_DOCUMENT_TYPE
        | N_DOM_IMPL_CREATE_DOCTYPE
        | crate::exec::xslt::N_DOM_XSLT_PROCESSOR_SET_PARAMETER
        | crate::exec::canvas2d::N_CANVAS_CREATE_CONIC_GRADIENT => Some(3),
        _ => None,
    }
}
use self::dom_install_events::*;
use self::dom_install_nodes::*;
