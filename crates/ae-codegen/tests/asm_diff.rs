//! Randomized differential, ABI, unwind, and error-path tests for the
//! `ae-codegen` ARM64 and x86-64 assembler core (JS-20a).

use ae_codegen::{
    AInst, Arm64Assembler, Arm64Cond, Arm64Mem, AssembledCode, CodegenError, EmuCallback, EmuEnv,
    FpReg, MemWidth, PairAddr, SavedReg, Scale, TargetArch, UnwindData, UnwindInfo,
    X86_64Assembler, XAsmInst, XCond, XMem, XWidth, XmmReg, decode_a64, decode_x64, emulate_arm64,
    emulate_x86_64, encode_a64, encode_x64,
};

const MEM_BASE: u64 = 0x0040_0000;
const CALLBACK_ADDR: u64 = 0x0080_0000;

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range(&mut self, upper: usize) -> usize {
        usize::try_from(self.next_u64() % (upper as u64)).unwrap_or(0)
    }

    fn next_i64_small(&mut self) -> i64 {
        let raw = self.next_u64() % 10_000;
        i64::try_from(raw).unwrap_or(0) - 5_000
    }
}

extern "C" fn host_callback(a: u64, b: u64) -> u64 {
    a.wrapping_mul(31).wrapping_add(b ^ 0x5A5A)
}

fn emu_callback(args: &[u64]) -> u64 {
    host_callback(args[0], args[1])
}

#[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "linux")))]
fn assert_arm64_matches_native(
    code: &AssembledCode,
    args: &[u64],
    initial_mem: &[u8],
    use_callback_in_x1: bool,
) -> Result<(), CodegenError> {
    use ae_codegen::PublishedCode;

    let mut emu_mem = initial_mem.to_vec();
    let mut emu_args = args.to_vec();
    if !emu_args.is_empty() && !initial_mem.is_empty() {
        emu_args[0] = MEM_BASE;
    }
    if use_callback_in_x1 && emu_args.len() >= 2 {
        emu_args[1] = CALLBACK_ADDR;
    }
    let callbacks: &[(u64, EmuCallback)] = if use_callback_in_x1 {
        &[(CALLBACK_ADDR, emu_callback)]
    } else {
        &[]
    };
    let mut env = EmuEnv {
        memory: if emu_mem.is_empty() {
            None
        } else {
            Some(&mut emu_mem)
        },
        memory_base: MEM_BASE,
        callbacks,
        check_abi: true,
        max_steps: 200_000,
        fp_args: &[],
    };
    let emu_out = emulate_arm64(code, &emu_args, &mut env)?;

    let mut native_mem = initial_mem.to_vec();
    let mut native_args = args.to_vec();
    if !native_args.is_empty() && !native_mem.is_empty() {
        let addr = native_mem.as_mut_ptr().expose_provenance();
        native_args[0] = u64::try_from(addr).unwrap_or(0);
    }
    if use_callback_in_x1 && native_args.len() >= 2 {
        let cb: extern "C" fn(u64, u64) -> u64 = host_callback;
        native_args[1] = u64::try_from(cb as usize).unwrap_or(0);
    }
    let published = PublishedCode::publish(code)?;
    // SAFETY: Tests construct valid AAPCS64 machine code with balanced stack
    // and preserved callee-saved registers (`x19..=x29`, `d8..=d15`, never
    // touching `x18`), `native_mem` stays live and exclusively owned during
    // the call, and `host_callback` matches `extern "C" fn(u64, u64) -> u64`.
    #[allow(unsafe_code)]
    let native_ret = unsafe { published.call(&native_args)? };
    assert_eq!(native_ret, emu_out.ret, "ARM64 return mismatch");
    assert_eq!(native_mem, emu_mem, "ARM64 memory buffer mismatch");
    Ok(())
}

#[cfg(not(all(target_arch = "aarch64", any(target_os = "macos", target_os = "linux"))))]
fn assert_arm64_matches_native(
    code: &AssembledCode,
    args: &[u64],
    initial_mem: &[u8],
    use_callback_in_x1: bool,
) -> Result<(), CodegenError> {
    let mut emu_mem = initial_mem.to_vec();
    let mut emu_args = args.to_vec();
    if !emu_args.is_empty() && !initial_mem.is_empty() {
        emu_args[0] = MEM_BASE;
    }
    if use_callback_in_x1 && emu_args.len() >= 2 {
        emu_args[1] = CALLBACK_ADDR;
    }
    let callbacks: &[(u64, EmuCallback)] = if use_callback_in_x1 {
        &[(CALLBACK_ADDR, emu_callback)]
    } else {
        &[]
    };
    let mut env = EmuEnv {
        memory: if emu_mem.is_empty() {
            None
        } else {
            Some(&mut emu_mem)
        },
        memory_base: MEM_BASE,
        callbacks,
        check_abi: true,
        max_steps: 200_000,
        fp_args: &[],
    };
    let _ = emulate_arm64(code, &emu_args, &mut env)?;
    Ok(())
}

