//! Decode, validation, link, and trap errors.
//!
//! Untrusted bytes and host results return these values. They do not panic.

use std::borrow::Cow;
use std::fmt;

use ae_gc::GcError;

/// Failure while decoding, validating, instantiating, or running a module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The byte stream does not follow the binary grammar.
    Malformed {
        /// Absolute offset of the failing byte, when known.
        offset: usize,
        /// What the grammar rejected.
        detail: Cow<'static, str>,
    },
    /// The module is well-formed but fails validation.
    Invalid {
        /// Validation rule that failed.
        detail: &'static str,
    },
    /// Validation failed because an index-space entry is missing or invalid.
    InvalidIndexed {
        /// Validation rule that failed.
        detail: &'static str,
        /// Index named by the failing validation rule.
        index: u32,
    },
    /// Validation failed with a diagnostic naming module positions, such as
    /// the subtype indices of a supertype mismatch.
    InvalidOwned {
        /// Validation diagnostic with positions already rendered.
        detail: String,
    },
    /// A recognized feature this slice does not execute.
    Unsupported {
        /// Feature name.
        detail: &'static str,
    },
    /// An instantiation import does not match the module.
    Link {
        /// Link rule that failed.
        detail: &'static str,
    },
    /// An implementation resource limit was hit.
    Resource {
        /// Which limit.
        detail: &'static str,
    },
    /// A validated module trapped at run time.
    Trap(Trap),
    /// `ae-gc` refused an allocation or a root.
    Gc(String),
    /// A validator and interpreter disagreement. Not a guest trap.
    Broken {
        /// Invariant that failed.
        detail: &'static str,
    },
}

/// Spec trap from a validated instruction or a host call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trap {
    /// `unreachable`.
    Unreachable,
    /// An atomic wait or notify accessed a memory that is not shared.
    UnsharedMemory,
    /// An atomic access whose effective address is not naturally aligned.
    UnalignedAtomic,
    /// Integer division or remainder by zero.
    IntegerDivideByZero,
    /// Signed division overflow (`MIN / -1`).
    IntegerOverflow,
    /// A truncated float is NaN, infinite, or outside the integer range.
    InvalidConversionToInteger,
    /// A load, store, fill, copy, init, or active data segment fell outside linear memory.
    OutOfBoundsMemory,
    /// An index fell outside the funcref table or an element segment.
    OutOfBoundsTable,
    /// An indirect call index lay outside the table.
    UndefinedElement,
    /// An empty table slot.
    UninitializedElement,
    /// A null funcref popped by `call_ref` or `return_call_ref`.
    NullFunctionReference,
    /// The callee's type does not match the `call_indirect` or `call_ref` type.
    IndirectCallTypeMismatch,
    /// A host import trapped or returned the wrong shape.
    HostSignature,
    /// `ref.as_non_null` popped a null funcref.
    NullReference,
    /// `i31.get_s`/`i31.get_u` popped a null `i31` reference.
    NullI31Reference,
    /// `struct.get`/`struct.set` popped a null struct reference.
    NullStructReference,
    /// An array instruction popped a null array reference.
    NullArrayReference,
    /// `array.get`/`array.set` indexed outside the array length.
    OutOfBoundsArray,
    /// `ref.cast` found a runtime type outside the target type.
    CastFailure,
    /// `throw` left the function with no catching handler.
    UncaughtException,
    /// Resuming a continuation whose frames were already consumed.
    ContinuationConsumed,
    /// A suspension escaped every enclosing resume boundary.
    UnhandledSuspension,
    /// A continuation reference operand was null.
    NullContinuation,
}

impl Error {
    pub(crate) const fn malformed(offset: usize, detail: &'static str) -> Self {
        Self::Malformed {
            offset,
            detail: Cow::Borrowed(detail),
        }
    }

    /// Malformed with a byte-dependent diagnostic, such as `illegal opcode ff`.
    pub(crate) fn malformed_owned(offset: usize, detail: String) -> Self {
        Self::Malformed {
            offset,
            detail: Cow::Owned(detail),
        }
    }

    pub(crate) const fn invalid(detail: &'static str) -> Self {
        Self::Invalid { detail }
    }

    pub(crate) const fn invalid_indexed(detail: &'static str, index: u32) -> Self {
        Self::InvalidIndexed { detail, index }
    }

    pub(crate) fn invalid_owned(detail: String) -> Self {
        Self::InvalidOwned { detail }
    }

    pub(crate) const fn unsupported(detail: &'static str) -> Self {
        Self::Unsupported { detail }
    }

    pub(crate) const fn link(detail: &'static str) -> Self {
        Self::Link { detail }
    }

    pub(crate) const fn resource(detail: &'static str) -> Self {
        Self::Resource { detail }
    }

    pub(crate) const fn broken(detail: &'static str) -> Self {
        Self::Broken { detail }
    }

    pub(crate) fn gc(err: GcError) -> Self {
        Self::Gc(err.to_string())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { offset, detail } => {
                write!(f, "malformed wasm at {offset}: {detail}")
            }
            Self::Invalid { detail } => write!(f, "invalid wasm: {detail}"),
            Self::InvalidIndexed { detail, index } => {
                write!(f, "invalid wasm: {detail} {index}")
            }
            Self::InvalidOwned { detail } => write!(f, "invalid wasm: {detail}"),
            Self::Unsupported { detail } => write!(f, "unsupported wasm feature: {detail}"),
            Self::Link { detail } => write!(f, "wasm link error: {detail}"),
            Self::Resource { detail } => write!(f, "wasm resource limit: {detail}"),
            Self::Trap(trap) => write!(f, "wasm trap: {trap}"),
            Self::Gc(detail) => write!(f, "wasm gc error: {detail}"),
            Self::Broken { detail } => write!(f, "wasm interpreter invariant: {detail}"),
        }
    }
}

impl fmt::Display for Trap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unreachable => "unreachable",
            Self::IntegerDivideByZero => "integer divide by zero",
            Self::IntegerOverflow => "integer overflow",
            Self::InvalidConversionToInteger => "invalid conversion to integer",
            Self::OutOfBoundsMemory => "out of bounds memory access",
            Self::OutOfBoundsTable => "out of bounds table access",
            Self::UndefinedElement => "undefined element",
            Self::UninitializedElement => "uninitialized element",
            Self::NullFunctionReference => "null function reference",
            Self::IndirectCallTypeMismatch => "indirect call type mismatch",
            Self::HostSignature => "host import signature",
            Self::NullReference => "null reference",
            Self::NullI31Reference => "null i31 reference",
            Self::NullStructReference => "null structure reference",
            Self::NullArrayReference => "null array reference",
            Self::OutOfBoundsArray => "out of bounds array access",
            Self::CastFailure => "cast failure",
            Self::UncaughtException => "uncaught exception",
            Self::ContinuationConsumed => "continuation already consumed",
            Self::UnhandledSuspension => "unhandled tag",
            Self::NullContinuation => "null continuation",
            Self::UnsharedMemory => "expected shared memory",
            Self::UnalignedAtomic => "unaligned atomic",
        })
    }
}

impl std::error::Error for Error {}
impl std::error::Error for Trap {}

impl From<Trap> for Error {
    fn from(trap: Trap) -> Self {
        Self::Trap(trap)
    }
}
