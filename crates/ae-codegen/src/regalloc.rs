//! Graph-coloring register allocation for the lowered straight-line program.
//!
//! `x0` through `x13` are the palette. `x14` and `x15` are scratches used only
//! while a spilled operand is reloaded for one instruction. Spills live in the
//! frame allocated by `sub sp`, which is restored before `ret`.

use std::collections::BTreeSet;

use crate::arm64::{ArithImm, COND_EQ, COND_LO, COND_NE, PInst, XZR, fits_arith_imm};
use crate::error::CodegenError;
use crate::ir::Opcode;
use crate::lower::{LInst, operands};
use crate::program::VReg;

const PALETTE: usize = 14;
const SCRATCH_A: u8 = 14;
const SCRATCH_B: u8 = 15;
/// Caller-saved scalar doubles. `d8`–`d15` are callee-saved and stay untouched.
const FP_A: u8 = 30;
const FP_B: u8 = 31;
/// Extra caller-saved doubles used only while expanding remainder.
const FP_RAW: u8 = 29;
const FP_PARK: u8 = 28;
const FP_MARK: u8 = 27;
/// `(±Infinity) << 1`, held in the top move-wide lane.
const INF_SHIFT_LANE: u16 = 0xFFE0;
/// Sign bit of a binary64 value, held in the top move-wide lane.
const SIGN_LANE: u16 = 0x8000;

/// Colors `insts` and expands spills into `sp`-relative loads and stores.
pub(crate) fn allocate(insts: &[LInst]) -> Result<Vec<PInst>, CodegenError> {
    let count = span(insts);
    let edges = interfere(insts, count)?;
    let pinned = precolor(insts, count)?;
    let assignment = assign_colors(count, &edges, pinned)?;
    let referenced = referenced(insts, count);
    let (slot, frame) = spill_slots(&assignment, &referenced)?;
    let mut emitter = Emitter {
        assignment,
        slot,
        frame,
        code: Vec::new(),
    };
    emitter.emit_all(insts)
}

fn span(insts: &[LInst]) -> usize {
    let mut max = 0_usize;
    for inst in insts {
        let ops = operands(inst);
        for reg in ops.def.into_iter().chain(ops.uses.into_iter().flatten()) {
            max = max.max(reg.index().saturating_add(1));
        }
    }
    max
}

fn reg_index(reg: VReg, count: usize) -> Result<usize, CodegenError> {
    let index = reg.index();
    if index >= count {
        return Err(CodegenError::RegisterAllocation);
    }
    Ok(index)
}

fn interfere(insts: &[LInst], count: usize) -> Result<Vec<BTreeSet<usize>>, CodegenError> {
    let mut edges = vec![BTreeSet::new(); count];
    let mut live = vec![false; count];
    for inst in insts.iter().rev() {
        let ops = operands(inst);
        if let Some(defined) = ops.def {
            let defined = reg_index(defined, count)?;
            for (other, alive) in live.iter().copied().enumerate() {
                if alive {
                    link(&mut edges, defined, other);
                }
            }
            if let Some(flag) = live.get_mut(defined) {
                *flag = false;
            }
        }
        for used in ops.uses.into_iter().flatten() {
            let used = reg_index(used, count)?;
            if let Some(flag) = live.get_mut(used) {
                *flag = true;
            }
        }
    }
    Ok(edges)
}

fn link(edges: &mut [BTreeSet<usize>], left: usize, right: usize) {
    if left == right {
        return;
    }
    if let Some(row) = edges.get_mut(left) {
        row.insert(right);
    }
    if let Some(row) = edges.get_mut(right) {
        row.insert(left);
    }
}

fn precolor(insts: &[LInst], count: usize) -> Result<Vec<Option<u8>>, CodegenError> {
    let mut color = vec![None; count];
    for inst in insts {
        let LInst::Entry { dst, arg } = *inst else {
            continue;
        };
        if usize::from(arg) >= PALETTE {
            return Err(CodegenError::RegisterAllocation);
        }
        let index = reg_index(dst, count)?;
        let slot = color
            .get_mut(index)
            .ok_or(CodegenError::RegisterAllocation)?;
        if let Some(existing) = *slot
            && existing != arg
        {
            return Err(CodegenError::RegisterAllocation);
        }
        *slot = Some(arg);
    }
    Ok(color)
}

fn assign_colors(
    count: usize,
    edges: &[BTreeSet<usize>],
    mut color: Vec<Option<u8>>,
) -> Result<Vec<Option<u8>>, CodegenError> {
    let pinned: Vec<bool> = color.iter().map(Option::is_some).collect();
    let mut remaining: BTreeSet<usize> = (0..count).filter(|node| !pinned[*node]).collect();
    let mut stack = Vec::new();
    while !remaining.is_empty() {
        let Some(node) = pop_next(&remaining, edges, &pinned) else {
            break;
        };
        remaining.remove(&node);
        stack.push(node);
    }
    while let Some(node) = stack.pop() {
        let mut taken = [false; PALETTE];
        if let Some(neighbors) = edges.get(node) {
            for neighbor in neighbors {
                let Some(chosen) = color.get(*neighbor).copied().flatten() else {
                    continue;
                };
                if let Some(flag) = taken.get_mut(usize::from(chosen)) {
                    *flag = true;
                }
            }
        }
        let Some(open) = taken.iter().position(|used| !*used) else {
            if let Some(slot) = color.get_mut(node) {
                *slot = None;
            }
            continue;
        };
        let chosen = u8::try_from(open).map_err(|_| CodegenError::RegisterAllocation)?;
        let slot = color
            .get_mut(node)
            .ok_or(CodegenError::RegisterAllocation)?;
        *slot = Some(chosen);
    }
    for node in 0..count {
        let Some(chosen) = color.get(node).copied().flatten() else {
            continue;
        };
        let Some(neighbors) = edges.get(node) else {
            continue;
        };
        for neighbor in neighbors {
            if color.get(*neighbor).copied().flatten() == Some(chosen) {
                return Err(CodegenError::RegisterAllocation);
            }
        }
    }
    Ok(color)
}

fn pop_next(
    remaining: &BTreeSet<usize>,
    edges: &[BTreeSet<usize>],
    pinned: &[bool],
) -> Option<usize> {
    let low = remaining
        .iter()
        .copied()
        .find(|node| degree(*node, edges, remaining, pinned) < PALETTE);
    if let Some(node) = low {
        return Some(node);
    }
    remaining
        .iter()
        .copied()
        .max_by_key(|node| degree(*node, edges, remaining, pinned))
}

fn degree(
    node: usize,
    edges: &[BTreeSet<usize>],
    remaining: &BTreeSet<usize>,
    pinned: &[bool],
) -> usize {
    let Some(neighbors) = edges.get(node) else {
        return 0;
    };
    neighbors
        .iter()
        .filter(|other| remaining.contains(*other) || pinned.get(**other).copied().unwrap_or(false))
        .count()
}

fn referenced(insts: &[LInst], count: usize) -> Vec<bool> {
    let mut used = vec![false; count];
    for inst in insts {
        let ops = operands(inst);
        for reg in ops.def.into_iter().chain(ops.uses.into_iter().flatten()) {
            if let Some(flag) = used.get_mut(reg.index()) {
                *flag = true;
            }
        }
    }
    used
}

fn spill_slots(
    color: &[Option<u8>],
    used: &[bool],
) -> Result<(Vec<Option<u16>>, Option<ArithImm>), CodegenError> {
    let mut spilled = Vec::new();
    for (index, chosen) in color.iter().enumerate() {
        if chosen.is_none() && used.get(index).copied().unwrap_or(false) {
            spilled.push(index);
        }
    }
    let mut slot = vec![None; color.len()];
    for (index, spilled_at) in spilled.iter().copied().enumerate() {
        let byte = index.checked_mul(8).ok_or(CodegenError::FrameTooLarge)?;
        let offset = u16::try_from(byte).map_err(|_| CodegenError::FrameTooLarge)?;
        let cell = slot
            .get_mut(spilled_at)
            .ok_or(CodegenError::RegisterAllocation)?;
        *cell = Some(offset);
    }
    Ok((slot, frame_for(spilled.len())?))
}

fn frame_for(slots: usize) -> Result<Option<ArithImm>, CodegenError> {
    if slots == 0 {
        return Ok(None);
    }
    let bytes = slots.checked_mul(8).ok_or(CodegenError::FrameTooLarge)?;
    let aligned = bytes.checked_add(15).ok_or(CodegenError::FrameTooLarge)? & !15;
    let aligned = u16::try_from(aligned).map_err(|_| CodegenError::FrameTooLarge)?;
    let imm = fits_arith_imm(i64::from(aligned)).ok_or(CodegenError::FrameTooLarge)?;
    Ok(Some(imm))
}

enum Loc {
    Reg(u8),
    Slot(u16),
}

struct Emitter {
    assignment: Vec<Option<u8>>,
    slot: Vec<Option<u16>>,
    frame: Option<ArithImm>,
    code: Vec<PInst>,
}

impl Emitter {
    fn emit_all(&mut self, insts: &[LInst]) -> Result<Vec<PInst>, CodegenError> {
        if let Some(imm) = self.frame {
            self.code.push(PInst::SubSp { imm });
        }
        for inst in insts {
            self.emit(inst)?;
        }
        Ok(std::mem::take(&mut self.code))
    }

    fn emit(&mut self, inst: &LInst) -> Result<(), CodegenError> {
        match *inst {
            LInst::Entry { dst, arg } => self.emit_entry(dst, arg),
            LInst::Binary {
                op,
                dst,
                left,
                right,
            } => self.emit_binary(op, dst, left, right),
            LInst::AddImm { dst, left, imm } => self.emit_add_imm(dst, left, imm),
            LInst::SubImm { dst, left, imm } => self.emit_sub_imm(dst, left, imm),
            LInst::MovZ {
                dst,
                imm16,
                shift_hw,
            } => self.emit_movz(dst, imm16, shift_hw),
            LInst::MovK {
                dst,
                imm16,
                shift_hw,
            } => self.emit_movk(dst, imm16, shift_hw),
            LInst::MovXzr { dst } => self.emit_xzr(dst),
            LInst::Cmp { left, right } => self.emit_cmp(left, right),
            LInst::CselLo { dst, taken } => self.emit_csel(dst, taken),
            LInst::Csdb => {
                self.code.push(PInst::Csdb);
                Ok(())
            }
            LInst::Ret { value } => self.emit_ret(value),
            LInst::FloatToInt { dst, src } => self.emit_float_to_int(dst, src),
        }
    }

    fn emit_entry(&mut self, dst: VReg, arg: u8) -> Result<(), CodegenError> {
        match self.locate(dst)? {
            Loc::Reg(phys) if phys == arg => Ok(()),
            Loc::Reg(phys) => {
                self.code.push(PInst::MovReg {
                    dest: phys,
                    src: arg,
                });
                Ok(())
            }
            Loc::Slot(offset) => {
                self.code.push(PInst::StrSp {
                    src: arg,
                    byte_off: offset,
                });
                Ok(())
            }
        }
    }

    fn emit_binary(
        &mut self,
        op: Opcode,
        dst: VReg,
        left: VReg,
        right: VReg,
    ) -> Result<(), CodegenError> {
        if op.is_float() {
            return self.emit_float(op, dst, left, right);
        }
        let (left_phys, right_phys) = self.read_two(left, right)?;
        let phys = self.dest_phys(dst, &[(left, left_phys), (right, right_phys)])?;
        self.code
            .push(binary_inst(op, phys, left_phys, right_phys)?);
        self.store(dst, phys)
    }

    /// Float values stay in general registers as bit patterns. Each op copies
    /// them through caller-saved `d30`/`d31` and writes the bits back.
    fn emit_float(
        &mut self,
        op: Opcode,
        dst: VReg,
        left: VReg,
        right: VReg,
    ) -> Result<(), CodegenError> {
        let (left_phys, right_phys) = self.read_two(left, right)?;
        let phys = self.dest_phys(dst, &[(left, left_phys), (right, right_phys)])?;
        if op == Opcode::FRem {
            emit_remainder(&mut self.code, left_phys, right_phys, phys);
            return self.store(dst, phys);
        }
        self.code.push(PInst::FmovToD {
            dest: FP_A,
            src: left_phys,
        });
        self.code.push(PInst::FmovToD {
            dest: FP_B,
            src: right_phys,
        });
        let arith = match op {
            Opcode::FAdd => PInst::Fadd {
                dest: FP_A,
                left: FP_A,
                right: FP_B,
            },
            Opcode::FSub => PInst::Fsub {
                dest: FP_A,
                left: FP_A,
                right: FP_B,
            },
            Opcode::FMul => PInst::Fmul {
                dest: FP_A,
                left: FP_A,
                right: FP_B,
            },
            Opcode::FDiv => PInst::Fdiv {
                dest: FP_A,
                left: FP_A,
                right: FP_B,
            },
            Opcode::FRem => {
                return Err(CodegenError::Internal("remainder is expanded before match"));
            }
            Opcode::Add
            | Opcode::Sub
            | Opcode::Mul
            | Opcode::And
            | Opcode::Or
            | Opcode::Xor
            | Opcode::Shl
            | Opcode::Shr => {
                return Err(CodegenError::Internal("integer op in the float encoder"));
            }
        };
        self.code.push(arith);
        self.code.push(PInst::FmovToX {
            dest: phys,
            src: FP_A,
        });
        self.store(dst, phys)
    }

