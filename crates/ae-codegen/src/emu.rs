//! Safe interpreter of the `AArch64` bytes this core emits.
//!
//! [`run`] decodes instruction words and updates a register file. It does not
//! consult the SSA IR. [`crate::interpret`] remains the IR reference.

use crate::arm64::{ArithImm, PInst, decode_all};
use crate::error::CodegenError;
use crate::ir::fcvtzs;

const STACK: usize = 128 * 1024;
const CARRY: u8 = 1;
const ZERO: u8 = 2;
const NEGATIVE: u8 = 4;
const OVERFLOW: u8 = 8;

/// Executes `bytes` with integer arguments in `x0` upward.
pub(crate) fn run(bytes: &[u8], args: &[u64]) -> Result<u64, CodegenError> {
    if args.len() > 31 {
        return Err(CodegenError::Internal("emulator argument file"));
    }
    let insts = decode_all(bytes)?;
    let mut machine = Machine::new();
    for (index, value) in args.iter().copied().enumerate() {
        let reg =
            u8::try_from(index).map_err(|_| CodegenError::Internal("emulator argument file"))?;
        machine.write(reg, value);
    }
    for (pc, inst) in insts.iter().copied().enumerate() {
        if machine.step(inst, pc)? {
            return Ok(machine.read(0));
        }
    }
    Err(fault(insts.len()))
}

struct Machine {
    x: [u64; 31],
    /// Scalar double registers. Only the low 64 bits are used.
    v: [u64; 32],
    sp: usize,
    mem: Vec<u8>,
    flags: u8,
}

impl Machine {
    fn new() -> Self {
        Self {
            x: [0; 31],
            v: [0; 32],
            sp: STACK,
            mem: vec![0; STACK],
            flags: 0,
        }
    }

    fn step(&mut self, inst: PInst, pc: usize) -> Result<bool, CodegenError> {
        match inst {
            PInst::Ret => return Ok(true),
            PInst::Csdb => {}
            PInst::AddReg { dest, left, right } => {
                self.write(dest, self.read(left).wrapping_add(self.read(right)));
            }
            PInst::SubReg { dest, left, right } => {
                self.write(dest, self.read(left).wrapping_sub(self.read(right)));
            }
            PInst::AndReg { dest, left, right } => {
                self.write(dest, self.read(left) & self.read(right));
            }
            PInst::OrrReg { dest, left, right } => {
                self.write(dest, self.read(left) | self.read(right));
            }
            PInst::EorReg { dest, left, right } => {
                self.write(dest, self.read(left) ^ self.read(right));
            }
            PInst::Mul { dest, left, right } => {
                self.write(dest, self.read(left).wrapping_mul(self.read(right)));
            }
            PInst::Lsl { dest, left, right } => {
                self.write(
                    dest,
                    self.read(left).wrapping_shl(shift_count(self.read(right))),
                );
            }
            PInst::Lsr { dest, left, right } => {
                self.write(
                    dest,
                    self.read(left).wrapping_shr(shift_count(self.read(right))),
                );
            }
            PInst::AddImm { dest, left, imm } => {
                self.write(dest, self.read(left).wrapping_add(arith_u64(imm)));
            }
            PInst::SubImm { dest, left, imm } => {
                self.write(dest, self.read(left).wrapping_sub(arith_u64(imm)));
            }
            PInst::MovReg { dest, src } => self.write(dest, self.read(src)),
            PInst::MovZ {
                dest,
                imm16,
                shift_hw,
            } => self.write(dest, wide_bits(imm16, shift_hw, pc)?),
            PInst::MovK {
                dest,
                imm16,
                shift_hw,
            } => {
                let updated = insert_lane(self.read(dest), imm16, shift_hw, pc)?;
                self.write(dest, updated);
            }
            PInst::Cmp { left, right } => self.compare(self.read(left), self.read(right)),
            PInst::Csel {
                dest,
                left,
                right,
                cond,
            } => {
                let value = if self.cond_holds(cond) {
                    self.read(left)
                } else {
                    self.read(right)
                };
                self.write(dest, value);
            }
            PInst::SubSp { imm } => self.bump_sp(imm, true, pc)?,
            PInst::AddSp { imm } => self.bump_sp(imm, false, pc)?,
            PInst::StrSp { src, byte_off } => self.store(byte_off, self.read(src), pc)?,
            PInst::LdrSp { dest, byte_off } => {
                let value = self.load(byte_off, pc)?;
                self.write(dest, value);
            }
            PInst::Fadd { dest, left, right } => {
                let value = f64::from_bits(self.vread(left)) + f64::from_bits(self.vread(right));
                self.vwrite(dest, value.to_bits());
            }
            PInst::Fsub { dest, left, right } => {
                let value = f64::from_bits(self.vread(left)) - f64::from_bits(self.vread(right));
                self.vwrite(dest, value.to_bits());
            }
            PInst::Fmul { dest, left, right } => {
                let value = f64::from_bits(self.vread(left)) * f64::from_bits(self.vread(right));
                self.vwrite(dest, value.to_bits());
            }
            PInst::Fdiv { dest, left, right } => {
                let value = f64::from_bits(self.vread(left)) / f64::from_bits(self.vread(right));
                self.vwrite(dest, value.to_bits());
            }
            PInst::Frintz { dest, src } => {
                let value = f64::from_bits(self.vread(src)).trunc();
                self.vwrite(dest, value.to_bits());
            }
            PInst::FmovToD { dest, src } => self.vwrite(dest, self.read(src)),
            PInst::FmovToX { dest, src } => self.write(dest, self.vread(src)),
            PInst::Fcvtzs { dest, src } => self.write(dest, fcvtzs(self.vread(src))),
        }
        Ok(false)
    }

