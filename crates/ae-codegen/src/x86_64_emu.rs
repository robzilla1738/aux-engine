//! Safe interpreter of the `x86-64` System V AMD64 bytes emitted by
//! [`crate::x86_64`].
//!
//! [`run`] decodes raw machine bytes and executes them against a 16-GPR, 8-XMM,
//! 128 KiB stack machine without consulting the SSA IR. Callee-saved registers
//! (`rbx`, `rbp`, `r12`–`r15`) are seeded with sentinel patterns and verified
//! preserved on `ret`.

use crate::error::CodegenError;
use crate::x86_64::{Cond, RAX, RCX, RSP, SYSV_ARG_REGS, XInst, decode_all};

const STACK_SIZE: usize = 128 * 1024;
/// Entry `rsp`: leaves 64 bytes above for the 8-byte return address and
/// System V stack arguments `6` and `7`, with `(ENTRY_RSP + 8) % 16 == 0`.
const ENTRY_RSP: usize = STACK_SIZE - 72;

const FLAG_CF: u8 = 1;
const FLAG_ZF: u8 = 2;
const FLAG_PF: u8 = 4;

const CALLEE_SAVED: [(usize, u64); 6] = [
    (3, 0xCAFE_BABE_0000_0003),
    (5, 0xCAFE_BABE_0000_0005),
    (12, 0xCAFE_BABE_0000_000C),
    (13, 0xCAFE_BABE_0000_000D),
    (14, 0xCAFE_BABE_0000_000E),
    (15, 0xCAFE_BABE_0000_000F),
];

/// Executes `x86-64` machine `bytes` under the System V AMD64 calling convention.
pub(crate) fn run(bytes: &[u8], args: &[u64]) -> Result<u64, CodegenError> {
    if args.len() > 8 {
        return Err(CodegenError::Internal("x86-64 emulator argument file"));
    }
    let insts = decode_all(bytes)?;
    let mut machine = Machine::new(args)?;
    for (pc, inst) in insts.iter().copied().enumerate() {
        if machine.step(inst, pc)? {
            machine.verify_abi(pc)?;
            return Ok(machine.gpr[usize::from(RAX)]);
        }
    }
    Err(CodegenError::EmulateFault { pc: insts.len() })
}

struct Machine {
    gpr: [u64; 16],
    xmm: [u64; 8],
    mem: Vec<u8>,
    flags: u8,
}

impl Machine {
    fn new(args: &[u64]) -> Result<Self, CodegenError> {
        let mut gpr = [0_u64; 16];
        for &(reg, sentinel) in &CALLEE_SAVED {
            gpr[reg] = sentinel;
        }
        let Ok(entry_rsp) = u64::try_from(ENTRY_RSP) else {
            return Err(CodegenError::Internal("x86-64 stack geometry"));
        };
        gpr[usize::from(RSP)] = entry_rsp;
        let mut mem = vec![0_u8; STACK_SIZE];
        // Return address sentinel at `[rsp]`.
        mem[ENTRY_RSP..ENTRY_RSP + 8].copy_from_slice(&0xDEAD_BEEF_CAFE_F00D_u64.to_le_bytes());

        for (index, &value) in args.iter().enumerate() {
            if let Some(&reg) = SYSV_ARG_REGS.get(index) {
                gpr[usize::from(reg)] = value;
            } else {
                let stack_off = ENTRY_RSP + 8 + (index - 6) * 8;
                mem[stack_off..stack_off + 8].copy_from_slice(&value.to_le_bytes());
            }
        }
        Ok(Self {
            gpr,
            xmm: [0; 8],
            mem,
            flags: 0,
        })
    }

    fn verify_abi(&self, pc: usize) -> Result<(), CodegenError> {
        let Ok(entry_rsp) = u64::try_from(ENTRY_RSP) else {
            return Err(CodegenError::EmulateFault { pc });
        };
        if self.gpr[usize::from(RSP)] != entry_rsp {
            return Err(CodegenError::EmulateFault { pc });
        }
        for &(reg, sentinel) in &CALLEE_SAVED {
            if self.gpr[reg] != sentinel {
                return Err(CodegenError::EmulateFault { pc });
            }
        }
        Ok(())
    }

    fn read_gpr(&self, reg: u8) -> u64 {
        self.gpr[usize::from(reg & 15)]
    }

