//! Safe interpreter of the `x86-64` System V AMD64 bytes emitted by
//! [`crate::x86_64`].
//!
//! [`run`] decodes raw machine bytes emitted by either `x86_64::encode` or
//! [`crate::X86_64Assembler`] and executes them against a 16-GPR, 16×128-bit
//! XMM, 128 KiB stack machine (plus optional guest memory and host callbacks).
//! Callee-saved registers (`rbx`, `rbp`, `r12`–`r15`) and `rsp` balance are
//! verified on return.

use crate::AssembledCode;
use crate::emu::{EmuEnv, EmuOutput};
use crate::error::CodegenError;
use crate::x86_64::{
    RAX, RCX, RSP, SYSV_ARG_REGS, XAsmInst, XCond, XMem, XWidth, decode_x64_with_offsets,
};

const CODE_BASE: u64 = 0x0010_0000;
const STACK_SIZE: usize = 128 * 1024;
const STACK_BASE: u64 = 0x0020_0000;
/// Entry `rsp`: leaves 64 bytes above for the 8-byte return address and
/// System V stack arguments `6` and `7`, with `(ENTRY_RSP + 8) % 16 == 0`.
const ENTRY_RSP: u64 = STACK_BASE + (STACK_SIZE as u64) - 72;
const EXIT_RIP: u64 = 0xDEAD_BEEF_CAFE_F00D;
const DEFAULT_MAX_STEPS: usize = 1_000_000;

const FLAG_CF: u8 = 1;
const FLAG_ZF: u8 = 2;
const FLAG_PF: u8 = 4;
const FLAG_SF: u8 = 8;
const FLAG_OF: u8 = 16;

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
    let mut env = EmuEnv::default();
    run_bytes(bytes, args, &mut env).map(|out| out.ret)
}

/// Executes an assembled `x86-64` program in safe Rust against `env`.
///
/// # Errors
/// Returns [`CodegenError`] on invalid instruction streams, out-of-bounds memory
/// accesses, step-limit exhaustion, or ABI preservation violations.
pub fn emulate_x86_64(
    code: &AssembledCode,
    args: &[u64],
    env: &mut EmuEnv<'_>,
) -> Result<EmuOutput, CodegenError> {
    if code.target() != crate::TargetArch::X86_64 {
        return Err(CodegenError::JitUnavailable);
    }
    run_bytes(code.bytes(), args, env)
}

fn run_bytes(bytes: &[u8], args: &[u64], env: &mut EmuEnv<'_>) -> Result<EmuOutput, CodegenError> {
    if args.len() > 8 || env.fp_args.len() > 8 {
        return Err(CodegenError::Internal("x86-64 emulator argument file"));
    }
    let decoded = decode_x64_with_offsets(bytes)?;
    let mut machine = Machine::new(args, env.fp_args, env.check_abi);
    let mut rip = CODE_BASE;
    let mut steps = 0_usize;
    let limit = if env.max_steps == 0 {
        DEFAULT_MAX_STEPS
    } else {
        env.max_steps
    };
    loop {
        if steps >= limit {
            return Err(fault(rip));
        }
        steps += 1;
        let Some(rel_off) = rip.checked_sub(CODE_BASE) else {
            return Err(fault(rip));
        };
        let Ok(rel_usize) = usize::try_from(rel_off) else {
            return Err(fault(rip));
        };
        let Ok(idx) = decoded.binary_search_by_key(&rel_usize, |&(off, _, _)| off) else {
            return Err(fault(rip));
        };
        let (off, len, inst) = decoded[idx];
        let next_rip = CODE_BASE + u64::try_from(off + len).map_err(|_| fault(rip))?;
        match machine.step(inst, next_rip, env, idx)? {
            Flow::Next => rip = next_rip,
            Flow::Jump(addr) => {
                if addr == EXIT_RIP {
                    if env.check_abi {
                        machine.verify_abi(idx)?;
                    }
                    return Ok(EmuOutput {
                        ret: machine.gpr[usize::from(RAX)],
                        fp_ret: machine.xmm[0],
                    });
                }
                rip = addr;
            }
        }
    }
}

