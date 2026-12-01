//! Graph-coloring register allocation for the lowered straight-line program.
//!
//! `x0` through `x13` are the palette. `x14` and `x15` are scratches used only
//! while a spilled operand is reloaded for one instruction. Spills live in the
//! frame allocated by `sub sp`, which is restored before `ret`.

use std::collections::BTreeSet;

use crate::arm64::{ArithImm, COND_LO, PInst, XZR, fits_arith_imm};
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
        Opcode::FAdd | Opcode::FSub | Opcode::FMul | Opcode::FDiv => {
            return Err(CodegenError::Internal("integer encoder saw a float op"));
        }
    })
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
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        assert_eq!(crate::wx::execute(&bytes, &[])?, expected);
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
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        assert_eq!(crate::wx::execute(&bytes, &[])?, expected_bits);
        Ok(())
    }
}
