//! `x86-64` ISLE-style instruction selection, System V AMD64 register
//! allocation, binary encoding, and byte-stream decoding.
//!
//! Spec: SPEC.md §4 (strict W^X, constant blinding, Spectre bounds-check
//! masking) and §14 (`ae-codegen` shared multi-ISA backend); System V
//! Application Binary Interface AMD64 Architecture Processor Supplement §3.2.3.
//!
//! Calling convention (System V AMD64):
//! - Integer / IEEE-754 bit-pattern arguments `0..6` arrive in `rdi`, `rsi`,
//!   `rdx`, `rcx`, `r8`, `r9`; arguments `6` and `7` arrive on the caller stack
//!   at `[rsp + frame + 8]` and `[rsp + frame + 16]` above the 8-byte return
//!   address.
//! - Return value is placed in `rax`.
//! - Only caller-saved GPRs (`rax`, `rcx`, `rdx`, `rsi`, `rdi`, `r8`, `r9`,
//!   `r10`, `r11`) and caller-saved scalar double registers (`xmm0`–`xmm4`) are
//!   modified; callee-saved `rbx`, `rbp`, and `r12`–`r15` are untouched.

use std::collections::BTreeSet;

use crate::error::CodegenError;
use crate::ir::Opcode;
use crate::program::{Scheduled, VOp, VReg};

pub(crate) const RAX: u8 = 0;
pub(crate) const RCX: u8 = 1;
pub(crate) const RDX: u8 = 2;
pub(crate) const RSP: u8 = 4;
pub(crate) const RSI: u8 = 6;
pub(crate) const RDI: u8 = 7;
pub(crate) const R8: u8 = 8;
pub(crate) const R9: u8 = 9;
pub(crate) const R10: u8 = 10;
pub(crate) const R11: u8 = 11;

const XMM0: u8 = 0;
const XMM1: u8 = 1;
const XMM2: u8 = 2;
const XMM3: u8 = 3;
const XMM4: u8 = 4;

/// System V AMD64 register arguments `0..6`.
pub(crate) const SYSV_ARG_REGS: [u8; 6] = [RDI, RSI, RDX, RCX, R8, R9];

/// Colorable caller-saved GPR palette. `RCX` is kept unallocated after the
/// prologue so variable shifts (`shl`/`shr` by `cl`) never clobber a colored
/// register, and `R10`/`R11` serve as dedicated reload/expansion scratches.
const PALETTE: [u8; 6] = [RDI, RSI, RDX, R8, R9, RAX];

/// `+2^63` in IEEE-754 binary64, the first magnitude `FCVTZS` saturates.
const F64_TWO_POW_63_BITS: u64 = 0x43E0_0000_0000_0000;
/// `(±Infinity) << 1` in binary64 bit representation.
const F64_INF_SHIFTED: u64 = 0xFFE0_0000_0000_0000;
/// Sign bit of an IEEE-754 binary64 value.
const F64_SIGN_BIT: u64 = 0x8000_0000_0000_0000;

/// Condition codes used by `CMOVcc r64, r64`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cond {
    /// `CF == 1` (unsigned `<`).
    Below,
    /// `CF == 0` (unsigned `>=`, or ordered `>=` after `UCOMISD`).
    AboveEqual,
    /// `ZF == 1` (`==`).
    Equal,
    /// `ZF == 0` (`!=`).
    NotEqual,
    /// `PF == 1` (unordered `NaN` after `UCOMISD`).
    Parity,
}

impl Cond {
    const fn opcode_byte(self) -> u8 {
        match self {
            Self::Below => 0x42,
            Self::AboveEqual => 0x43,
            Self::Equal => 0x44,
            Self::NotEqual => 0x45,
            Self::Parity => 0x4A,
        }
    }

    const fn from_opcode_byte(byte: u8) -> Option<Self> {
        match byte {
            0x42 => Some(Self::Below),
            0x43 => Some(Self::AboveEqual),
            0x44 => Some(Self::Equal),
            0x45 => Some(Self::NotEqual),
            0x4A => Some(Self::Parity),
            _ => None,
        }
    }
}

/// Physical `x86-64` instruction emitted by this backend and decoded by
/// [`crate::x86_64_emu`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum XInst {
    MovImm64 { dst: u8, imm: u64 },
    MovRR { dst: u8, src: u8 },
    AddRR { dst: u8, right: u8 },
    SubRR { dst: u8, right: u8 },
    AndRR { dst: u8, right: u8 },
    OrRR { dst: u8, right: u8 },
    XorRR { dst: u8, right: u8 },
    ImulRR { dst: u8, right: u8 },
    ShlCl { dst: u8 },
    ShrCl { dst: u8 },
    CmpRR { left: u8, right: u8 },
    CmovCC { cond: Cond, dst: u8, src: u8 },
    Lfence,
    SubRsp { bytes: u32 },
    AddRsp { bytes: u32 },
    LoadRsp { dst: u8, offset: u32 },
    StoreRsp { src: u8, offset: u32 },
    MovqToXmm { dst_xmm: u8, src_gpr: u8 },
    MovqToGpr { dst_gpr: u8, src_xmm: u8 },
    AddSd { dst_xmm: u8, right_xmm: u8 },
    SubSd { dst_xmm: u8, right_xmm: u8 },
    MulSd { dst_xmm: u8, right_xmm: u8 },
    DivSd { dst_xmm: u8, right_xmm: u8 },
    RoundSdZero { dst_xmm: u8, src_xmm: u8 },
    UcomiSd { left_xmm: u8, right_xmm: u8 },
    CvttSd2Si { dst_gpr: u8, src_xmm: u8 },
    Ret,
}

/// Lowered virtual instruction prior to register allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum XLInst {
    Entry {
        dst: VReg,
        arg: u8,
    },
    Imm {
        dst: VReg,
        bits: u64,
    },
    Zero {
        dst: VReg,
    },
    Binary {
        op: Opcode,
        dst: VReg,
        left: VReg,
        right: VReg,
    },
    SpectreMask {
        dst: VReg,
        index: VReg,
        length: VReg,
    },
    FloatToInt {
        dst: VReg,
        src: VReg,
    },
    Ret {
        value: VReg,
    },
}

#[derive(Clone, Copy)]
enum RuleMatch {
    ImmZero,
    ImmAny,
    Binary(Opcode),
    Spectre,
    FloatToInt,
}

