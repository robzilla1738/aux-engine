#![forbid(unsafe_code)]

//! Deterministic build-time and library spec table generator for Aux Engine (`ae-specgen`).
//!
//! Ingests pinned WHATWG HTML, W3C `webref` CSS, `WebIDL` (`DOMJIT`), and HTML-AAM/Core-AAM
//! snapshots using pure-Rust RFC 8259 JSON, `WebIDL`, and SHA-256 primitives, emitting
//! reproducible Rust lookup tables with embedded provenance digests.
//!
//! Spec: Aux Engine SPEC §7 (Parsing, Serialization, and Spec-Driven Codegen).

pub mod bindings_emit;
pub mod emit;
pub mod json;
pub mod sha256;
pub mod webidl;
pub mod webref;
pub mod webref_css;

pub use emit::{
    EMBEDDED_AAM_SPEC, EMBEDDED_CSS_SPEC, EMBEDDED_HTML_SPEC, EMBEDDED_WEBIDL_SPEC, GeneratedFile,
    SpecGenError, emit_aam_tables, emit_css_tables, emit_html_tables, emit_manifest_json,
    emit_webidl_bindings, generate_all_from_dir, generate_embedded_all,
};
pub use json::{
    JsonError, JsonValue, escape_json_string, parse_json, to_json_string, to_json_string_pretty,
};
pub use sha256::{Sha256, sha256, sha256_hex};
pub use webidl::{
    DomJitDescriptor, ExtendedAttribute, IdlArgument, IdlCallback, IdlDictionary,
    IdlDictionaryMember, IdlDocument, IdlEnum, IdlIncludes, IdlInterface, IdlInterfaceMember,
    IdlInterfaceMixin, IdlTypedef, WebIdlError, domjit_descriptor, exposed_targets,
    has_ce_reactions, has_legacy_unforgeable, has_same_object, merge_idl_documents, parse_webidl,
};
pub use webref_css::emit_webref_property_registry;