    fn emit_float_to_int(&mut self, dst: VReg, src: VReg) -> Result<(), CodegenError> {
        let mut reserved = Vec::new();
        let src_phys = self.read(src, &mut reserved)?;
        let phys = self.dest_phys(dst, &[(src, src_phys)])?;
        self.code.push(PInst::FmovToD {
            dest: FP_A,
            src: src_phys,
        });
        self.code.push(PInst::Fcvtzs {
            dest: phys,
            src: FP_A,
        });
        self.store(dst, phys)
    }

    fn emit_add_imm(&mut self, dst: VReg, left: VReg, imm: ArithImm) -> Result<(), CodegenError> {
        let mut reserved = Vec::new();
        let left_phys = self.read(left, &mut reserved)?;
        let phys = self.dest_phys(dst, &[(left, left_phys)])?;
        self.code.push(PInst::AddImm {
            dest: phys,
            left: left_phys,
            imm,
        });
        self.store(dst, phys)
    }

    fn emit_sub_imm(&mut self, dst: VReg, left: VReg, imm: ArithImm) -> Result<(), CodegenError> {
        let mut reserved = Vec::new();
        let left_phys = self.read(left, &mut reserved)?;
        let phys = self.dest_phys(dst, &[(left, left_phys)])?;
        self.code.push(PInst::SubImm {
            dest: phys,
            left: left_phys,
            imm,
        });
        self.store(dst, phys)
    }

    fn emit_movz(&mut self, dst: VReg, imm16: u16, shift_hw: u8) -> Result<(), CodegenError> {
        let phys = self.dest_phys(dst, &[])?;
        self.code.push(PInst::MovZ {
            dest: phys,
            imm16,
            shift_hw,
        });
        self.store(dst, phys)
    }

    fn emit_movk(&mut self, dst: VReg, imm16: u16, shift_hw: u8) -> Result<(), CodegenError> {
        let mut reserved = Vec::new();
        let current = self.read(dst, &mut reserved)?;
        let phys = self.dest_phys(dst, &[(dst, current)])?;
        self.code.push(PInst::MovK {
            dest: phys,
            imm16,
            shift_hw,
        });
        self.store(dst, phys)
    }

    fn emit_xzr(&mut self, dst: VReg) -> Result<(), CodegenError> {
        let phys = self.dest_phys(dst, &[])?;
        self.code.push(PInst::MovReg {
            dest: phys,
            src: XZR,
        });
        self.store(dst, phys)
    }

    fn emit_cmp(&mut self, left: VReg, right: VReg) -> Result<(), CodegenError> {
        let (left_phys, right_phys) = self.read_two(left, right)?;
        self.code.push(PInst::Cmp {
            left: left_phys,
            right: right_phys,
        });
        Ok(())
    }

    fn emit_csel(&mut self, dst: VReg, taken: VReg) -> Result<(), CodegenError> {
        let mut reserved = Vec::new();
        let taken_phys = self.read(taken, &mut reserved)?;
        let phys = self.dest_phys(dst, &[(taken, taken_phys)])?;
        self.code.push(PInst::Csel {
            dest: phys,
            left: taken_phys,
            right: XZR,
            cond: COND_LO,
        });
        self.store(dst, phys)
    }

    fn emit_ret(&mut self, value: VReg) -> Result<(), CodegenError> {
        let mut reserved = Vec::new();
        let phys = self.read(value, &mut reserved)?;
        if phys != 0 {
            self.code.push(PInst::MovReg { dest: 0, src: phys });
        }
        if let Some(imm) = self.frame {
            self.code.push(PInst::AddSp { imm });
        }
        self.code.push(PInst::Ret);
        Ok(())
    }

    fn read_two(&mut self, left: VReg, right: VReg) -> Result<(u8, u8), CodegenError> {
        let mut reserved = Vec::new();
        let left_phys = self.read(left, &mut reserved)?;
        let right_phys = if left == right {
            left_phys
        } else {
            self.read(right, &mut reserved)?
        };
        Ok((left_phys, right_phys))
    }

    fn read(&mut self, reg: VReg, reserved: &mut Vec<u8>) -> Result<u8, CodegenError> {
        match self.locate(reg)? {
            Loc::Reg(phys) => Ok(phys),
            Loc::Slot(offset) => {
                let scratch = free_scratch(reserved)?;
                self.code.push(PInst::LdrSp {
                    dest: scratch,
                    byte_off: offset,
                });
                reserved.push(scratch);
                Ok(scratch)
            }
        }
    }

    fn dest_phys(&self, dst: VReg, tied: &[(VReg, u8)]) -> Result<u8, CodegenError> {
        if let Loc::Reg(phys) = self.locate(dst)? {
            return Ok(phys);
        }
        for (reg, phys) in tied {
            if *reg == dst {
                return Ok(*phys);
            }
        }
        Ok(SCRATCH_A)
    }

    fn store(&mut self, dst: VReg, phys: u8) -> Result<(), CodegenError> {
        if let Loc::Slot(offset) = self.locate(dst)? {
            self.code.push(PInst::StrSp {
                src: phys,
                byte_off: offset,
            });
        }
        Ok(())
    }

    fn locate(&self, reg: VReg) -> Result<Loc, CodegenError> {
        let index = reg.index();
        if let Some(phys) = self.assignment.get(index).copied().flatten() {
            return Ok(Loc::Reg(phys));
        }
        if let Some(offset) = self.slot.get(index).copied().flatten() {
            return Ok(Loc::Slot(offset));
        }
        Err(CodegenError::RegisterAllocation)
    }
}

fn free_scratch(reserved: &[u8]) -> Result<u8, CodegenError> {
    if !reserved.contains(&SCRATCH_A) {
        return Ok(SCRATCH_A);
    }
    if !reserved.contains(&SCRATCH_B) {
        return Ok(SCRATCH_B);
    }
    Err(CodegenError::RegisterAllocation)
}

/// ECMAScript remainder. Arm64 has no `frem`.
///
/// The finite case is `fdiv`, `frintz` (toward zero), `fmul`, and `fsub`.
/// An infinite divisor selects a finite dividend. A zero result keeps the
/// dividend's sign. `x14` and `x15` are free after the operands are in `d30`
/// and `d31`, including when a spill reload used them.
///
/// This expansion is not exact for every operand pair, so `compile` proves the
/// pair first and reports [`CodegenError::InexactRemainder`] instead. The model
/// of this sequence is `ir::remainder_sequence`; keep the two in lockstep.
fn emit_remainder(code: &mut Vec<PInst>, dividend: u8, divisor: u8, dest: u8) {
    emit_raw_remainder(code, dividend, divisor);
    select_finite_over_infinite_divisor(code);
    apply_zero_sign(code, dest);
}

fn emit_raw_remainder(code: &mut Vec<PInst>, dividend: u8, divisor: u8) {
    code.push(PInst::FmovToD {
        dest: FP_A,
        src: dividend,
    });
    code.push(PInst::FmovToD {
        dest: FP_B,
        src: divisor,
    });
    code.push(PInst::Fdiv {
        dest: FP_RAW,
        left: FP_A,
        right: FP_B,
    });
    code.push(PInst::Frintz {
        dest: FP_RAW,
        src: FP_RAW,
    });
    code.push(PInst::Fmul {
        dest: FP_RAW,
        left: FP_B,
        right: FP_RAW,
    });
    code.push(PInst::Fsub {
        dest: FP_RAW,
        left: FP_A,
        right: FP_RAW,
    });
}

fn select_finite_over_infinite_divisor(code: &mut Vec<PInst>) {
    // `d` is ±∞ when `(bits << 1) == 0xffe0 << 48`.
    movz_hi(code, SCRATCH_A, INF_SHIFT_LANE);
    code.push(PInst::FmovToX {
        dest: SCRATCH_B,
        src: FP_B,
    });
    code.push(PInst::FmovToD {
        dest: FP_PARK,
        src: SCRATCH_A,
    });
    code.push(PInst::MovZ {
        dest: SCRATCH_A,
        imm16: 1,
        shift_hw: 0,
    });
    code.push(PInst::Lsl {
        dest: SCRATCH_B,
        left: SCRATCH_B,
        right: SCRATCH_A,
    });
    code.push(PInst::FmovToX {
        dest: SCRATCH_A,
        src: FP_PARK,
    });
    code.push(PInst::Cmp {
        left: SCRATCH_B,
        right: SCRATCH_A,
    });
    code.push(PInst::Csel {
        dest: SCRATCH_B,
        left: SCRATCH_A,
        right: XZR,
        cond: COND_EQ,
    });
    code.push(PInst::FmovToD {
        dest: FP_MARK,
        src: SCRATCH_B,
    });
    // `n` is finite when `(bits << 1)` is unsigned-lower than that pattern.
    code.push(PInst::FmovToX {
        dest: SCRATCH_B,
        src: FP_A,
    });
    code.push(PInst::MovZ {
        dest: SCRATCH_A,
        imm16: 1,
        shift_hw: 0,
    });
    code.push(PInst::Lsl {
        dest: SCRATCH_B,
        left: SCRATCH_B,
        right: SCRATCH_A,
    });
    movz_hi(code, SCRATCH_A, INF_SHIFT_LANE);
    code.push(PInst::Cmp {
        left: SCRATCH_B,
        right: SCRATCH_A,
    });
    code.push(PInst::Csel {
        dest: SCRATCH_B,
        left: SCRATCH_A,
        right: XZR,
        cond: COND_LO,
    });
    code.push(PInst::FmovToX {
        dest: SCRATCH_A,
        src: FP_MARK,
    });
    code.push(PInst::AndReg {
        dest: SCRATCH_A,
        left: SCRATCH_A,
        right: SCRATCH_B,
    });
    code.push(PInst::Cmp {
        left: SCRATCH_A,
        right: XZR,
    });
    code.push(PInst::FmovToX {
        dest: SCRATCH_A,
        src: FP_A,
    });
    code.push(PInst::FmovToX {
        dest: SCRATCH_B,
        src: FP_RAW,
    });
    code.push(PInst::Csel {
        dest: SCRATCH_A,
        left: SCRATCH_A,
        right: SCRATCH_B,
        cond: COND_NE,
    });
}

fn apply_zero_sign(code: &mut Vec<PInst>, dest: u8) {
    // A ±0 result takes the dividend's sign bit. `SCRATCH_A` holds the chosen bits.
    code.push(PInst::FmovToD {
        dest: FP_PARK,
        src: SCRATCH_A,
    });
    code.push(PInst::FmovToX {
        dest: SCRATCH_B,
        src: FP_A,
    });
    movz_hi(code, SCRATCH_A, SIGN_LANE);
    code.push(PInst::AndReg {
        dest: SCRATCH_B,
        left: SCRATCH_B,
        right: SCRATCH_A,
    });
    code.push(PInst::FmovToD {
        dest: FP_MARK,
        src: SCRATCH_B,
    });
    code.push(PInst::FmovToX {
        dest: SCRATCH_A,
        src: FP_PARK,
    });
    code.push(PInst::MovZ {
        dest: SCRATCH_B,
        imm16: 1,
        shift_hw: 0,
    });
    code.push(PInst::Lsl {
        dest: SCRATCH_A,
        left: SCRATCH_A,
        right: SCRATCH_B,
    });
    code.push(PInst::Cmp {
        left: SCRATCH_A,
        right: XZR,
    });
    code.push(PInst::FmovToX {
        dest: SCRATCH_A,
        src: FP_MARK,
    });
    code.push(PInst::FmovToX {
        dest: SCRATCH_B,
        src: FP_PARK,
    });
    code.push(PInst::Csel {
        dest: SCRATCH_A,
        left: SCRATCH_A,
        right: SCRATCH_B,
        cond: COND_EQ,
    });
    if dest != SCRATCH_A {
        code.push(PInst::MovReg {
            dest,
            src: SCRATCH_A,
        });
    }
}

fn movz_hi(code: &mut Vec<PInst>, dest: u8, imm16: u16) {
    code.push(PInst::MovZ {
        dest,
        imm16,
        shift_hw: 3,
    });
}

fn binary_inst(op: Opcode, dest: u8, left: u8, right: u8) -> Result<PInst, CodegenError> {
    Ok(match op {
        Opcode::Add => PInst::AddReg { dest, left, right },
        Opcode::Sub => PInst::SubReg { dest, left, right },
        Opcode::And => PInst::AndReg { dest, left, right },
        Opcode::Or => PInst::OrrReg { dest, left, right },
        Opcode::Xor => PInst::EorReg { dest, left, right },
        Opcode::Mul => PInst::Mul { dest, left, right },
        Opcode::Shl => PInst::Lsl { dest, left, right },
        Opcode::Shr => PInst::Lsr { dest, left, right },
        Opcode::FAdd | Opcode::FSub | Opcode::FMul | Opcode::FDiv | Opcode::FRem => {
            return Err(CodegenError::Internal("integer encoder saw a float op"));
        }
    })
}

// ---------------------------------------------------------------------------
// Split-range CFG register allocator, stack maps, deopt metadata, and
// ARM64 / x86-64 CFG emitters (JS-20b).
// ---------------------------------------------------------------------------

use crate::arm64::{AInst, Arm64Assembler, Arm64Cond, Arm64Mem, FpReg, MemWidth};
use crate::ir::{CfgCond, CfgFunction, CfgMemWidth, CfgOp, CfgVal, ValueType};
use crate::lower::{CfgLEdge, CfgLTerminator, LoweredCfg, lower_cfg};
use crate::wx::{SavedReg, UnwindInfo};
use crate::x86_64::{
    RCX as X64_RCX, RDI as X64_RDI, RDX as X64_RDX, RSI as X64_RSI, RSP as X64_RSP,
    X86_64Assembler, XAsmInst, XCond, XMem, XWidth, XmmReg,
};
use crate::{AssembledCode, Label, TargetArch};