enum Flow {
    Next,
    Jump(u64),
}

struct Machine {
    gpr: [u64; 16],
    xmm: [u128; 16],
    stack: Vec<u8>,
    flags: u8,
}

impl Machine {
    fn new(args: &[u64], fp_args: &[u64], seed_callee: bool) -> Self {
        let mut gpr = [0_u64; 16];
        if seed_callee {
            for &(reg, sentinel) in &CALLEE_SAVED {
                gpr[reg] = sentinel;
            }
        }
        gpr[usize::from(RSP)] = ENTRY_RSP;
        let mut stack = vec![0_u8; STACK_SIZE];
        let ret_slot = STACK_SIZE - 72;
        stack[ret_slot..ret_slot + 8].copy_from_slice(&EXIT_RIP.to_le_bytes());

        for (index, &value) in args.iter().enumerate() {
            if let Some(&reg) = SYSV_ARG_REGS.get(index) {
                gpr[usize::from(reg)] = value;
            } else {
                let stack_off = ret_slot + 8 + (index - 6) * 8;
                stack[stack_off..stack_off + 8].copy_from_slice(&value.to_le_bytes());
            }
        }
        let mut xmm = [0_u128; 16];
        for (i, &val) in fp_args.iter().enumerate() {
            xmm[i] = u128::from(val);
        }
        Self {
            gpr,
            xmm,
            stack,
            flags: 0,
        }
    }