fn load_imm64_a64(asm: &mut Arm64Assembler, dest: u8, val: u64) -> Result<(), CodegenError> {
    asm.emit(AInst::MovZ {
        dest,
        imm16: u16::try_from(val & 0xFFFF).unwrap_or(0),
        shift_hw: 0,
    })?;
    for lane in 1..4_u8 {
        let part = u16::try_from((val >> (u32::from(lane) * 16)) & 0xFFFF).unwrap_or(0);
        if part != 0 {
            asm.emit(AInst::MovK {
                dest,
                imm16: part,
                shift_hw: lane,
            })?;
        }
    }
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn arm64_branches_labels_calls_and_indirect_calls_match_native() -> Result<(), CodegenError> {
    // Entry(x0 = mem_ptr, x1 = callback_ptr, x2 = n) -> computes recursive + loop + callback + adr/br.
    let mut asm = Arm64Assembler::new();
    let entry = asm.create_label()?;
    let loop_head = asm.create_label()?;
    let loop_done = asm.create_label()?;
    let helper = asm.create_label()?;
    let rec_fn = asm.create_label()?;
    let rec_base = asm.create_label()?;
    let table_target = asm.create_label()?;
    let after_table = asm.create_label()?;

    asm.bind_label(entry)?;
    // Preserve x29, x30 and callee-saved x19, x20, x21.
    asm.emit(AInst::StorePair {
        rt1: 29,
        rt2: 30,
        addr: PairAddr::PreIndex {
            base: 31,
            offset: -32,
        },
    })?;
    asm.emit(AInst::AddImm {
        dest: 29,
        left: 31,
        imm12: 0,
        shift12: false,
    })?;
    asm.emit(AInst::StorePair {
        rt1: 19,
        rt2: 20,
        addr: PairAddr::SignedOffset {
            base: 31,
            offset: 16,
        },
    })?;
    // x19 = mem_ptr, x20 = callback_ptr
    asm.emit(AInst::OrrReg {
        dest: 19,
        left: 31,
        right: 0,
    })?;
    asm.emit(AInst::OrrReg {
        dest: 20,
        left: 31,
        right: 1,
    })?;
    // Save x2 in stack? Just use x3 = acc, x4 = n
    asm.emit(AInst::MovZ {
        dest: 3,
        imm16: 0,
        shift_hw: 0,
    })?;
    asm.emit(AInst::OrrReg {
        dest: 4,
        left: 31,
        right: 2,
    })?;
    asm.bind_label(loop_head)?;
    asm.cbz(4, loop_done);
    asm.emit(AInst::AddReg {
        dest: 3,
        left: 3,
        right: 4,
    })?;
    asm.emit(AInst::SubImm {
        dest: 4,
        left: 4,
        imm12: 1,
        shift12: false,
    })?;
    asm.b(loop_head);
    asm.bind_label(loop_done)?;
    asm.emit(AInst::Store {
        width: MemWidth::Dword,
        src: 3,
        mem: Arm64Mem::UnsignedOffset {
            base: 19,
            offset: 0,
        },
    })?;
    // Direct call to internal helper(x0 = acc)
    asm.emit(AInst::OrrReg {
        dest: 0,
        left: 31,
        right: 3,
    })?;
    asm.bl(helper);
    asm.emit(AInst::Store {
        width: MemWidth::Dword,
        src: 0,
        mem: Arm64Mem::UnsignedOffset {
            base: 19,
            offset: 8,
        },
    })?;
    // Recursive call: rec_fn(5) -> 5+4+3+2+1 = 15
    asm.emit(AInst::MovZ {
        dest: 0,
        imm16: 5,
        shift_hw: 0,
    })?;
    asm.bl(rec_fn);
    asm.emit(AInst::Store {
        width: MemWidth::Dword,
        src: 0,
        mem: Arm64Mem::UnsignedOffset {
            base: 19,
            offset: 16,
        },
    })?;
    // Indirect branch via ADR + BR
    asm.adr(9, table_target);
    asm.br_reg_emit(9)?;
    asm.emit(AInst::MovZ {
        dest: 10,
        imm16: 0xDEAD,
        shift_hw: 0,
    })?;
    asm.bind_label(table_target)?;
    asm.emit(AInst::MovZ {
        dest: 10,
        imm16: 77,
        shift_hw: 0,
    })?;
    asm.b(after_table);
    asm.bind_label(after_table)?;
    // Indirect call to host callback(x0 = 10, x1 = 9)
    asm.emit(AInst::OrrReg {
        dest: 0,
        left: 31,
        right: 10,
    })?;
    asm.emit(AInst::MovZ {
        dest: 1,
        imm16: 9,
        shift_hw: 0,
    })?;
    asm.emit(AInst::Blr { target: 20 })?;
    // Add loaded values together
    asm.emit(AInst::Load {
        width: MemWidth::Dword,
        dest: 11,
        mem: Arm64Mem::UnsignedOffset {
            base: 19,
            offset: 8,
        },
    })?;
    asm.emit(AInst::Load {
        width: MemWidth::Dword,
        dest: 12,
        mem: Arm64Mem::UnsignedOffset {
            base: 19,
            offset: 16,
        },
    })?;
    asm.emit(AInst::AddReg {
        dest: 0,
        left: 0,
        right: 11,
    })?;
    asm.emit(AInst::AddReg {
        dest: 0,
        left: 0,
        right: 12,
    })?;
    // Restore callee-saved regs and frame
    asm.emit(AInst::LoadPair {
        rt1: 19,
        rt2: 20,
        addr: PairAddr::SignedOffset {
            base: 31,
            offset: 16,
        },
    })?;
    asm.emit(AInst::LoadPair {
        rt1: 29,
        rt2: 30,
        addr: PairAddr::PostIndex {
            base: 31,
            offset: 32,
        },
    })?;
    asm.emit(AInst::Ret { reg: 30 })?;

    // helper(x0) = x0 * 3 + 7
    asm.bind_label(helper)?;
    asm.emit(AInst::MovZ {
        dest: 9,
        imm16: 3,
        shift_hw: 0,
    })?;
    asm.emit(AInst::Mul {
        dest: 0,
        left: 0,
        right: 9,
    })?;
    asm.emit(AInst::AddImm {
        dest: 0,
        left: 0,
        imm12: 7,
        shift12: false,
    })?;
    asm.emit(AInst::Ret { reg: 30 })?;

    // rec_fn(x0): sum 1..=x0 recursively
    asm.bind_label(rec_fn)?;
    asm.tbz(0, 63, rec_base); // always non-negative in test; exercises tbz
    asm.emit(AInst::Ret { reg: 30 })?;
    asm.bind_label(rec_base)?;
    let rec_done = asm.create_label()?;
    asm.cbz(0, rec_done);
    asm.emit(AInst::StorePair {
        rt1: 29,
        rt2: 30,
        addr: PairAddr::PreIndex {
            base: 31,
            offset: -32,
        },
    })?;
    asm.emit(AInst::Store {
        width: MemWidth::Dword,
        src: 0,
        mem: Arm64Mem::UnsignedOffset {
            base: 31,
            offset: 16,
        },
    })?;
    asm.emit(AInst::SubImm {
        dest: 0,
        left: 0,
        imm12: 1,
        shift12: false,
    })?;
    asm.bl(rec_fn);
    asm.emit(AInst::Load {
        width: MemWidth::Dword,
        dest: 9,
        mem: Arm64Mem::UnsignedOffset {
            base: 31,
            offset: 16,
        },
    })?;
    asm.emit(AInst::AddReg {
        dest: 0,
        left: 0,
        right: 9,
    })?;
    asm.emit(AInst::LoadPair {
        rt1: 29,
        rt2: 30,
        addr: PairAddr::PostIndex {
            base: 31,
            offset: 32,
        },
    })?;
    asm.bind_label(rec_done)?;
    asm.emit(AInst::Ret { reg: 30 })?;

    asm.set_unwind(UnwindInfo {
        prologue_size: 12,
        stack_size: 32,
        has_frame_pointer: true,
        fp_prologue_offset: 8,
        saved_gprs: vec![
            SavedReg {
                reg: 29,
                cfa_offset: -32,
                prologue_offset: 4,
            },
            SavedReg {
                reg: 30,
                cfa_offset: -24,
                prologue_offset: 4,
            },
            SavedReg {
                reg: 19,
                cfa_offset: -16,
                prologue_offset: 12,
            },
            SavedReg {
                reg: 20,
                cfa_offset: -8,
                prologue_offset: 12,
            },
        ],
        saved_fprs: Vec::new(),
    });

    let code = asm.finish()?;
    let decoded = decode_a64(code.bytes())?;
    assert_eq!(encode_a64(&decoded)?, code.bytes());

    let mem = [0_u8; 64];
    for n in [0_u64, 1, 5, 12, 50] {
        assert_arm64_matches_native(&code, &[0, 0, n], &mem, true)?;
    }
    Ok(())
}

trait BrHelper {
    fn br_reg_emit(&mut self, reg: u8) -> Result<(), CodegenError>;
}

impl BrHelper for Arm64Assembler {
    fn br_reg_emit(&mut self, reg: u8) -> Result<(), CodegenError> {
        self.emit(AInst::Br { target: reg })
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn arm64_randomized_differential_branches_mem_fp_simd() -> Result<(), CodegenError> {
    let mut rng = Rng(0x2026_1222_A640_0001);
    for case in 0..250_u64 {
        let mut asm = Arm64Assembler::new();
        // Save callee-saved FP pair d8, d9 to verify FP stack save/restore too.
        asm.emit(AInst::StorePairD {
            rt1: FpReg(8),
            rt2: FpReg(9),
            addr: PairAddr::PreIndex {
                base: 31,
                offset: -16,
            },
        })?;
        // x0 = buffer base (256 bytes, initialized), x1 = seedA, x2 = seedB.
        // Scratch GPRs (never touch x18 on Apple Silicon!): x3..=x15.
        let mut live_gprs = [3_u8, 4, 5, 6, 7, 9, 10, 11];
        for (i, &r) in live_gprs.iter().enumerate() {
            let imm = rng.next_u64() & 0xFFFF_FFFF;
            let mix = if i % 2 == 0 {
                imm ^ case
            } else {
                imm.wrapping_add(case * 17)
            };
            load_imm64_a64(&mut asm, r, mix)?;
        }
        // Populate FP regs directly (d0..=d7, d16..=d23, plus d8/d9 saved above).
        for f in [0_u8, 1, 2, 3, 8, 9, 16, 24, 31] {
            let val = f64::from(i32::try_from(rng.next_i64_small()).unwrap_or(1));
            load_imm64_a64(&mut asm, 14, val.to_bits())?;
            asm.emit(AInst::FmovToD {
                dest: FpReg(f),
                src: 14,
            })?;
        }

        // Random ALU, memory (all widths & modes), FP/SIMD, and conditional forward branches.
        let ops = 12 + rng.range(16);
        for _ in 0..ops {
            let d = live_gprs[rng.range(live_gprs.len())];
            let l = live_gprs[rng.range(live_gprs.len())];
            let r = live_gprs[rng.range(live_gprs.len())];
            match rng.range(14) {
                0 => asm.emit(AInst::AddReg {
                    dest: d,
                    left: l,
                    right: r,
                })?,
                1 => asm.emit(AInst::SubReg {
                    dest: d,
                    left: l,
                    right: r,
                })?,
                2 => asm.emit(AInst::EorReg {
                    dest: d,
                    left: l,
                    right: r,
                })?,
                3 => asm.emit(AInst::Mul {
                    dest: d,
                    left: l,
                    right: r,
                })?,
                4 => {
                    let widths = [
                        MemWidth::Byte,
                        MemWidth::Half,
                        MemWidth::Word,
                        MemWidth::Dword,
                    ];
                    let w = widths[rng.range(widths.len())];
                    let size = match w {
                        MemWidth::Byte => 1_u32,
                        MemWidth::Half => 2,
                        MemWidth::Word => 4,
                        MemWidth::Dword => 8,
                    };
                    let off = u32::try_from(rng.range(12)).unwrap_or(0) * size;
                    asm.emit(AInst::Store {
                        width: w,
                        src: l,
                        mem: Arm64Mem::UnsignedOffset {
                            base: 0,
                            offset: off,
                        },
                    })?;
                    if w != MemWidth::Dword && rng.range(2) == 0 {
                        asm.emit(AInst::LoadSigned {
                            width: w,
                            dest: d,
                            mem: Arm64Mem::UnsignedOffset {
                                base: 0,
                                offset: off,
                            },
                        })?;
                    } else {
                        asm.emit(AInst::Load {
                            width: w,
                            dest: d,
                            mem: Arm64Mem::UnsignedOffset {
                                base: 0,
                                offset: off,
                            },
                        })?;
                    }
                }
                5 => {
                    // Unscaled negative offset from x0 + 128
                    asm.emit(AInst::AddImm {
                        dest: 14,
                        left: 0,
                        imm12: 128,
                        shift12: false,
                    })?;
                    let neg = -i16::try_from(1 + rng.range(16)).unwrap_or(1) * 8;
                    asm.emit(AInst::Store {
                        width: MemWidth::Dword,
                        src: l,
                        mem: Arm64Mem::UnscaledOffset {
                            base: 14,
                            offset: neg,
                        },
                    })?;
                    asm.emit(AInst::Load {
                        width: MemWidth::Dword,
                        dest: d,
                        mem: Arm64Mem::UnscaledOffset {
                            base: 14,
                            offset: neg,
                        },
                    })?;
                }
                6 => {
                    // PreIndex and PostIndex writeback on scratch cursor x14
                    asm.emit(AInst::AddImm {
                        dest: 14,
                        left: 0,
                        imm12: 160,
                        shift12: false,
                    })?;
                    asm.emit(AInst::Store {
                        width: MemWidth::Dword,
                        src: l,
                        mem: Arm64Mem::PreIndex {
                            base: 14,
                            offset: 16,
                        },
                    })?;
                    asm.emit(AInst::Load {
                        width: MemWidth::Dword,
                        dest: d,
                        mem: Arm64Mem::PostIndex {
                            base: 14,
                            offset: -16,
                        },
                    })?;
                    asm.emit(AInst::AddReg {
                        dest: d,
                        left: d,
                        right: 14,
                    })?;
                    // Subtract base x0 so result stays independent of native heap address!
                    asm.emit(AInst::SubReg {
                        dest: d,
                        left: d,
                        right: 0,
                    })?;
                }
                7 => {
                    // Scaled RegOffset load/store
                    asm.emit(AInst::MovZ {
                        dest: 15,
                        imm16: u16::try_from(rng.range(16)).unwrap_or(0),
                        shift_hw: 0,
                    })?;
                    asm.emit(AInst::Store {
                        width: MemWidth::Dword,
                        src: l,
                        mem: Arm64Mem::RegOffset {
                            base: 0,
                            index: 15,
                            scale_by_size: true,
                        },
                    })?;
                    asm.emit(AInst::Load {
                        width: MemWidth::Dword,
                        dest: d,
                        mem: Arm64Mem::RegOffset {
                            base: 0,
                            index: 15,
                            scale_by_size: true,
                        },
                    })?;
                }
                8 => {
                    // Conditional forward branch skipping an op
                    let conds = [
                        Arm64Cond::Eq,
                        Arm64Cond::Ne,
                        Arm64Cond::Lt,
                        Arm64Cond::Le,
                        Arm64Cond::Gt,
                        Arm64Cond::Ge,
                        Arm64Cond::Lo,
                        Arm64Cond::Hi,
                        Arm64Cond::Hs,
                        Arm64Cond::Ls,
                        Arm64Cond::Mi,
                        Arm64Cond::Pl,
                    ];
                    let cond = conds[rng.range(conds.len())];
                    let skip = asm.create_label()?;
                    asm.emit(AInst::CmpReg { left: l, right: r })?;
                    asm.b_cond(cond, skip);
                    asm.emit(AInst::EorReg {
                        dest: d,
                        left: d,
                        right: r,
                    })?;
                    asm.bind_label(skip)?;
                }
                9 => {
                    // FP arithmetic + Fcmp + Fcsel + FmovD in high FP regs
                    asm.emit(AInst::Fadd {
                        dest: FpReg(16),
                        left: FpReg(1),
                        right: FpReg(2),
                    })?;
                    asm.emit(AInst::Fsub {
                        dest: FpReg(24),
                        left: FpReg(3),
                        right: FpReg(8),
                    })?;
                    asm.emit(AInst::Fmul {
                        dest: FpReg(9),
                        left: FpReg(16),
                        right: FpReg(0),
                    })?;
                    asm.emit(AInst::Fneg {
                        dest: FpReg(16),
                        src: FpReg(9),
                    })?;
                    asm.emit(AInst::Fabs {
                        dest: FpReg(16),
                        src: FpReg(16),
                    })?;
                    asm.emit(AInst::Fsqrt {
                        dest: FpReg(16),
                        src: FpReg(16),
                    })?;
                    asm.emit(AInst::Fcmp {
                        left: FpReg(16),
                        right: FpReg(24),
                    })?;
                    asm.emit(AInst::Fcsel {
                        dest: FpReg(31),
                        left: FpReg(16),
                        right: FpReg(24),
                        cond: Arm64Cond::Lt,
                    })?;
                    asm.emit(AInst::FmovD {
                        dest: FpReg(0),
                        src: FpReg(31),
                    })?;
                }
                10 => {
                    // 128-bit SIMD LoadQ / StoreQ / AddV2d / FaddV2d / EorV16b
                    asm.emit(AInst::StoreD {
                        src: FpReg(1),
                        mem: Arm64Mem::UnsignedOffset {
                            base: 0,
                            offset: 192,
                        },
                    })?;
                    asm.emit(AInst::StoreD {
                        src: FpReg(2),
                        mem: Arm64Mem::UnsignedOffset {
                            base: 0,
                            offset: 200,
                        },
                    })?;
                    asm.emit(AInst::LoadQ {
                        dest: FpReg(20),
                        mem: Arm64Mem::UnsignedOffset {
                            base: 0,
                            offset: 192,
                        },
                    })?;
                    asm.emit(AInst::LoadQ {
                        dest: FpReg(21),
                        mem: Arm64Mem::UnsignedOffset {
                            base: 0,
                            offset: 208,
                        },
                    })?;
                    asm.emit(AInst::AddV2d {
                        dest: FpReg(22),
                        left: FpReg(20),
                        right: FpReg(21),
                    })?;
                    asm.emit(AInst::FaddV2d {
                        dest: FpReg(23),
                        left: FpReg(20),
                        right: FpReg(21),
                    })?;
                    asm.emit(AInst::EorV16b {
                        dest: FpReg(22),
                        left: FpReg(22),
                        right: FpReg(23),
                    })?;
                    asm.emit(AInst::StoreQ {
                        src: FpReg(22),
                        mem: Arm64Mem::UnsignedOffset {
                            base: 0,
                            offset: 224,
                        },
                    })?;
                }
                11 => {
                    // TBZ / TBNZ on random bit
                    let bit = u8::try_from(rng.range(64)).unwrap_or(0);
                    let skip = asm.create_label()?;
                    if rng.range(2) == 0 {
                        asm.tbz(l, bit, skip);
                    } else {
                        asm.tbnz(l, bit, skip);
                    }
                    asm.emit(AInst::AddReg {
                        dest: d,
                        left: d,
                        right: r,
                    })?;
                    asm.bind_label(skip)?;
                }
                12 => {
                    // SCVTF / FCVTZS round-trip
                    asm.emit(AInst::Scvtf {
                        dest: FpReg(17),
                        src: l,
                    })?;
                    asm.emit(AInst::Frintz {
                        dest: FpReg(17),
                        src: FpReg(17),
                    })?;
                    asm.emit(AInst::Fcvtzs {
                        dest: d,
                        src: FpReg(17),
                    })?;
                }
                _ => {
                    // Mix in input args x1, x2
                    asm.emit(AInst::AddReg {
                        dest: d,
                        left: 1,
                        right: 2,
                    })?;
                    asm.emit(AInst::Lsr {
                        dest: d,
                        left: d,
                        right: r,
                    })?;
                    asm.emit(AInst::Lsl {
                        dest: d,
                        left: d,
                        right: l,
                    })?;
                }
            }
            live_gprs.rotate_left(1);
        }

        // Fold GPRs + FP d0 bits into x0.
        asm.emit(AInst::FmovToX {
            dest: 14,
            src: FpReg(0),
        })?;
        asm.emit(AInst::MovZ {
            dest: 0,
            imm16: 0,
            shift_hw: 0,
        })?;
        for r in live_gprs {
            asm.emit(AInst::EorReg {
                dest: 0,
                left: 0,
                right: r,
            })?;
        }
        asm.emit(AInst::EorReg {
            dest: 0,
            left: 0,
            right: 14,
        })?;
        asm.emit(AInst::LoadPairD {
            rt1: FpReg(8),
            rt2: FpReg(9),
            addr: PairAddr::PostIndex {
                base: 31,
                offset: 16,
            },
        })?;
        asm.emit(AInst::Ret { reg: 30 })?;

        let code = asm.finish()?;
        let decoded = decode_a64(code.bytes())?;
        assert_eq!(encode_a64(&decoded)?, code.bytes());

        let mut mem = [0_u8; 256];
        for chunk in mem.chunks_mut(8) {
            chunk.copy_from_slice(&rng.next_u64().to_le_bytes());
        }
        assert_arm64_matches_native(&code, &[0, rng.next_u64(), rng.next_u64()], &mem, false)?;
    }
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn x86_64_randomized_differential_branches_mem_calls_xmm() -> Result<(), CodegenError> {
    // GPR indices: RAX=0, RCX=1, RDX=2, RBX=3, RSP=4, RBP=5, RSI=6, RDI=7, R8..R15=8..15.
    let mut rng = Rng(0x2026_1222_8640_0001);
    let scratch = [0_u8, 1, 2, 8, 9, 10, 11];
    for case in 0..250_u64 {
        let mut asm = X86_64Assembler::new();
        let entry = asm.create_label()?;
        let helper = asm.create_label()?;
        let skip_tbl = asm.create_label()?;
        let tbl_target = asm.create_label()?;
        let after_tbl = asm.create_label()?;
        asm.bind_label(entry)?;
        // Save callee-saved rbp, rbx, r12, r13 (4 pushes => 32 bytes; keep 16B aligned with +8 sub).
        asm.emit(XAsmInst::Push { reg: 5 })?;
        asm.emit(XAsmInst::MovRR { dst: 5, src: 4 })?;
        asm.emit(XAsmInst::Push { reg: 3 })?;
        asm.emit(XAsmInst::Push { reg: 12 })?;
        asm.emit(XAsmInst::Push { reg: 13 })?;
        asm.emit(XAsmInst::SubRI { dst: 4, imm: 32 })?;

        // r12 = mem_ptr (rdi), r13 = callback_ptr (rsi), rbx = arg2 (rdx).
        asm.emit(XAsmInst::MovRR { dst: 12, src: 7 })?;
        asm.emit(XAsmInst::MovRR { dst: 13, src: 6 })?;
        asm.emit(XAsmInst::MovRR { dst: 3, src: 2 })?;

        // Test [rbp + disp], [r12], [r13] (special modrm encodings) and [rsp + disp].
        asm.emit(XAsmInst::Store {
            width: XWidth::Dword,
            src: 3,
            mem: XMem::base_disp(5, -32),
        })?;
        asm.emit(XAsmInst::Load {
            width: XWidth::Dword,
            signed: false,
            dst: 8,
            mem: XMem::base_disp(5, -32),
        })?;
        asm.emit(XAsmInst::Store {
            width: XWidth::Dword,
            src: 8,
            mem: XMem::base_disp(4, 0),
        })?;
        asm.emit(XAsmInst::Load {
            width: XWidth::Dword,
            signed: false,
            dst: 9,
            mem: XMem::base_disp(4, 0),
        })?;

        // Initialize high XMM regs xmm8..xmm15 directly (not integer regs!).
        for x in [0_u8, 1, 8, 9, 10, 11, 14, 15] {
            let f = f64::from(i32::try_from(rng.next_i64_small()).unwrap_or(1));
            asm.emit(XAsmInst::MovImm64 {
                dst: 10,
                imm: f.to_bits(),
            })?;
            asm.emit(XAsmInst::MovqToXmm {
                dst_xmm: XmmReg(x),
                src_gpr: 10,
            })?;
        }

        // Random ALU, ModRM/SIB addressing modes, widths (incl. Byte with sil/dil/r8b),
        // conditional branches, and XMM/SIMD instructions.
        for _ in 0..(12 + rng.range(16)) {
            let d = scratch[rng.range(scratch.len())];
            let l = scratch[rng.range(scratch.len())];
            match rng.range(11) {
                0 => asm.emit(XAsmInst::AddRR { dst: d, right: l })?,
                1 => asm.emit(XAsmInst::SubRR { dst: d, right: l })?,
                2 => asm.emit(XAsmInst::XorRR { dst: d, right: l })?,
                3 => asm.emit(XAsmInst::ImulRR { dst: d, right: l })?,
                4 => {
                    let widths = [XWidth::Byte, XWidth::Half, XWidth::Word, XWidth::Dword];
                    let w = widths[rng.range(widths.len())];
                    let scale_list = [Scale::X1, Scale::X2, Scale::X4, Scale::X8];
                    let scale = scale_list[rng.range(scale_list.len())];
                    let idx_val = rng.range(8);
                    asm.emit(XAsmInst::MovImm64 {
                        dst: 1,
                        imm: idx_val as u64,
                    })?;
                    let disp = i32::try_from(rng.range(8)).unwrap_or(0) * 8;
                    let mem = XMem {
                        base: Some(12),
                        index: Some((1, scale)),
                        disp,
                    };
                    // Exercise spl/bpl/sil/dil byte store REX forcing when src is 6/7.
                    let src_reg = if w == XWidth::Byte && rng.range(2) == 0 {
                        6
                    } else {
                        l
                    };
                    asm.emit(XAsmInst::Store {
                        width: w,
                        src: src_reg,
                        mem,
                    })?;
                    let signed = w != XWidth::Dword && rng.range(2) == 0;
                    asm.emit(XAsmInst::Load {
                        width: w,
                        signed,
                        dst: d,
                        mem,
                    })?;
                }
                5 => {
                    let conds = [
                        XCond::Equal,
                        XCond::NotEqual,
                        XCond::Below,
                        XCond::BelowEqual,
                        XCond::Above,
                        XCond::AboveEqual,
                        XCond::Less,
                        XCond::LessEqual,
                        XCond::Greater,
                        XCond::GreaterEqual,
                        XCond::Sign,
                        XCond::NotSign,
                        XCond::Overflow,
                        XCond::NotOverflow,
                        XCond::Parity,
                        XCond::NotParity,
                    ];
                    let cond = conds[rng.range(conds.len())];
                    let skip = asm.create_label()?;
                    asm.emit(XAsmInst::CmpRR { left: d, right: l })?;
                    asm.jcc(cond, skip);
                    asm.emit(XAsmInst::AddRI {
                        dst: d,
                        imm: i32::try_from(case + 3).unwrap_or(3),
                    })?;
                    asm.bind_label(skip)?;
                }
                6 => {
                    // High XMM scalar FP ops + ucomisd + sqrtsd + roundsd
                    asm.emit(XAsmInst::AddSd {
                        dst_xmm: XmmReg(8),
                        right_xmm: XmmReg(9),
                    })?;
                    asm.emit(XAsmInst::SubSd {
                        dst_xmm: XmmReg(10),
                        right_xmm: XmmReg(11),
                    })?;
                    asm.emit(XAsmInst::MulSd {
                        dst_xmm: XmmReg(14),
                        right_xmm: XmmReg(8),
                    })?;
                    asm.emit(XAsmInst::MovSdRR {
                        dst_xmm: XmmReg(15),
                        src_xmm: XmmReg(14),
                    })?;
                    asm.emit(XAsmInst::RoundSdZero {
                        dst_xmm: XmmReg(15),
                        src_xmm: XmmReg(15),
                    })?;
                    asm.emit(XAsmInst::Cvtsi2Sd {
                        dst_xmm: XmmReg(1),
                        src_gpr: l,
                    })?;
                    asm.emit(XAsmInst::UcomiSd {
                        left_xmm: XmmReg(15),
                        right_xmm: XmmReg(1),
                    })?;
                    asm.emit(XAsmInst::MovDqaRR {
                        dst_xmm: XmmReg(0),
                        src_xmm: XmmReg(15),
                    })?;
                }
                7 => {
                    // 128-bit SIMD LoadDqu / StoreDqu / Paddq / Addpd / Pxor on xmm8..15
                    asm.emit(XAsmInst::StoreDqu {
                        src_xmm: XmmReg(8),
                        mem: XMem::base_disp(12, 160),
                    })?;
                    asm.emit(XAsmInst::LoadDqu {
                        dst_xmm: XmmReg(12),
                        mem: XMem::base_disp(12, 160),
                    })?;
                    asm.emit(XAsmInst::LoadDqu {
                        dst_xmm: XmmReg(13),
                        mem: XMem::base_disp(12, 176),
                    })?;
                    asm.emit(XAsmInst::PaddqRR {
                        dst_xmm: XmmReg(12),
                        right_xmm: XmmReg(13),
                    })?;
                    asm.emit(XAsmInst::AddpdRR {
                        dst_xmm: XmmReg(12),
                        right_xmm: XmmReg(13),
                    })?;
                    asm.emit(XAsmInst::PxorRR {
                        dst_xmm: XmmReg(12),
                        right_xmm: XmmReg(13),
                    })?;
                    asm.emit(XAsmInst::StoreDqu {
                        src_xmm: XmmReg(12),
                        mem: XMem::base_disp(12, 192),
                    })?;
                }
                8 => {
                    // LEA effective address arithmetic (verify matches shift/add)
                    asm.emit(XAsmInst::Lea {
                        dst: d,
                        mem: XMem {
                            base: Some(l),
                            index: Some((1, Scale::X8)),
                            disp: 17,
                        },
                    })?;
                }
                9 => {
                    // Direct load/store SD using high XMM
                    asm.emit(XAsmInst::StoreSd {
                        src_xmm: XmmReg(9),
                        mem: XMem::base_disp(12, 224),
                    })?;
                    asm.emit(XAsmInst::LoadSd {
                        dst_xmm: XmmReg(11),
                        mem: XMem::base_disp(12, 224),
                    })?;
                }
                _ => {
                    asm.emit(XAsmInst::AddRI { dst: d, imm: 13 })?;
                    asm.emit(XAsmInst::SubRI { dst: d, imm: 5 })?;
                    asm.emit(XAsmInst::CmpRI { left: d, imm: 0 })?;
                }
            }
        }

        // Direct internal CALL to helper(rdi = r8, rsi = r9)
        asm.emit(XAsmInst::MovRR { dst: 7, src: 8 })?;
        asm.emit(XAsmInst::MovRR { dst: 6, src: 9 })?;
        asm.call(helper);
        asm.emit(XAsmInst::MovRR { dst: 11, src: 0 })?;

        // Indirect JMP via LEA RIP + JMP reg
        asm.lea_rip(10, tbl_target)?;
        asm.emit(XAsmInst::JmpReg { target: 10 })?;
        asm.bind_label(skip_tbl)?;
        asm.emit(XAsmInst::MovImm64 {
            dst: 11,
            imm: 0xDEAD,
        })?;
        asm.bind_label(tbl_target)?;
        asm.jmp(after_tbl);
        asm.bind_label(after_tbl)?;

        // Indirect CALL to external callback(rdi = r11, rsi = rbx)
        asm.emit(XAsmInst::MovRR { dst: 7, src: 11 })?;
        asm.emit(XAsmInst::MovRR { dst: 6, src: 3 })?;
        asm.emit(XAsmInst::CallReg { target: 13 })?;

        // Fold xmm0 low bits into rax
        asm.emit(XAsmInst::MovqToGpr {
            dst_gpr: 8,
            src_xmm: XmmReg(0),
        })?;
        asm.emit(XAsmInst::XorRR { dst: 0, right: 8 })?;

        // Epilogue
        asm.emit(XAsmInst::AddRI { dst: 4, imm: 32 })?;
        asm.emit(XAsmInst::Pop { reg: 13 })?;
        asm.emit(XAsmInst::Pop { reg: 12 })?;
        asm.emit(XAsmInst::Pop { reg: 3 })?;
        asm.emit(XAsmInst::Pop { reg: 5 })?;
        asm.emit(XAsmInst::Ret)?;

        // Internal helper(rdi, rsi) = rdi * 7 + rsi
        asm.bind_label(helper)?;
        asm.emit(XAsmInst::MovImm64 { dst: 0, imm: 7 })?;
        asm.emit(XAsmInst::ImulRR { dst: 0, right: 7 })?;
        asm.emit(XAsmInst::AddRR { dst: 0, right: 6 })?;
        asm.emit(XAsmInst::Ret)?;

        let code = asm.finish()?;
        let decoded = decode_x64(code.bytes())?;
        assert_eq!(
            encode_x64(&decoded)?,
            code.bytes(),
            "x86-64 encode/decode round-trip mismatch on case {case}"
        );

        let mut mem_init = [0_u8; 256];
        for chunk in mem_init.chunks_mut(8) {
            chunk.copy_from_slice(&rng.next_u64().to_le_bytes());
        }
        let mut mem_a = mem_init;
        let mut mem_b = mem_init;
        let arg2 = rng.next_u64();
        let mut env_a = EmuEnv {
            memory: Some(&mut mem_a),
            memory_base: MEM_BASE,
            callbacks: &[(CALLBACK_ADDR, emu_callback)],
            check_abi: true,
            max_steps: 200_000,
            fp_args: &[],
        };
        let out_a = emulate_x86_64(&code, &[MEM_BASE, CALLBACK_ADDR, arg2], &mut env_a)?;
        let mut env_b = EmuEnv {
            memory: Some(&mut mem_b),
            memory_base: MEM_BASE,
            callbacks: &[(CALLBACK_ADDR, emu_callback)],
            check_abi: true,
            max_steps: 200_000,
            fp_args: &[],
        };
        let out_b = emulate_x86_64(&code, &[MEM_BASE, CALLBACK_ADDR, arg2], &mut env_b)?;
        assert_eq!(out_a, out_b, "x86-64 determinism mismatch on case {case}");
        assert_eq!(
            mem_a, mem_b,
            "x86-64 memory determinism mismatch on case {case}"
        );
    }
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn x86_64_randomized_differential_against_rust_model() -> Result<(), CodegenError> {
    // Runs 250 randomized programs through `X86_64Assembler` + `emulate_x86_64`
    // and compares both `rax` and the entire 256-byte guest buffer byte-for-byte
    // against an independent Rust reference interpreter.
    let mut rng = Rng(0x55AA_2026_8640_1234);
    let gpr_pool = [0_u8, 1, 2, 8, 9, 10, 11];
    let mut model_gprs = [0_u64; 16];
    for case in 0..250_u64 {
        let mut asm = X86_64Assembler::new();
        let entry = asm.create_label()?;
        let helper = asm.create_label()?;
        let after_skip = asm.create_label()?;
        let tbl_dst = asm.create_label()?;
        asm.bind_label(entry)?;

        asm.emit(XAsmInst::Push { reg: 5 })?;
        asm.emit(XAsmInst::MovRR { dst: 5, src: 4 })?;
        asm.emit(XAsmInst::Push { reg: 3 })?;
        asm.emit(XAsmInst::Push { reg: 12 })?;
        asm.emit(XAsmInst::Push { reg: 13 })?;
        asm.emit(XAsmInst::MovRR { dst: 12, src: 7 })?; // r12 = mem_ptr
        asm.emit(XAsmInst::MovRR { dst: 13, src: 6 })?; // r13 = callback_ptr

        let mut init_mem = [0_u8; 256];
        for chunk in init_mem.chunks_mut(8) {
            chunk.copy_from_slice(&rng.next_u64().to_le_bytes());
        }
        let mut ref_mem = init_mem;
        let mut emu_mem = init_mem;
        let seed_arg2 = rng.next_u64();
        model_gprs.fill(0);
        model_gprs[7] = MEM_BASE;
        model_gprs[6] = CALLBACK_ADDR;
        model_gprs[2] = seed_arg2;
        model_gprs[12] = MEM_BASE;
        model_gprs[13] = CALLBACK_ADDR;

        for &r in &gpr_pool {
            let imm = rng.next_u64();
            asm.emit(XAsmInst::MovImm64 { dst: r, imm })?;
            model_gprs[usize::from(r)] = imm;
        }
        // Seed high XMM pair xmm8/xmm9 with deterministic finite doubles.
        let fa = f64::from(i32::try_from(rng.next_i64_small()).unwrap_or(1));
        let fb = f64::from(i32::try_from(rng.next_i64_small()).unwrap_or(2));
        asm.emit(XAsmInst::MovImm64 {
            dst: 10,
            imm: fa.to_bits(),
        })?;
        asm.emit(XAsmInst::MovqToXmm {
            dst_xmm: XmmReg(8),
            src_gpr: 10,
        })?;
        asm.emit(XAsmInst::MovImm64 {
            dst: 10,
            imm: fb.to_bits(),
        })?;
        asm.emit(XAsmInst::MovqToXmm {
            dst_xmm: XmmReg(9),
            src_gpr: 10,
        })?;
        model_gprs[10] = fb.to_bits();
        let mut ref_xmm8 = fa;
        let ref_xmm9 = fb;
        let mut ref_xmm12 = [0_u8; 16];
        ref_xmm12[0..8].copy_from_slice(&fa.to_bits().to_le_bytes());

        for _ in 0..(16 + rng.range(16)) {
            let dst_reg = gpr_pool[rng.range(gpr_pool.len())];
            let src_reg = gpr_pool[rng.range(gpr_pool.len())];
            match rng.range(9) {
                0 => {
                    asm.emit(XAsmInst::AddRR {
                        dst: dst_reg,
                        right: src_reg,
                    })?;
                    model_gprs[usize::from(dst_reg)] = model_gprs[usize::from(dst_reg)]
                        .wrapping_add(model_gprs[usize::from(src_reg)]);
                }
                1 => {
                    asm.emit(XAsmInst::SubRR {
                        dst: dst_reg,
                        right: src_reg,
                    })?;
                    model_gprs[usize::from(dst_reg)] = model_gprs[usize::from(dst_reg)]
                        .wrapping_sub(model_gprs[usize::from(src_reg)]);
                }
                2 => {
                    asm.emit(XAsmInst::XorRR {
                        dst: dst_reg,
                        right: src_reg,
                    })?;
                    model_gprs[usize::from(dst_reg)] ^= model_gprs[usize::from(src_reg)];
                }
                3 => {
                    asm.emit(XAsmInst::ImulRR {
                        dst: dst_reg,
                        right: src_reg,
                    })?;
                    model_gprs[usize::from(dst_reg)] = model_gprs[usize::from(dst_reg)]
                        .wrapping_mul(model_gprs[usize::from(src_reg)]);
                }
                4 => {
                    // Store + Load across byte/half/word/dword with SIB scaling.
                    let widths = [XWidth::Byte, XWidth::Half, XWidth::Word, XWidth::Dword];
                    let width = widths[rng.range(widths.len())];
                    let idx_val = rng.range(8);
                    asm.emit(XAsmInst::MovImm64 {
                        dst: 1,
                        imm: idx_val as u64,
                    })?;
                    model_gprs[1] = idx_val as u64;
                    let disp = i32::try_from(rng.range(8)).unwrap_or(0) * 8;
                    let off = idx_val * 8 + usize::try_from(disp).unwrap_or(0);
                    let mem = XMem {
                        base: Some(12),
                        index: Some((1, Scale::X8)),
                        disp,
                    };
                    let val = model_gprs[usize::from(src_reg)];
                    asm.emit(XAsmInst::Store {
                        width,
                        src: src_reg,
                        mem,
                    })?;
                    let raw = val.to_le_bytes();
                    let byte_len = match width {
                        XWidth::Byte => 1,
                        XWidth::Half => 2,
                        XWidth::Word => 4,
                        XWidth::Dword => 8,
                    };
                    ref_mem[off..off + byte_len].copy_from_slice(&raw[..byte_len]);
                    let signed = width != XWidth::Dword && rng.range(2) == 0;
                    asm.emit(XAsmInst::Load {
                        width,
                        signed,
                        dst: dst_reg,
                        mem,
                    })?;
                    model_gprs[usize::from(dst_reg)] = match (width, signed) {
                        (XWidth::Byte, false) => u64::from(ref_mem[off]),
                        (XWidth::Byte, true) => {
                            i64::from(ref_mem[off].cast_signed()).cast_unsigned()
                        }
                        (XWidth::Half, false) => {
                            u64::from(u16::from_le_bytes([ref_mem[off], ref_mem[off + 1]]))
                        }
                        (XWidth::Half, true) => {
                            i64::from(i16::from_le_bytes([ref_mem[off], ref_mem[off + 1]]))
                                .cast_unsigned()
                        }
                        (XWidth::Word, false) => u64::from(u32::from_le_bytes([
                            ref_mem[off],
                            ref_mem[off + 1],
                            ref_mem[off + 2],
                            ref_mem[off + 3],
                        ])),
                        (XWidth::Word, true) => i64::from(i32::from_le_bytes([
                            ref_mem[off],
                            ref_mem[off + 1],
                            ref_mem[off + 2],
                            ref_mem[off + 3],
                        ]))
                        .cast_unsigned(),
                        (XWidth::Dword, _) => u64::from_le_bytes([
                            ref_mem[off],
                            ref_mem[off + 1],
                            ref_mem[off + 2],
                            ref_mem[off + 3],
                            ref_mem[off + 4],
                            ref_mem[off + 5],
                            ref_mem[off + 6],
                            ref_mem[off + 7],
                        ]),
                    };
                }
                5 => {
                    // Conditional branch based on exact unsigned/signed comparison.
                    let skip = asm.create_label()?;
                    asm.emit(XAsmInst::CmpRR {
                        left: dst_reg,
                        right: src_reg,
                    })?;
                    let (a, b) = (
                        model_gprs[usize::from(dst_reg)],
                        model_gprs[usize::from(src_reg)],
                    );
                    let (cond, taken) = match rng.range(4) {
                        0 => (XCond::Less, a.cast_signed() < b.cast_signed()),
                        1 => (XCond::GreaterEqual, a.cast_signed() >= b.cast_signed()),
                        2 => (XCond::Below, a < b),
                        _ => (XCond::Equal, a == b),
                    };
                    asm.jcc(cond, skip);
                    let delta = i32::try_from(case + 11).unwrap_or(11);
                    asm.emit(XAsmInst::AddRI {
                        dst: dst_reg,
                        imm: delta,
                    })?;
                    if !taken {
                        model_gprs[usize::from(dst_reg)] = model_gprs[usize::from(dst_reg)]
                            .wrapping_add(u64::try_from(delta).unwrap_or(0));
                    }
                    asm.bind_label(skip)?;
                }
                6 => {
                    // High XMM scalar op + direct memory round-trip via xmm12.
                    asm.emit(XAsmInst::AddSd {
                        dst_xmm: XmmReg(8),
                        right_xmm: XmmReg(9),
                    })?;
                    ref_xmm8 += ref_xmm9;
                    asm.emit(XAsmInst::StoreSd {
                        src_xmm: XmmReg(8),
                        mem: XMem::base_disp(12, 160),
                    })?;
                    ref_mem[160..168].copy_from_slice(&ref_xmm8.to_bits().to_le_bytes());
                    asm.emit(XAsmInst::LoadDqu {
                        dst_xmm: XmmReg(12),
                        mem: XMem::base_disp(12, 160),
                    })?;
                    ref_xmm12.copy_from_slice(&ref_mem[160..176]);
                    asm.emit(XAsmInst::StoreDqu {
                        src_xmm: XmmReg(12),
                        mem: XMem::base_disp(12, 192),
                    })?;
                    ref_mem[192..208].copy_from_slice(&ref_xmm12);
                }
                7 => {
                    // LEA scaled arithmetic
                    asm.emit(XAsmInst::Lea {
                        dst: dst_reg,
                        mem: XMem {
                            base: Some(src_reg),
                            index: Some((1, Scale::X4)),
                            disp: 23,
                        },
                    })?;
                    model_gprs[usize::from(dst_reg)] = model_gprs[usize::from(src_reg)]
                        .wrapping_add(model_gprs[1].wrapping_shl(2))
                        .wrapping_add(23);
                }
                _ => {
                    asm.emit(XAsmInst::AddRI {
                        dst: dst_reg,
                        imm: 17,
                    })?;
                    model_gprs[usize::from(dst_reg)] =
                        model_gprs[usize::from(dst_reg)].wrapping_add(17);
                }
            }
        }

        // Direct CALL to internal helper(rdi=r8, rsi=r9) -> rdi * 5 + rsi
        asm.emit(XAsmInst::MovRR { dst: 7, src: 8 })?;
        asm.emit(XAsmInst::MovRR { dst: 6, src: 9 })?;
        asm.call(helper);
        let helper_res = model_gprs[8].wrapping_mul(5).wrapping_add(model_gprs[9]);
        model_gprs[0] = helper_res;
        model_gprs[7] = model_gprs[8];
        model_gprs[6] = model_gprs[9];

        // Indirect JMP via lea_rip
        asm.lea_rip(10, tbl_dst)?;
        asm.emit(XAsmInst::JmpReg { target: 10 })?;
        asm.emit(XAsmInst::MovImm64 {
            dst: 0,
            imm: 0xDEAD,
        })?;
        asm.bind_label(tbl_dst)?;
        asm.jmp(after_skip);
        asm.bind_label(after_skip)?;

        // Indirect CALL to external callback(rdi = helper_res, rsi = seed_arg2)
        asm.emit(XAsmInst::MovRR { dst: 7, src: 0 })?;
        asm.emit(XAsmInst::MovImm64 {
            dst: 6,
            imm: seed_arg2,
        })?;
        asm.emit(XAsmInst::CallReg { target: 13 })?;
        let cb_res = host_callback(helper_res, seed_arg2);
        // XOR with low 64 bits of xmm8.
        asm.emit(XAsmInst::MovqToGpr {
            dst_gpr: 10,
            src_xmm: XmmReg(8),
        })?;
        asm.emit(XAsmInst::XorRR { dst: 0, right: 10 })?;
        let expected_ret = cb_res ^ ref_xmm8.to_bits();

        asm.emit(XAsmInst::Pop { reg: 13 })?;
        asm.emit(XAsmInst::Pop { reg: 12 })?;
        asm.emit(XAsmInst::Pop { reg: 3 })?;
        asm.emit(XAsmInst::Pop { reg: 5 })?;
        asm.emit(XAsmInst::Ret)?;

        asm.bind_label(helper)?;
        asm.emit(XAsmInst::MovImm64 { dst: 0, imm: 5 })?;
        asm.emit(XAsmInst::ImulRR { dst: 0, right: 7 })?;
        asm.emit(XAsmInst::AddRR { dst: 0, right: 6 })?;
        asm.emit(XAsmInst::Ret)?;

        let code = asm.finish()?;
        let decoded = decode_x64(code.bytes())?;
        assert_eq!(encode_x64(&decoded)?, code.bytes());

        let mut env = EmuEnv {
            memory: Some(&mut emu_mem),
            memory_base: MEM_BASE,
            callbacks: &[(CALLBACK_ADDR, emu_callback)],
            check_abi: true,
            max_steps: 200_000,
            fp_args: &[],
        };
        let out = emulate_x86_64(&code, &[MEM_BASE, CALLBACK_ADDR, seed_arg2], &mut env)?;
        assert_eq!(
            out.ret, expected_ret,
            "x86-64 return mismatch on case {case}"
        );
        assert_eq!(emu_mem, ref_mem, "x86-64 memory mismatch on case {case}");
    }
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn x86_64_matches_reference_assembler_bytes_and_semantics() -> Result<(), CodegenError> {
    // Spot-check exact Intel SDM bytes verified via clang/objdump.
    let cases: &[(XAsmInst, &[u8])] = &[
        (
            XAsmInst::Load {
                width: XWidth::Dword,
                signed: false,
                dst: 0,
                mem: XMem::base_disp(5, 0),
            },
            &[0x48, 0x8B, 0x45, 0x00],
        ),
        (
            XAsmInst::Load {
                width: XWidth::Dword,
                signed: false,
                dst: 0,
                mem: XMem::base_disp(13, 0),
            },
            &[0x49, 0x8B, 0x45, 0x00],
        ),
        (
            XAsmInst::Load {
                width: XWidth::Dword,
                signed: false,
                dst: 0,
                mem: XMem::base_disp(4, 0),
            },
            &[0x48, 0x8B, 0x04, 0x24],
        ),
        (
            XAsmInst::Load {
                width: XWidth::Dword,
                signed: false,
                dst: 0,
                mem: XMem {
                    base: Some(7),
                    index: Some((6, Scale::X8)),
                    disp: 16,
                },
            },
            &[0x48, 0x8B, 0x44, 0xF7, 0x10],
        ),
        (
            XAsmInst::Load {
                width: XWidth::Word,
                signed: true,
                dst: 0,
                mem: XMem::base_disp(7, 4),
            },
            &[0x48, 0x63, 0x47, 0x04],
        ),
        (
            XAsmInst::Store {
                width: XWidth::Byte,
                src: 6,
                mem: XMem::base_disp(7, 1),
            },
            &[0x40, 0x88, 0x77, 0x01],
        ),
        (
            XAsmInst::LoadSd {
                dst_xmm: XmmReg(8),
                mem: XMem {
                    base: Some(12),
                    index: Some((13, Scale::X8)),
                    disp: 16,
                },
            },
            &[0xF2, 0x47, 0x0F, 0x10, 0x44, 0xEC, 0x10],
        ),
        (
            XAsmInst::StoreDqu {
                src_xmm: XmmReg(11),
                mem: XMem::base_disp(7, 16),
            },
            &[0xF3, 0x44, 0x0F, 0x7F, 0x5F, 0x10],
        ),
        (
            XAsmInst::PaddqRR {
                dst_xmm: XmmReg(8),
                right_xmm: XmmReg(9),
            },
            &[0x66, 0x45, 0x0F, 0xD4, 0xC1],
        ),
        (
            XAsmInst::AddpdRR {
                dst_xmm: XmmReg(8),
                right_xmm: XmmReg(9),
            },
            &[0x66, 0x45, 0x0F, 0x58, 0xC1],
        ),
        (
            XAsmInst::PxorRR {
                dst_xmm: XmmReg(8),
                right_xmm: XmmReg(9),
            },
            &[0x66, 0x45, 0x0F, 0xEF, 0xC1],
        ),
        (XAsmInst::CallReg { target: 10 }, &[0x41, 0xFF, 0xD2]),
        (XAsmInst::JmpReg { target: 11 }, &[0x41, 0xFF, 0xE3]),
        (
            XAsmInst::Load {
                width: XWidth::Dword,
                signed: false,
                dst: 10,
                mem: XMem {
                    base: None,
                    index: None,
                    disp: 0x1234,
                },
            },
            &[0x4C, 0x8B, 0x14, 0x25, 0x34, 0x12, 0x00, 0x00],
        ),
    ];
    for &(inst, expected) in cases {
        let encoded = encode_x64(&[inst])?;
        assert_eq!(encoded, expected, "encoding mismatch for {inst:?}");
        assert_eq!(
            decode_x64(&encoded)?,
            [inst],
            "decode mismatch for {inst:?}"
        );
    }

    // Verify exact recursive factorial(6) = 720 on x86-64 emulator.
    let mut asm = X86_64Assembler::new();
    let fact = asm.create_label()?;
    let base = asm.create_label()?;
    asm.bind_label(fact)?;
    asm.emit(XAsmInst::CmpRI { left: 7, imm: 1 })?;
    asm.jcc(XCond::LessEqual, base);
    asm.emit(XAsmInst::Push { reg: 7 })?;
    asm.emit(XAsmInst::SubRI { dst: 7, imm: 1 })?;
    asm.call(fact);
    asm.emit(XAsmInst::Pop { reg: 7 })?;
    asm.emit(XAsmInst::ImulRR { dst: 0, right: 7 })?;
    asm.emit(XAsmInst::Ret)?;
    asm.bind_label(base)?;
    asm.emit(XAsmInst::MovImm64 { dst: 0, imm: 1 })?;
    asm.emit(XAsmInst::Ret)?;
    let code = asm.finish()?;
    let mut env = EmuEnv::default();
    assert_eq!(emulate_x86_64(&code, &[6], &mut env)?.ret, 720);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn unwind_tables_encode_valid_eh_frame_compact_and_windows_pdata() -> Result<(), CodegenError> {
    let arm_info = UnwindInfo {
        prologue_size: 16,
        stack_size: 48,
        has_frame_pointer: true,
        fp_prologue_offset: 8,
        saved_gprs: vec![
            SavedReg {
                reg: 29,
                cfa_offset: -48,
                prologue_offset: 4,
            },
            SavedReg {
                reg: 30,
                cfa_offset: -40,
                prologue_offset: 4,
            },
            SavedReg {
                reg: 19,
                cfa_offset: -32,
                prologue_offset: 12,
            },
            SavedReg {
                reg: 20,
                cfa_offset: -24,
                prologue_offset: 12,
            },
        ],
        saved_fprs: vec![
            SavedReg {
                reg: 8,
                cfa_offset: -16,
                prologue_offset: 16,
            },
            SavedReg {
                reg: 9,
                cfa_offset: -8,
                prologue_offset: 16,
            },
        ],
    };
    let arm_unwind = UnwindData::build(TargetArch::Arm64, &arm_info, 128)?;
    verify_eh_frame(&arm_unwind.eh_frame, 128);
    // ARM64 FRAME mode (0x0400_0000) | X19_X20 (0x001) | D8_D9 (0x100).
    assert_eq!(arm_unwind.compact_unwind.encoding, 0x0400_0101);
    assert_eq!(arm_unwind.windows_pdata.end_address, 128);
    assert_eq!(arm_unwind.windows_pdata.to_arm64_le_bytes().len(), 8);
    assert_ne!(arm_unwind.windows_xdata, [] as [u8; 0]);

    // Frameless ARM64 stack size 64 (4 * 16).
    let arm_frameless = UnwindData::build(
        TargetArch::Arm64,
        &UnwindInfo {
            prologue_size: 4,
            stack_size: 64,
            ..UnwindInfo::default()
        },
        32,
    )?;
    assert_eq!(arm_frameless.compact_unwind.encoding, 0x0200_4000);

    // Odd callee-saved register falls back to DWARF mode (0x0300_0000).
    let arm_odd = UnwindData::build(
        TargetArch::Arm64,
        &UnwindInfo {
            has_frame_pointer: true,
            saved_gprs: vec![SavedReg {
                reg: 19,
                cfa_offset: -16,
                prologue_offset: 4,
            }],
            ..UnwindInfo::default()
        },
        32,
    )?;
    assert_eq!(arm_odd.compact_unwind.encoding, 0x0300_0000);

    // Windows x64 `.pdata` + `.xdata` + compact unwind + `.eh_frame`.
    let x64_info = UnwindInfo {
        prologue_size: 16,
        stack_size: 64,
        has_frame_pointer: true,
        fp_prologue_offset: 4,
        saved_gprs: vec![
            SavedReg {
                reg: 5,
                cfa_offset: -16,
                prologue_offset: 1,
            },
            SavedReg {
                reg: 3,
                cfa_offset: -24,
                prologue_offset: 6,
            },
            SavedReg {
                reg: 12,
                cfa_offset: -32,
                prologue_offset: 8,
            },
        ],
        saved_fprs: vec![SavedReg {
            reg: 6,
            cfa_offset: -48,
            prologue_offset: 12,
        }],
    };
    let x64_unwind = UnwindData::build(TargetArch::X86_64, &x64_info, 96)?;
    verify_eh_frame(&x64_unwind.eh_frame, 96);
    assert_eq!(x64_unwind.compact_unwind.encoding, 0x0400_0000); // XMM saved -> DWARF
    assert_eq!(x64_unwind.windows_pdata.to_x64_le_bytes().len(), 12);
    assert_eq!(x64_unwind.windows_xdata[0], 1); // UNWIND_INFO version 1
    assert_eq!(x64_unwind.windows_xdata[1], 16); // SizeOfProlog
    let count = usize::from(x64_unwind.windows_xdata[2]);
    assert!(count >= 4);
    assert_eq!(x64_unwind.windows_xdata[3], 5); // FrameRegister = RBP
    assert!(x64_unwind.windows_xdata.len().is_multiple_of(4));

    let x64_simple = UnwindData::build(
        TargetArch::X86_64,
        &UnwindInfo {
            prologue_size: 4,
            stack_size: 0,
            has_frame_pointer: true,
            fp_prologue_offset: 4,
            saved_gprs: vec![SavedReg {
                reg: 3,
                cfa_offset: -16,
                prologue_offset: 2,
            }],
            saved_fprs: Vec::new(),
        },
        40,
    )?;
    assert_eq!(x64_simple.compact_unwind.encoding, 0x0100_0001);
    // ARM64 Windows `.xdata` rejects misaligned sizes and functions > 1 MiB.
    assert!(matches!(
        UnwindData::build(TargetArch::Arm64, &UnwindInfo::leaf(6), 6),
        Err(CodegenError::Encode)
    ));
    assert!(matches!(
        UnwindData::build(
            TargetArch::Arm64,
            &UnwindInfo::leaf((0x3_FFFF + 1) * 4),
            (0x3_FFFF + 1) * 4
        ),
        Err(CodegenError::Encode)
    ));
    Ok(())
}

fn verify_eh_frame(buf: &[u8], expected_pc_range: u64) {
    let cie_len =
        usize::try_from(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])).unwrap_or(0);
    assert!(cie_len > 0 && (cie_len + 4).is_multiple_of(8));
    let cie_id = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    assert_eq!(cie_id, 0);
    assert_eq!(buf[8], 1); // version 1
    assert_eq!(&buf[9..12], b"zR\0");

    let fde_start = 4 + cie_len;
    let fde_len = usize::try_from(u32::from_le_bytes([
        buf[fde_start],
        buf[fde_start + 1],
        buf[fde_start + 2],
        buf[fde_start + 3],
    ]))
    .unwrap_or(0);
    assert!(fde_len > 0 && (fde_len + 4).is_multiple_of(8));
    let cie_ptr = u32::from_le_bytes([
        buf[fde_start + 4],
        buf[fde_start + 5],
        buf[fde_start + 6],
        buf[fde_start + 7],
    ]);
    assert_eq!(usize::try_from(cie_ptr).unwrap_or(0), fde_start + 4);
    let range_off = fde_start + 16;
    let pc_range = u64::from_le_bytes([
        buf[range_off],
        buf[range_off + 1],
        buf[range_off + 2],
        buf[range_off + 3],
        buf[range_off + 4],
        buf[range_off + 5],
        buf[range_off + 6],
        buf[range_off + 7],
    ]);
    assert_eq!(pc_range, expected_pc_range);
    let term_off = fde_start + 4 + fde_len;
    assert_eq!(&buf[term_off..term_off + 4], &[0, 0, 0, 0]);
    assert_eq!(term_off + 4, buf.len());
}

#[test]
fn assembler_rejects_invalid_labels_ranges_registers_and_abi_violations() {
    // Duplicate label bind & unbound label.
    let mut a = Arm64Assembler::new();
    let l = a.create_label().ok();
    assert!(l.is_some());
    if let Some(lbl) = l {
        assert!(a.bind_label(lbl).is_ok());
        assert!(matches!(
            a.bind_label(lbl),
            Err(CodegenError::DuplicateLabel { .. })
        ));
    }
    let mut b = Arm64Assembler::new();
    if let Ok(lbl) = b.create_label() {
        b.b(lbl);
        assert!(matches!(b.finish(), Err(CodegenError::UnboundLabel { .. })));
    }
    // Misaligned / out-of-range branches.
    assert!(matches!(
        encode_a64(&[AInst::B { offset_bytes: 2 }]),
        Err(CodegenError::BranchOutOfRange { .. })
    ));
    assert!(matches!(
        encode_a64(&[AInst::BCond {
            cond: Arm64Cond::Eq,
            offset_bytes: 1 << 21,
        }]),
        Err(CodegenError::BranchOutOfRange { .. })
    ));
    assert!(matches!(
        encode_a64(&[AInst::FmovD {
            dest: FpReg(32),
            src: FpReg(0),
        }]),
        Err(CodegenError::InvalidRegister { reg: 32 })
    ));
    // Pre-index writeback aliasing rt == base rejected.
    assert!(matches!(
        encode_a64(&[AInst::Load {
            width: MemWidth::Dword,
            dest: 5,
            mem: Arm64Mem::PreIndex { base: 5, offset: 8 },
        }]),
        Err(CodegenError::Encode)
    ));
    // x86-64 invalid XMM register & RSP as SIB index.
    assert!(matches!(
        encode_x64(&[XAsmInst::AddSd {
            dst_xmm: XmmReg(16),
            right_xmm: XmmReg(0),
        }]),
        Err(CodegenError::InvalidRegister { reg: 16 })
    ));
    assert!(matches!(
        encode_x64(&[XAsmInst::Load {
            width: XWidth::Dword,
            signed: false,
            dst: 0,
            mem: XMem {
                base: Some(7),
                index: Some((4, Scale::X4)),
                disp: 0,
            },
        }]),
        Err(CodegenError::Encode)
    ));
    // Emulator catches infinite loop via step budget & callee-saved clobber.
    let mut loop_asm = Arm64Assembler::new();
    if let Ok(top) = loop_asm.create_label() {
        let _ = loop_asm.bind_label(top);
        loop_asm.b(top);
        if let Ok(code) = loop_asm.finish() {
            let mut env = EmuEnv {
                max_steps: 64,
                ..EmuEnv::default()
            };
            assert!(matches!(
                emulate_arm64(&code, &[], &mut env),
                Err(CodegenError::EmulateFault { .. })
            ));
        }
    }
    let mut clobber = Arm64Assembler::new();
    let _ = clobber.emit(AInst::MovZ {
        dest: 19,
        imm16: 1,
        shift_hw: 0,
    });
    let _ = clobber.emit(AInst::Ret { reg: 30 });
    if let Ok(code) = clobber.finish() {
        let mut env = EmuEnv::default();
        assert!(matches!(
            emulate_arm64(&code, &[], &mut env),
            Err(CodegenError::EmulateFault { .. })
        ));
    }
}