const A64_GPR_POOL: &[u8] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
const A64_GPR_A: u8 = 13;
const A64_GPR_B: u8 = 14;
const A64_GPR_C: u8 = 15;
const A64_FPR_POOL: &[u8] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27,
];
const A64_FPR_A: u8 = 28;
const A64_FPR_B: u8 = 29;
const A64_FPR_C: u8 = 30;

const X64_GPR_POOL: &[u8] = &[0, 2, 6, 7, 8, 9];
const X64_GPR_A: u8 = 10;
const X64_GPR_B: u8 = X64_RCX;
const X64_GPR_C: u8 = 11;
const X64_FPR_POOL: &[u8] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
const X64_FPR_A: u8 = 14;
const X64_FPR_B: u8 = 15;

const X64_F64_TWO_POW_63: u64 = 0x43E0_0000_0000_0000;

/// Physical machine location holding an SSA value at a given program point.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PhysicalHome {
    /// General-purpose register (`x*` on ARM64, `r*` on x86-64).
    Gpr(u8),
    /// Floating-point / vector register (`d*` on ARM64, `xmm*` on x86-64).
    Fpr(u8),
    /// 8-byte spill slot offset from `sp` / `rsp`.
    StackSlot(u32),
}

/// Mapping from one live SSA value to its physical home at a safepoint or deopt guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootLocation {
    /// Live SSA value identifier.
    pub value: CfgVal,
    /// Register or stack slot holding `value` at the recorded code offset.
    pub home: PhysicalHome,
}

/// GC stack map emitted for one [`CfgOp::Safepoint`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackMap {
    /// Byte offset inside [`CompiledCfg::code`].
    pub code_offset: u32,
    /// Safepoint identifier.
    pub id: u32,
    /// Active stack frame size in bytes.
    pub frame_size: u32,
    /// Physical location of each live GC root value.
    pub live_roots: Vec<RootLocation>,
}

/// Deoptimization frame-reconstruction metadata emitted for one [`CfgOp::DeoptGuard`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeoptPoint {
    /// Byte offset of the cold deopt stub entry (before any live register is clobbered).
    pub code_offset: u32,
    /// Guard identifier.
    pub deopt_id: u32,
    /// Active stack frame size in bytes.
    pub frame_size: u32,
    /// Physical location of every live value captured by the guard.
    pub live_values: Vec<RootLocation>,
}

/// Compiled CFG artifact produced by [`compile_cfg`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledCfg {
    /// Assembled target machine code with resolved labels and unwind data.
    pub code: AssembledCode,
    /// Safepoint stack maps indexed in emission order.
    pub stack_maps: Vec<StackMap>,
    /// Deopt stub metadata indexed in emission order.
    pub deopt_points: Vec<DeoptPoint>,
    /// Stack frame size allocated in the prologue (`sp`-relative base for spill slots).
    pub frame_size: u32,
    /// Whether the allocator performed at least one live-range split.
    pub split_count: usize,
}

#[derive(Clone, Debug)]
struct SplitSpill {
    inst_pos: usize,
    from: PhysicalHome,
    to: PhysicalHome,
}

struct SplitAlloc {
    pieces: Vec<Vec<(usize, PhysicalHome)>>,
    spills: Vec<SplitSpill>,
    spill_bytes: u32,
    split_count: usize,
    has_call: bool,
    live_in: Vec<BTreeSet<CfgVal>>,
    block_start: Vec<usize>,
    block_end: Vec<usize>,
    inst_pos: Vec<Vec<usize>>,
}

impl SplitAlloc {
    fn home_at(&self, val: CfgVal, pos: usize) -> PhysicalHome {
        let list = &self.pieces[val.index()];
        let mut chosen = list[0].1;
        for &(start, home) in list {
            if start <= pos {
                chosen = home;
            } else {
                break;
            }
        }
        chosen
    }
}

/// Compiles a multi-block [`CfgFunction`] to `target` using RPO lowering,
/// critical-edge splitting, split-range linear-scan register allocation, and
/// the JS-20a assemblers.
///
/// # Errors
/// Returns [`CodegenError`] on invalid IR, frame overflow, or encoding failures.
pub fn compile_cfg(target: TargetArch, func: &CfgFunction) -> Result<CompiledCfg, CodegenError> {
    let lowered = lower_cfg(func)?;
    let alloc = allocate_split(target, &lowered)?;
    match target {
        TargetArch::Arm64 => emit_cfg_arm64(&lowered, &alloc),
        TargetArch::X86_64 => emit_cfg_x86_64(&lowered, &alloc),
    }
}

#[derive(Clone, Debug)]
struct Interval {
    val: CfgVal,
    ty: ValueType,
    start: usize,
    end: usize,
    uses: Vec<usize>,
    spans_call: bool,
}

impl Interval {
    fn next_use_after(&self, pos: usize) -> usize {
        for &u in &self.uses {
            if u >= pos {
                return u;
            }
        }
        self.end
    }
}

#[allow(clippy::too_many_lines)]
fn allocate_split(target: TargetArch, cfg: &LoweredCfg) -> Result<SplitAlloc, CodegenError> {
    let num_blocks = cfg.blocks.len();
    let num_vals = cfg.val_types.len();

    // 1. Backward liveness dataflow (live_in excludes each block's own params).
    let mut defs = vec![BTreeSet::<CfgVal>::new(); num_blocks];
    let mut uses = vec![BTreeSet::<CfgVal>::new(); num_blocks];
    for &bi in &cfg.rpo {
        let block = &cfg.blocks[bi];
        for &p in &block.params {
            defs[bi].insert(p);
        }
        for inst in &block.insts {
            inst.op.for_each_use(|v| {
                if !defs[bi].contains(&v) {
                    uses[bi].insert(v);
                }
            });
            if let Some(res) = inst.result {
                defs[bi].insert(res);
            }
        }
        block.terminator.for_each_use(|v| {
            if !defs[bi].contains(&v) {
                uses[bi].insert(v);
            }
        });
    }
    let mut live_in = vec![BTreeSet::<CfgVal>::new(); num_blocks];
    let mut live_out = vec![BTreeSet::<CfgVal>::new(); num_blocks];
    let mut changed = true;
    while changed {
        changed = false;
        for &bi in cfg.rpo.iter().rev() {
            let mut new_out = BTreeSet::new();
            for succ in cfg.blocks[bi].terminator.successors() {
                for &v in &live_in[succ] {
                    new_out.insert(v);
                }
            }
            let mut new_in = uses[bi].clone();
            for &v in &new_out {
                if !defs[bi].contains(&v) {
                    new_in.insert(v);
                }
            }
            if new_out != live_out[bi] || new_in != live_in[bi] {
                live_out[bi] = new_out;
                live_in[bi] = new_in;
                changed = true;
            }
        }
    }

    // 2. Linear positions across RPO blocks.
    let mut block_start = vec![0_usize; num_blocks];
    let mut block_end = vec![0_usize; num_blocks];
    let mut inst_pos = vec![Vec::<usize>::new(); num_blocks];
    let mut call_positions = Vec::<usize>::new();
    let mut pos = 0_usize;
    for &bi in &cfg.rpo {
        block_start[bi] = pos;
        pos += 2;
        let block = &cfg.blocks[bi];
        let mut ip = Vec::with_capacity(block.insts.len());
        for inst in &block.insts {
            ip.push(pos);
            if matches!(inst.op, CfgOp::CallIndirect { .. }) {
                call_positions.push(pos);
            }
            pos += 2;
        }
        inst_pos[bi] = ip;
        block_end[bi] = pos;
        pos += 2;
    }

    // 3. Build live intervals.
    let mut start = vec![usize::MAX; num_vals];
    let mut end = vec![0_usize; num_vals];
    let mut use_lists = vec![Vec::<usize>::new(); num_vals];
    for &bi in &cfg.rpo {
        let block = &cfg.blocks[bi];
        let bstart = block_start[bi];
        let bend = block_end[bi];
        for &v in &live_in[bi] {
            start[v.index()] = start[v.index()].min(bstart);
            end[v.index()] = end[v.index()].max(bstart);
        }
        for &p in &block.params {
            start[p.index()] = start[p.index()].min(bstart);
            end[p.index()] = end[p.index()].max(bstart + 1);
        }
        for (ii, inst) in block.insts.iter().enumerate() {
            let ip = inst_pos[bi][ii];
            inst.op.for_each_use(|v| {
                start[v.index()] = start[v.index()].min(ip);
                end[v.index()] = end[v.index()].max(ip + 1);
                use_lists[v.index()].push(ip);
            });
            if let Some(res) = inst.result {
                start[res.index()] = start[res.index()].min(ip + 1);
                end[res.index()] = end[res.index()].max(ip + 2);
            }
        }
        block.terminator.for_each_use(|v| {
            start[v.index()] = start[v.index()].min(bend);
            end[v.index()] = end[v.index()].max(bend + 1);
            use_lists[v.index()].push(bend);
        });
        for &v in &live_out[bi] {
            end[v.index()] = end[v.index()].max(bend + 1);
        }
    }

    let mut intervals = Vec::new();
    for v in 0..num_vals {
        let val = CfgVal(u32::try_from(v).map_err(|_| CodegenError::TooManyValues)?);
        if start[v] == usize::MAX {
            continue;
        }
        use_lists[v].sort_unstable();
        use_lists[v].dedup();
        let spans_call = call_positions
            .iter()
            .any(|&cp| start[v] < cp && end[v] > cp);
        intervals.push(Interval {
            val,
            ty: cfg.val_types[v],
            start: start[v],
            end: end[v],
            uses: std::mem::take(&mut use_lists[v]),
            spans_call,
        });
    }
    intervals.sort_by_key(|iv| (iv.start, iv.val.0));

    // 4. Split-range linear scan over disjoint GPR and FPR pools.
    let (gpr_pool, fpr_pool) = match target {
        TargetArch::Arm64 => (A64_GPR_POOL, A64_FPR_POOL),
        TargetArch::X86_64 => (X64_GPR_POOL, X64_FPR_POOL),
    };
    let mut pieces = vec![Vec::<(usize, PhysicalHome)>::new(); num_vals];
    for (v, &ty) in cfg.val_types.iter().enumerate() {
        let _ = ty;
        // Dead values get a placeholder slot that is never read.
        pieces[v].push((0, PhysicalHome::StackSlot(0)));
    }
    let mut spills = Vec::<SplitSpill>::new();
    let mut spill_slots = 0_u32;
    let mut split_count = 0_usize;

    let mut alloc_slot = || -> Result<u32, CodegenError> {
        let off = spill_slots
            .checked_mul(8)
            .ok_or(CodegenError::FrameTooLarge)?;
        spill_slots = spill_slots
            .checked_add(1)
            .ok_or(CodegenError::FrameTooLarge)?;
        Ok(off)
    };

    // Keep track of active intervals holding registers: (interval_idx, reg, home_end).
    let mut active_int: Vec<(usize, u8)> = Vec::new();
    let mut active_flt: Vec<(usize, u8)> = Vec::new();

    for idx in 0..intervals.len() {
        let cur_start = intervals[idx].start;
        let cur_ty = intervals[idx].ty;
        let cur_val = intervals[idx].val;
        let spans_call = intervals[idx].spans_call;

        active_int.retain(|&(ai, _)| intervals[ai].end > cur_start);
        active_flt.retain(|&(ai, _)| intervals[ai].end > cur_start);

        if spans_call {
            let slot = alloc_slot()?;
            let home = PhysicalHome::StackSlot(slot);
            pieces[cur_val.index()] = vec![(cur_start, home)];
            split_count += 1;
            continue;
        }

        let (pool, active) = match cur_ty {
            ValueType::I64 => (gpr_pool, &mut active_int),
            ValueType::F64 => (fpr_pool, &mut active_flt),
        };
        if let Some(&reg) = pool
            .iter()
            .find(|&&r| !active.iter().any(|&(_, ar)| ar == r))
        {
            let home = match cur_ty {
                ValueType::I64 => PhysicalHome::Gpr(reg),
                ValueType::F64 => PhysicalHome::Fpr(reg),
            };
            pieces[cur_val.index()] = vec![(cur_start, home)];
            active.push((idx, reg));
            continue;
        }

        // Pool full: pick the active interval with the farthest next use. If it
        // outlives `cur` and started strictly before `cur_start`, split it at
        // `cur_start` and hand its physical register to `cur`; otherwise spill `cur`.
        let victim_pos = active
            .iter()
            .enumerate()
            .max_by_key(|&(_, &(ai, _))| intervals[ai].next_use_after(cur_start));
        let cur_next = intervals[idx].next_use_after(cur_start);
        let spill_pos = cur_start.saturating_sub(1);
        if let Some((vec_idx, &(vi, vreg))) = victim_pos
            && !cur_start.is_multiple_of(2)
            && intervals[vi].start < spill_pos
            && intervals[vi].next_use_after(cur_start) > cur_next
        {
            let vval = intervals[vi].val;
            let old_home = match cur_ty {
                ValueType::I64 => PhysicalHome::Gpr(vreg),
                ValueType::F64 => PhysicalHome::Fpr(vreg),
            };
            let slot = alloc_slot()?;
            let new_home = PhysicalHome::StackSlot(slot);
            pieces[vval.index()].push((spill_pos, new_home));
            spills.push(SplitSpill {
                inst_pos: spill_pos,
                from: old_home,
                to: new_home,
            });
            split_count += 1;
            active.swap_remove(vec_idx);
            pieces[cur_val.index()] = vec![(cur_start, old_home)];
            active.push((idx, vreg));
        } else {
            let slot = alloc_slot()?;
            pieces[cur_val.index()] = vec![(cur_start, PhysicalHome::StackSlot(slot))];
        }
    }

    let spill_bytes = spill_slots
        .checked_mul(8)
        .ok_or(CodegenError::FrameTooLarge)?;
    Ok(SplitAlloc {
        pieces,
        spills,
        spill_bytes,
        split_count,
        has_call: !call_positions.is_empty(),
        live_in,
        block_start,
        block_end,
        inst_pos,
    })
}