    fn verify_abi(&self, pc: usize) -> Result<(), CodegenError> {
        // After `ret` pops the 8-byte return address, `rsp` sits at `ENTRY_RSP + 8`.
        if self.gpr[usize::from(RSP)] != ENTRY_RSP + 8 {
            return Err(CodegenError::EmulateFault { pc });
        }
        for &(reg, sentinel) in &CALLEE_SAVED {
            if self.gpr[reg] != sentinel {
                return Err(CodegenError::EmulateFault { pc });
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn step(
        &mut self,
        inst: XAsmInst,
        next_rip: u64,
        env: &mut EmuEnv<'_>,
        pc_idx: usize,
    ) -> Result<Flow, CodegenError> {
        match inst {
            XAsmInst::Lfence | XAsmInst::Nop => {}
            XAsmInst::Ret => {
                let ret_addr = self.pop_u64(env, pc_idx)?;
                return Ok(Flow::Jump(ret_addr));
            }
            XAsmInst::MovImm64 { dst, imm } => self.write_gpr(dst, imm),
            XAsmInst::MovRR { dst, src } => self.write_gpr(dst, self.read_gpr(src)),
            XAsmInst::AddRR { dst, right } => {
                let v = self.alu_add(self.read_gpr(dst), self.read_gpr(right));
                self.write_gpr(dst, v);
            }
            XAsmInst::AddRI { dst, imm } => {
                let v = self.alu_add(self.read_gpr(dst), i64::from(imm).cast_unsigned());
                self.write_gpr(dst, v);
            }
            XAsmInst::SubRR { dst, right } => {
                let v = self.alu_sub(self.read_gpr(dst), self.read_gpr(right));
                self.write_gpr(dst, v);
            }
            XAsmInst::SubRI { dst, imm } => {
                let v = self.alu_sub(self.read_gpr(dst), i64::from(imm).cast_unsigned());
                self.write_gpr(dst, v);
            }
            XAsmInst::AndRR { dst, right } => {
                let v = self.read_gpr(dst) & self.read_gpr(right);
                self.write_gpr(dst, v);
                self.set_logic_flags(v);
            }
            XAsmInst::OrRR { dst, right } => {
                let v = self.read_gpr(dst) | self.read_gpr(right);
                self.write_gpr(dst, v);
                self.set_logic_flags(v);
            }
            XAsmInst::XorRR { dst, right } => {
                let v = self.read_gpr(dst) ^ self.read_gpr(right);
                self.write_gpr(dst, v);
                self.set_logic_flags(v);
            }
            XAsmInst::ImulRR { dst, right } => {
                let prod = self.read_gpr(dst).wrapping_mul(self.read_gpr(right));
                self.write_gpr(dst, prod);
            }
            XAsmInst::ShlCl { dst } => {
                let count = u32::try_from(self.read_gpr(RCX) & 63).unwrap_or(0);
                let v = self.read_gpr(dst).wrapping_shl(count);
                self.write_gpr(dst, v);
            }
            XAsmInst::ShrCl { dst } => {
                let count = u32::try_from(self.read_gpr(RCX) & 63).unwrap_or(0);
                let v = self.read_gpr(dst).wrapping_shr(count);
                self.write_gpr(dst, v);
            }
            XAsmInst::CmpRR { left, right } => {
                let _ = self.alu_sub(self.read_gpr(left), self.read_gpr(right));
            }
            XAsmInst::CmpRI { left, imm } => {
                let _ = self.alu_sub(self.read_gpr(left), i64::from(imm).cast_unsigned());
            }
            XAsmInst::CmovCC { cond, dst, src } => {
                if self.cond_holds(cond) {
                    self.write_gpr(dst, self.read_gpr(src));
                }
            }
            XAsmInst::Push { reg } => self.push_u64(self.read_gpr(reg), env, pc_idx)?,
            XAsmInst::Pop { reg } => {
                let v = self.pop_u64(env, pc_idx)?;
                self.write_gpr(reg, v);
            }
            XAsmInst::Lea { dst, mem } => self.write_gpr(dst, self.resolve_mem(mem)),
            XAsmInst::LeaRip { dst, rel32 } => {
                self.write_gpr(dst, add_signed(next_rip, i64::from(rel32), pc_idx)?);
            }
            XAsmInst::Jmp { rel32 } => {
                return Ok(Flow::Jump(add_signed(next_rip, i64::from(rel32), pc_idx)?));
            }
            XAsmInst::Jcc { cond, rel32 } => {
                if self.cond_holds(cond) {
                    return Ok(Flow::Jump(add_signed(next_rip, i64::from(rel32), pc_idx)?));
                }
            }
            XAsmInst::Call { rel32 } => {
                let target = add_signed(next_rip, i64::from(rel32), pc_idx)?;
                return self.do_call(target, next_rip, env, pc_idx);
            }
            XAsmInst::CallReg { target } => {
                let addr = self.read_gpr(target);
                return self.do_call(addr, next_rip, env, pc_idx);
            }
            XAsmInst::JmpReg { target } => return Ok(Flow::Jump(self.read_gpr(target))),
            XAsmInst::Load {
                width,
                signed,
                dst,
                mem,
            } => {
                let addr = self.resolve_mem(mem);
                let v = self.load_int(addr, width, signed, env, pc_idx)?;
                self.write_gpr(dst, v);
            }
            XAsmInst::Store { width, src, mem } => {
                let addr = self.resolve_mem(mem);
                self.store_int(addr, width, self.read_gpr(src), env, pc_idx)?;
            }
            XAsmInst::MovqToXmm { dst_xmm, src_gpr } => {
                self.write_sd(dst_xmm.0, self.read_gpr(src_gpr));
            }
            XAsmInst::MovqToGpr { dst_gpr, src_xmm } => {
                self.write_gpr(dst_gpr, self.read_sd(src_xmm.0));
            }
            XAsmInst::MovDqaRR { dst_xmm, src_xmm } => {
                self.xmm[usize::from(dst_xmm.0 & 15)] = self.xmm[usize::from(src_xmm.0 & 15)];
            }
            XAsmInst::MovSdRR { dst_xmm, src_xmm } => {
                let low = u128::from(self.read_sd(src_xmm.0));
                let hi = self.xmm[usize::from(dst_xmm.0 & 15)] & !u128::from(u64::MAX);
                self.xmm[usize::from(dst_xmm.0 & 15)] = hi | low;
            }
            XAsmInst::LoadSd { dst_xmm, mem } => {
                let addr = self.resolve_mem(mem);
                let v = self.load_int(addr, XWidth::Dword, false, env, pc_idx)?;
                self.write_sd(dst_xmm.0, v);
            }
            XAsmInst::StoreSd { src_xmm, mem } => {
                let addr = self.resolve_mem(mem);
                self.store_int(addr, XWidth::Dword, self.read_sd(src_xmm.0), env, pc_idx)?;
            }
            XAsmInst::LoadDqu { dst_xmm, mem } => {
                let addr = self.resolve_mem(mem);
                let mut raw = [0_u8; 16];
                self.read_bytes(addr, &mut raw, env, pc_idx)?;
                self.xmm[usize::from(dst_xmm.0 & 15)] = u128::from_le_bytes(raw);
            }
            XAsmInst::StoreDqu { src_xmm, mem } => {
                let addr = self.resolve_mem(mem);
                let raw = self.xmm[usize::from(src_xmm.0 & 15)].to_le_bytes();
                self.write_bytes(addr, &raw, env, pc_idx)?;
            }
            XAsmInst::AddSd { dst_xmm, right_xmm } => {
                let a = f64::from_bits(self.read_sd(dst_xmm.0));
                let b = f64::from_bits(self.read_sd(right_xmm.0));
                self.write_sd_merge(dst_xmm.0, (a + b).to_bits());
            }
            XAsmInst::SubSd { dst_xmm, right_xmm } => {
                let a = f64::from_bits(self.read_sd(dst_xmm.0));
                let b = f64::from_bits(self.read_sd(right_xmm.0));
                self.write_sd_merge(dst_xmm.0, (a - b).to_bits());
            }
            XAsmInst::MulSd { dst_xmm, right_xmm } => {
                let a = f64::from_bits(self.read_sd(dst_xmm.0));
                let b = f64::from_bits(self.read_sd(right_xmm.0));
                self.write_sd_merge(dst_xmm.0, (a * b).to_bits());
            }
            XAsmInst::DivSd { dst_xmm, right_xmm } => {
                let a = f64::from_bits(self.read_sd(dst_xmm.0));
                let b = f64::from_bits(self.read_sd(right_xmm.0));
                self.write_sd_merge(dst_xmm.0, (a / b).to_bits());
            }
            XAsmInst::SqrtSd { dst_xmm, src_xmm } => {
                let a = f64::from_bits(self.read_sd(src_xmm.0));
                self.write_sd_merge(dst_xmm.0, a.sqrt().to_bits());
            }
            XAsmInst::RoundSdZero { dst_xmm, src_xmm } => {
                let a = f64::from_bits(self.read_sd(src_xmm.0));
                self.write_sd_merge(dst_xmm.0, a.trunc().to_bits());
            }
            XAsmInst::UcomiSd {
                left_xmm,
                right_xmm,
            } => {
                let a = f64::from_bits(self.read_sd(left_xmm.0));
                let b = f64::from_bits(self.read_sd(right_xmm.0));
                self.flags = if a.is_nan() || b.is_nan() {
                    FLAG_ZF | FLAG_PF | FLAG_CF
                } else if a > b {
                    0
                } else if a < b {
                    FLAG_CF
                } else {
                    FLAG_ZF
                };
            }
            XAsmInst::Cvtsi2Sd { dst_xmm, src_gpr } => {
                #[allow(clippy::cast_precision_loss)]
                let f = self.read_gpr(src_gpr).cast_signed() as f64;
                self.write_sd_merge(dst_xmm.0, f.to_bits());
            }
            XAsmInst::CvttSd2Si { dst_gpr, src_xmm } => {
                let val = f64::from_bits(self.read_sd(src_xmm.0));
                let limit = f64::from_bits(0x43E0_0000_0000_0000);
                // Exact Intel SDM CVTTSD2SI 64-bit integer indefinite on overflow/NaN.
                let out = if val.is_nan() || val >= limit || val < -limit {
                    i64::MIN.cast_unsigned()
                } else {
                    #[allow(clippy::cast_possible_truncation)]
                    let truncated = val as i64;
                    truncated.cast_unsigned()
                };
                self.write_gpr(dst_gpr, out);
            }
            XAsmInst::PaddqRR { dst_xmm, right_xmm } => {
                let (a0, a1) = split_u128(self.xmm[usize::from(dst_xmm.0 & 15)]);
                let (b0, b1) = split_u128(self.xmm[usize::from(right_xmm.0 & 15)]);
                self.xmm[usize::from(dst_xmm.0 & 15)] =
                    join_u128(a0.wrapping_add(b0), a1.wrapping_add(b1));
            }
            XAsmInst::AddpdRR { dst_xmm, right_xmm } => {
                let (a0, a1) = split_u128(self.xmm[usize::from(dst_xmm.0 & 15)]);
                let (b0, b1) = split_u128(self.xmm[usize::from(right_xmm.0 & 15)]);
                let r0 = (f64::from_bits(a0) + f64::from_bits(b0)).to_bits();
                let r1 = (f64::from_bits(a1) + f64::from_bits(b1)).to_bits();
                self.xmm[usize::from(dst_xmm.0 & 15)] = join_u128(r0, r1);
            }
            XAsmInst::PxorRR { dst_xmm, right_xmm } => {
                self.xmm[usize::from(dst_xmm.0 & 15)] ^= self.xmm[usize::from(right_xmm.0 & 15)];
            }
        }
        Ok(Flow::Next)
    }

    fn do_call(
        &mut self,
        target: u64,
        next_rip: u64,
        env: &mut EmuEnv<'_>,
        pc_idx: usize,
    ) -> Result<Flow, CodegenError> {
        if let Some(&(_, callback)) = env.callbacks.iter().find(|&&(addr, _)| addr == target) {
            let args = [
                self.gpr[usize::from(SYSV_ARG_REGS[0])],
                self.gpr[usize::from(SYSV_ARG_REGS[1])],
                self.gpr[usize::from(SYSV_ARG_REGS[2])],
                self.gpr[usize::from(SYSV_ARG_REGS[3])],
                self.gpr[usize::from(SYSV_ARG_REGS[4])],
                self.gpr[usize::from(SYSV_ARG_REGS[5])],
            ];
            self.gpr[usize::from(RAX)] = callback(&args);
            return Ok(Flow::Next);
        }
        self.push_u64(next_rip, env, pc_idx)?;
        Ok(Flow::Jump(target))
    }

    fn push_u64(
        &mut self,
        value: u64,
        env: &mut EmuEnv<'_>,
        pc_idx: usize,
    ) -> Result<(), CodegenError> {
        let rsp = self
            .read_gpr(RSP)
            .checked_sub(8)
            .ok_or(CodegenError::EmulateFault { pc: pc_idx })?;
        self.write_gpr(RSP, rsp);
        self.write_bytes(rsp, &value.to_le_bytes(), env, pc_idx)
    }

    fn pop_u64(&mut self, env: &EmuEnv<'_>, pc_idx: usize) -> Result<u64, CodegenError> {
        let rsp = self.read_gpr(RSP);
        let mut buf = [0_u8; 8];
        self.read_bytes(rsp, &mut buf, env, pc_idx)?;
        let next = rsp
            .checked_add(8)
            .ok_or(CodegenError::EmulateFault { pc: pc_idx })?;
        self.write_gpr(RSP, next);
        Ok(u64::from_le_bytes(buf))
    }

    fn resolve_mem(&self, mem: XMem) -> u64 {
        let base = mem.base.map_or(0, |r| self.read_gpr(r));
        let idx = mem
            .index
            .map_or(0, |(r, scale)| self.read_gpr(r).wrapping_shl(scale.shift()));
        base.wrapping_add(idx)
            .wrapping_add(i64::from(mem.disp).cast_unsigned())
    }

    fn load_int(
        &self,
        addr: u64,
        width: XWidth,
        signed: bool,
        env: &EmuEnv<'_>,
        pc_idx: usize,
    ) -> Result<u64, CodegenError> {
        let mut buf = [0_u8; 8];
        let len = width.byte_len();
        self.read_bytes(addr, &mut buf[..len], env, pc_idx)?;
        Ok(match (width, signed) {
            (XWidth::Byte, false) => u64::from(buf[0]),
            (XWidth::Byte, true) => i64::from(buf[0].cast_signed()).cast_unsigned(),
            (XWidth::Half, false) => u64::from(u16::from_le_bytes([buf[0], buf[1]])),
            (XWidth::Half, true) => i64::from(i16::from_le_bytes([buf[0], buf[1]])).cast_unsigned(),
            (XWidth::Word, false) => {
                u64::from(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]))
            }
            (XWidth::Word, true) => {
                i64::from(i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])).cast_unsigned()
            }
            (XWidth::Dword, _) => u64::from_le_bytes(buf),
        })
    }

    fn store_int(
        &mut self,
        addr: u64,
        width: XWidth,
        value: u64,
        env: &mut EmuEnv<'_>,
        pc_idx: usize,
    ) -> Result<(), CodegenError> {
        let bytes = value.to_le_bytes();
        self.write_bytes(addr, &bytes[..width.byte_len()], env, pc_idx)
    }

    fn read_bytes(
        &self,
        addr: u64,
        out: &mut [u8],
        env: &EmuEnv<'_>,
        pc_idx: usize,
    ) -> Result<(), CodegenError> {
        let len = out.len();
        if let Some(off) = addr.checked_sub(STACK_BASE)
            && let Ok(start) = usize::try_from(off)
            && let Some(end) = start.checked_add(len)
            && let Some(slice) = self.stack.get(start..end)
        {
            out.copy_from_slice(slice);
            return Ok(());
        }
        if let Some(mem) = env.memory.as_deref()
            && let Some(off) = addr.checked_sub(env.memory_base)
            && let Ok(start) = usize::try_from(off)
            && let Some(end) = start.checked_add(len)
            && let Some(slice) = mem.get(start..end)
        {
            out.copy_from_slice(slice);
            return Ok(());
        }
        Err(CodegenError::EmulateFault { pc: pc_idx })
    }

    fn write_bytes(
        &mut self,
        addr: u64,
        src: &[u8],
        env: &mut EmuEnv<'_>,
        pc_idx: usize,
    ) -> Result<(), CodegenError> {
        let len = src.len();
        if let Some(off) = addr.checked_sub(STACK_BASE)
            && let Ok(start) = usize::try_from(off)
            && let Some(end) = start.checked_add(len)
            && let Some(slice) = self.stack.get_mut(start..end)
        {
            slice.copy_from_slice(src);
            return Ok(());
        }
        if let Some(mem) = env.memory.as_deref_mut()
            && let Some(off) = addr.checked_sub(env.memory_base)
            && let Ok(start) = usize::try_from(off)
            && let Some(end) = start.checked_add(len)
            && let Some(slice) = mem.get_mut(start..end)
        {
            slice.copy_from_slice(src);
            return Ok(());
        }
        Err(CodegenError::EmulateFault { pc: pc_idx })
    }

    fn read_gpr(&self, reg: u8) -> u64 {
        self.gpr[usize::from(reg & 15)]
    }

    fn write_gpr(&mut self, reg: u8, value: u64) {
        self.gpr[usize::from(reg & 15)] = value;
    }

    fn read_sd(&self, xmm: u8) -> u64 {
        u64::try_from(self.xmm[usize::from(xmm & 15)] & u128::from(u64::MAX)).unwrap_or(0)
    }

    fn write_sd(&mut self, xmm: u8, value: u64) {
        self.xmm[usize::from(xmm & 15)] = u128::from(value);
    }

    fn write_sd_merge(&mut self, xmm: u8, value: u64) {
        let hi = self.xmm[usize::from(xmm & 15)] & !u128::from(u64::MAX);
        self.xmm[usize::from(xmm & 15)] = hi | u128::from(value);
    }

    fn alu_add(&mut self, left: u64, right: u64) -> u64 {
        let (sum, carry) = left.overflowing_add(right);
        let (_, overflow) = left.cast_signed().overflowing_add(right.cast_signed());
        self.flags =
            common_flags(sum) | (u8::from(carry) * FLAG_CF) | (u8::from(overflow) * FLAG_OF);
        sum
    }

    fn alu_sub(&mut self, left: u64, right: u64) -> u64 {
        let (diff, borrow) = left.overflowing_sub(right);
        let (_, overflow) = left.cast_signed().overflowing_sub(right.cast_signed());
        self.flags =
            common_flags(diff) | (u8::from(borrow) * FLAG_CF) | (u8::from(overflow) * FLAG_OF);
        diff
    }

    fn set_logic_flags(&mut self, result: u64) {
        self.flags = common_flags(result);
    }

    fn cond_holds(&self, cond: XCond) -> bool {
        let cf = self.flags & FLAG_CF != 0;
        let zf = self.flags & FLAG_ZF != 0;
        let pf = self.flags & FLAG_PF != 0;
        let sf = self.flags & FLAG_SF != 0;
        let of = self.flags & FLAG_OF != 0;
        match cond {
            XCond::Overflow => of,
            XCond::NotOverflow => !of,
            XCond::Below => cf,
            XCond::AboveEqual => !cf,
            XCond::Equal => zf,
            XCond::NotEqual => !zf,
            XCond::BelowEqual => cf || zf,
            XCond::Above => !cf && !zf,
            XCond::Sign => sf,
            XCond::NotSign => !sf,
            XCond::Parity => pf,
            XCond::NotParity => !pf,
            XCond::Less => sf != of,
            XCond::GreaterEqual => sf == of,
            XCond::LessEqual => zf || sf != of,
            XCond::Greater => !zf && sf == of,
        }
    }
}

