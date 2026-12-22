//! Codegen core: equality saturation, an ISLE lowering table, and arm64 emission.
//!
//! Integer opcodes are wrapping `u64` math. `fadd`, `fsub`, `fmul`, `fdiv`, and
//! `frem` publish IEEE-754 binary64 results as bit patterns in `x0`, or as a
//! signed integer after `fcvtzs` when the caller asks for that conversion.
//! Division by zero publishes `Infinity` or `NaN` and does not trap. `frem` is
//! ECMAScript remainder: the finite case is `fdiv`, a toward-zero round, `fmul`,
//! and `fsub`. That expansion is exact for some operand pairs only, so
//! [`compile`] proves every `frem` pair first and returns
//! [`CodegenError::InexactRemainder`] instead of a wrong result; the caller
//! deopts and interprets the leaf.
//!
//! Spec: SPEC.md §4 (strict W^X, constant blinding, speculative bounds-check masking)
//! and §14 (`ae-codegen`).
//!
//! [`compile`] does not interpret the IR. [`emulate`] decodes the emitted bytes in safe
//! Rust. [`execute`] maps those bytes with W^X on Apple Silicon. [`interpret`] is the
//! IR reference used to check both.

mod arm64;
mod blind;
mod egraph;
mod emu;
mod error;
mod ir;
mod lower;
mod peak;
mod program;
mod regalloc;
mod rewrite;
mod spectre;
mod wx;
mod x86_64;
mod x86_64_emu;

pub use arm64::{
    AInst, Arm64Assembler, Arm64Cond, Arm64Mem, FpReg, MemWidth, PairAddr, decode_a64,
    decode_a64_word, encode_a64, encode_a64_word,
};
pub use blind::random_blinding_key;
pub use emu::{EmuCallback, EmuEnv, EmuOutput, emulate_arm64};
pub use error::CodegenError;
pub use ir::{
    BlockId, CfgBlock, CfgCond, CfgEnv, CfgFunction, CfgInst, CfgMemWidth, CfgOp, CfgOutcome,
    CfgVal, Function, Opcode, SafepointSnapshot, Terminator, Value, ValueType, interpret,
    interpret_cfg, number_remainder,
};
pub use peak::{PeakStats, SmtProof, optimize_peak, verify_smt};
pub use regalloc::{CompiledCfg, DeoptPoint, PhysicalHome, RootLocation, StackMap, compile_cfg};
pub use wx::{
    CompactUnwindEntry, PublishedCode, PublishedLeaves, RuntimeFunction, SavedReg, UnwindData,
    UnwindInfo,
};
pub use x86_64::{
    Scale, X86_64Assembler, XAsmInst, XCond, XMem, XWidth, XmmReg, decode_x64, encode_x64,
};
pub use x86_64_emu::emulate_x86_64;

/// Position-independent label emitted by [`Arm64Assembler`] or [`X86_64Assembler`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Label(pub u32);

/// Finished machine-code buffer with resolved labels and encoded unwind data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssembledCode {
    target: TargetArch,
    bytes: Vec<u8>,
    label_offsets: Vec<usize>,
    unwind: UnwindData,
}

impl AssembledCode {
    pub(crate) fn new(
        target: TargetArch,
        bytes: Vec<u8>,
        label_offsets: Vec<usize>,
        unwind: UnwindData,
    ) -> Self {
        Self {
            target,
            bytes,
            label_offsets,
            unwind,
        }
    }

    /// Target ISA of [`Self::bytes`].
    #[must_use]
    pub const fn target(&self) -> TargetArch {
        self.target
    }

    /// Encoded machine instructions.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Byte offset where `label` was bound, if present in this buffer.
    #[must_use]
    pub fn label_offset(&self, label: Label) -> Option<usize> {
        self.label_offsets.get(label.0 as usize).copied()
    }

    /// Encoded DWARF `.eh_frame`, macOS compact unwind, and Windows `.pdata`/`.xdata`.
    #[must_use]
    pub const fn unwind(&self) -> &UnwindData {
        &self.unwind
    }
}