    fn vread(&self, reg: u8) -> u64 {
        self.v.get(usize::from(reg)).copied().unwrap_or(0)
    }

    fn vwrite(&mut self, reg: u8, value: u64) {
        if let Some(slot) = self.v.get_mut(usize::from(reg)) {
            *slot = value;
        }
    }

    fn read(&self, reg: u8) -> u64 {
        self.x.get(usize::from(reg)).copied().unwrap_or(0)
    }

    fn write(&mut self, reg: u8, value: u64) {
        if let Some(slot) = self.x.get_mut(usize::from(reg)) {
            *slot = value;
        }
    }

    fn compare(&mut self, left: u64, right: u64) {
        let (result, borrow) = left.overflowing_sub(right);
        let (_, overflow) = left.cast_signed().overflowing_sub(right.cast_signed());
        self.set_flag(CARRY, !borrow);
        self.set_flag(ZERO, result == 0);
        self.set_flag(NEGATIVE, result & (1_u64 << 63) != 0);
        self.set_flag(OVERFLOW, overflow);
    }

    fn set_flag(&mut self, flag: u8, on: bool) {
        if on {
            self.flags |= flag;
        } else {
            self.flags &= !flag;
        }
    }

    fn flag(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    fn cond_holds(&self, cond: u8) -> bool {
        let group = cond & 0xE;
        let held = match group {
            0 => self.flag(ZERO),
            2 => self.flag(CARRY),
            4 => self.flag(NEGATIVE),
            6 => self.flag(OVERFLOW),
            8 => self.flag(CARRY) && !self.flag(ZERO),
            10 => self.flag(NEGATIVE) == self.flag(OVERFLOW),
            12 => !self.flag(ZERO) && self.flag(NEGATIVE) == self.flag(OVERFLOW),
            14 => true,
            _ => false,
        };
        if cond & 1 == 1 && group != 14 {
            !held
        } else {
            held
        }
    }

    fn bump_sp(&mut self, imm: ArithImm, down: bool, pc: usize) -> Result<(), CodegenError> {
        let amount = arith_usize(imm, pc)?;
        if down {
            self.sp = self.sp.checked_sub(amount).ok_or(fault(pc))?;
            return Ok(());
        }
        let next = self.sp.checked_add(amount).ok_or(fault(pc))?;
        if next > self.mem.len() {
            return Err(fault(pc));
        }
        self.sp = next;
        Ok(())
    }

    fn store(&mut self, byte_off: u16, value: u64, pc: usize) -> Result<(), CodegenError> {
        let addr = self.addr(byte_off, pc)?;
        let Some(slot) = self.mem.get_mut(addr..addr.saturating_add(8)) else {
            return Err(fault(pc));
        };
        slot.copy_from_slice(&value.to_le_bytes());
        Ok(())
    }

    fn load(&self, byte_off: u16, pc: usize) -> Result<u64, CodegenError> {
        let addr = self.addr(byte_off, pc)?;
        let Some(slot) = self.mem.get(addr..addr.saturating_add(8)) else {
            return Err(fault(pc));
        };
        let mut buf = [0_u8; 8];
        buf.copy_from_slice(slot);
        Ok(u64::from_le_bytes(buf))
    }

    fn addr(&self, byte_off: u16, pc: usize) -> Result<usize, CodegenError> {
        let start = self
            .sp
            .checked_add(usize::from(byte_off))
            .ok_or(fault(pc))?;
        let end = start.checked_add(8).ok_or(fault(pc))?;
        if end > self.mem.len() {
            return Err(fault(pc));
        }
        Ok(start)
    }
}

fn arith_u64(imm: ArithImm) -> u64 {
    let value = u64::from(imm.imm12);
    if imm.shift12 { value << 12 } else { value }
}

fn arith_usize(imm: ArithImm, pc: usize) -> Result<usize, CodegenError> {
    usize::try_from(arith_u64(imm)).map_err(|_| fault(pc))
}

fn wide_bits(imm16: u16, shift_hw: u8, pc: usize) -> Result<u64, CodegenError> {
    Ok(u64::from(imm16) << lane_shift(shift_hw, pc)?)
}

fn insert_lane(current: u64, imm16: u16, shift_hw: u8, pc: usize) -> Result<u64, CodegenError> {
    let shift = lane_shift(shift_hw, pc)?;
    let mask = 0xFFFF_u64 << shift;
    Ok((current & !mask) | (u64::from(imm16) << shift))
}

fn lane_shift(shift_hw: u8, pc: usize) -> Result<u32, CodegenError> {
    if shift_hw > 3 {
        return Err(fault(pc));
    }
    Ok(u32::from(shift_hw).saturating_mul(16))
}

fn shift_count(amount: u64) -> u32 {
    u32::try_from(amount & 63).unwrap_or_default()
}

fn fault(pc: usize) -> CodegenError {
    CodegenError::EmulateFault { pc }
}

#[cfg(test)]
mod tests {
    use super::run;
    use crate::arm64::{COND_LO, PInst, XZR, encode};

    #[test]
    fn decodes_and_executes_add() -> Result<(), crate::error::CodegenError> {
        let bytes = encode(&[
            PInst::AddReg {
                dest: 0,
                left: 0,
                right: 1,
            },
            PInst::Ret,
        ])?;
        assert_eq!(run(&bytes, &[20, 22])?, 42);
        Ok(())
    }

    #[test]
    fn masked_compare_is_branchless() -> Result<(), crate::error::CodegenError> {
        let bytes = encode(&[
            PInst::Cmp { left: 0, right: 1 },
            PInst::Csel {
                dest: 0,
                left: 0,
                right: XZR,
                cond: COND_LO,
            },
            PInst::Csdb,
            PInst::Ret,
        ])?;
        assert_eq!(run(&bytes, &[5, 10])?, 5);
        assert_eq!(run(&bytes, &[10, 10])?, 0);
        assert_eq!(run(&bytes, &[12, 10])?, 0);
        Ok(())
    }
}