    fn write_gpr(&mut self, reg: u8, value: u64) {
        self.gpr[usize::from(reg & 15)] = value;
    }

    fn set_int_flags(&mut self, result: u64, carry: bool) {
        let mut flags = 0;
        if carry {
            flags |= FLAG_CF;
        }
        if result == 0 {
            flags |= FLAG_ZF;
        }
        self.flags = flags;
    }

    fn cond_holds(&self, cond: Cond) -> bool {
        match cond {
            Cond::Below => self.flags & FLAG_CF != 0,
            Cond::AboveEqual => self.flags & FLAG_CF == 0,
            Cond::Equal => self.flags & FLAG_ZF != 0,
            Cond::NotEqual => self.flags & FLAG_ZF == 0,
            Cond::Parity => self.flags & FLAG_PF != 0,
        }
    }

    fn stack_addr(&self, offset: u32, pc: usize) -> Result<usize, CodegenError> {
        let rsp =
            usize::try_from(self.read_gpr(RSP)).map_err(|_| CodegenError::EmulateFault { pc })?;
        let addr = rsp
            .checked_add(usize::try_from(offset).unwrap_or(usize::MAX))
            .ok_or(CodegenError::EmulateFault { pc })?;
        let end = addr
            .checked_add(8)
            .ok_or(CodegenError::EmulateFault { pc })?;
        if end > self.mem.len() {
            return Err(CodegenError::EmulateFault { pc });
        }
        Ok(addr)
    }

