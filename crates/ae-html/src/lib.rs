#![forbid(unsafe_code)]

//! Spec-driven HTML5 parsing, serialization, speculative preload scanning, and
//! zero-side-effect fast fragment parsing for Aux Engine.
//!
//! Spec: WHATWG HTML §13.2–§13.4.

pub mod dom;
pub mod entities;
pub mod fast_path;
pub mod forms;
pub mod html5lib_serialize;
pub mod preload;
pub mod serializer;
pub mod tokenizer;
pub mod tree_builder;

pub use dom::{
    AttrNamespace, Attribute, DoctypeData, ElementData, HtmlDocument, Namespace, Node, NodeKind,
    QuirksMode, ShadowRootData, ShadowRootMode, SlotAssignmentMode,
};
pub use fast_path::{FastPathParseResult, HtmlFastPathParser};
pub use html5lib_serialize::{
    Html5libQuotes, Html5libSerializeOptions, Html5libToken, serialize_html5lib,
};
pub use preload::{Preload, PreloadKind, scan_preloads};
pub use serializer::{serialize_children, serialize_document, serialize_node_html};
pub use tokenizer::{
    DoctypeToken, RawAttribute, TagToken, Token, Tokenizer, TokenizerState, UnitAttribute,
    UnitDoctypeToken, UnitTagToken, UnitToken, UnitsText,
};
pub use tree_builder::{
    FragmentContext, FragmentNamespace, HostError, HtmlParseError, HtmlParseResult,
    HtmlParserFailure, HtmlParserOptions, InsertionMode, ScriptHost, ScriptHostError,
    parse_document, parse_document_with_options, parse_document_with_script_host, parse_fragment,
    parse_fragment_context, parse_fragment_context_with_options,
    parse_fragment_context_with_script_host, parse_fragment_with_options,
};