/// Native instruction set architecture targeted by [`compile_for`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TargetArch {
    /// `AArch64` with `AAPCS64` integer/bit-pattern register convention.
    Arm64,
    /// `x86-64` with System V AMD64 calling convention (`rdi, rsi, rdx, rcx, r8, r9` + stack).
    X86_64,
}

impl TargetArch {
    /// Host architecture when supported by this backend.
    #[cfg(target_arch = "aarch64")]
    pub const HOST: Option<Self> = Some(Self::Arm64);
    /// Host architecture when supported by this backend.
    #[cfg(target_arch = "x86_64")]
    pub const HOST: Option<Self> = Some(Self::X86_64);
    /// Host architecture when supported by this backend.
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub const HOST: Option<Self> = None;

    /// Default compilation target (`Self::HOST` when supported, else `Self::Arm64`).
    #[must_use]
    pub const fn default_target() -> Self {
        match Self::HOST {
            Some(arch) => arch,
            None => Self::Arm64,
        }
    }

    /// Whether strict W^X native execution of compiler-emitted [`CompiledCode`]
    /// leaves is supported on the running OS + CPU.
    ///
    /// Note: Windows `x86_64` is excluded for `CompiledCode` until the compiler
    /// lowers to the Win64 ABI (the current `x86_64` backend emits System V AMD64).
    /// [`PublishedCode`] still supports Windows `x86_64` for caller-supplied Win64 code.
    #[must_use]
    pub const fn host_can_publish_wx() -> bool {
        cfg!(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(target_os = "windows", target_arch = "aarch64")
        ))
    }
}

/// Knobs for [`compile`] and [`compile_for`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompileOptions {
    /// Mask mixed into immediates that occupy more than one move-wide lane.
    ///
    /// Zero is legal when every immediate fits in one `MOVZ`. A wider immediate
    /// then fails with [`CodegenError::BlindingKeyRequired`].
    pub blinding_key: u64,
}

/// Machine code for one straight-line integer or binary64 leaf.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledCode {
    target: TargetArch,
    bytes: Vec<u8>,
    arg_count: u8,
}

impl CompiledCode {
    /// Target ISA of [`Self::bytes`].
    #[must_use]
    pub const fn target(&self) -> TargetArch {
        self.target
    }

    /// Encoded machine instructions.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Number of integer/bit-pattern arguments the leaf reads.
    #[must_use]
    pub const fn arg_count(&self) -> u8 {
        self.arg_count
    }
}

/// Lowers `func` to machine code for the host ISA (`Arm64` on `aarch64`,
/// `X86_64` on `x86_64`, falling back to `Arm64` for byte emulation elsewhere).
///
/// # Errors
/// Returns [`CodegenError`] when the function is incomplete, a wide immediate
/// has a zero blinding key, a `frem` pair is not exactly representable by the
/// division expansion, or an instruction cannot be encoded.
pub fn compile(func: &Function, options: &CompileOptions) -> Result<CompiledCode, CodegenError> {
    compile_for(TargetArch::default_target(), func, options)
}

/// Lowers `func` to machine code for `target` (`Arm64` or `X86_64`).
///
/// Both targets share remainder verification, e-graph equality saturation,
/// Spectre bounds-check masking, extraction, and wide-constant blinding, then
/// run target-specific ISLE instruction selection, register allocation, and
/// binary encoding.
///
/// # Errors
/// Returns [`CodegenError`] on invalid IR, missing blinding keys, inexact
/// remainders, or encoding failures.
pub fn compile_for(
    target: TargetArch,
    func: &Function,
    options: &CompileOptions,
) -> Result<CompiledCode, CodegenError> {
    ir::verify_remainders(func)?;
    let (mut graph, ret) = egraph::build(func)?;
    rewrite::saturate(&mut graph)?;
    spectre::mask_bounds_checks(&mut graph)?;
    let scheduled = egraph::schedule(&graph, ret)?;
    let blinded = blind::blind(scheduled, options.blinding_key)?;
    let bytes = match target {
        TargetArch::Arm64 => {
            let lowered = lower::lower(&blinded)?;
            let machine = regalloc::allocate(&lowered)?;
            arm64::encode(&machine)?
        }
        TargetArch::X86_64 => x86_64::compile_scheduled(&blinded)?,
    };
    Ok(CompiledCode {
        target,
        bytes,
        arg_count: func.arg_count(),
    })
}