fn edge_parallel_moves(
    cfg: &LoweredCfg,
    alloc: &SplitAlloc,
    from_bi: usize,
    edge: &CfgLEdge,
) -> Vec<(PhysicalHome, PhysicalHome)> {
    // A branch trampoline executes zero instructions and has one predecessor,
    // so live values still occupy `tramp_pred`'s exit homes rather than the
    // trampoline's RPO position (which sibling blocks may precede).
    let src_bi = cfg.blocks[from_bi].tramp_pred.unwrap_or(from_bi);
    let from_pos = alloc.block_end[src_bi];
    let to_pos = alloc.block_start[edge.target];
    let mut moves = Vec::new();
    for &v in &alloc.live_in[edge.target] {
        let src = alloc.home_at(v, from_pos);
        let dst = alloc.home_at(v, to_pos);
        if src != dst {
            moves.push((dst, src));
        }
    }
    for &(param, arg) in &edge.moves {
        let src = alloc.home_at(arg, from_pos);
        let dst = alloc.home_at(param, to_pos);
        if src != dst {
            moves.push((dst, src));
        }
    }
    moves
}

fn resolve_parallel_copies(
    mut moves: Vec<(PhysicalHome, PhysicalHome)>,
    int_scratch: PhysicalHome,
    flt_scratch: PhysicalHome,
    mut emit_move: impl FnMut(PhysicalHome, PhysicalHome) -> Result<(), CodegenError>,
) -> Result<(), CodegenError> {
    moves.retain(|&(d, s)| d != s);
    while !moves.is_empty() {
        if let Some(idx) = moves
            .iter()
            .position(|&(d, _)| !moves.iter().any(|&(_, s)| s == d))
        {
            let (dst, src) = moves.swap_remove(idx);
            emit_move(dst, src)?;
            continue;
        }
        // Pure cycle: save first destination into typed scratch and redirect reads of it.
        let (cyc_dst, _) = moves[0];
        let tmp = match cyc_dst {
            PhysicalHome::Fpr(_) => flt_scratch,
            PhysicalHome::Gpr(_) | PhysicalHome::StackSlot(_) => int_scratch,
        };
        emit_move(tmp, cyc_dst)?;
        for &mut (_, ref mut src) in &mut moves {
            if *src == cyc_dst {
                *src = tmp;
            }
        }
    }
    Ok(())
}

fn align16(n: u32) -> Result<u32, CodegenError> {
    if n == 0 {
        return Ok(0);
    }
    n.div_ceil(16)
        .checked_mul(16)
        .ok_or(CodegenError::FrameTooLarge)
}

// ---------------------------------------------------------------------------
// ARM64 CFG emitter using Arm64Assembler (JS-20a)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_lines)]
fn emit_cfg_arm64(cfg: &LoweredCfg, alloc: &SplitAlloc) -> Result<CompiledCfg, CodegenError> {
    let mut asm = Arm64Assembler::new();
    let mut labels = Vec::with_capacity(cfg.blocks.len());
    for _ in 0..cfg.blocks.len() {
        labels.push(asm.create_label()?);
    }
    let aligned_spills = align16(alloc.spill_bytes)?;
    let frame_size = if alloc.has_call {
        aligned_spills
            .checked_add(16)
            .ok_or(CodegenError::FrameTooLarge)?
    } else {
        aligned_spills
    };
    let mut deopt_stubs: Vec<(Label, u32, usize, Vec<RootLocation>)> = Vec::new();
    let mut stack_maps = Vec::new();
    let mut deopt_points = Vec::new();

    // Prologue.
    if frame_size > 0 {
        a64_sub_sp(&mut asm, frame_size)?;
    }
    let prologue_size = u32::try_from(asm.offset()).map_err(|_| CodegenError::FrameTooLarge)?;
    let mut saved_gprs = Vec::new();
    if alloc.has_call {
        let lr_off = i32::try_from(aligned_spills).map_err(|_| CodegenError::FrameTooLarge)?;
        a64_store_x_off(&mut asm, 29, 31, lr_off)?;
        a64_store_x_off(&mut asm, 30, 31, lr_off + 8)?;
        saved_gprs.push(SavedReg {
            reg: 29,
            cfa_offset: -i32::try_from(frame_size - aligned_spills)
                .map_err(|_| CodegenError::FrameTooLarge)?,
            prologue_offset: prologue_size,
        });
        saved_gprs.push(SavedReg {
            reg: 30,
            cfa_offset: -i32::try_from(frame_size - aligned_spills - 8)
                .map_err(|_| CodegenError::FrameTooLarge)?,
            prologue_offset: prologue_size,
        });
    }

    // Move entry arguments into block 0 param homes (F64 reads GPR first -> disjoint).
    let entry_start = alloc.block_start[0];
    let mut gpr_entry_moves = Vec::new();
    for (i, (&param, &ty)) in cfg.blocks[0]
        .params
        .iter()
        .zip(&cfg.param_types)
        .enumerate()
    {
        let arg_reg = u8::try_from(i).map_err(|_| CodegenError::TooManyValues)?;
        let dst = alloc.home_at(param, entry_start);
        match ty {
            ValueType::F64 => {
                asm.emit(AInst::FmovToD {
                    dest: FpReg(A64_FPR_A),
                    src: arg_reg,
                })?;
                a64_store_home(&mut asm, dst, PhysicalHome::Fpr(A64_FPR_A))?;
            }
            ValueType::I64 => {
                gpr_entry_moves.push((dst, PhysicalHome::Gpr(arg_reg)));
            }
        }
    }
    resolve_parallel_copies(
        gpr_entry_moves,
        PhysicalHome::Gpr(A64_GPR_C),
        PhysicalHome::Fpr(A64_FPR_C),
        |dst, src| a64_move_home(&mut asm, dst, src),
    )?;

    // Emit RPO blocks.
    for &bi in &cfg.rpo {
        asm.bind_label(labels[bi])?;
        let block = &cfg.blocks[bi];
        for (ii, inst) in block.insts.iter().enumerate() {
            let ip = alloc.inst_pos[bi][ii];
            for sp in &alloc.spills {
                if sp.inst_pos == ip {
                    a64_move_home(&mut asm, sp.to, sp.from)?;
                }
            }
            match &inst.op {
                CfgOp::Safepoint { id, live_roots } => {
                    let code_offset =
                        u32::try_from(asm.offset()).map_err(|_| CodegenError::FrameTooLarge)?;
                    let roots = live_roots
                        .iter()
                        .map(|&v| RootLocation {
                            value: v,
                            home: alloc.home_at(v, ip),
                        })
                        .collect();
                    stack_maps.push(StackMap {
                        code_offset,
                        id: *id,
                        frame_size,
                        live_roots: roots,
                    });
                    asm.emit(AInst::Nop)?;
                }
                CfgOp::DeoptGuard {
                    cond,
                    deopt_id,
                    live_values,
                } => {
                    let cond_reg = a64_load_gpr(&mut asm, alloc.home_at(*cond, ip), A64_GPR_A)?;
                    let stub_label = asm.create_label()?;
                    asm.cbz(cond_reg, stub_label);
                    let locs = live_values
                        .iter()
                        .map(|&v| RootLocation {
                            value: v,
                            home: alloc.home_at(v, ip),
                        })
                        .collect();
                    deopt_stubs.push((stub_label, *deopt_id, bi, locs));
                }
                op => {
                    let dst_home = inst.result.map(|r| alloc.home_at(r, ip + 1));
                    a64_emit_op(&mut asm, op, dst_home, alloc, ip)?;
                }
            }
        }
        let bend = alloc.block_end[bi];
        match &block.terminator {
            CfgLTerminator::Jump(edge) => {
                let moves = edge_parallel_moves(cfg, alloc, bi, edge);
                resolve_parallel_copies(
                    moves,
                    PhysicalHome::Gpr(A64_GPR_C),
                    PhysicalHome::Fpr(A64_FPR_C),
                    |dst, src| a64_move_home(&mut asm, dst, src),
                )?;
                asm.b(labels[edge.target]);
            }
            CfgLTerminator::Branch {
                cond,
                then_edge,
                else_edge,
            } => {
                let creg = a64_load_gpr(&mut asm, alloc.home_at(*cond, bend), A64_GPR_A)?;
                asm.cbnz(creg, labels[then_edge.target]);
                asm.b(labels[else_edge.target]);
            }
            CfgLTerminator::Return(val) => {
                let home = alloc.home_at(*val, bend);
                match cfg.return_type {
                    ValueType::I64 => {
                        let r = a64_load_gpr(&mut asm, home, 0)?;
                        if r != 0 {
                            asm.emit(AInst::OrrReg {
                                dest: 0,
                                left: XZR,
                                right: r,
                            })?;
                        }
                    }
                    ValueType::F64 => {
                        let f = a64_load_fpr(&mut asm, home, A64_FPR_A)?;
                        asm.emit(AInst::FmovToX {
                            dest: 0,
                            src: FpReg(f),
                        })?;
                    }
                }
                a64_epilogue(&mut asm, alloc.has_call, aligned_spills, frame_size)?;
            }
            CfgLTerminator::Trap(code) => {
                a64_load_imm64(&mut asm, 0, u64::from(*code))?;
                a64_epilogue(&mut asm, alloc.has_call, aligned_spills, frame_size)?;
            }
        }
    }

    // Emit cold deopt stubs after the hot path.
    for (stub_label, deopt_id, _bi, locs) in deopt_stubs {
        asm.bind_label(stub_label)?;
        let code_offset = u32::try_from(asm.offset()).map_err(|_| CodegenError::FrameTooLarge)?;
        deopt_points.push(DeoptPoint {
            code_offset,
            deopt_id,
            frame_size,
            live_values: locs,
        });
        a64_load_imm64(&mut asm, 0, u64::from(deopt_id))?;
        a64_epilogue(&mut asm, alloc.has_call, aligned_spills, frame_size)?;
    }

    asm.set_unwind(UnwindInfo {
        prologue_size,
        stack_size: frame_size,
        has_frame_pointer: false,
        fp_prologue_offset: 0,
        saved_gprs,
        saved_fprs: Vec::new(),
    });
    let code = asm.finish()?;
    Ok(CompiledCfg {
        code,
        stack_maps,
        deopt_points,
        frame_size,
        split_count: alloc.split_count,
    })
}