    #[allow(clippy::too_many_lines)]
    fn step(&mut self, inst: XInst, pc: usize) -> Result<bool, CodegenError> {
        match inst {
            XInst::Ret => return Ok(true),
            XInst::Lfence => {}
            XInst::MovImm64 { dst, imm } => self.write_gpr(dst, imm),
            XInst::MovRR { dst, src } => self.write_gpr(dst, self.read_gpr(src)),
            XInst::AddRR { dst, right } => {
                let (sum, carry) = self.read_gpr(dst).overflowing_add(self.read_gpr(right));
                self.write_gpr(dst, sum);
                self.set_int_flags(sum, carry);
            }
            XInst::SubRR { dst, right } => {
                let (diff, borrow) = self.read_gpr(dst).overflowing_sub(self.read_gpr(right));
                self.write_gpr(dst, diff);
                self.set_int_flags(diff, borrow);
            }
            XInst::AndRR { dst, right } => {
                let val = self.read_gpr(dst) & self.read_gpr(right);
                self.write_gpr(dst, val);
                self.set_int_flags(val, false);
            }
            XInst::OrRR { dst, right } => {
                let val = self.read_gpr(dst) | self.read_gpr(right);
                self.write_gpr(dst, val);
                self.set_int_flags(val, false);
            }
            XInst::XorRR { dst, right } => {
                let val = self.read_gpr(dst) ^ self.read_gpr(right);
                self.write_gpr(dst, val);
                self.set_int_flags(val, false);
            }
            XInst::ImulRR { dst, right } => {
                let prod = self.read_gpr(dst).wrapping_mul(self.read_gpr(right));
                self.write_gpr(dst, prod);
            }
            XInst::ShlCl { dst } => {
                let count = u32::try_from(self.read_gpr(RCX) & 63).unwrap_or(0);
                let val = self.read_gpr(dst).wrapping_shl(count);
                self.write_gpr(dst, val);
            }
            XInst::ShrCl { dst } => {
                let count = u32::try_from(self.read_gpr(RCX) & 63).unwrap_or(0);
                let val = self.read_gpr(dst).wrapping_shr(count);
                self.write_gpr(dst, val);
            }
            XInst::CmpRR { left, right } => {
                let (diff, borrow) = self.read_gpr(left).overflowing_sub(self.read_gpr(right));
                self.set_int_flags(diff, borrow);
            }
            XInst::CmovCC { cond, dst, src } => {
                if self.cond_holds(cond) {
                    self.write_gpr(dst, self.read_gpr(src));
                }
            }
            XInst::SubRsp { bytes } => {
                let rsp = self
                    .read_gpr(RSP)
                    .checked_sub(u64::from(bytes))
                    .ok_or(CodegenError::EmulateFault { pc })?;
                self.write_gpr(RSP, rsp);
            }
            XInst::AddRsp { bytes } => {
                let rsp = self
                    .read_gpr(RSP)
                    .checked_add(u64::from(bytes))
                    .ok_or(CodegenError::EmulateFault { pc })?;
                self.write_gpr(RSP, rsp);
            }
            XInst::LoadRsp { dst, offset } => {
                let addr = self.stack_addr(offset, pc)?;
                let raw: [u8; 8] = self.mem[addr..addr + 8]
                    .try_into()
                    .map_err(|_| CodegenError::EmulateFault { pc })?;
                self.write_gpr(dst, u64::from_le_bytes(raw));
            }
            XInst::StoreRsp { src, offset } => {
                let addr = self.stack_addr(offset, pc)?;
                let bytes = self.read_gpr(src).to_le_bytes();
                self.mem[addr..addr + 8].copy_from_slice(&bytes);
            }
            XInst::MovqToXmm { dst_xmm, src_gpr } => {
                self.xmm[usize::from(dst_xmm & 7)] = self.read_gpr(src_gpr);
            }
            XInst::MovqToGpr { dst_gpr, src_xmm } => {
                self.write_gpr(dst_gpr, self.xmm[usize::from(src_xmm & 7)]);
            }
            XInst::AddSd { dst_xmm, right_xmm } => {
                let a = f64::from_bits(self.xmm[usize::from(dst_xmm & 7)]);
                let b = f64::from_bits(self.xmm[usize::from(right_xmm & 7)]);
                self.xmm[usize::from(dst_xmm & 7)] = (a + b).to_bits();
            }
            XInst::SubSd { dst_xmm, right_xmm } => {
                let a = f64::from_bits(self.xmm[usize::from(dst_xmm & 7)]);
                let b = f64::from_bits(self.xmm[usize::from(right_xmm & 7)]);
                self.xmm[usize::from(dst_xmm & 7)] = (a - b).to_bits();
            }
            XInst::MulSd { dst_xmm, right_xmm } => {
                let a = f64::from_bits(self.xmm[usize::from(dst_xmm & 7)]);
                let b = f64::from_bits(self.xmm[usize::from(right_xmm & 7)]);
                self.xmm[usize::from(dst_xmm & 7)] = (a * b).to_bits();
            }
            XInst::DivSd { dst_xmm, right_xmm } => {
                let a = f64::from_bits(self.xmm[usize::from(dst_xmm & 7)]);
                let b = f64::from_bits(self.xmm[usize::from(right_xmm & 7)]);
                self.xmm[usize::from(dst_xmm & 7)] = (a / b).to_bits();
            }
            XInst::RoundSdZero { dst_xmm, src_xmm } => {
                let val = f64::from_bits(self.xmm[usize::from(src_xmm & 7)]);
                self.xmm[usize::from(dst_xmm & 7)] = val.trunc().to_bits();
            }
            XInst::UcomiSd {
                left_xmm,
                right_xmm,
            } => {
                let a = f64::from_bits(self.xmm[usize::from(left_xmm & 7)]);
                let b = f64::from_bits(self.xmm[usize::from(right_xmm & 7)]);
                if a.is_nan() || b.is_nan() {
                    self.flags = FLAG_ZF | FLAG_PF | FLAG_CF;
                } else if a > b {
                    self.flags = 0;
                } else if a < b {
                    self.flags = FLAG_CF;
                } else {
                    self.flags = FLAG_ZF;
                }
            }
            XInst::CvttSd2Si { dst_gpr, src_xmm } => {
                let val = f64::from_bits(self.xmm[usize::from(src_xmm & 7)]);
                let limit = f64::from_bits(0x43E0_0000_0000_0000);
                // Exact Intel SDM CVTTSD2SI 64-bit behavior: returns integer
                // indefinite (`0x8000_0000_0000_0000`) on NaN, >= 2^63, or < -2^63.
                let out = if val.is_nan() || val >= limit || val < -limit {
                    i64::MIN.cast_unsigned()
                } else {
                    #[allow(clippy::cast_possible_truncation)]
                    let truncated = val as i64;
                    truncated.cast_unsigned()
                };
                self.write_gpr(dst_gpr, out);
            }
        }
        Ok(false)
    }
}