/// Executes `code` by decoding its bytes (`Arm64` or `X86_64`) in safe Rust.
///
/// # Errors
/// Returns [`CodegenError`] when the argument count does not match or a byte
/// does not decode to an instruction this core emits.
pub fn emulate(code: &CompiledCode, args: &[u64]) -> Result<u64, CodegenError> {
    check_args(code.arg_count, args.len())?;
    match code.target {
        TargetArch::Arm64 => emu::run(&code.bytes, args),
        TargetArch::X86_64 => x86_64_emu::run(&code.bytes, args),
    }
}

/// Publishes `code` with strict W^X and calls it on the host CPU.
///
/// Supported on macOS `arm64`, Linux `arm64`, and Linux `x86-64` when
/// `code.target()` matches the host ISA. Other hosts or foreign-ISA buffers
/// return [`CodegenError::JitUnavailable`].
///
/// # Errors
/// Returns [`CodegenError`] when the argument count does not match, the host
/// cannot publish a JIT page, or an OS call fails.
pub fn execute(code: &CompiledCode, args: &[u64]) -> Result<u64, CodegenError> {
    check_args(code.arg_count, args.len())?;
    wx::execute(code.target, &code.bytes, args)
}

fn check_args(expected: u8, actual: usize) -> Result<(), CodegenError> {
    if actual != usize::from(expected) {
        return Err(CodegenError::ArgumentCount { expected, actual });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        CompileOptions, CompiledCode, Function, Opcode, TargetArch, check_args, compile,
        compile_for, emulate, execute, interpret,
    };
    use crate::arm64::{PInst, decode_all};
    use crate::error::CodegenError;

    fn options(key: u64) -> CompileOptions {
        CompileOptions { blinding_key: key }
    }

    fn agree(func: &Function, args: &[u64], key: u64) -> Result<(), CodegenError> {
        let expected = interpret(func, args)?;
        let arm = compile_for(TargetArch::Arm64, func, &options(key))?;
        assert_eq!(emulate(&arm, args)?, expected, "arm64 emulator mismatch");
        let x86 = compile_for(TargetArch::X86_64, func, &options(key))?;
        assert_eq!(emulate(&x86, args)?, expected, "x86_64 emulator mismatch");
        let host = compile(func, &options(key))?;
        assert_eq!(emulate(&host, args)?, expected);
        check_cpu(&host, args, expected)?;
        Ok(())
    }

    fn check_cpu(code: &CompiledCode, args: &[u64], expected: u64) -> Result<(), CodegenError> {
        if TargetArch::host_can_publish_wx() {
            assert_eq!(execute(code, args)?, expected);
        }
        Ok(())
    }

    fn words(bytes: &[u8]) -> Vec<u32> {
        let (chunks, _) = bytes.as_chunks::<4>();
        chunks
            .iter()
            .map(|chunk| u32::from_le_bytes(*chunk))
            .collect()
    }

    #[test]
    fn add_encodes_the_assembler_bytes_and_runs() -> Result<(), CodegenError> {
        let mut func = Function::new(2)?;
        let sum = func.binary(Opcode::Add, func.arg(0)?, func.arg(1)?)?;
        func.set_return(sum)?;
        let code = compile_for(TargetArch::Arm64, &func, &CompileOptions::default())?;
        assert_eq!(
            code.bytes(),
            &[0x00, 0x00, 0x01, 0x8B, 0xC0, 0x03, 0x5F, 0xD6]
        );
        agree(&func, &[20, 22], 0)?;
        Ok(())
    }

    #[test]
    fn sub_encodes_a_register_subtract() -> Result<(), CodegenError> {
        let mut func = Function::new(2)?;
        let diff = func.binary(Opcode::Sub, func.arg(0)?, func.arg(1)?)?;
        func.set_return(diff)?;
        let code = compile_for(TargetArch::Arm64, &func, &CompileOptions::default())?;
        assert_eq!(
            code.bytes(),
            &[0x00, 0x00, 0x01, 0xCB, 0xC0, 0x03, 0x5F, 0xD6]
        );
        agree(&func, &[50, 8], 0)?;
        Ok(())
    }

    #[test]
    fn returning_an_argument_is_a_move_or_ret() -> Result<(), CodegenError> {
        let mut first = Function::new(2)?;
        first.set_return(first.arg(0)?)?;
        let identity = compile_for(TargetArch::Arm64, &first, &CompileOptions::default())?;
        assert_eq!(identity.bytes(), &[0xC0, 0x03, 0x5F, 0xD6]);

        let mut second = Function::new(2)?;
        second.set_return(second.arg(1)?)?;
        let moved = compile_for(TargetArch::Arm64, &second, &CompileOptions::default())?;
        assert_eq!(
            moved.bytes(),
            &[0xE0, 0x03, 0x01, 0xAA, 0xC0, 0x03, 0x5F, 0xD6]
        );
        agree(&first, &[7, 9], 0)?;
        agree(&second, &[7, 9], 0)?;
        Ok(())
    }

    #[test]
    fn nested_adds_fold_to_one_immediate() -> Result<(), CodegenError> {
        let mut func = Function::new(1)?;
        let twenty = func.iconst(20)?;
        let twenty_two = func.iconst(22)?;
        let left = func.binary(Opcode::Add, func.arg(0)?, twenty)?;
        let sum = func.binary(Opcode::Add, left, twenty_two)?;
        func.set_return(sum)?;
        let code = compile_for(TargetArch::Arm64, &func, &CompileOptions::default())?;
        assert_eq!(
            code.bytes(),
            &[0x00, 0xA8, 0x00, 0x91, 0xC0, 0x03, 0x5F, 0xD6]
        );
        agree(&func, &[1], 0)?;
        Ok(())
    }

    #[test]
    fn integer_ops_match_the_interpreter() -> Result<(), CodegenError> {
        let mut func = Function::new(2)?;
        let added = func.binary(Opcode::Add, func.arg(0)?, func.arg(1)?)?;
        let three = func.iconst(3)?;
        let shifted = func.binary(Opcode::Shl, added, three)?;
        let back = func.binary(Opcode::Shr, shifted, three)?;
        let product = func.binary(Opcode::Mul, back, func.arg(1)?)?;
        let masked = func.binary(Opcode::And, product, func.arg(0)?)?;
        let either = func.binary(Opcode::Or, masked, func.arg(1)?)?;
        let mixed = func.binary(Opcode::Xor, either, func.arg(0)?)?;
        func.set_return(mixed)?;
        agree(&func, &[0x11, 0x07], 0)?;
        agree(&func, &[u64::MAX, 2], 0)?;
        Ok(())
    }

    fn f64_const(func: &mut Function, value: f64) -> Result<crate::Value, CodegenError> {
        func.iconst(value.to_bits().cast_signed())
    }

    #[test]
    fn fadd_runs_the_emitted_bits() -> Result<(), CodegenError> {
        let mut func = Function::new(2)?;
        let sum = func.binary(Opcode::FAdd, func.arg(0)?, func.arg(1)?)?;
        func.set_return(sum)?;
        let code = compile_for(TargetArch::Arm64, &func, &CompileOptions::default())?;
        assert!(code.bytes().chunks(4).any(|word| {
            u32::from_le_bytes(word.try_into().unwrap_or([0; 4])) & 0xFFE0_FC00 == 0x1E60_2800
        }));
        let args = [1.5_f64.to_bits(), 1.25_f64.to_bits()];
        agree(&func, &args, 0)?;
        assert_eq!(emulate(&code, &args)?, 2.75_f64.to_bits());
        Ok(())
    }

    #[test]
    fn fsub_and_fmul_match_ieee() -> Result<(), CodegenError> {
        let mut sub = Function::new(0)?;
        let left = f64_const(&mut sub, 3.5)?;
        let right = f64_const(&mut sub, 1.25)?;
        let diff = sub.binary(Opcode::FSub, left, right)?;
        sub.set_return(diff)?;
        agree(&sub, &[], 0)?;
        assert_eq!(interpret(&sub, &[])?, 2.25_f64.to_bits());

        let mut mul = Function::new(0)?;
        let left = f64_const(&mut mul, 1.5)?;
        let right = f64_const(&mut mul, 1.5)?;
        let product = mul.binary(Opcode::FMul, left, right)?;
        mul.set_return(product)?;
        agree(&mul, &[], 0)?;
        assert_eq!(interpret(&mul, &[])?, 2.25_f64.to_bits());
        Ok(())
    }

    #[test]
    fn fdiv_emits_fdiv_and_matches_ieee() -> Result<(), CodegenError> {
        let mut func = Function::new(2)?;
        let quotient = func.binary(Opcode::FDiv, func.arg(0)?, func.arg(1)?)?;
        func.set_return(quotient)?;
        let code = compile_for(TargetArch::Arm64, &func, &CompileOptions::default())?;
        assert!(has_fp(code.bytes(), 0x1E60_1800), "fdiv missing");
        let finite = [1.5_f64.to_bits(), 0.5_f64.to_bits()];
        assert_eq!(interpret(&func, &finite)?, 3.0_f64.to_bits());
        agree(&func, &finite, 0)?;
        let positive = [1.0_f64.to_bits(), 0.0_f64.to_bits()];
        assert_eq!(interpret(&func, &positive)?, f64::INFINITY.to_bits());
        agree(&func, &positive, 0)?;
        let negative = [(-1.0_f64).to_bits(), 0.0_f64.to_bits()];
        assert_eq!(interpret(&func, &negative)?, f64::NEG_INFINITY.to_bits());
        agree(&func, &negative, 0)?;
        let nan = [0.0_f64.to_bits(), 0.0_f64.to_bits()];
        assert!(f64::from_bits(interpret(&func, &nan)?).is_nan());
        agree(&func, &nan, 0)?;
        Ok(())
    }

    #[test]
    fn frem_emits_fdiv_and_matches_ieee_remainder() -> Result<(), CodegenError> {
        let exact: [(f64, f64); 14] = [
            (5.0, 2.0),
            (-5.0, 2.0),
            (-4.0, 2.0),
            (0.0, 2.0),
            (-0.0, 2.0),
            (5.0, f64::INFINITY),
            (-5.0, f64::NEG_INFINITY),
            (0.0, f64::INFINITY),
            (-0.0, f64::INFINITY),
            (1.5, 0.5),
            (-1.5, 0.5),
            (5.5, 2.0),
            (-5.5, -2.0),
            (8.0, -3.0),
        ];
        for (left, right) in exact {
            let func = frem_const(left, right)?;
            let code = compile_for(TargetArch::Arm64, &func, &CompileOptions::default())?;
            assert!(has_fp(code.bytes(), 0x1E60_1800), "fdiv missing");
            assert!(
                has_word(code.bytes(), 0x1E65_C000, 0xFFFF_FC00),
                "frintz missing"
            );
            assert!(has_fp(code.bytes(), 0x1E60_0800), "fmul missing");
            assert!(has_fp(code.bytes(), 0x1E60_3800), "fsub missing");
            let expected = (left % right).to_bits();
            assert_eq!(interpret(&func, &[])?, expected, "{left} % {right}");
            assert_eq!(emulate(&code, &[])?, expected, "{left} % {right}");
            agree(&func, &[], 0)?;
        }
        Ok(())
    }

    #[test]
    fn frem_special_pairs_are_exact_or_deopt() -> Result<(), CodegenError> {
        let special: [(f64, f64); 8] = [
            (1.0, 0.0),
            (-1.0, 0.0),
            (0.0, 0.0),
            (f64::INFINITY, 2.0),
            (f64::NEG_INFINITY, 2.0),
            (f64::NAN, 2.0),
            (2.0, f64::NAN),
            (f64::INFINITY, f64::INFINITY),
        ];
        for (left, right) in special {
            let func = frem_const(left, right)?;
            let expected = (left % right).to_bits();
            assert!(f64::from_bits(interpret(&func, &[])?).is_nan());
            match compile(&func, &CompileOptions::default()) {
                Ok(code) => assert_eq!(
                    emulate(&code, &[])?,
                    expected,
                    "{left} % {right} was published inexactly"
                ),
                Err(CodegenError::InexactRemainder { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    #[test]
    fn frem_repros_deopt_instead_of_publishing_a_wrong_result() -> Result<(), CodegenError> {
        // Exact IEEE remainders the `fdiv`/`frintz`/`fmul`/`fsub` expansion
        // cannot reproduce. Each pair must be a typed deopt, never a value.
        let repros: [(f64, f64); 7] = [
            (1e308, 3.0),
            (9_223_372_036_854_775_807.0, 255.0),
            (1e21, 4_294_967_295.0),
            (1.0, 1e-6),
            (5.0, 5e-324),
            (1e16, 3.0),
            (64.0, std::f64::consts::E),
        ];
        for (left, right) in repros {
            let func = frem_const(left, right)?;
            let expected = (left % right).to_bits();
            assert_eq!(interpret(&func, &[])?, expected, "{left} % {right}");
            match compile(&func, &CompileOptions::default()) {
                Err(CodegenError::InexactRemainder {
                    dividend: Some(dividend),
                    divisor: Some(divisor),
                }) => {
                    assert_eq!(dividend, left.to_bits(), "{left} % {right} dividend");
                    assert_eq!(divisor, right.to_bits(), "{left} % {right} divisor");
                }
                other => {
                    return Err(CodegenError::Internal(match other {
                        Ok(_) => "an inexact remainder was published",
                        Err(_) => "an inexact remainder was reported untyped",
                    }));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn frem_on_arguments_is_a_typed_deopt() -> Result<(), CodegenError> {
        let mut func = Function::new(2)?;
        let remainder = func.binary(Opcode::FRem, func.arg(0)?, func.arg(1)?)?;
        func.set_return(remainder)?;
        assert!(matches!(
            compile(&func, &CompileOptions::default()),
            Err(CodegenError::InexactRemainder {
                dividend: None,
                divisor: None
            })
        ));
        Ok(())
    }

    /// A zero-argument leaf that returns `left % right` from two constants.
    fn frem_const(left: f64, right: f64) -> Result<Function, CodegenError> {
        let mut func = Function::new(0)?;
        let dividend = f64_const(&mut func, left)?;
        let divisor = f64_const(&mut func, right)?;
        let remainder = func.binary(Opcode::FRem, dividend, divisor)?;
        func.set_return(remainder)?;
        Ok(func)
    }

    #[test]
    fn float_chain_converts_an_exact_integer_with_fcvtzs() -> Result<(), CodegenError> {
        const KEY: u64 = 0xA5A5_A5A5_A5A5_A5A5;
        let mut func = Function::new(0)?;
        let left = f64_const(&mut func, 20.5)?;
        let right = f64_const(&mut func, 21.5)?;
        let sum = func.binary(Opcode::FAdd, left, right)?;
        let two = f64_const(&mut func, 2.0)?;
        let product = func.binary(Opcode::FMul, sum, two)?;
        let four = f64_const(&mut func, 4.0)?;
        let diff = func.binary(Opcode::FSub, product, four)?;
        let integer = func.float_to_int(diff)?;
        func.set_return(integer)?;
        assert!(matches!(
            compile(&func, &CompileOptions::default()),
            Err(CodegenError::BlindingKeyRequired)
        ));
        let code = compile_for(TargetArch::Arm64, &func, &options(KEY))?;
        assert!(!publishes_immediate(code.bytes(), 20.5_f64.to_bits())?);
        assert!(!publishes_immediate(code.bytes(), 21.5_f64.to_bits())?);
        assert!(has_fp(code.bytes(), 0x1E60_2800));
        assert!(has_fp(code.bytes(), 0x1E60_0800));
        assert!(has_fp(code.bytes(), 0x1E60_3800));
        assert!(has_word(code.bytes(), 0x9E78_0000, 0xFFFF_FC00));
        agree(&func, &[], KEY)?;
        assert_eq!(emulate(&code, &[])?, 80);
        Ok(())
    }

    #[test]
    fn integer_add_encoding_is_unchanged_by_float_ops() -> Result<(), CodegenError> {
        let mut func = Function::new(2)?;
        let sum = func.binary(Opcode::Add, func.arg(0)?, func.arg(1)?)?;
        func.set_return(sum)?;
        let code = compile_for(TargetArch::Arm64, &func, &CompileOptions::default())?;
        assert_eq!(
            code.bytes(),
            &[0x00, 0x00, 0x01, 0x8B, 0xC0, 0x03, 0x5F, 0xD6]
        );
        Ok(())
    }

    fn has_fp(bytes: &[u8], opcode: u32) -> bool {
        has_word(bytes, opcode, 0xFFE0_FC00)
    }

    fn has_word(bytes: &[u8], opcode: u32, mask: u32) -> bool {
        bytes.chunks(4).any(|word| {
            let raw = u32::from_le_bytes([
                word.first().copied().unwrap_or(0),
                word.get(1).copied().unwrap_or(0),
                word.get(2).copied().unwrap_or(0),
                word.get(3).copied().unwrap_or(0),
            ]);
            raw & mask == opcode
        })
    }

    #[test]
    fn shift_count_keeps_six_bits() -> Result<(), CodegenError> {
        let mut func = Function::new(2)?;
        let shifted = func.binary(Opcode::Shl, func.arg(0)?, func.arg(1)?)?;
        func.set_return(shifted)?;
        agree(&func, &[1, 70], 0)?;
        Ok(())
    }

    #[test]
    fn spectre_mask_is_branchless_and_matches() -> Result<(), CodegenError> {
        let mut func = Function::new(2)?;
        let index = func.binary(Opcode::And, func.arg(0)?, func.arg(0)?)?;
        let zero = func.iconst(0)?;
        let length = func.binary(Opcode::Or, func.arg(1)?, zero)?;
        let masked = func.checked_index(index, length)?;
        func.set_return(masked)?;
        let code = compile_for(TargetArch::Arm64, &func, &CompileOptions::default())?;
        let encoded = words(code.bytes());
        assert!(encoded.contains(&0xD503_229F));
        assert!(!encoded.iter().any(|word| word >> 24 == 0x54));
        assert!(encoded.iter().any(|word| word & 0xFFE0_0C00 == 0x9A80_0000));
        agree(&func, &[5, 10], 0)?;
        agree(&func, &[10, 10], 0)?;
        agree(&func, &[12, 10], 0)?;
        Ok(())
    }

    #[test]
    fn constant_bounds_checks_still_emit_csdb() -> Result<(), CodegenError> {
        let mut func = Function::new(0)?;
        let index = func.iconst(1)?;
        let length = func.iconst(4)?;
        let masked = func.checked_index(index, length)?;
        func.set_return(masked)?;
        let code = compile_for(TargetArch::Arm64, &func, &CompileOptions::default())?;
        assert!(words(code.bytes()).contains(&0xD503_229F));
        agree(&func, &[], 0)?;
        Ok(())
    }

    #[test]
    fn wide_constants_are_blinded() -> Result<(), CodegenError> {
        const SECRET: u64 = 0x1234_5678_9ABC_DEF0;
        const KEY: u64 = 0x1111_1111_1111_1111;
        let mut func = Function::new(1)?;
        let wide = func.iconst(SECRET.cast_signed())?;
        let sum = func.binary(Opcode::Add, func.arg(0)?, wide)?;
        func.set_return(sum)?;
        match compile(&func, &CompileOptions::default()) {
            Err(CodegenError::BlindingKeyRequired) => {}
            Err(err) => return Err(err),
            Ok(_) => return Err(CodegenError::Internal("missing blinding key")),
        }
        let code = compile_for(TargetArch::Arm64, &func, &options(KEY))?;
        assert!(!publishes_immediate(code.bytes(), SECRET)?);
        assert!(
            !code
                .bytes()
                .windows(8)
                .any(|window| window == SECRET.to_le_bytes())
        );
        let other = compile_for(TargetArch::Arm64, &func, &options(0x2222_2222_2222_2222))?;
        assert_ne!(code.bytes(), other.bytes());
        agree(&func, &[1], KEY)?;
        agree(&func, &[1], 0x2222_2222_2222_2222)?;
        Ok(())
    }

    #[test]
    fn one_lane_constant_stays_a_movz() -> Result<(), CodegenError> {
        let mut func = Function::new(0)?;
        let narrow = func.iconst(0x1234)?;
        func.set_return(narrow)?;
        let code = compile_for(TargetArch::Arm64, &func, &CompileOptions::default())?;
        let insts = decode_all(code.bytes())?;
        assert!(insts.iter().any(|inst| matches!(
            inst,
            PInst::MovZ {
                imm16: 0x1234,
                shift_hw: 0,
                ..
            }
        )));
        agree(&func, &[], 0)?;
        Ok(())
    }

    #[test]
    fn rejects_bad_shapes() -> Result<(), CodegenError> {
        assert!(matches!(
            Function::new(9),
            Err(CodegenError::TooManyArguments { .. })
        ));
        let func = Function::new(0)?;
        assert!(matches!(
            compile(&func, &CompileOptions::default()),
            Err(CodegenError::MissingReturn)
        ));
        let mut one = Function::new(1)?;
        one.set_return(one.arg(0)?)?;
        let code = compile(&one, &CompileOptions::default())?;
        assert!(matches!(
            check_args(code.arg_count(), 0),
            Err(CodegenError::ArgumentCount { .. })
        ));
        Ok(())
    }

    fn publishes_immediate(bytes: &[u8], secret: u64) -> Result<bool, CodegenError> {
        let insts = decode_all(bytes)?;
        let mut built = [0_u64; 31];
        let mut pure = [false; 31];
        for inst in insts {
            match inst {
                PInst::MovZ {
                    dest,
                    imm16,
                    shift_hw,
                } if dest < 31 => {
                    let index = usize::from(dest);
                    built[index] =
                        u64::from(imm16) << u32::from(shift_hw.min(3)).saturating_mul(16);
                    pure[index] = true;
                    if built[index] == secret {
                        return Ok(true);
                    }
                }
                PInst::MovK {
                    dest,
                    imm16,
                    shift_hw,
                } if dest < 31 && pure[usize::from(dest)] => {
                    let index = usize::from(dest);
                    let shift = u32::from(shift_hw.min(3)).saturating_mul(16);
                    let mask = 0xFFFF_u64 << shift;
                    built[index] = (built[index] & !mask) | (u64::from(imm16) << shift);
                    pure[index] = true;
                    if built[index] == secret {
                        return Ok(true);
                    }
                }
                PInst::MovZ { .. } | PInst::MovK { .. } => {}
                other => {
                    if let Some(dest) = defined_reg(other)
                        && dest < 31
                    {
                        pure[usize::from(dest)] = false;
                    }
                }
            }
        }
        Ok(false)
    }

    fn defined_reg(inst: PInst) -> Option<u8> {
        match inst {
            PInst::AddReg { dest, .. }
            | PInst::AddImm { dest, .. }
            | PInst::SubReg { dest, .. }
            | PInst::SubImm { dest, .. }
            | PInst::AndReg { dest, .. }
            | PInst::OrrReg { dest, .. }
            | PInst::EorReg { dest, .. }
            | PInst::Mul { dest, .. }
            | PInst::Lsl { dest, .. }
            | PInst::Lsr { dest, .. }
            | PInst::MovReg { dest, .. }
            | PInst::Csel { dest, .. }
            | PInst::LdrSp { dest, .. }
            | PInst::FmovToX { dest, .. }
            | PInst::Fcvtzs { dest, .. } => Some(dest),
            PInst::MovZ { .. }
            | PInst::MovK { .. }
            | PInst::Cmp { .. }
            | PInst::Csdb
            | PInst::Ret
            | PInst::SubSp { .. }
            | PInst::AddSp { .. }
            | PInst::StrSp { .. }
            | PInst::Fadd { .. }
            | PInst::Fsub { .. }
            | PInst::Fmul { .. }
            | PInst::Fdiv { .. }
            | PInst::Frintz { .. }
            | PInst::FmovToD { .. } => None,
        }
    }
}
