#![forbid(unsafe_code)]

//! `WebIDL` binding descriptors for Aux Engine.
//!
//! Parses `WebIDL` with the `ae-specgen` parser and lowers it into typed interface,
//! member, and `DOMJIT` descriptors. The pinned core `DOM` snapshot shipped with
//! `ae-specgen` is the default corpus.
//!
//! Spec: WHATWG Web IDL §2–§3; Aux Engine SPEC §9 (`DOMJIT` intrinsic descriptors).

mod bind;
mod ty;

pub use bind::{
    Argument, BindError, Bindings, ConstValue, DictionaryBinding, DictionaryField, DomJit,
    EnumBinding, Exposure, InterfaceBinding, Member, MemberKind, OperationKind, SideEffectSet,
    bindings_from_idl, core_dom_bindings,
};
pub use ty::{IdlType, SoaField, TypeError};