struct XRule {
    pattern: RuleMatch,
}

/// ISLE-style instruction-selection table for `x86-64`. Earlier rules win.
static X86_ISLE_RULES: &[XRule] = &[
    XRule {
        pattern: RuleMatch::ImmZero,
    },
    XRule {
        pattern: RuleMatch::ImmAny,
    },
    XRule {
        pattern: RuleMatch::Binary(Opcode::Add),
    },
    XRule {
        pattern: RuleMatch::Binary(Opcode::Sub),
    },
    XRule {
        pattern: RuleMatch::Binary(Opcode::Mul),
    },
    XRule {
        pattern: RuleMatch::Binary(Opcode::And),
    },
    XRule {
        pattern: RuleMatch::Binary(Opcode::Or),
    },
    XRule {
        pattern: RuleMatch::Binary(Opcode::Xor),
    },
    XRule {
        pattern: RuleMatch::Binary(Opcode::Shl),
    },
    XRule {
        pattern: RuleMatch::Binary(Opcode::Shr),
    },
    XRule {
        pattern: RuleMatch::Binary(Opcode::FAdd),
    },
    XRule {
        pattern: RuleMatch::Binary(Opcode::FSub),
    },
    XRule {
        pattern: RuleMatch::Binary(Opcode::FMul),
    },
    XRule {
        pattern: RuleMatch::Binary(Opcode::FDiv),
    },
    XRule {
        pattern: RuleMatch::Binary(Opcode::FRem),
    },
    XRule {
        pattern: RuleMatch::FloatToInt,
    },
    XRule {
        pattern: RuleMatch::Spectre,
    },
];

/// Runs `x86-64` instruction selection, System V AMD64 register allocation, and
/// binary encoding on an already-saturated, Spectre-masked, blinded schedule.
pub(crate) fn compile_scheduled(program: &Scheduled) -> Result<Vec<u8>, CodegenError> {
    let lowered = lower(program)?;
    let machine = allocate(&lowered, program.fixed.len())?;
    encode(&machine)
}

fn lower(program: &Scheduled) -> Result<Vec<XLInst>, CodegenError> {
    let mut out = Vec::new();
    let mut entries = Vec::new();
    for (index, pinned) in program.fixed.iter().enumerate() {
        let Some(arg) = pinned else { continue };
        let raw = u16::try_from(index).map_err(|_| CodegenError::TooManyValues)?;
        entries.push((*arg, VReg(raw)));
    }
    entries.sort_by_key(|(arg, _)| *arg);
    for (arg, dst) in entries {
        out.push(XLInst::Entry { dst, arg });
    }
    for inst in &program.insts {
        let selected = select_inst(inst.dst, inst.op, inst.left, inst.right)?;
        out.push(selected);
    }
    out.push(XLInst::Ret { value: program.ret });
    Ok(out)
}

fn select_inst(
    dst: VReg,
    op: VOp,
    left: Option<VReg>,
    right: Option<VReg>,
) -> Result<XLInst, CodegenError> {
    for rule in X86_ISLE_RULES {
        match (rule.pattern, op) {
            (RuleMatch::ImmZero, VOp::Const(0) | VOp::Materialize(0)) => {
                return Ok(XLInst::Zero { dst });
            }
            (RuleMatch::ImmAny, VOp::Const(v) | VOp::Materialize(v)) => {
                return Ok(XLInst::Imm {
                    dst,
                    bits: v.cast_unsigned(),
                });
            }
            (RuleMatch::Binary(expected), VOp::Binary(actual)) if expected == actual => {
                let lhs = left.ok_or(CodegenError::BadArity { op: op.name() })?;
                let rhs = right.ok_or(CodegenError::BadArity { op: op.name() })?;
                return Ok(XLInst::Binary {
                    op: actual,
                    dst,
                    left: lhs,
                    right: rhs,
                });
            }
            (RuleMatch::FloatToInt, VOp::FloatToInt) => {
                let src = left.ok_or(CodegenError::BadArity { op: "float_to_int" })?;
                return Ok(XLInst::FloatToInt { dst, src });
            }
            (RuleMatch::Spectre, VOp::SpectreMask) => {
                let index = left.ok_or(CodegenError::BadArity { op: "spectre_mask" })?;
                let length = right.ok_or(CodegenError::BadArity { op: "spectre_mask" })?;
                return Ok(XLInst::SpectreMask { dst, index, length });
            }
            _ => {}
        }
    }
    Err(CodegenError::NoLoweringRule { op: op.name() })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Home {
    Reg(u8),
    Spill(u32),
}

fn inst_uses_def(inst: &XLInst) -> (Option<VReg>, [Option<VReg>; 2]) {
    match *inst {
        XLInst::Entry { dst, .. } | XLInst::Imm { dst, .. } | XLInst::Zero { dst } => {
            (Some(dst), [None, None])
        }
        XLInst::Binary {
            dst, left, right, ..
        }
        | XLInst::SpectreMask {
            dst,
            index: left,
            length: right,
        } => (Some(dst), [Some(left), Some(right)]),
        XLInst::FloatToInt { dst, src } => (Some(dst), [Some(src), None]),
        XLInst::Ret { value } => (None, [Some(value), None]),
    }
}

fn allocate(insts: &[XLInst], vreg_count: usize) -> Result<Vec<XInst>, CodegenError> {
    let mut live_sets: Vec<BTreeSet<VReg>> = vec![BTreeSet::new(); insts.len() + 1];
    for index in (0..insts.len()).rev() {
        let (def, uses) = inst_uses_def(&insts[index]);
        let mut live = live_sets[index + 1].clone();
        if let Some(d) = def {
            live.remove(&d);
        }
        for u in uses.into_iter().flatten() {
            live.insert(u);
        }
        live_sets[index] = live;
    }

    let mut adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); vreg_count];
    for (index, inst) in insts.iter().enumerate() {
        let (def, _) = inst_uses_def(inst);
        if let Some(d) = def {
            for &other in &live_sets[index + 1] {
                if other != d {
                    adj[d.index()].insert(other.index());
                    adj[other.index()].insert(d.index());
                }
            }
        }
    }
    for set in &live_sets {
        for &a in set {
            for &b in set {
                if a != b {
                    adj[a.index()].insert(b.index());
                }
            }
        }
    }

    let mut homes: Vec<Option<Home>> = vec![None; vreg_count];
    // Pre-color direct System V register arguments (0, 1, 2, 4, 5) to their
    // arrival registers (`RDI, RSI, RDX, R8, R9`) so zero moves are needed.
    for inst in insts {
        if let XLInst::Entry { dst, arg } = *inst {
            let preferred = match arg {
                0 => Some(RDI),
                1 => Some(RSI),
                2 => Some(RDX),
                4 => Some(R8),
                5 => Some(R9),
                _ => None,
            };
            if let Some(reg) = preferred {
                homes[dst.index()] = Some(Home::Reg(reg));
            }
        }
    }

    let mut spill_slots = 0_u32;
    for v in 0..vreg_count {
        if homes[v].is_some() {
            continue;
        }
        let mut forbidden = BTreeSet::new();
        for &nbr in &adj[v] {
            if let Some(Home::Reg(reg)) = homes[nbr] {
                forbidden.insert(reg);
            }
        }
        if let Some(&reg) = PALETTE.iter().find(|reg| !forbidden.contains(reg)) {
            homes[v] = Some(Home::Reg(reg));
        } else {
            let slot = spill_slots;
            spill_slots = spill_slots
                .checked_add(1)
                .ok_or(CodegenError::FrameTooLarge)?;
            homes[v] = Some(Home::Spill(slot));
        }
    }

    // Round spill frame up to a multiple of 16 bytes.
    let raw_bytes = spill_slots
        .checked_mul(8)
        .ok_or(CodegenError::FrameTooLarge)?;
    let frame_bytes = if raw_bytes == 0 {
        0
    } else {
        raw_bytes
            .div_ceil(16)
            .checked_mul(16)
            .ok_or(CodegenError::FrameTooLarge)?
    };

    let mut emit = Emitter {
        homes,
        frame_bytes,
        code: Vec::new(),
    };
    emit.emit_all(insts)?;
    Ok(emit.code)
}