#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
fn a64_emit_op(
    asm: &mut Arm64Assembler,
    op: &CfgOp,
    dst_home: Option<PhysicalHome>,
    alloc: &SplitAlloc,
    ip: usize,
) -> Result<(), CodegenError> {
    let g = |v: CfgVal, s: u8, a: &mut Arm64Assembler| -> Result<u8, CodegenError> {
        a64_load_gpr(a, alloc.home_at(v, ip), s)
    };
    let f = |v: CfgVal, s: u8, a: &mut Arm64Assembler| -> Result<u8, CodegenError> {
        a64_load_fpr(a, alloc.home_at(v, ip), s)
    };
    match *op {
        CfgOp::IConst(imm) => {
            a64_load_imm64(asm, A64_GPR_A, imm.cast_unsigned())?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Gpr(A64_GPR_A))?;
            }
        }
        CfgOp::FConst(bits) => {
            a64_load_imm64(asm, A64_GPR_A, bits)?;
            asm.emit(AInst::FmovToD {
                dest: FpReg(A64_FPR_A),
                src: A64_GPR_A,
            })?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Fpr(A64_FPR_A))?;
            }
        }
        CfgOp::Add(a, b)
        | CfgOp::Sub(a, b)
        | CfgOp::Mul(a, b)
        | CfgOp::And(a, b)
        | CfgOp::Or(a, b)
        | CfgOp::Xor(a, b)
        | CfgOp::Shl(a, b)
        | CfgOp::Lsr(a, b) => {
            let l = g(a, A64_GPR_A, asm)?;
            let r = g(b, A64_GPR_B, asm)?;
            let inst = match *op {
                CfgOp::Add(_, _) => AInst::AddReg {
                    dest: A64_GPR_A,
                    left: l,
                    right: r,
                },
                CfgOp::Sub(_, _) => AInst::SubReg {
                    dest: A64_GPR_A,
                    left: l,
                    right: r,
                },
                CfgOp::Mul(_, _) => AInst::Mul {
                    dest: A64_GPR_A,
                    left: l,
                    right: r,
                },
                CfgOp::And(_, _) => AInst::AndReg {
                    dest: A64_GPR_A,
                    left: l,
                    right: r,
                },
                CfgOp::Or(_, _) => AInst::OrrReg {
                    dest: A64_GPR_A,
                    left: l,
                    right: r,
                },
                CfgOp::Xor(_, _) => AInst::EorReg {
                    dest: A64_GPR_A,
                    left: l,
                    right: r,
                },
                CfgOp::Shl(_, _) => AInst::Lsl {
                    dest: A64_GPR_A,
                    left: l,
                    right: r,
                },
                _ => AInst::Lsr {
                    dest: A64_GPR_A,
                    left: l,
                    right: r,
                },
            };
            asm.emit(inst)?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Gpr(A64_GPR_A))?;
            }
        }
        CfgOp::FAdd(a, b) | CfgOp::FSub(a, b) | CfgOp::FMul(a, b) | CfgOp::FDiv(a, b) => {
            let l = f(a, A64_FPR_A, asm)?;
            let r = f(b, A64_FPR_B, asm)?;
            let inst = match *op {
                CfgOp::FAdd(_, _) => AInst::Fadd {
                    dest: FpReg(A64_FPR_A),
                    left: FpReg(l),
                    right: FpReg(r),
                },
                CfgOp::FSub(_, _) => AInst::Fsub {
                    dest: FpReg(A64_FPR_A),
                    left: FpReg(l),
                    right: FpReg(r),
                },
                CfgOp::FMul(_, _) => AInst::Fmul {
                    dest: FpReg(A64_FPR_A),
                    left: FpReg(l),
                    right: FpReg(r),
                },
                _ => AInst::Fdiv {
                    dest: FpReg(A64_FPR_A),
                    left: FpReg(l),
                    right: FpReg(r),
                },
            };
            asm.emit(inst)?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Fpr(A64_FPR_A))?;
            }
        }
        CfgOp::FNeg(a) => {
            let s = f(a, A64_FPR_A, asm)?;
            asm.emit(AInst::Fneg {
                dest: FpReg(A64_FPR_A),
                src: FpReg(s),
            })?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Fpr(A64_FPR_A))?;
            }
        }
        CfgOp::FAbs(a) => {
            let s = f(a, A64_FPR_A, asm)?;
            asm.emit(AInst::Fabs {
                dest: FpReg(A64_FPR_A),
                src: FpReg(s),
            })?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Fpr(A64_FPR_A))?;
            }
        }
        CfgOp::FSqrt(a) => {
            let s = f(a, A64_FPR_A, asm)?;
            asm.emit(AInst::Fsqrt {
                dest: FpReg(A64_FPR_A),
                src: FpReg(s),
            })?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Fpr(A64_FPR_A))?;
            }
        }
        CfgOp::FCvtToS64(a) => {
            let s = f(a, A64_FPR_A, asm)?;
            asm.emit(AInst::Fcvtzs {
                dest: A64_GPR_A,
                src: FpReg(s),
            })?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Gpr(A64_GPR_A))?;
            }
        }
        CfgOp::SCvtToF64(a) => {
            let s = g(a, A64_GPR_A, asm)?;
            asm.emit(AInst::Scvtf {
                dest: FpReg(A64_FPR_A),
                src: s,
            })?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Fpr(A64_FPR_A))?;
            }
        }
        CfgOp::BitcastI64ToF64(a) => {
            let s = g(a, A64_GPR_A, asm)?;
            asm.emit(AInst::FmovToD {
                dest: FpReg(A64_FPR_A),
                src: s,
            })?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Fpr(A64_FPR_A))?;
            }
        }
        CfgOp::BitcastF64ToI64(a) => {
            let s = f(a, A64_FPR_A, asm)?;
            asm.emit(AInst::FmovToX {
                dest: A64_GPR_A,
                src: FpReg(s),
            })?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Gpr(A64_GPR_A))?;
            }
        }
        CfgOp::ICmp(cond, a, b) => {
            let l = g(a, A64_GPR_A, asm)?;
            let r = g(b, A64_GPR_B, asm)?;
            asm.emit(AInst::CmpReg { left: l, right: r })?;
            asm.emit(AInst::MovZ {
                dest: A64_GPR_A,
                imm16: 1,
                shift_hw: 0,
            })?;
            asm.emit(AInst::Csel {
                dest: A64_GPR_A,
                left: A64_GPR_A,
                right: XZR,
                cond: a64_icmp_cond(cond),
            })?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Gpr(A64_GPR_A))?;
            }
        }
        CfgOp::FCmp(cond, a, b) => {
            let l = f(a, A64_FPR_A, asm)?;
            let r = f(b, A64_FPR_B, asm)?;
            asm.emit(AInst::Fcmp {
                left: FpReg(l),
                right: FpReg(r),
            })?;
            asm.emit(AInst::MovZ {
                dest: A64_GPR_A,
                imm16: 1,
                shift_hw: 0,
            })?;
            asm.emit(AInst::Csel {
                dest: A64_GPR_A,
                left: A64_GPR_A,
                right: XZR,
                cond: a64_fcmp_cond(cond),
            })?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Gpr(A64_GPR_A))?;
            }
        }
        CfgOp::Select {
            cond,
            if_true,
            if_false,
        } => {
            let c = g(cond, A64_GPR_C, asm)?;
            asm.emit(AInst::CmpReg {
                left: c,
                right: XZR,
            })?;
            if matches!(dst_home, Some(PhysicalHome::Fpr(_))) {
                let t = f(if_true, A64_FPR_A, asm)?;
                let fl = f(if_false, A64_FPR_B, asm)?;
                asm.emit(AInst::Fcsel {
                    dest: FpReg(A64_FPR_A),
                    left: FpReg(t),
                    right: FpReg(fl),
                    cond: Arm64Cond::Ne,
                })?;
                if let Some(d) = dst_home {
                    a64_store_home(asm, d, PhysicalHome::Fpr(A64_FPR_A))?;
                }
            } else {
                let t = g(if_true, A64_GPR_A, asm)?;
                let fl = g(if_false, A64_GPR_B, asm)?;
                asm.emit(AInst::Csel {
                    dest: A64_GPR_A,
                    left: t,
                    right: fl,
                    cond: Arm64Cond::Ne,
                })?;
                if let Some(d) = dst_home {
                    a64_store_home(asm, d, PhysicalHome::Gpr(A64_GPR_A))?;
                }
            }
        }
        CfgOp::Load {
            addr,
            offset,
            width,
            signed,
        } => {
            let base = g(addr, A64_GPR_A, asm)?;
            let eff = a64_eff_addr(asm, base, offset)?;
            let w = a64_width(width);
            let mem = Arm64Mem::UnsignedOffset {
                base: eff,
                offset: 0,
            };
            if signed && w != MemWidth::Dword {
                asm.emit(AInst::LoadSigned {
                    width: w,
                    dest: A64_GPR_A,
                    mem,
                })?;
            } else {
                asm.emit(AInst::Load {
                    width: w,
                    dest: A64_GPR_A,
                    mem,
                })?;
            }
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Gpr(A64_GPR_A))?;
            }
        }
        CfgOp::Store {
            addr,
            offset,
            width,
            value,
        } => {
            let base = g(addr, A64_GPR_A, asm)?;
            let eff = a64_eff_addr(asm, base, offset)?;
            let v = g(value, A64_GPR_B, asm)?;
            asm.emit(AInst::Store {
                width: a64_width(width),
                src: v,
                mem: Arm64Mem::UnsignedOffset {
                    base: eff,
                    offset: 0,
                },
            })?;
        }
        CfgOp::LoadF64 { addr, offset } => {
            let base = g(addr, A64_GPR_A, asm)?;
            let eff = a64_eff_addr(asm, base, offset)?;
            asm.emit(AInst::LoadD {
                dest: FpReg(A64_FPR_A),
                mem: Arm64Mem::UnsignedOffset {
                    base: eff,
                    offset: 0,
                },
            })?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Fpr(A64_FPR_A))?;
            }
        }
        CfgOp::StoreF64 {
            addr,
            offset,
            value,
        } => {
            let base = g(addr, A64_GPR_A, asm)?;
            let eff = a64_eff_addr(asm, base, offset)?;
            let v = f(value, A64_FPR_A, asm)?;
            asm.emit(AInst::StoreD {
                src: FpReg(v),
                mem: Arm64Mem::UnsignedOffset {
                    base: eff,
                    offset: 0,
                },
            })?;
        }
        CfgOp::CallIndirect { target, ref args } => {
            // Stash target in A64_GPR_C (`x15`), which parallel_copy never uses.
            let t_reg = g(target, A64_GPR_C, asm)?;
            if t_reg != A64_GPR_C {
                asm.emit(AInst::OrrReg {
                    dest: A64_GPR_C,
                    left: XZR,
                    right: t_reg,
                })?;
            }
            let arg_moves: Vec<(PhysicalHome, PhysicalHome)> = args
                .iter()
                .enumerate()
                .map(|(i, &a)| {
                    (
                        PhysicalHome::Gpr(u8::try_from(i).unwrap_or(0)),
                        alloc.home_at(a, ip),
                    )
                })
                .collect();
            resolve_parallel_copies(
                arg_moves,
                PhysicalHome::Gpr(A64_GPR_A),
                PhysicalHome::Fpr(A64_FPR_A),
                |dst, src| a64_move_home_two(asm, dst, src, A64_GPR_B, A64_FPR_B),
            )?;
            asm.emit(AInst::Blr { target: A64_GPR_C })?;
            if let Some(d) = dst_home {
                a64_store_home(asm, d, PhysicalHome::Gpr(0))?;
            }
        }
        CfgOp::Safepoint { .. } | CfgOp::DeoptGuard { .. } => {}
    }
    Ok(())
}

fn a64_eff_addr(asm: &mut Arm64Assembler, base: u8, offset: i32) -> Result<u8, CodegenError> {
    if offset == 0 {
        return Ok(base);
    }
    a64_load_imm64(asm, A64_GPR_C, i64::from(offset).cast_unsigned())?;
    asm.emit(AInst::AddReg {
        dest: A64_GPR_C,
        left: base,
        right: A64_GPR_C,
    })?;
    Ok(A64_GPR_C)
}

fn a64_icmp_cond(cond: CfgCond) -> Arm64Cond {
    match cond {
        CfgCond::Eq => Arm64Cond::Eq,
        CfgCond::Ne => Arm64Cond::Ne,
        CfgCond::Lt => Arm64Cond::Lt,
        CfgCond::Le => Arm64Cond::Le,
        CfgCond::Gt => Arm64Cond::Gt,
        CfgCond::Ge => Arm64Cond::Ge,
        CfgCond::Ult => Arm64Cond::Lo,
        CfgCond::Ule => Arm64Cond::Ls,
        CfgCond::Ugt => Arm64Cond::Hi,
        CfgCond::Uge => Arm64Cond::Hs,
    }
}

fn a64_fcmp_cond(cond: CfgCond) -> Arm64Cond {
    // Exact ordered IEEE-754 predicates for ARM64 FCMP NZCV flags (NaN -> 0011).
    match cond {
        CfgCond::Eq => Arm64Cond::Eq,
        CfgCond::Ne => Arm64Cond::Ne,
        CfgCond::Lt | CfgCond::Ult => Arm64Cond::Mi,
        CfgCond::Le | CfgCond::Ule => Arm64Cond::Ls,
        CfgCond::Gt | CfgCond::Ugt => Arm64Cond::Gt,
        CfgCond::Ge | CfgCond::Uge => Arm64Cond::Ge,
    }
}

const fn a64_width(w: CfgMemWidth) -> MemWidth {
    match w {
        CfgMemWidth::I8 => MemWidth::Byte,
        CfgMemWidth::I16 => MemWidth::Half,
        CfgMemWidth::I32 => MemWidth::Word,
        CfgMemWidth::I64 => MemWidth::Dword,
    }
}

fn a64_epilogue(
    asm: &mut Arm64Assembler,
    has_call: bool,
    aligned_spills: u32,
    frame_size: u32,
) -> Result<(), CodegenError> {
    if has_call {
        let lr_off = i32::try_from(aligned_spills).map_err(|_| CodegenError::FrameTooLarge)?;
        a64_load_x_off(asm, 29, 31, lr_off)?;
        a64_load_x_off(asm, 30, 31, lr_off + 8)?;
    }
    if frame_size > 0 {
        a64_add_sp(asm, frame_size)?;
    }
    asm.emit(AInst::Ret { reg: 30 })
}

fn a64_sub_sp(asm: &mut Arm64Assembler, mut bytes: u32) -> Result<(), CodegenError> {
    while bytes > 0 {
        let chunk = bytes.min(0xFFF);
        asm.emit(AInst::SubImm {
            dest: 31,
            left: 31,
            imm12: u16::try_from(chunk).map_err(|_| CodegenError::FrameTooLarge)?,
            shift12: false,
        })?;
        bytes -= chunk;
    }
    Ok(())
}

fn a64_add_sp(asm: &mut Arm64Assembler, mut bytes: u32) -> Result<(), CodegenError> {
    while bytes > 0 {
        let chunk = bytes.min(0xFFF);
        asm.emit(AInst::AddImm {
            dest: 31,
            left: 31,
            imm12: u16::try_from(chunk).map_err(|_| CodegenError::FrameTooLarge)?,
            shift12: false,
        })?;
        bytes -= chunk;
    }
    Ok(())
}