fn common_flags(result: u64) -> u8 {
    let low = (result & 0xFF) as u8;
    (u8::from(result == 0) * FLAG_ZF)
        | (u8::from(low.count_ones().is_multiple_of(2)) * FLAG_PF)
        | (u8::from(result & (1_u64 << 63) != 0) * FLAG_SF)
}

fn add_signed(base: u64, delta: i64, pc_idx: usize) -> Result<u64, CodegenError> {
    if delta >= 0 {
        base.checked_add(delta.cast_unsigned())
            .ok_or(CodegenError::EmulateFault { pc: pc_idx })
    } else {
        base.checked_sub(delta.unsigned_abs())
            .ok_or(CodegenError::EmulateFault { pc: pc_idx })
    }
}

fn split_u128(val: u128) -> (u64, u64) {
    let lo = u64::try_from(val & u128::from(u64::MAX)).unwrap_or(0);
    let hi = u64::try_from(val >> 64).unwrap_or(0);
    (lo, hi)
}

fn join_u128(lo: u64, hi: u64) -> u128 {
    u128::from(lo) | (u128::from(hi) << 64)
}

const fn fault(rip: u64) -> CodegenError {
    #[allow(clippy::cast_possible_truncation)]
    let pc = rip as usize;
    CodegenError::EmulateFault { pc }
}