struct Emitter {
    homes: Vec<Option<Home>>,
    frame_bytes: u32,
    code: Vec<XInst>,
}

impl Emitter {
    fn home(&self, vreg: VReg) -> Result<Home, CodegenError> {
        self.homes
            .get(vreg.index())
            .copied()
            .flatten()
            .ok_or(CodegenError::RegisterAllocation)
    }

    fn emit_all(&mut self, insts: &[XLInst]) -> Result<(), CodegenError> {
        if self.frame_bytes > 0 {
            self.code.push(XInst::SubRsp {
                bytes: self.frame_bytes,
            });
        }
        // Prologue: materialize System V AMD64 entry arguments cleanly without
        // overwriting any unread arrival register.
        let mut entries = Vec::new();
        let mut body_start = 0;
        for (idx, inst) in insts.iter().enumerate() {
            if let XLInst::Entry { dst, arg } = *inst {
                entries.push((arg, dst));
                body_start = idx + 1;
            } else {
                break;
            }
        }
        // Step 1: store any spilled register args (`0..6`) directly from their
        // arrival register before moving `arg 3` (`RCX`).
        for &(arg, dst) in &entries {
            if let Some(&src_reg) = SYSV_ARG_REGS.get(usize::from(arg))
                && let Home::Spill(slot) = self.home(dst)?
            {
                self.code.push(XInst::StoreRsp {
                    src: src_reg,
                    offset: slot * 8,
                });
            }
        }
        // Step 2: move `arg 3` from `RCX` into its colored palette register (if
        // not spilled); pre-colored `0, 1, 2, 4, 5` are already in place.
        for &(arg, dst) in &entries {
            if arg == 3
                && let Home::Reg(dst_reg) = self.home(dst)?
                && dst_reg != RCX
            {
                self.code.push(XInst::MovRR {
                    dst: dst_reg,
                    src: RCX,
                });
            }
        }
        // Step 3: load stack arguments `6` and `7` from `[rsp + frame + 8]` and
        // `[rsp + frame + 16]`.
        for &(arg, dst) in &entries {
            if arg >= 6 {
                let caller_disp = self
                    .frame_bytes
                    .checked_add(8 + u32::from(arg - 6) * 8)
                    .ok_or(CodegenError::FrameTooLarge)?;
                match self.home(dst)? {
                    Home::Reg(dst_reg) => {
                        self.code.push(XInst::LoadRsp {
                            dst: dst_reg,
                            offset: caller_disp,
                        });
                    }
                    Home::Spill(slot) => {
                        self.code.push(XInst::LoadRsp {
                            dst: R10,
                            offset: caller_disp,
                        });
                        self.code.push(XInst::StoreRsp {
                            src: R10,
                            offset: slot * 8,
                        });
                    }
                }
            }
        }

        for inst in &insts[body_start..] {
            self.emit_inst(*inst)?;
        }
        Ok(())
    }

    fn load_vreg(&mut self, vreg: VReg, scratch: u8) -> Result<u8, CodegenError> {
        match self.home(vreg)? {
            Home::Reg(reg) => Ok(reg),
            Home::Spill(slot) => {
                self.code.push(XInst::LoadRsp {
                    dst: scratch,
                    offset: slot * 8,
                });
                Ok(scratch)
            }
        }
    }

    fn dest_reg(&self, vreg: VReg) -> Result<u8, CodegenError> {
        match self.home(vreg)? {
            Home::Reg(reg) => Ok(reg),
            Home::Spill(_) => Ok(R10),
        }
    }