fn a64_load_imm64(asm: &mut Arm64Assembler, dest: u8, val: u64) -> Result<(), CodegenError> {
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

fn a64_load_x_off(
    asm: &mut Arm64Assembler,
    dest: u8,
    base: u8,
    off: i32,
) -> Result<(), CodegenError> {
    let off_u = u32::try_from(off).map_err(|_| CodegenError::FrameTooLarge)?;
    if off_u <= 32760 && off_u.is_multiple_of(8) {
        asm.emit(AInst::Load {
            width: MemWidth::Dword,
            dest,
            mem: Arm64Mem::UnsignedOffset {
                base,
                offset: off_u,
            },
        })
    } else {
        a64_load_imm64(asm, A64_GPR_B, u64::from(off_u))?;
        asm.emit(AInst::Load {
            width: MemWidth::Dword,
            dest,
            mem: Arm64Mem::RegOffset {
                base,
                index: A64_GPR_B,
                scale_by_size: false,
            },
        })
    }
}

fn a64_store_x_off(
    asm: &mut Arm64Assembler,
    src: u8,
    base: u8,
    off: i32,
) -> Result<(), CodegenError> {
    let off_u = u32::try_from(off).map_err(|_| CodegenError::FrameTooLarge)?;
    if off_u <= 32760 && off_u.is_multiple_of(8) {
        asm.emit(AInst::Store {
            width: MemWidth::Dword,
            src,
            mem: Arm64Mem::UnsignedOffset {
                base,
                offset: off_u,
            },
        })
    } else {
        a64_load_imm64(asm, A64_GPR_B, u64::from(off_u))?;
        asm.emit(AInst::Store {
            width: MemWidth::Dword,
            src,
            mem: Arm64Mem::RegOffset {
                base,
                index: A64_GPR_B,
                scale_by_size: false,
            },
        })
    }
}

fn a64_load_gpr(
    asm: &mut Arm64Assembler,
    home: PhysicalHome,
    scratch: u8,
) -> Result<u8, CodegenError> {
    match home {
        PhysicalHome::Gpr(r) => Ok(r),
        PhysicalHome::Fpr(f) => {
            asm.emit(AInst::FmovToX {
                dest: scratch,
                src: FpReg(f),
            })?;
            Ok(scratch)
        }
        PhysicalHome::StackSlot(off) => {
            a64_load_x_off(
                asm,
                scratch,
                31,
                i32::try_from(off).map_err(|_| CodegenError::FrameTooLarge)?,
            )?;
            Ok(scratch)
        }
    }
}

fn a64_load_fpr(
    asm: &mut Arm64Assembler,
    home: PhysicalHome,
    scratch: u8,
) -> Result<u8, CodegenError> {
    match home {
        PhysicalHome::Fpr(f) => Ok(f),
        PhysicalHome::Gpr(r) => {
            asm.emit(AInst::FmovToD {
                dest: FpReg(scratch),
                src: r,
            })?;
            Ok(scratch)
        }
        PhysicalHome::StackSlot(off) => {
            let off_u = off;
            if off_u <= 32760 && off_u.is_multiple_of(8) {
                asm.emit(AInst::LoadD {
                    dest: FpReg(scratch),
                    mem: Arm64Mem::UnsignedOffset {
                        base: 31,
                        offset: off_u,
                    },
                })?;
            } else {
                a64_load_imm64(asm, A64_GPR_B, u64::from(off_u))?;
                asm.emit(AInst::LoadD {
                    dest: FpReg(scratch),
                    mem: Arm64Mem::RegOffset {
                        base: 31,
                        index: A64_GPR_B,
                        scale_by_size: false,
                    },
                })?;
            }
            Ok(scratch)
        }
    }
}

fn a64_store_home(
    asm: &mut Arm64Assembler,
    dst: PhysicalHome,
    src: PhysicalHome,
) -> Result<(), CodegenError> {
    a64_move_home_two(asm, dst, src, A64_GPR_B, A64_FPR_B)
}

fn a64_move_home(
    asm: &mut Arm64Assembler,
    dst: PhysicalHome,
    src: PhysicalHome,
) -> Result<(), CodegenError> {
    a64_move_home_two(asm, dst, src, A64_GPR_A, A64_FPR_A)
}

fn a64_move_home_two(
    asm: &mut Arm64Assembler,
    dst: PhysicalHome,
    src: PhysicalHome,
    tmp_g: u8,
    tmp_f: u8,
) -> Result<(), CodegenError> {
    if dst == src {
        return Ok(());
    }
    match (dst, src) {
        (PhysicalHome::Gpr(d), PhysicalHome::Gpr(s)) => asm.emit(AInst::OrrReg {
            dest: d,
            left: XZR,
            right: s,
        }),
        (PhysicalHome::Fpr(d), PhysicalHome::Fpr(s)) => asm.emit(AInst::FmovD {
            dest: FpReg(d),
            src: FpReg(s),
        }),
        (PhysicalHome::Gpr(d), PhysicalHome::Fpr(s)) => asm.emit(AInst::FmovToX {
            dest: d,
            src: FpReg(s),
        }),
        (PhysicalHome::Fpr(d), PhysicalHome::Gpr(s)) => asm.emit(AInst::FmovToD {
            dest: FpReg(d),
            src: s,
        }),
        (PhysicalHome::Gpr(d), PhysicalHome::StackSlot(off)) => a64_load_x_off(
            asm,
            d,
            31,
            i32::try_from(off).map_err(|_| CodegenError::FrameTooLarge)?,
        ),
        (PhysicalHome::StackSlot(off), PhysicalHome::Gpr(s)) => a64_store_x_off(
            asm,
            s,
            31,
            i32::try_from(off).map_err(|_| CodegenError::FrameTooLarge)?,
        ),
        (PhysicalHome::Fpr(d), PhysicalHome::StackSlot(off)) => {
            let loaded = a64_load_fpr(asm, PhysicalHome::StackSlot(off), tmp_f)?;
            asm.emit(AInst::FmovD {
                dest: FpReg(d),
                src: FpReg(loaded),
            })
        }
        (PhysicalHome::StackSlot(off), PhysicalHome::Fpr(s)) => {
            if off <= 32760 && off.is_multiple_of(8) {
                asm.emit(AInst::StoreD {
                    src: FpReg(s),
                    mem: Arm64Mem::UnsignedOffset {
                        base: 31,
                        offset: off,
                    },
                })
            } else {
                a64_load_imm64(asm, tmp_g, u64::from(off))?;
                asm.emit(AInst::StoreD {
                    src: FpReg(s),
                    mem: Arm64Mem::RegOffset {
                        base: 31,
                        index: tmp_g,
                        scale_by_size: false,
                    },
                })
            }
        }
        (PhysicalHome::StackSlot(doff), PhysicalHome::StackSlot(soff)) => {
            a64_load_x_off(
                asm,
                tmp_g,
                31,
                i32::try_from(soff).map_err(|_| CodegenError::FrameTooLarge)?,
            )?;
            a64_store_x_off(
                asm,
                tmp_g,
                31,
                i32::try_from(doff).map_err(|_| CodegenError::FrameTooLarge)?,
            )
        }
    }
}

// ---------------------------------------------------------------------------
// x86-64 CFG emitter using X86_64Assembler (JS-20a)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_lines)]
fn emit_cfg_x86_64(cfg: &LoweredCfg, alloc: &SplitAlloc) -> Result<CompiledCfg, CodegenError> {
    let mut asm = X86_64Assembler::new();
    let mut labels = Vec::with_capacity(cfg.blocks.len());
    for _ in 0..cfg.blocks.len() {
        labels.push(asm.create_label()?);
    }
    let aligned_spills = align16(alloc.spill_bytes)?;
    // On SysV AMD64 entry, `rsp % 16 == 8`; subtracting `16*k + 8` keeps `rsp` 16B aligned for calls.
    let frame_size = if alloc.has_call {
        aligned_spills
            .checked_add(8)
            .ok_or(CodegenError::FrameTooLarge)?
    } else {
        aligned_spills
    };
    if frame_size > 0 {
        asm.emit(XAsmInst::SubRI {
            dst: X64_RSP,
            imm: i32::try_from(frame_size).map_err(|_| CodegenError::FrameTooLarge)?,
        })?;
    }
    let prologue_size = u32::try_from(asm.offset()).map_err(|_| CodegenError::FrameTooLarge)?;

    let sysv = [X64_RDI, X64_RSI, X64_RDX, X64_RCX, 8_u8, 9_u8];
    let entry_start = alloc.block_start[0];
    let mut gpr_entry_moves = Vec::new();
    for (i, (&param, &ty)) in cfg.blocks[0]
        .params
        .iter()
        .zip(&cfg.param_types)
        .enumerate()
    {
        let dst = alloc.home_at(param, entry_start);
        let src_home = if let Some(&reg) = sysv.get(i) {
            PhysicalHome::Gpr(reg)
        } else {
            let caller_off = frame_size
                .checked_add(8 + u32::try_from(i - 6).unwrap_or(0) * 8)
                .ok_or(CodegenError::FrameTooLarge)?;
            PhysicalHome::StackSlot(caller_off)
        };
        match ty {
            ValueType::F64 => {
                let g = x64_load_gpr(&mut asm, src_home, X64_GPR_A)?;
                asm.emit(XAsmInst::MovqToXmm {
                    dst_xmm: XmmReg(X64_FPR_A),
                    src_gpr: g,
                })?;
                x64_move_home(&mut asm, dst, PhysicalHome::Fpr(X64_FPR_A))?;
            }
            ValueType::I64 => gpr_entry_moves.push((dst, src_home)),
        }
    }
    resolve_parallel_copies(
        gpr_entry_moves,
        PhysicalHome::Gpr(X64_GPR_C),
        PhysicalHome::Fpr(X64_FPR_B),
        |dst, src| x64_move_home(&mut asm, dst, src),
    )?;

    let mut deopt_stubs: Vec<(Label, u32, Vec<RootLocation>)> = Vec::new();
    let mut stack_maps = Vec::new();
    let mut deopt_points = Vec::new();

    for &bi in &cfg.rpo {
        asm.bind_label(labels[bi])?;
        let block = &cfg.blocks[bi];
        for (ii, inst) in block.insts.iter().enumerate() {
            let ip = alloc.inst_pos[bi][ii];
            for sp in &alloc.spills {
                if sp.inst_pos == ip {
                    x64_move_home(&mut asm, sp.to, sp.from)?;
                }
            }
            match &inst.op {
                CfgOp::Safepoint { id, live_roots } => {
                    let code_offset =
                        u32::try_from(asm.offset()).map_err(|_| CodegenError::FrameTooLarge)?;
                    let roots = live_roots
                        .iter()
                        .map(|&v| RootLocation {
                            value: v,
                            home: alloc.home_at(v, ip),
                        })
                        .collect();
                    stack_maps.push(StackMap {
                        code_offset,
                        id: *id,
                        frame_size,
                        live_roots: roots,
                    });
                    asm.emit(XAsmInst::Nop)?;
                }
                CfgOp::DeoptGuard {
                    cond,
                    deopt_id,
                    live_values,
                } => {
                    let c = x64_load_gpr(&mut asm, alloc.home_at(*cond, ip), X64_GPR_A)?;
                    asm.emit(XAsmInst::CmpRI { left: c, imm: 0 })?;
                    let stub_label = asm.create_label()?;
                    asm.jcc(XCond::Equal, stub_label);
                    let locs = live_values
                        .iter()
                        .map(|&v| RootLocation {
                            value: v,
                            home: alloc.home_at(v, ip),
                        })
                        .collect();
                    deopt_stubs.push((stub_label, *deopt_id, locs));
                }
                op => {
                    let dst_home = inst.result.map(|r| alloc.home_at(r, ip + 1));
                    x64_emit_op(&mut asm, op, dst_home, alloc, ip)?;
                }
            }
        }
        let bend = alloc.block_end[bi];
        match &block.terminator {
            CfgLTerminator::Jump(edge) => {
                let moves = edge_parallel_moves(cfg, alloc, bi, edge);
                resolve_parallel_copies(
                    moves,
                    PhysicalHome::Gpr(X64_GPR_C),
                    PhysicalHome::Fpr(X64_FPR_B),
                    |dst, src| x64_move_home(&mut asm, dst, src),
                )?;
                asm.jmp(labels[edge.target]);
            }
            CfgLTerminator::Branch {
                cond,
                then_edge,
                else_edge,
            } => {
                let c = x64_load_gpr(&mut asm, alloc.home_at(*cond, bend), X64_GPR_A)?;
                asm.emit(XAsmInst::CmpRI { left: c, imm: 0 })?;
                asm.jcc(XCond::NotEqual, labels[then_edge.target]);
                asm.jmp(labels[else_edge.target]);
            }
            CfgLTerminator::Return(val) => {
                let home = alloc.home_at(*val, bend);
                match cfg.return_type {
                    ValueType::I64 => {
                        let r = x64_load_gpr(&mut asm, home, 0)?;
                        if r != 0 {
                            asm.emit(XAsmInst::MovRR { dst: 0, src: r })?;
                        }
                    }
                    ValueType::F64 => {
                        let f = x64_load_fpr(&mut asm, home, X64_FPR_A)?;
                        asm.emit(XAsmInst::MovqToGpr {
                            dst_gpr: 0,
                            src_xmm: XmmReg(f),
                        })?;
                    }
                }
                x64_epilogue(&mut asm, frame_size)?;
            }
            CfgLTerminator::Trap(code) => {
                asm.emit(XAsmInst::MovImm64 {
                    dst: 0,
                    imm: u64::from(*code),
                })?;
                x64_epilogue(&mut asm, frame_size)?;
            }
        }
    }

    for (stub_label, deopt_id, locs) in deopt_stubs {
        asm.bind_label(stub_label)?;
        let code_offset = u32::try_from(asm.offset()).map_err(|_| CodegenError::FrameTooLarge)?;
        deopt_points.push(DeoptPoint {
            code_offset,
            deopt_id,
            frame_size,
            live_values: locs,
        });
        asm.emit(XAsmInst::MovImm64 {
            dst: 0,
            imm: u64::from(deopt_id),
        })?;
        x64_epilogue(&mut asm, frame_size)?;
    }

    asm.set_unwind(UnwindInfo {
        prologue_size,
        stack_size: frame_size,
        has_frame_pointer: false,
        fp_prologue_offset: 0,
        saved_gprs: Vec::new(),
        saved_fprs: Vec::new(),
    });
    let code = asm.finish()?;
    Ok(CompiledCfg {
        code,
        stack_maps,
        deopt_points,
        frame_size,
        split_count: alloc.split_count,
    })
}

#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
fn x64_emit_op(
    asm: &mut X86_64Assembler,
    op: &CfgOp,
    dst_home: Option<PhysicalHome>,
    alloc: &SplitAlloc,
    ip: usize,
) -> Result<(), CodegenError> {
    let g = |v: CfgVal, s: u8, a: &mut X86_64Assembler| -> Result<u8, CodegenError> {
        x64_load_gpr(a, alloc.home_at(v, ip), s)
    };
    let f = |v: CfgVal, s: u8, a: &mut X86_64Assembler| -> Result<u8, CodegenError> {
        x64_load_fpr(a, alloc.home_at(v, ip), s)
    };
    match *op {
        CfgOp::IConst(imm) => {
            asm.emit(XAsmInst::MovImm64 {
                dst: X64_GPR_A,
                imm: imm.cast_unsigned(),
            })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Gpr(X64_GPR_A))?;
            }
        }
        CfgOp::FConst(bits) => {
            asm.emit(XAsmInst::MovImm64 {
                dst: X64_GPR_A,
                imm: bits,
            })?;
            asm.emit(XAsmInst::MovqToXmm {
                dst_xmm: XmmReg(X64_FPR_A),
                src_gpr: X64_GPR_A,
            })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Fpr(X64_FPR_A))?;
            }
        }
        CfgOp::Add(a, b)
        | CfgOp::Sub(a, b)
        | CfgOp::Mul(a, b)
        | CfgOp::And(a, b)
        | CfgOp::Or(a, b)
        | CfgOp::Xor(a, b) => {
            let l = g(a, X64_GPR_A, asm)?;
            let r = g(b, X64_GPR_C, asm)?;
            if l != X64_GPR_A {
                asm.emit(XAsmInst::MovRR {
                    dst: X64_GPR_A,
                    src: l,
                })?;
            }
            let inst = match *op {
                CfgOp::Add(_, _) => XAsmInst::AddRR {
                    dst: X64_GPR_A,
                    right: r,
                },
                CfgOp::Sub(_, _) => XAsmInst::SubRR {
                    dst: X64_GPR_A,
                    right: r,
                },
                CfgOp::Mul(_, _) => XAsmInst::ImulRR {
                    dst: X64_GPR_A,
                    right: r,
                },
                CfgOp::And(_, _) => XAsmInst::AndRR {
                    dst: X64_GPR_A,
                    right: r,
                },
                CfgOp::Or(_, _) => XAsmInst::OrRR {
                    dst: X64_GPR_A,
                    right: r,
                },
                _ => XAsmInst::XorRR {
                    dst: X64_GPR_A,
                    right: r,
                },
            };
            asm.emit(inst)?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Gpr(X64_GPR_A))?;
            }
        }
        CfgOp::Shl(a, b) | CfgOp::Lsr(a, b) => {
            let l = g(a, X64_GPR_A, asm)?;
            if l != X64_GPR_A {
                asm.emit(XAsmInst::MovRR {
                    dst: X64_GPR_A,
                    src: l,
                })?;
            }
            let r = g(b, X64_RCX, asm)?;
            if r != X64_RCX {
                asm.emit(XAsmInst::MovRR {
                    dst: X64_RCX,
                    src: r,
                })?;
            }
            if matches!(*op, CfgOp::Shl(_, _)) {
                asm.emit(XAsmInst::ShlCl { dst: X64_GPR_A })?;
            } else {
                asm.emit(XAsmInst::ShrCl { dst: X64_GPR_A })?;
            }
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Gpr(X64_GPR_A))?;
            }
        }
        CfgOp::FAdd(a, b) | CfgOp::FSub(a, b) | CfgOp::FMul(a, b) | CfgOp::FDiv(a, b) => {
            let l = f(a, X64_FPR_A, asm)?;
            let r = f(b, X64_FPR_B, asm)?;
            if l != X64_FPR_A {
                asm.emit(XAsmInst::MovSdRR {
                    dst_xmm: XmmReg(X64_FPR_A),
                    src_xmm: XmmReg(l),
                })?;
            }
            let inst = match *op {
                CfgOp::FAdd(_, _) => XAsmInst::AddSd {
                    dst_xmm: XmmReg(X64_FPR_A),
                    right_xmm: XmmReg(r),
                },
                CfgOp::FSub(_, _) => XAsmInst::SubSd {
                    dst_xmm: XmmReg(X64_FPR_A),
                    right_xmm: XmmReg(r),
                },
                CfgOp::FMul(_, _) => XAsmInst::MulSd {
                    dst_xmm: XmmReg(X64_FPR_A),
                    right_xmm: XmmReg(r),
                },
                _ => XAsmInst::DivSd {
                    dst_xmm: XmmReg(X64_FPR_A),
                    right_xmm: XmmReg(r),
                },
            };
            asm.emit(inst)?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Fpr(X64_FPR_A))?;
            }
        }
        CfgOp::FNeg(a) => {
            let s = f(a, X64_FPR_A, asm)?;
            asm.emit(XAsmInst::MovqToGpr {
                dst_gpr: X64_GPR_A,
                src_xmm: XmmReg(s),
            })?;
            asm.emit(XAsmInst::MovImm64 {
                dst: X64_GPR_C,
                imm: 1_u64 << 63,
            })?;
            asm.emit(XAsmInst::XorRR {
                dst: X64_GPR_A,
                right: X64_GPR_C,
            })?;
            asm.emit(XAsmInst::MovqToXmm {
                dst_xmm: XmmReg(X64_FPR_A),
                src_gpr: X64_GPR_A,
            })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Fpr(X64_FPR_A))?;
            }
        }
        CfgOp::FAbs(a) => {
            let s = f(a, X64_FPR_A, asm)?;
            asm.emit(XAsmInst::MovqToGpr {
                dst_gpr: X64_GPR_A,
                src_xmm: XmmReg(s),
            })?;
            asm.emit(XAsmInst::MovImm64 {
                dst: X64_GPR_C,
                imm: !(1_u64 << 63),
            })?;
            asm.emit(XAsmInst::AndRR {
                dst: X64_GPR_A,
                right: X64_GPR_C,
            })?;
            asm.emit(XAsmInst::MovqToXmm {
                dst_xmm: XmmReg(X64_FPR_A),
                src_gpr: X64_GPR_A,
            })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Fpr(X64_FPR_A))?;
            }
        }
        CfgOp::FSqrt(a) => {
            let s = f(a, X64_FPR_A, asm)?;
            asm.emit(XAsmInst::SqrtSd {
                dst_xmm: XmmReg(X64_FPR_A),
                src_xmm: XmmReg(s),
            })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Fpr(X64_FPR_A))?;
            }
        }
        CfgOp::FCvtToS64(a) => {
            let s = f(a, X64_FPR_A, asm)?;
            if s != X64_FPR_A {
                asm.emit(XAsmInst::MovSdRR {
                    dst_xmm: XmmReg(X64_FPR_A),
                    src_xmm: XmmReg(s),
                })?;
            }
            asm.emit(XAsmInst::CvttSd2Si {
                dst_gpr: X64_GPR_B,
                src_xmm: XmmReg(X64_FPR_A),
            })?;
            asm.emit(XAsmInst::MovImm64 {
                dst: X64_GPR_C,
                imm: X64_F64_TWO_POW_63,
            })?;
            asm.emit(XAsmInst::MovqToXmm {
                dst_xmm: XmmReg(X64_FPR_B),
                src_gpr: X64_GPR_C,
            })?;
            asm.emit(XAsmInst::MovImm64 {
                dst: X64_GPR_C,
                imm: i64::MAX.cast_unsigned(),
            })?;
            asm.emit(XAsmInst::UcomiSd {
                left_xmm: XmmReg(X64_FPR_A),
                right_xmm: XmmReg(X64_FPR_B),
            })?;
            asm.emit(XAsmInst::CmovCC {
                cond: XCond::AboveEqual,
                dst: X64_GPR_B,
                src: X64_GPR_C,
            })?;
            asm.emit(XAsmInst::XorRR {
                dst: X64_GPR_C,
                right: X64_GPR_C,
            })?;
            asm.emit(XAsmInst::UcomiSd {
                left_xmm: XmmReg(X64_FPR_A),
                right_xmm: XmmReg(X64_FPR_A),
            })?;
            asm.emit(XAsmInst::CmovCC {
                cond: XCond::Parity,
                dst: X64_GPR_B,
                src: X64_GPR_C,
            })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Gpr(X64_GPR_B))?;
            }
        }
        CfgOp::SCvtToF64(a) => {
            let s = g(a, X64_GPR_A, asm)?;
            asm.emit(XAsmInst::Cvtsi2Sd {
                dst_xmm: XmmReg(X64_FPR_A),
                src_gpr: s,
            })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Fpr(X64_FPR_A))?;
            }
        }
        CfgOp::BitcastI64ToF64(a) => {
            let s = g(a, X64_GPR_A, asm)?;
            asm.emit(XAsmInst::MovqToXmm {
                dst_xmm: XmmReg(X64_FPR_A),
                src_gpr: s,
            })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Fpr(X64_FPR_A))?;
            }
        }
        CfgOp::BitcastF64ToI64(a) => {
            let s = f(a, X64_FPR_A, asm)?;
            asm.emit(XAsmInst::MovqToGpr {
                dst_gpr: X64_GPR_A,
                src_xmm: XmmReg(s),
            })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Gpr(X64_GPR_A))?;
            }
        }
        CfgOp::ICmp(cond, a, b) => {
            let l = g(a, X64_GPR_A, asm)?;
            let r = g(b, X64_GPR_C, asm)?;
            asm.emit(XAsmInst::CmpRR { left: l, right: r })?;
            // `MovImm64` preserves RFLAGS from `CmpRR` (unlike `XorRR`).
            asm.emit(XAsmInst::MovImm64 {
                dst: X64_GPR_A,
                imm: 0,
            })?;
            asm.emit(XAsmInst::MovImm64 {
                dst: X64_GPR_C,
                imm: 1,
            })?;
            asm.emit(XAsmInst::CmovCC {
                cond: x64_icmp_cond(cond),
                dst: X64_GPR_A,
                src: X64_GPR_C,
            })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Gpr(X64_GPR_A))?;
            }
        }
        CfgOp::FCmp(cond, a, b) => {
            let l = f(a, X64_FPR_A, asm)?;
            let r = f(b, X64_FPR_B, asm)?;
            asm.emit(XAsmInst::XorRR {
                dst: X64_GPR_A,
                right: X64_GPR_A,
            })?;
            asm.emit(XAsmInst::MovImm64 {
                dst: X64_GPR_C,
                imm: 1,
            })?;
            match cond {
                CfgCond::Gt | CfgCond::Ugt => {
                    asm.emit(XAsmInst::UcomiSd {
                        left_xmm: XmmReg(l),
                        right_xmm: XmmReg(r),
                    })?;
                    asm.emit(XAsmInst::CmovCC {
                        cond: XCond::Above,
                        dst: X64_GPR_A,
                        src: X64_GPR_C,
                    })?;
                }
                CfgCond::Ge | CfgCond::Uge => {
                    asm.emit(XAsmInst::UcomiSd {
                        left_xmm: XmmReg(l),
                        right_xmm: XmmReg(r),
                    })?;
                    asm.emit(XAsmInst::CmovCC {
                        cond: XCond::AboveEqual,
                        dst: X64_GPR_A,
                        src: X64_GPR_C,
                    })?;
                }
                CfgCond::Lt | CfgCond::Ult => {
                    asm.emit(XAsmInst::UcomiSd {
                        left_xmm: XmmReg(r),
                        right_xmm: XmmReg(l),
                    })?;
                    asm.emit(XAsmInst::CmovCC {
                        cond: XCond::Above,
                        dst: X64_GPR_A,
                        src: X64_GPR_C,
                    })?;
                }
                CfgCond::Le | CfgCond::Ule => {
                    asm.emit(XAsmInst::UcomiSd {
                        left_xmm: XmmReg(r),
                        right_xmm: XmmReg(l),
                    })?;
                    asm.emit(XAsmInst::CmovCC {
                        cond: XCond::AboveEqual,
                        dst: X64_GPR_A,
                        src: X64_GPR_C,
                    })?;
                }
                CfgCond::Eq => {
                    asm.emit(XAsmInst::UcomiSd {
                        left_xmm: XmmReg(l),
                        right_xmm: XmmReg(r),
                    })?;
                    asm.emit(XAsmInst::CmovCC {
                        cond: XCond::Equal,
                        dst: X64_GPR_A,
                        src: X64_GPR_C,
                    })?;
                    // `MovImm64` preserves PF from `UcomiSd` (unlike `XorRR`).
                    asm.emit(XAsmInst::MovImm64 {
                        dst: X64_GPR_C,
                        imm: 0,
                    })?;
                    asm.emit(XAsmInst::CmovCC {
                        cond: XCond::Parity,
                        dst: X64_GPR_A,
                        src: X64_GPR_C,
                    })?;
                }
                CfgCond::Ne => {
                    asm.emit(XAsmInst::UcomiSd {
                        left_xmm: XmmReg(l),
                        right_xmm: XmmReg(r),
                    })?;
                    asm.emit(XAsmInst::CmovCC {
                        cond: XCond::NotEqual,
                        dst: X64_GPR_A,
                        src: X64_GPR_C,
                    })?;
                    asm.emit(XAsmInst::CmovCC {
                        cond: XCond::Parity,
                        dst: X64_GPR_A,
                        src: X64_GPR_C,
                    })?;
                }
            }
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Gpr(X64_GPR_A))?;
            }
        }
        CfgOp::Select {
            cond,
            if_true,
            if_false,
        } => {
            let c = g(cond, X64_GPR_B, asm)?;
            let t = g(if_true, X64_GPR_C, asm)?;
            let fl = g(if_false, X64_GPR_A, asm)?;
            asm.emit(XAsmInst::CmpRI { left: c, imm: 0 })?;
            if fl != X64_GPR_A {
                asm.emit(XAsmInst::MovRR {
                    dst: X64_GPR_A,
                    src: fl,
                })?;
            }
            asm.emit(XAsmInst::CmovCC {
                cond: XCond::NotEqual,
                dst: X64_GPR_A,
                src: t,
            })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Gpr(X64_GPR_A))?;
            }
        }
        CfgOp::Load {
            addr,
            offset,
            width,
            signed,
        } => {
            let base = g(addr, X64_GPR_A, asm)?;
            asm.emit(XAsmInst::Load {
                width: x64_width(width),
                signed,
                dst: X64_GPR_A,
                mem: XMem::base_disp(base, offset),
            })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Gpr(X64_GPR_A))?;
            }
        }
        CfgOp::Store {
            addr,
            offset,
            width,
            value,
        } => {
            let base = g(addr, X64_GPR_A, asm)?;
            let v = g(value, X64_GPR_C, asm)?;
            asm.emit(XAsmInst::Store {
                width: x64_width(width),
                src: v,
                mem: XMem::base_disp(base, offset),
            })?;
        }
        CfgOp::LoadF64 { addr, offset } => {
            let base = g(addr, X64_GPR_A, asm)?;
            asm.emit(XAsmInst::LoadSd {
                dst_xmm: XmmReg(X64_FPR_A),
                mem: XMem::base_disp(base, offset),
            })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Fpr(X64_FPR_A))?;
            }
        }
        CfgOp::StoreF64 {
            addr,
            offset,
            value,
        } => {
            let base = g(addr, X64_GPR_A, asm)?;
            let v = f(value, X64_FPR_A, asm)?;
            asm.emit(XAsmInst::StoreSd {
                src_xmm: XmmReg(v),
                mem: XMem::base_disp(base, offset),
            })?;
        }
        CfgOp::CallIndirect { target, ref args } => {
            // Stash target in R11 (`X64_GPR_C`); argument copy uses R10 & X64_FPR_A.
            let t = g(target, X64_GPR_C, asm)?;
            if t != X64_GPR_C {
                asm.emit(XAsmInst::MovRR {
                    dst: X64_GPR_C,
                    src: t,
                })?;
            }
            let sysv = [X64_RDI, X64_RSI, X64_RDX, X64_RCX];
            let arg_moves: Vec<(PhysicalHome, PhysicalHome)> = args
                .iter()
                .enumerate()
                .map(|(i, &a)| (PhysicalHome::Gpr(sysv[i]), alloc.home_at(a, ip)))
                .collect();
            resolve_parallel_copies(
                arg_moves,
                PhysicalHome::Gpr(X64_GPR_A),
                PhysicalHome::Fpr(X64_FPR_A),
                |dst, src| x64_move_home(asm, dst, src),
            )?;
            asm.emit(XAsmInst::CallReg { target: X64_GPR_C })?;
            if let Some(d) = dst_home {
                x64_move_home(asm, d, PhysicalHome::Gpr(0))?;
            }
        }
        CfgOp::Safepoint { .. } | CfgOp::DeoptGuard { .. } => {}
    }
    Ok(())
}

