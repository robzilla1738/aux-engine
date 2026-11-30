//! Failures from IR construction, optimization, lowering, and publication.

use std::fmt;

/// Recoverable codegen failure.
///
/// Library paths return this instead of panicking on malformed IR or a host that
/// cannot publish a JIT page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodegenError {
    /// More than the eight AAPCS64 argument registers were requested.
    TooManyArguments {
        /// Requested argument count.
        count: u8,
        /// Maximum supported argument count.
        max: u8,
    },
    /// Argument index is outside the function's argument list.
    UnknownArgument {
        /// Requested index.
        index: u8,
        /// Declared argument count.
        count: u8,
    },
    /// A [`crate::Value`] does not belong to this function.
    BadValue {
        /// Raw value index that was rejected.
        raw: u32,
    },
    /// `compile` was called before [`crate::Function::set_return`].
    MissingReturn,
    /// The function or e-graph exceeded the core value budget.
    TooManyValues,
    /// An operator was given the wrong number of operands.
    BadArity {
        /// Operator name.
        op: &'static str,
    },
    /// Equality saturation could not finish because the e-class graph cycled.
    EgraphLimit,
    /// Extraction hit a class whose only nodes refer to themselves.
    CyclicValue,
    /// A bounds check reached lowering without the Spectre masking transform.
    UnloweredCheck,
    /// No ISLE rule matched a scheduled operator.
    NoLoweringRule {
        /// Operator name.
        op: &'static str,
    },
    /// A multi-lane immediate needed blinding and the key was zero.
    BlindingKeyRequired,
    /// Graph coloring could not assign the fixed register set.
    RegisterAllocation,
    /// Spill slots did not fit in one `sub sp` immediate.
    FrameTooLarge,
    /// The encoder was asked to emit an immediate it cannot represent.
    Encode,
    /// Machine code was empty or not a multiple of four bytes.
    TruncatedCode,
    /// The byte emulator found an encoding this core does not produce.
    UnknownInstruction {
        /// Rejected 32-bit instruction word.
        word: u32,
    },
    /// Emulated execution left the mapped stack or fell off the code.
    EmulateFault {
        /// Instruction index at the fault.
        pc: usize,
    },
    /// Caller passed a different number of arguments than the function declares.
    ArgumentCount {
        /// Declared argument count.
        expected: u8,
        /// Provided argument count.
        actual: usize,
    },
    /// This host cannot map an executable JIT page.
    JitUnavailable,
    /// An OS call used to publish JIT code failed.
    Jit {
        /// System call name.
        op: &'static str,
        /// `errno` from the failed call, or `0` when the OS did not report one.
        errno: i32,
    },
    /// The blinding key could not be read from the OS random source.
    RandomSource,
    /// A compiler invariant failed. This is not a user-IR error.
    Internal(&'static str),
}

impl fmt::Display for CodegenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyArguments { count, max } => {
                write!(formatter, "function has {count} arguments; max is {max}")
            }
            Self::UnknownArgument { index, count } => {
                write!(formatter, "argument {index} is outside 0..{count}")
            }
            Self::BadValue { raw } => write!(formatter, "value {raw:#x} is not in this function"),
            Self::MissingReturn => formatter.write_str("function has no return value"),
            Self::TooManyValues => formatter.write_str("value budget exceeded"),
            Self::BadArity { op } => {
                write!(formatter, "{op} was given the wrong number of operands")
            }
            Self::EgraphLimit => formatter.write_str("e-graph rebuild did not converge"),
            Self::CyclicValue => formatter.write_str("e-class extraction hit a cycle"),
            Self::UnloweredCheck => {
                formatter.write_str("bounds check reached lowering without Spectre masking")
            }
            Self::NoLoweringRule { op } => write!(formatter, "no ISLE rule lowers {op}"),
            Self::BlindingKeyRequired => {
                formatter.write_str("wide immediate requires a non-zero blinding key")
            }
            Self::RegisterAllocation => formatter.write_str("register allocation failed"),
            Self::FrameTooLarge => formatter.write_str("spill frame does not fit an add immediate"),
            Self::Encode => formatter.write_str("instruction immediate is not encodable"),
            Self::TruncatedCode => formatter.write_str("machine code is empty or misaligned"),
            Self::UnknownInstruction { word } => {
                write!(formatter, "unknown instruction word {word:#010x}")
            }
            Self::EmulateFault { pc } => write!(formatter, "emulator fault at instruction {pc}"),
            Self::ArgumentCount { expected, actual } => {
                write!(formatter, "expected {expected} arguments, got {actual}")
            }
            Self::JitUnavailable => {
                formatter.write_str("JIT page publication is unavailable on this host")
            }
            Self::Jit { op, errno } => write!(formatter, "{op} failed with errno {errno}"),
            Self::RandomSource => formatter.write_str("could not read a blinding key"),
            Self::Internal(detail) => write!(formatter, "internal codegen error: {detail}"),
        }
    }
}

impl std::error::Error for CodegenError {}