    fn commit_dest(&mut self, vreg: VReg, computed_reg: u8) -> Result<(), CodegenError> {
        match self.home(vreg)? {
            Home::Reg(reg) => {
                if reg != computed_reg {
                    self.code.push(XInst::MovRR {
                        dst: reg,
                        src: computed_reg,
                    });
                }
            }
            Home::Spill(slot) => {
                self.code.push(XInst::StoreRsp {
                    src: computed_reg,
                    offset: slot * 8,
                });
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn emit_inst(&mut self, inst: XLInst) -> Result<(), CodegenError> {
        match inst {
            XLInst::Entry { .. } => Err(CodegenError::Internal("late Entry in x86-64 stream")),
            XLInst::Zero { dst } => {
                let d = self.dest_reg(dst)?;
                self.code.push(XInst::XorRR { dst: d, right: d });
                self.commit_dest(dst, d)
            }
            XLInst::Imm { dst, bits } => {
                let d = self.dest_reg(dst)?;
                self.code.push(XInst::MovImm64 { dst: d, imm: bits });
                self.commit_dest(dst, d)
            }
            XLInst::Binary {
                op,
                dst,
                left,
                right,
            } => {
                if op.is_float() {
                    self.emit_float_binary(op, dst, left, right)
                } else {
                    self.emit_int_binary(op, dst, left, right)
                }
            }
            XLInst::SpectreMask { dst, index, length } => {
                let idx_reg = self.load_vreg(index, R10)?;
                let len_reg = self.load_vreg(length, R11)?;
                self.code.push(XInst::XorRR {
                    dst: RCX,
                    right: RCX,
                });
                self.code.push(XInst::CmpRR {
                    left: idx_reg,
                    right: len_reg,
                });
                self.code.push(XInst::CmovCC {
                    cond: Cond::Below,
                    dst: RCX,
                    src: idx_reg,
                });
                self.code.push(XInst::Lfence);
                self.commit_dest(dst, RCX)
            }
            XLInst::FloatToInt { dst, src } => {
                let src_reg = self.load_vreg(src, R10)?;
                self.code.push(XInst::MovqToXmm {
                    dst_xmm: XMM0,
                    src_gpr: src_reg,
                });
                self.code.push(XInst::CvttSd2Si {
                    dst_gpr: RCX,
                    src_xmm: XMM0,
                });
                self.code.push(XInst::MovImm64 {
                    dst: R11,
                    imm: F64_TWO_POW_63_BITS,
                });
                self.code.push(XInst::MovqToXmm {
                    dst_xmm: XMM1,
                    src_gpr: R11,
                });
                self.code.push(XInst::MovImm64 {
                    dst: R11,
                    imm: i64::MAX.cast_unsigned(),
                });
                self.code.push(XInst::UcomiSd {
                    left_xmm: XMM0,
                    right_xmm: XMM1,
                });
                self.code.push(XInst::CmovCC {
                    cond: Cond::AboveEqual,
                    dst: RCX,
                    src: R11,
                });
                self.code.push(XInst::XorRR {
                    dst: R11,
                    right: R11,
                });
                self.code.push(XInst::UcomiSd {
                    left_xmm: XMM0,
                    right_xmm: XMM0,
                });
                self.code.push(XInst::CmovCC {
                    cond: Cond::Parity,
                    dst: RCX,
                    src: R11,
                });
                self.commit_dest(dst, RCX)
            }
            XLInst::Ret { value } => {
                let val_reg = self.load_vreg(value, RAX)?;
                if val_reg != RAX {
                    self.code.push(XInst::MovRR {
                        dst: RAX,
                        src: val_reg,
                    });
                }
                if self.frame_bytes > 0 {
                    self.code.push(XInst::AddRsp {
                        bytes: self.frame_bytes,
                    });
                }
                self.code.push(XInst::Ret);
                Ok(())
            }
        }
    }

    fn emit_int_binary(
        &mut self,
        op: Opcode,
        dst: VReg,
        left: VReg,
        right: VReg,
    ) -> Result<(), CodegenError> {
        let lhs = self.load_vreg(left, R10)?;
        let rhs = self.load_vreg(right, R11)?;
        if matches!(op, Opcode::Shl | Opcode::Shr) {
            // Copy `lhs` to `R10` first if `lhs == RCX`, then load count into `RCX`.
            if R10 != lhs {
                self.code.push(XInst::MovRR { dst: R10, src: lhs });
            }
            if rhs != RCX {
                self.code.push(XInst::MovRR { dst: RCX, src: rhs });
            }
            match op {
                Opcode::Shl => self.code.push(XInst::ShlCl { dst: R10 }),
                Opcode::Shr => self.code.push(XInst::ShrCl { dst: R10 }),
                _ => {}
            }
            return self.commit_dest(dst, R10);
        }
        // Compute in `RCX` (always unallocated scratch) so two-address x86-64
        // ops never clobber `rhs` when `dst` aliases `right`.
        self.code.push(XInst::MovRR { dst: RCX, src: lhs });
        match op {
            Opcode::Add => self.code.push(XInst::AddRR {
                dst: RCX,
                right: rhs,
            }),
            Opcode::Sub => self.code.push(XInst::SubRR {
                dst: RCX,
                right: rhs,
            }),
            Opcode::Mul => self.code.push(XInst::ImulRR {
                dst: RCX,
                right: rhs,
            }),
            Opcode::And => self.code.push(XInst::AndRR {
                dst: RCX,
                right: rhs,
            }),
            Opcode::Or => self.code.push(XInst::OrRR {
                dst: RCX,
                right: rhs,
            }),
            Opcode::Xor => self.code.push(XInst::XorRR {
                dst: RCX,
                right: rhs,
            }),
            _ => return Err(CodegenError::Internal("unexpected integer opcode")),
        }
        self.commit_dest(dst, RCX)
    }

    fn emit_float_binary(
        &mut self,
        op: Opcode,
        dst: VReg,
        left: VReg,
        right: VReg,
    ) -> Result<(), CodegenError> {
        let lhs = self.load_vreg(left, R10)?;
        let rhs = self.load_vreg(right, R11)?;
        if op == Opcode::FRem {
            self.emit_frem(lhs, rhs);
            return self.commit_dest(dst, RCX);
        }
        self.code.push(XInst::MovqToXmm {
            dst_xmm: XMM0,
            src_gpr: lhs,
        });
        self.code.push(XInst::MovqToXmm {
            dst_xmm: XMM1,
            src_gpr: rhs,
        });
        match op {
            Opcode::FAdd => self.code.push(XInst::AddSd {
                dst_xmm: XMM0,
                right_xmm: XMM1,
            }),
            Opcode::FSub => self.code.push(XInst::SubSd {
                dst_xmm: XMM0,
                right_xmm: XMM1,
            }),
            Opcode::FMul => self.code.push(XInst::MulSd {
                dst_xmm: XMM0,
                right_xmm: XMM1,
            }),
            Opcode::FDiv => self.code.push(XInst::DivSd {
                dst_xmm: XMM0,
                right_xmm: XMM1,
            }),
            _ => return Err(CodegenError::Internal("unexpected float opcode")),
        }
        self.code.push(XInst::MovqToGpr {
            dst_gpr: RCX,
            src_xmm: XMM0,
        });
        self.commit_dest(dst, RCX)
    }

    /// Branchless IEEE-754 truncating remainder expansion matching `AArch64`
    /// `emit_remainder` and [`crate::ir::verify_remainders`].
    #[allow(clippy::too_many_lines)]
    fn emit_frem(&mut self, dividend_gpr: u8, divisor_gpr: u8) {
        // Save dividend in XMM0, divisor in XMM1, and compute raw `n - d * trunc(n / d)` in XMM2.
        self.code.push(XInst::MovqToXmm {
            dst_xmm: XMM0,
            src_gpr: dividend_gpr,
        });
        self.code.push(XInst::MovqToXmm {
            dst_xmm: XMM1,
            src_gpr: divisor_gpr,
        });
        self.code.push(XInst::MovqToXmm {
            dst_xmm: XMM2,
            src_gpr: dividend_gpr,
        });
        self.code.push(XInst::DivSd {
            dst_xmm: XMM2,
            right_xmm: XMM1,
        });
        self.code.push(XInst::RoundSdZero {
            dst_xmm: XMM2,
            src_xmm: XMM2,
        });
        self.code.push(XInst::MulSd {
            dst_xmm: XMM2,
            right_xmm: XMM1,
        });
        self.code.push(XInst::MovqToXmm {
            dst_xmm: XMM3,
            src_gpr: dividend_gpr,
        });
        self.code.push(XInst::SubSd {
            dst_xmm: XMM3,
            right_xmm: XMM2,
        });

        // If `divisor` is ±Infinity (`(d << 1) == 0xFFE0_0000_0000_0000`) AND
        // `dividend` is finite (`(n << 1) < 0xFFE0_0000_0000_0000`), choose `dividend`.
        self.code.push(XInst::MovqToGpr {
            dst_gpr: R10,
            src_xmm: XMM1,
        });
        self.code.push(XInst::AddRR {
            dst: R10,
            right: R10,
        });
        self.code.push(XInst::MovImm64 {
            dst: R11,
            imm: F64_INF_SHIFTED,
        });
        self.code.push(XInst::XorRR {
            dst: RCX,
            right: RCX,
        });
        self.code.push(XInst::CmpRR {
            left: R10,
            right: R11,
        });
        self.code.push(XInst::CmovCC {
            cond: Cond::Equal,
            dst: RCX,
            src: R11,
        });
        self.code.push(XInst::MovqToXmm {
            dst_xmm: XMM4,
            src_gpr: RCX,
        });

        self.code.push(XInst::MovqToGpr {
            dst_gpr: R10,
            src_xmm: XMM0,
        });
        self.code.push(XInst::AddRR {
            dst: R10,
            right: R10,
        });
        self.code.push(XInst::XorRR {
            dst: RCX,
            right: RCX,
        });
        self.code.push(XInst::CmpRR {
            left: R10,
            right: R11,
        });
        self.code.push(XInst::CmovCC {
            cond: Cond::Below,
            dst: RCX,
            src: R11,
        });
        self.code.push(XInst::MovqToGpr {
            dst_gpr: R10,
            src_xmm: XMM4,
        });
        self.code.push(XInst::AndRR {
            dst: RCX,
            right: R10,
        });

        // `RCX != 0` iff finite dividend & infinite divisor; pick XMM0 vs XMM3.
        self.code.push(XInst::XorRR {
            dst: R11,
            right: R11,
        });
        self.code.push(XInst::CmpRR {
            left: RCX,
            right: R11,
        });
        self.code.push(XInst::MovqToGpr {
            dst_gpr: RCX,
            src_xmm: XMM3,
        });
        self.code.push(XInst::MovqToGpr {
            dst_gpr: R10,
            src_xmm: XMM0,
        });
        self.code.push(XInst::CmovCC {
            cond: Cond::NotEqual,
            dst: RCX,
            src: R10,
        });

        // Preserve dividend sign on a ±0 result (`(result << 1) == 0`).
        self.code.push(XInst::MovImm64 {
            dst: R11,
            imm: F64_SIGN_BIT,
        });
        self.code.push(XInst::AndRR {
            dst: R10,
            right: R11,
        });
        self.code.push(XInst::MovRR { dst: R11, src: RCX });
        self.code.push(XInst::AddRR {
            dst: R11,
            right: R11,
        });
        self.code.push(XInst::MovqToXmm {
            dst_xmm: XMM4,
            src_gpr: R10,
        });
        self.code.push(XInst::XorRR {
            dst: R10,
            right: R10,
        });
        self.code.push(XInst::CmpRR {
            left: R11,
            right: R10,
        });
        self.code.push(XInst::MovqToGpr {
            dst_gpr: R10,
            src_xmm: XMM4,
        });
        self.code.push(XInst::CmovCC {
            cond: Cond::Equal,
            dst: RCX,
            src: R10,
        });
    }
}

const fn rex_w(r: u8, b: u8) -> u8 {
    0x48 | (((r >> 3) & 1) << 2) | ((b >> 3) & 1)
}

const fn modrm_reg(reg: u8, rm: u8) -> u8 {
    0xC0 | ((reg & 7) << 3) | (rm & 7)
}

fn check_gpr(reg: u8) -> Result<(), CodegenError> {
    if reg < 16 {
        Ok(())
    } else {
        Err(CodegenError::Encode)
    }
}

fn check_xmm(reg: u8) -> Result<(), CodegenError> {
    if reg < 8 {
        Ok(())
    } else {
        Err(CodegenError::Encode)
    }
}

/// Encodes physical `x86-64` instructions to raw machine bytes.
#[allow(clippy::too_many_lines)]
pub(crate) fn encode(insts: &[XInst]) -> Result<Vec<u8>, CodegenError> {
    let mut out = Vec::with_capacity(insts.len() * 5);
    for &inst in insts {
        match inst {
            XInst::MovImm64 { dst, imm } => {
                check_gpr(dst)?;
                out.push(rex_w(0, dst));
                out.push(0xB8 + (dst & 7));
                out.extend_from_slice(&imm.to_le_bytes());
            }
            XInst::MovRR { dst, src } => {
                check_gpr(dst)?;
                check_gpr(src)?;
                out.extend_from_slice(&[rex_w(src, dst), 0x89, modrm_reg(src, dst)]);
            }
            XInst::AddRR { dst, right } => {
                check_gpr(dst)?;
                check_gpr(right)?;
                out.extend_from_slice(&[rex_w(right, dst), 0x01, modrm_reg(right, dst)]);
            }
            XInst::SubRR { dst, right } => {
                check_gpr(dst)?;
                check_gpr(right)?;
                out.extend_from_slice(&[rex_w(right, dst), 0x29, modrm_reg(right, dst)]);
            }
            XInst::AndRR { dst, right } => {
                check_gpr(dst)?;
                check_gpr(right)?;
                out.extend_from_slice(&[rex_w(right, dst), 0x21, modrm_reg(right, dst)]);
            }
            XInst::OrRR { dst, right } => {
                check_gpr(dst)?;
                check_gpr(right)?;
                out.extend_from_slice(&[rex_w(right, dst), 0x09, modrm_reg(right, dst)]);
            }
            XInst::XorRR { dst, right } => {
                check_gpr(dst)?;
                check_gpr(right)?;
                out.extend_from_slice(&[rex_w(right, dst), 0x31, modrm_reg(right, dst)]);
            }
            XInst::ImulRR { dst, right } => {
                check_gpr(dst)?;
                check_gpr(right)?;
                out.extend_from_slice(&[rex_w(dst, right), 0x0F, 0xAF, modrm_reg(dst, right)]);
            }
            XInst::ShlCl { dst } => {
                check_gpr(dst)?;
                out.extend_from_slice(&[rex_w(0, dst), 0xD3, modrm_reg(4, dst)]);
            }
            XInst::ShrCl { dst } => {
                check_gpr(dst)?;
                out.extend_from_slice(&[rex_w(0, dst), 0xD3, modrm_reg(5, dst)]);
            }
            XInst::CmpRR { left, right } => {
                check_gpr(left)?;
                check_gpr(right)?;
                out.extend_from_slice(&[rex_w(right, left), 0x39, modrm_reg(right, left)]);
            }
            XInst::CmovCC { cond, dst, src } => {
                check_gpr(dst)?;
                check_gpr(src)?;
                out.extend_from_slice(&[
                    rex_w(dst, src),
                    0x0F,
                    cond.opcode_byte(),
                    modrm_reg(dst, src),
                ]);
            }
            XInst::Lfence => out.extend_from_slice(&[0x0F, 0xAE, 0xE8]),
            XInst::SubRsp { bytes } => {
                if i32::try_from(bytes).is_err() {
                    return Err(CodegenError::FrameTooLarge);
                }
                out.extend_from_slice(&[0x48, 0x81, 0xEC]);
                out.extend_from_slice(&bytes.to_le_bytes());
            }
            XInst::AddRsp { bytes } => {
                if i32::try_from(bytes).is_err() {
                    return Err(CodegenError::FrameTooLarge);
                }
                out.extend_from_slice(&[0x48, 0x81, 0xC4]);
                out.extend_from_slice(&bytes.to_le_bytes());
            }
            XInst::LoadRsp { dst, offset } => {
                check_gpr(dst)?;
                if i32::try_from(offset).is_err() {
                    return Err(CodegenError::FrameTooLarge);
                }
                out.extend_from_slice(&[rex_w(dst, RSP), 0x8B, 0x84 | ((dst & 7) << 3), 0x24]);
                out.extend_from_slice(&offset.to_le_bytes());
            }
            XInst::StoreRsp { src, offset } => {
                check_gpr(src)?;
                if i32::try_from(offset).is_err() {
                    return Err(CodegenError::FrameTooLarge);
                }
                out.extend_from_slice(&[rex_w(src, RSP), 0x89, 0x84 | ((src & 7) << 3), 0x24]);
                out.extend_from_slice(&offset.to_le_bytes());
            }
            XInst::MovqToXmm { dst_xmm, src_gpr } => {
                check_xmm(dst_xmm)?;
                check_gpr(src_gpr)?;
                out.extend_from_slice(&[
                    0x66,
                    rex_w(dst_xmm, src_gpr),
                    0x0F,
                    0x6E,
                    modrm_reg(dst_xmm, src_gpr),
                ]);
            }
            XInst::MovqToGpr { dst_gpr, src_xmm } => {
                check_gpr(dst_gpr)?;
                check_xmm(src_xmm)?;
                out.extend_from_slice(&[
                    0x66,
                    rex_w(src_xmm, dst_gpr),
                    0x0F,
                    0x7E,
                    modrm_reg(src_xmm, dst_gpr),
                ]);
            }
            XInst::AddSd { dst_xmm, right_xmm } => {
                check_xmm(dst_xmm)?;
                check_xmm(right_xmm)?;
                out.extend_from_slice(&[0xF2, 0x0F, 0x58, modrm_reg(dst_xmm, right_xmm)]);
            }
            XInst::SubSd { dst_xmm, right_xmm } => {
                check_xmm(dst_xmm)?;
                check_xmm(right_xmm)?;
                out.extend_from_slice(&[0xF2, 0x0F, 0x5C, modrm_reg(dst_xmm, right_xmm)]);
            }
            XInst::MulSd { dst_xmm, right_xmm } => {
                check_xmm(dst_xmm)?;
                check_xmm(right_xmm)?;
                out.extend_from_slice(&[0xF2, 0x0F, 0x59, modrm_reg(dst_xmm, right_xmm)]);
            }
            XInst::DivSd { dst_xmm, right_xmm } => {
                check_xmm(dst_xmm)?;
                check_xmm(right_xmm)?;
                out.extend_from_slice(&[0xF2, 0x0F, 0x5E, modrm_reg(dst_xmm, right_xmm)]);
            }
            XInst::RoundSdZero { dst_xmm, src_xmm } => {
                check_xmm(dst_xmm)?;
                check_xmm(src_xmm)?;
                out.extend_from_slice(&[0x66, 0x0F, 0x3A, 0x0B, modrm_reg(dst_xmm, src_xmm), 0x03]);
            }
            XInst::UcomiSd {
                left_xmm,
                right_xmm,
            } => {
                check_xmm(left_xmm)?;
                check_xmm(right_xmm)?;
                out.extend_from_slice(&[0x66, 0x0F, 0x2E, modrm_reg(left_xmm, right_xmm)]);
            }
            XInst::CvttSd2Si { dst_gpr, src_xmm } => {
                check_gpr(dst_gpr)?;
                check_xmm(src_xmm)?;
                out.extend_from_slice(&[
                    0xF2,
                    rex_w(dst_gpr, src_xmm),
                    0x0F,
                    0x2C,
                    modrm_reg(dst_gpr, src_xmm),
                ]);
            }
            XInst::Ret => out.push(0xC3),
        }
    }
    Ok(out)
}

/// Decodes a byte slice emitted by [`encode`] back into [`XInst`] values.
#[allow(clippy::too_many_lines)]
pub(crate) fn decode_all(bytes: &[u8]) -> Result<Vec<XInst>, CodegenError> {
    if bytes.is_empty() {
        return Err(CodegenError::TruncatedCode);
    }
    let mut insts = Vec::new();
    let mut cursor = 0;
    while cursor < bytes.len() {
        let first = bytes[cursor];
        if first == 0xC3 {
            insts.push(XInst::Ret);
            cursor += 1;
            continue;
        }
        if bytes.get(cursor..cursor + 3) == Some(&[0x0F, 0xAE, 0xE8]) {
            insts.push(XInst::Lfence);
            cursor += 3;
            continue;
        }
        if first == 0x66 {
            let (inst, consumed) = decode_66(&bytes[cursor..])?;
            insts.push(inst);
            cursor += consumed;
            continue;
        }
        if first == 0xF2 {
            let (inst, consumed) = decode_f2(&bytes[cursor..])?;
            insts.push(inst);
            cursor += consumed;
            continue;
        }
        if first & 0xF8 == 0x48 {
            let (inst, consumed) = decode_rex(&bytes[cursor..])?;
            insts.push(inst);
            cursor += consumed;
            continue;
        }
        return Err(CodegenError::UnknownInstruction {
            word: u32::from(first),
        });
    }
    Ok(insts)
}

fn decode_reg_modrm(rex: u8, modrm: u8) -> Result<(u8, u8), CodegenError> {
    if modrm & 0xC0 != 0xC0 {
        return Err(CodegenError::UnknownInstruction {
            word: u32::from(modrm),
        });
    }
    let r_hi = ((rex >> 2) & 1) << 3;
    let b_hi = (rex & 1) << 3;
    let reg = r_hi | ((modrm >> 3) & 7);
    let rm = b_hi | (modrm & 7);
    Ok((reg, rm))
}

fn decode_66(slice: &[u8]) -> Result<(XInst, usize), CodegenError> {
    if slice.len() >= 6
        && slice[1] == 0x0F
        && slice[2] == 0x3A
        && slice[3] == 0x0B
        && slice[5] == 0x03
    {
        let (dst_xmm, src_xmm) = decode_reg_modrm(0x48, slice[4])?;
        return Ok((XInst::RoundSdZero { dst_xmm, src_xmm }, 6));
    }
    if slice.len() >= 4 && slice[1] == 0x0F && slice[2] == 0x2E {
        let (left_xmm, right_xmm) = decode_reg_modrm(0x48, slice[3])?;
        return Ok((
            XInst::UcomiSd {
                left_xmm,
                right_xmm,
            },
            4,
        ));
    }
    if slice.len() >= 5 && (slice[1] & 0xF8 == 0x48) && slice[2] == 0x0F {
        let (reg, rm) = decode_reg_modrm(slice[1], slice[4])?;
        return match slice[3] {
            0x6E => Ok((
                XInst::MovqToXmm {
                    dst_xmm: reg,
                    src_gpr: rm,
                },
                5,
            )),
            0x7E => Ok((
                XInst::MovqToGpr {
                    dst_gpr: rm,
                    src_xmm: reg,
                },
                5,
            )),
            other => Err(CodegenError::UnknownInstruction {
                word: u32::from(other),
            }),
        };
    }
    Err(CodegenError::TruncatedCode)
}

fn decode_f2(slice: &[u8]) -> Result<(XInst, usize), CodegenError> {
    if slice.len() >= 5 && (slice[1] & 0xF8 == 0x48) && slice[2] == 0x0F && slice[3] == 0x2C {
        let (dst_gpr, src_xmm) = decode_reg_modrm(slice[1], slice[4])?;
        return Ok((XInst::CvttSd2Si { dst_gpr, src_xmm }, 5));
    }
    if slice.len() >= 4 && slice[1] == 0x0F {
        let (dst_xmm, right_xmm) = decode_reg_modrm(0x48, slice[3])?;
        return match slice[2] {
            0x58 => Ok((XInst::AddSd { dst_xmm, right_xmm }, 4)),
            0x5C => Ok((XInst::SubSd { dst_xmm, right_xmm }, 4)),
            0x59 => Ok((XInst::MulSd { dst_xmm, right_xmm }, 4)),
            0x5E => Ok((XInst::DivSd { dst_xmm, right_xmm }, 4)),
            other => Err(CodegenError::UnknownInstruction {
                word: u32::from(other),
            }),
        };
    }
    Err(CodegenError::TruncatedCode)
}

#[allow(clippy::too_many_lines)]
fn decode_rex(slice: &[u8]) -> Result<(XInst, usize), CodegenError> {
    let rex = slice[0];
    let op = *slice.get(1).ok_or(CodegenError::TruncatedCode)?;
    if (0xB8..=0xBF).contains(&op) {
        let imm_bytes: [u8; 8] = slice
            .get(2..10)
            .ok_or(CodegenError::TruncatedCode)?
            .try_into()
            .map_err(|_| CodegenError::TruncatedCode)?;
        let dst = ((rex & 1) << 3) | (op - 0xB8);
        return Ok((
            XInst::MovImm64 {
                dst,
                imm: u64::from_le_bytes(imm_bytes),
            },
            10,
        ));
    }
    if rex == 0x48 && op == 0x81 {
        let modrm = *slice.get(2).ok_or(CodegenError::TruncatedCode)?;
        let imm_bytes: [u8; 4] = slice
            .get(3..7)
            .ok_or(CodegenError::TruncatedCode)?
            .try_into()
            .map_err(|_| CodegenError::TruncatedCode)?;
        let bytes = u32::from_le_bytes(imm_bytes);
        return match modrm {
            0xEC => Ok((XInst::SubRsp { bytes }, 7)),
            0xC4 => Ok((XInst::AddRsp { bytes }, 7)),
            other => Err(CodegenError::UnknownInstruction {
                word: u32::from(other),
            }),
        };
    }
    if matches!(op, 0x8B | 0x89)
        && slice.get(2).is_some_and(|modrm| modrm & 0xC7 == 0x84)
        && slice.get(3) == Some(&0x24)
    {
        let modrm = slice[2];
        let disp_bytes: [u8; 4] = slice
            .get(4..8)
            .ok_or(CodegenError::TruncatedCode)?
            .try_into()
            .map_err(|_| CodegenError::TruncatedCode)?;
        let reg = (((rex >> 2) & 1) << 3) | ((modrm >> 3) & 7);
        let offset = u32::from_le_bytes(disp_bytes);
        return if op == 0x8B {
            Ok((XInst::LoadRsp { dst: reg, offset }, 8))
        } else {
            Ok((XInst::StoreRsp { src: reg, offset }, 8))
        };
    }
    if op == 0x0F {
        let op2 = *slice.get(2).ok_or(CodegenError::TruncatedCode)?;
        let modrm = *slice.get(3).ok_or(CodegenError::TruncatedCode)?;
        let (reg, rm) = decode_reg_modrm(rex, modrm)?;
        if op2 == 0xAF {
            return Ok((
                XInst::ImulRR {
                    dst: reg,
                    right: rm,
                },
                4,
            ));
        }
        if let Some(cond) = Cond::from_opcode_byte(op2) {
            return Ok((
                XInst::CmovCC {
                    cond,
                    dst: reg,
                    src: rm,
                },
                4,
            ));
        }
        return Err(CodegenError::UnknownInstruction {
            word: u32::from(op2),
        });
    }
    let modrm = *slice.get(2).ok_or(CodegenError::TruncatedCode)?;
    let (reg, rm) = decode_reg_modrm(rex, modrm)?;
    match op {
        0x89 => Ok((XInst::MovRR { dst: rm, src: reg }, 3)),
        0x01 => Ok((
            XInst::AddRR {
                dst: rm,
                right: reg,
            },
            3,
        )),
        0x29 => Ok((
            XInst::SubRR {
                dst: rm,
                right: reg,
            },
            3,
        )),
        0x21 => Ok((
            XInst::AndRR {
                dst: rm,
                right: reg,
            },
            3,
        )),
        0x09 => Ok((
            XInst::OrRR {
                dst: rm,
                right: reg,
            },
            3,
        )),
        0x31 => Ok((
            XInst::XorRR {
                dst: rm,
                right: reg,
            },
            3,
        )),
        0x39 => Ok((
            XInst::CmpRR {
                left: rm,
                right: reg,
            },
            3,
        )),
        0xD3 if reg == 4 => Ok((XInst::ShlCl { dst: rm }, 3)),
        0xD3 if reg == 5 => Ok((XInst::ShrCl { dst: rm }, 3)),
        _ => Err(CodegenError::UnknownInstruction {
            word: u32::from(op),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{XInst, XLInst, allocate, decode_all, encode};
    use crate::error::CodegenError;
    use crate::ir::Opcode;
    use crate::program::VReg;
    use crate::x86_64_emu::run;

    #[test]
    fn sysv_eight_arguments_read_registers_and_caller_stack() -> Result<(), CodegenError> {
        let mut insts = Vec::new();
        for idx in 0..8_u8 {
            insts.push(XLInst::Entry {
                dst: VReg(u16::from(idx)),
                arg: idx,
            });
        }
        let mut acc = VReg(0);
        let mut next = 8_u16;
        for idx in 1..8_u16 {
            let dst = VReg(next);
            next += 1;
            insts.push(XLInst::Binary {
                op: Opcode::Add,
                dst,
                left: acc,
                right: VReg(idx),
            });
            acc = dst;
        }
        insts.push(XLInst::Ret { value: acc });
        let machine = allocate(&insts, usize::from(next))?;
        let bytes = encode(&machine)?;
        let args = [11_u64, 22, 33, 44, 55, 66, 770, 880];
        assert_eq!(run(&bytes, &args)?, args.iter().sum::<u64>());
        Ok(())
    }

    #[test]
    fn high_pressure_values_spill_to_16_byte_aligned_rsp_frame() -> Result<(), CodegenError> {
        let count = 16_u16;
        let mut insts = Vec::new();
        for idx in 0..count {
            insts.push(XLInst::Imm {
                dst: VReg(idx),
                bits: u64::from(idx + 1) * 0x0101_0101_0101_0101,
            });
        }
        let mut acc = VReg(0);
        let mut next = count;
        for idx in 1..count {
            let dst = VReg(next);
            next += 1;
            insts.push(XLInst::Binary {
                op: Opcode::Xor,
                dst,
                left: acc,
                right: VReg(idx),
            });
            acc = dst;
        }
        insts.push(XLInst::Ret { value: acc });
        let machine = allocate(&insts, usize::from(next))?;
        let bytes = encode(&machine)?;
        let decoded = decode_all(&bytes)?;
        assert!(
            decoded
                .iter()
                .any(|i| matches!(i, XInst::SubRsp { bytes } if bytes % 16 == 0))
        );
        assert!(decoded.iter().any(|i| matches!(i, XInst::StoreRsp { .. })));
        assert!(decoded.iter().any(|i| matches!(i, XInst::LoadRsp { .. })));
        assert!(
            decoded
                .iter()
                .any(|i| matches!(i, XInst::AddRsp { bytes } if bytes % 16 == 0))
        );
        let expected =
            (1..=u64::from(count)).fold(0_u64, |xor, v| xor ^ (v * 0x0101_0101_0101_0101));
        assert_eq!(run(&bytes, &[])?, expected);
        Ok(())
    }

    #[test]
    fn float_to_int_matches_arm64_fcvtzs_on_non_finite_and_boundary_inputs()
    -> Result<(), CodegenError> {
        let insts = [
            XLInst::Entry {
                dst: VReg(0),
                arg: 0,
            },
            XLInst::FloatToInt {
                dst: VReg(1),
                src: VReg(0),
            },
            XLInst::Ret { value: VReg(1) },
        ];
        let bytes = encode(&allocate(&insts, 2)?)?;
        let cases: &[(f64, i64)] = &[
            (f64::NAN, 0),
            (f64::INFINITY, i64::MAX),
            (f64::NEG_INFINITY, i64::MIN),
            (9_223_372_036_854_775_808.0, i64::MAX),
            (-9_223_372_036_854_775_808.0, i64::MIN),
            (-0.0, 0),
            (42.9, 42),
            (-42.9, -42),
        ];
        for &(input, expected) in cases {
            assert_eq!(run(&bytes, &[input.to_bits()])?, expected.cast_unsigned());
        }
        Ok(())
    }
}