const fn x64_icmp_cond(cond: CfgCond) -> XCond {
    match cond {
        CfgCond::Eq => XCond::Equal,
        CfgCond::Ne => XCond::NotEqual,
        CfgCond::Lt => XCond::Less,
        CfgCond::Le => XCond::LessEqual,
        CfgCond::Gt => XCond::Greater,
        CfgCond::Ge => XCond::GreaterEqual,
        CfgCond::Ult => XCond::Below,
        CfgCond::Ule => XCond::BelowEqual,
        CfgCond::Ugt => XCond::Above,
        CfgCond::Uge => XCond::AboveEqual,
    }
}

const fn x64_width(w: CfgMemWidth) -> XWidth {
    match w {
        CfgMemWidth::I8 => XWidth::Byte,
        CfgMemWidth::I16 => XWidth::Half,
        CfgMemWidth::I32 => XWidth::Word,
        CfgMemWidth::I64 => XWidth::Dword,
    }
}

fn x64_epilogue(asm: &mut X86_64Assembler, frame_size: u32) -> Result<(), CodegenError> {
    if frame_size > 0 {
        asm.emit(XAsmInst::AddRI {
            dst: X64_RSP,
            imm: i32::try_from(frame_size).map_err(|_| CodegenError::FrameTooLarge)?,
        })?;
    }
    asm.emit(XAsmInst::Ret)
}

fn x64_load_gpr(
    asm: &mut X86_64Assembler,
    home: PhysicalHome,
    scratch: u8,
) -> Result<u8, CodegenError> {
    match home {
        PhysicalHome::Gpr(r) => Ok(r),
        PhysicalHome::Fpr(f) => {
            asm.emit(XAsmInst::MovqToGpr {
                dst_gpr: scratch,
                src_xmm: XmmReg(f),
            })?;
            Ok(scratch)
        }
        PhysicalHome::StackSlot(off) => {
            asm.emit(XAsmInst::Load {
                width: XWidth::Dword,
                signed: false,
                dst: scratch,
                mem: XMem::base_disp(
                    X64_RSP,
                    i32::try_from(off).map_err(|_| CodegenError::FrameTooLarge)?,
                ),
            })?;
            Ok(scratch)
        }
    }
}

fn x64_load_fpr(
    asm: &mut X86_64Assembler,
    home: PhysicalHome,
    scratch: u8,
) -> Result<u8, CodegenError> {
    match home {
        PhysicalHome::Fpr(f) => Ok(f),
        PhysicalHome::Gpr(r) => {
            asm.emit(XAsmInst::MovqToXmm {
                dst_xmm: XmmReg(scratch),
                src_gpr: r,
            })?;
            Ok(scratch)
        }
        PhysicalHome::StackSlot(off) => {
            asm.emit(XAsmInst::LoadSd {
                dst_xmm: XmmReg(scratch),
                mem: XMem::base_disp(
                    X64_RSP,
                    i32::try_from(off).map_err(|_| CodegenError::FrameTooLarge)?,
                ),
            })?;
            Ok(scratch)
        }
    }
}

fn x64_move_home(
    asm: &mut X86_64Assembler,
    dst: PhysicalHome,
    src: PhysicalHome,
) -> Result<(), CodegenError> {
    if dst == src {
        return Ok(());
    }
    match (dst, src) {
        (PhysicalHome::Gpr(d), PhysicalHome::Gpr(s)) => {
            asm.emit(XAsmInst::MovRR { dst: d, src: s })
        }
        (PhysicalHome::Fpr(d), PhysicalHome::Fpr(s)) => asm.emit(XAsmInst::MovSdRR {
            dst_xmm: XmmReg(d),
            src_xmm: XmmReg(s),
        }),
        (PhysicalHome::Gpr(d), PhysicalHome::Fpr(s)) => asm.emit(XAsmInst::MovqToGpr {
            dst_gpr: d,
            src_xmm: XmmReg(s),
        }),
        (PhysicalHome::Fpr(d), PhysicalHome::Gpr(s)) => asm.emit(XAsmInst::MovqToXmm {
            dst_xmm: XmmReg(d),
            src_gpr: s,
        }),
        (PhysicalHome::Gpr(d), PhysicalHome::StackSlot(off)) => asm.emit(XAsmInst::Load {
            width: XWidth::Dword,
            signed: false,
            dst: d,
            mem: XMem::base_disp(
                X64_RSP,
                i32::try_from(off).map_err(|_| CodegenError::FrameTooLarge)?,
            ),
        }),
        (PhysicalHome::StackSlot(off), PhysicalHome::Gpr(s)) => asm.emit(XAsmInst::Store {
            width: XWidth::Dword,
            src: s,
            mem: XMem::base_disp(
                X64_RSP,
                i32::try_from(off).map_err(|_| CodegenError::FrameTooLarge)?,
            ),
        }),
        (PhysicalHome::Fpr(d), PhysicalHome::StackSlot(off)) => asm.emit(XAsmInst::LoadSd {
            dst_xmm: XmmReg(d),
            mem: XMem::base_disp(
                X64_RSP,
                i32::try_from(off).map_err(|_| CodegenError::FrameTooLarge)?,
            ),
        }),
        (PhysicalHome::StackSlot(off), PhysicalHome::Fpr(s)) => asm.emit(XAsmInst::StoreSd {
            src_xmm: XmmReg(s),
            mem: XMem::base_disp(
                X64_RSP,
                i32::try_from(off).map_err(|_| CodegenError::FrameTooLarge)?,
            ),
        }),
        (PhysicalHome::StackSlot(doff), PhysicalHome::StackSlot(soff)) => {
            asm.emit(XAsmInst::Load {
                width: XWidth::Dword,
                signed: false,
                dst: X64_GPR_A,
                mem: XMem::base_disp(
                    X64_RSP,
                    i32::try_from(soff).map_err(|_| CodegenError::FrameTooLarge)?,
                ),
            })?;
            asm.emit(XAsmInst::Store {
                width: XWidth::Dword,
                src: X64_GPR_A,
                mem: XMem::base_disp(
                    X64_RSP,
                    i32::try_from(doff).map_err(|_| CodegenError::FrameTooLarge)?,
                ),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{LInst, VReg, allocate};
    use crate::arm64::{PInst, encode};
    use crate::emu::run;
    use crate::ir::Opcode;

    fn xor_chain(count: u16) -> Result<Vec<LInst>, crate::error::CodegenError> {
        let mut insts = Vec::new();
        let mut sources = Vec::new();
        for value in 1..=count {
            let dst = VReg(value - 1);
            sources.push(dst);
            insts.push(LInst::MovZ {
                dst,
                imm16: value,
                shift_hw: 0,
            });
        }
        let Some(first) = sources.first().copied() else {
            return Err(crate::error::CodegenError::Internal("xor chain"));
        };
        let mut acc = first;
        let mut next = count;
        for src in sources.iter().copied().skip(1) {
            let dst = VReg(next);
            next = next
                .checked_add(1)
                .ok_or(crate::error::CodegenError::TooManyValues)?;
            insts.push(LInst::Binary {
                op: Opcode::Xor,
                dst,
                left: acc,
                right: src,
            });
            acc = dst;
        }
        insts.push(LInst::Ret { value: acc });
        Ok(insts)
    }

    #[test]
    fn spilled_xor_chain_reloads_and_matches() -> Result<(), crate::error::CodegenError> {
        let insts = xor_chain(20)?;
        let machine = allocate(&insts)?;
        assert!(
            machine
                .iter()
                .any(|inst| matches!(inst, PInst::StrSp { .. }))
        );
        assert!(
            machine
                .iter()
                .any(|inst| matches!(inst, PInst::LdrSp { .. }))
        );
        let bytes = encode(&machine)?;
        let expected = (1..=20_u64).fold(0, |acc, value| acc ^ value);
        assert_eq!(run(&bytes, &[])?, expected);
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "linux")))]
        assert_eq!(
            crate::wx::execute(crate::TargetArch::Arm64, &bytes, &[])?,
            expected
        );
        Ok(())
    }

    #[test]
    fn spilled_float_adds_reload_and_match() -> Result<(), crate::error::CodegenError> {
        let count = 16_u16;
        let mut insts = Vec::new();
        let mut sources = Vec::new();
        for value in 1..=count {
            let dst = VReg(value - 1);
            sources.push(dst);
            insts.push(LInst::MovZ {
                dst,
                imm16: 0x3FF0 + value,
                shift_hw: 3,
            });
        }
        let Some(first) = sources.first().copied() else {
            return Err(crate::error::CodegenError::Internal("float chain"));
        };
        let mut acc = first;
        let mut next = count;
        let mut expected_bits = u64::from(0x3FF1_u16) << 48;
        for src in sources.iter().copied().skip(1) {
            let dst = VReg(next);
            next = next
                .checked_add(1)
                .ok_or(crate::error::CodegenError::TooManyValues)?;
            insts.push(LInst::Binary {
                op: Opcode::FAdd,
                dst,
                left: acc,
                right: src,
            });
            let lane = u16::try_from(src.index())
                .ok()
                .and_then(|index| 0x3FF0_u16.checked_add(index))
                .and_then(|lane| lane.checked_add(1))
                .ok_or(crate::error::CodegenError::Internal("float lane"))?;
            let right_bits = u64::from(lane) << 48;
            expected_bits = (f64::from_bits(expected_bits) + f64::from_bits(right_bits)).to_bits();
            acc = dst;
        }
        insts.push(LInst::Ret { value: acc });
        let machine = allocate(&insts)?;
        assert!(
            machine
                .iter()
                .any(|inst| matches!(inst, PInst::StrSp { .. }))
        );
        assert!(
            machine
                .iter()
                .any(|inst| matches!(inst, PInst::Fadd { .. }))
        );
        let bytes = encode(&machine)?;
        assert_eq!(run(&bytes, &[])?, expected_bits);
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "linux")))]
        assert_eq!(
            crate::wx::execute(crate::TargetArch::Arm64, &bytes, &[])?,
            expected_bits
        );
        Ok(())
    }
}
