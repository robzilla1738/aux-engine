//! Safe interpreter of `AArch64` machine bytes emitted by [`crate::arm64`].
//!
//! [`run`] executes straight-line leaves emitted by `arm64::encode`.
//! [`emulate_arm64`] executes full [`AssembledCode`] buffers including labels,
//! branches, PC-relative addressing, direct/indirect calls, external callbacks,
//! general load/store addressing modes, pair ops, and the full 32×128-bit
//! FP/SIMD register file (`d0..=d31` / `v0..=v31`).

use crate::AssembledCode;
use crate::arm64::{AInst, Arm64Cond, Arm64Mem, FpReg, MemWidth, PairAddr, decode_a64};
use crate::error::CodegenError;
use crate::ir::fcvtzs;

const CODE_BASE: u64 = 0x0010_0000;
const STACK_SIZE: usize = 128 * 1024;
const STACK_BASE: u64 = 0x0020_0000;
const EXIT_LR: u64 = 0xFFFF_FFFF_FFFF_0000;
const DEFAULT_MAX_STEPS: usize = 1_000_000;

const CARRY: u8 = 1;
const ZERO: u8 = 2;
const NEGATIVE: u8 = 4;
const OVERFLOW: u8 = 8;

/// `x19..=x28` plus `x29` (frame pointer).
const CALLEE_SAVED_GPRS: [usize; 11] = [19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29];
/// Low 64 bits of `d8..=d15` are callee-saved in AAPCS64.
const CALLEE_SAVED_FPRS: [usize; 8] = [8, 9, 10, 11, 12, 13, 14, 15];

/// Host callback signature invoked by [`EmuEnv::callbacks`].
pub type EmuCallback = fn(&[u64]) -> u64;

/// Optional external memory region and host callbacks exposed to an emulator run.
pub struct EmuEnv<'a> {
    /// Read/write guest buffer mapped at [`Self::memory_base`].
    pub memory: Option<&'a mut [u8]>,
    /// Virtual base address of [`Self::memory`].
    pub memory_base: u64,
    /// Synthetic target addresses mapped to host Rust callbacks.
    pub callbacks: &'a [(u64, EmuCallback)],
    /// Whether to seed and verify callee-saved registers and SP balance on return.
    pub check_abi: bool,
    /// Maximum executed instructions before reporting [`CodegenError::EmulateFault`].
    pub max_steps: usize,
    /// Initial values placed in `d0..` / `xmm0..` before entry.
    pub fp_args: &'a [u64],
}

impl std::fmt::Debug for EmuEnv<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmuEnv")
            .field("memory_len", &self.memory.as_ref().map(|m| m.len()))
            .field("memory_base", &self.memory_base)
            .field("callbacks", &self.callbacks.len())
            .field("check_abi", &self.check_abi)
            .field("max_steps", &self.max_steps)
            .field("fp_args", &self.fp_args.len())
            .finish()
    }
}

impl Default for EmuEnv<'_> {
    fn default() -> Self {
        Self {
            memory: None,
            memory_base: 0x0040_0000,
            callbacks: &[],
            check_abi: true,
            max_steps: DEFAULT_MAX_STEPS,
            fp_args: &[],
        }
    }
}

/// Final architectural return values from an emulated call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmuOutput {
    /// Integer return register (`x0` on `AArch64`, `rax` on `x86-64`).
    pub ret: u64,
    /// Full 128-bit vector return register (`v0` on `AArch64`, `xmm0` on `x86-64`).
    pub fp_ret: u128,
}

/// Executes straight-line or CFG `AArch64` `bytes` with integer arguments in `x0..`.
pub(crate) fn run(bytes: &[u8], args: &[u64]) -> Result<u64, CodegenError> {
    let mut env = EmuEnv {
        check_abi: false,
        ..EmuEnv::default()
    };
    run_bytes(bytes, args, &mut env).map(|out| out.ret)
}

/// Executes an assembled `AArch64` program in safe Rust against `env`.
///
/// # Errors
/// Returns [`CodegenError`] on invalid instruction streams, out-of-bounds memory
/// accesses, step-limit exhaustion, or ABI preservation violations.
pub fn emulate_arm64(
    code: &AssembledCode,
    args: &[u64],
    env: &mut EmuEnv<'_>,
) -> Result<EmuOutput, CodegenError> {
    if code.target() != crate::TargetArch::Arm64 {
        return Err(CodegenError::JitUnavailable);
    }
    run_bytes(code.bytes(), args, env)
}

fn run_bytes(bytes: &[u8], args: &[u64], env: &mut EmuEnv<'_>) -> Result<EmuOutput, CodegenError> {
    if args.len() > 8 || env.fp_args.len() > 8 {
        return Err(CodegenError::Internal("emulator argument file"));
    }
    let insts = decode_a64(bytes)?;
    let mut machine = Machine::new(args, env.fp_args, env.check_abi);
    let mut pc_idx = 0_usize;
    let mut steps = 0_usize;
    let limit = if env.max_steps == 0 {
        DEFAULT_MAX_STEPS
    } else {
        env.max_steps
    };
    loop {
        if steps >= limit {
            return Err(fault(pc_idx));
        }
        steps += 1;
        let Some(&inst) = insts.get(pc_idx) else {
            return Err(fault(pc_idx));
        };
        match machine.step(inst, pc_idx, env)? {
            StepFlow::Next => pc_idx = pc_idx.saturating_add(1),
            StepFlow::JumpAddr(addr) => {
                if addr == EXIT_LR {
                    if env.check_abi {
                        machine.verify_abi(pc_idx)?;
                    }
                    return Ok(EmuOutput {
                        ret: machine.read_x(0),
                        fp_ret: machine.v[0],
                    });
                }
                let Some(next) = addr_to_index(addr, insts.len()) else {
                    return Err(fault(pc_idx));
                };
                pc_idx = next;
            }
        }
    }
}

enum StepFlow {
    Next,
    JumpAddr(u64),
}

struct Machine {
    x: [u64; 31],
    v: [u128; 32],
    sp: u64,
    stack: Vec<u8>,
    flags: u8,
}

impl Machine {
    fn new(args: &[u64], fp_args: &[u64], seed_callee: bool) -> Self {
        let mut x = [0_u64; 31];
        let mut v = [0_u128; 32];
        if seed_callee {
            for &reg in &CALLEE_SAVED_GPRS {
                x[reg] = callee_gpr_sentinel(reg);
            }
            for &reg in &CALLEE_SAVED_FPRS {
                v[reg] = u128::from(callee_fpr_sentinel(reg));
            }
        }
        x[30] = EXIT_LR;
        for (i, &val) in args.iter().enumerate() {
            x[i] = val;
        }
        for (i, &val) in fp_args.iter().enumerate() {
            v[i] = u128::from(val);
        }
        Self {
            x,
            v,
            sp: STACK_BASE + STACK_SIZE as u64,
            stack: vec![0_u8; STACK_SIZE],
            flags: 0,
        }
    }

    fn verify_abi(&self, pc: usize) -> Result<(), CodegenError> {
        if self.sp != STACK_BASE + STACK_SIZE as u64 {
            return Err(fault(pc));
        }
        for &reg in &CALLEE_SAVED_GPRS {
            if self.x[reg] != callee_gpr_sentinel(reg) {
                return Err(fault(pc));
            }
        }
        for &reg in &CALLEE_SAVED_FPRS {
            let low = u64::try_from(self.v[reg] & u128::from(u64::MAX)).unwrap_or(0);
            if low != callee_fpr_sentinel(reg) {
                return Err(fault(pc));
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn step(
        &mut self,
        inst: AInst,
        pc_idx: usize,
        env: &mut EmuEnv<'_>,
    ) -> Result<StepFlow, CodegenError> {
        let pc_addr = CODE_BASE + (pc_idx as u64) * 4;
        match inst {
            AInst::Nop | AInst::Csdb => {}
            AInst::AddReg { dest, left, right } => {
                self.write_x(dest, self.read_x(left).wrapping_add(self.read_x(right)));
            }
            AInst::SubReg { dest, left, right } => {
                self.write_x(dest, self.read_x(left).wrapping_sub(self.read_x(right)));
            }
            AInst::AndReg { dest, left, right } => {
                self.write_x(dest, self.read_x(left) & self.read_x(right));
            }
            AInst::OrrReg { dest, left, right } => {
                self.write_x(dest, self.read_x(left) | self.read_x(right));
            }
            AInst::EorReg { dest, left, right } => {
                self.write_x(dest, self.read_x(left) ^ self.read_x(right));
            }
            AInst::Mul { dest, left, right } => {
                self.write_x(dest, self.read_x(left).wrapping_mul(self.read_x(right)));
            }
            AInst::Lsl { dest, left, right } => {
                self.write_x(
                    dest,
                    self.read_x(left)
                        .wrapping_shl(shift_count(self.read_x(right))),
                );
            }
            AInst::Lsr { dest, left, right } => {
                self.write_x(
                    dest,
                    self.read_x(left)
                        .wrapping_shr(shift_count(self.read_x(right))),
                );
            }
            AInst::AddImm {
                dest,
                left,
                imm12,
                shift12,
            } => {
                let value = self
                    .read_x_or_sp(left)
                    .wrapping_add(arith_u64_fields(imm12, shift12));
                self.write_x_or_sp(dest, value);
            }
            AInst::SubImm {
                dest,
                left,
                imm12,
                shift12,
            } => {
                let value = self
                    .read_x_or_sp(left)
                    .wrapping_sub(arith_u64_fields(imm12, shift12));
                self.write_x_or_sp(dest, value);
            }
            AInst::CmpReg { left, right } => self.compare(self.read_x(left), self.read_x(right)),
            AInst::CmpImm {
                left,
                imm12,
                shift12,
            } => self.compare(self.read_x_or_sp(left), arith_u64_fields(imm12, shift12)),
            AInst::MovZ {
                dest,
                imm16,
                shift_hw,
            } => self.write_x(dest, wide_bits(imm16, shift_hw, pc_idx)?),
            AInst::MovK {
                dest,
                imm16,
                shift_hw,
            } => {
                let updated = insert_lane(self.read_x(dest), imm16, shift_hw, pc_idx)?;
                self.write_x(dest, updated);
            }
            AInst::Csel {
                dest,
                left,
                right,
                cond,
            } => {
                let value = if self.cond_holds(cond) {
                    self.read_x(left)
                } else {
                    self.read_x(right)
                };
                self.write_x(dest, value);
            }
            AInst::B { offset_bytes } => {
                return Ok(StepFlow::JumpAddr(offset_pc(
                    pc_addr,
                    offset_bytes,
                    pc_idx,
                )?));
            }
            AInst::Bl { offset_bytes } => {
                self.write_x(30, pc_addr + 4);
                let target = offset_pc(pc_addr, offset_bytes, pc_idx)?;
                return self.call_target(target, env, pc_idx);
            }
            AInst::BCond { cond, offset_bytes } => {
                if self.cond_holds(cond) {
                    return Ok(StepFlow::JumpAddr(offset_pc(
                        pc_addr,
                        offset_bytes,
                        pc_idx,
                    )?));
                }
            }
            AInst::Cbz { reg, offset_bytes } => {
                if self.read_x(reg) == 0 {
                    return Ok(StepFlow::JumpAddr(offset_pc(
                        pc_addr,
                        offset_bytes,
                        pc_idx,
                    )?));
                }
            }
            AInst::Cbnz { reg, offset_bytes } => {
                if self.read_x(reg) != 0 {
                    return Ok(StepFlow::JumpAddr(offset_pc(
                        pc_addr,
                        offset_bytes,
                        pc_idx,
                    )?));
                }
            }
            AInst::Tbz {
                reg,
                bit,
                offset_bytes,
            } => {
                if (self.read_x(reg) >> u32::from(bit)) & 1 == 0 {
                    return Ok(StepFlow::JumpAddr(offset_pc(
                        pc_addr,
                        offset_bytes,
                        pc_idx,
                    )?));
                }
            }
            AInst::Tbnz {
                reg,
                bit,
                offset_bytes,
            } => {
                if (self.read_x(reg) >> u32::from(bit)) & 1 != 0 {
                    return Ok(StepFlow::JumpAddr(offset_pc(
                        pc_addr,
                        offset_bytes,
                        pc_idx,
                    )?));
                }
            }
            AInst::Adr { dest, offset_bytes } => {
                self.write_x(dest, offset_pc(pc_addr, offset_bytes, pc_idx)?);
            }
            AInst::Blr { target } => {
                let addr = self.read_x(target);
                self.write_x(30, pc_addr + 4);
                return self.call_target(addr, env, pc_idx);
            }
            AInst::Br { target } => return Ok(StepFlow::JumpAddr(self.read_x(target))),
            AInst::Ret { reg } => return Ok(StepFlow::JumpAddr(self.read_x(reg))),
            AInst::Load { width, dest, mem } => {
                let addr = self.resolve_mem(mem, width.byte_size(), pc_idx)?;
                let value = self.load_int(addr, width, false, env, pc_idx)?;
                self.write_x(dest, value);
            }
            AInst::LoadSigned { width, dest, mem } => {
                let addr = self.resolve_mem(mem, width.byte_size(), pc_idx)?;
                let value = self.load_int(addr, width, true, env, pc_idx)?;
                self.write_x(dest, value);
            }
            AInst::Store { width, src, mem } => {
                let addr = self.resolve_mem(mem, width.byte_size(), pc_idx)?;
                self.store_int(addr, width, self.read_x(src), env, pc_idx)?;
            }
            AInst::LoadPair { rt1, rt2, addr } => {
                let base_addr = self.resolve_pair(addr, pc_idx)?;
                let v1 = self.load_int(base_addr, MemWidth::Dword, false, env, pc_idx)?;
                let v2 = self.load_int(base_addr + 8, MemWidth::Dword, false, env, pc_idx)?;
                self.write_x(rt1, v1);
                self.write_x(rt2, v2);
            }
            AInst::StorePair { rt1, rt2, addr } => {
                let base_addr = self.resolve_pair(addr, pc_idx)?;
                self.store_int(base_addr, MemWidth::Dword, self.read_x(rt1), env, pc_idx)?;
                self.store_int(
                    base_addr + 8,
                    MemWidth::Dword,
                    self.read_x(rt2),
                    env,
                    pc_idx,
                )?;
            }
            AInst::LoadPairD { rt1, rt2, addr } => {
                let base_addr = self.resolve_pair(addr, pc_idx)?;
                let v1 = self.load_int(base_addr, MemWidth::Dword, false, env, pc_idx)?;
                let v2 = self.load_int(base_addr + 8, MemWidth::Dword, false, env, pc_idx)?;
                self.write_d(rt1, v1);
                self.write_d(rt2, v2);
            }
            AInst::StorePairD { rt1, rt2, addr } => {
                let base_addr = self.resolve_pair(addr, pc_idx)?;
                self.store_int(base_addr, MemWidth::Dword, self.read_d(rt1), env, pc_idx)?;
                self.store_int(
                    base_addr + 8,
                    MemWidth::Dword,
                    self.read_d(rt2),
                    env,
                    pc_idx,
                )?;
            }
            AInst::LoadD { dest, mem } => {
                let addr = self.resolve_mem(mem, 8, pc_idx)?;
                let v = self.load_int(addr, MemWidth::Dword, false, env, pc_idx)?;
                self.write_d(dest, v);
            }
            AInst::StoreD { src, mem } => {
                let addr = self.resolve_mem(mem, 8, pc_idx)?;
                self.store_int(addr, MemWidth::Dword, self.read_d(src), env, pc_idx)?;
            }
            AInst::LoadQ { dest, mem } => {
                let addr = self.resolve_mem(mem, 16, pc_idx)?;
                let mut raw = [0_u8; 16];
                self.read_bytes(addr, &mut raw, env, pc_idx)?;
                self.write_q(dest, u128::from_le_bytes(raw));
            }
            AInst::StoreQ { src, mem } => {
                let addr = self.resolve_mem(mem, 16, pc_idx)?;
                let raw = self.read_q(src).to_le_bytes();
                self.write_bytes(addr, &raw, env, pc_idx)?;
            }
            AInst::FmovD { dest, src } => self.write_d(dest, self.read_d(src)),
            AInst::FmovToD { dest, src } => self.write_d(dest, self.read_x(src)),
            AInst::FmovToX { dest, src } => self.write_x(dest, self.read_d(src)),
            AInst::Fadd { dest, left, right } => {
                let v = f64::from_bits(self.read_d(left)) + f64::from_bits(self.read_d(right));
                self.write_d(dest, v.to_bits());
            }
            AInst::Fsub { dest, left, right } => {
                let v = f64::from_bits(self.read_d(left)) - f64::from_bits(self.read_d(right));
                self.write_d(dest, v.to_bits());
            }
            AInst::Fmul { dest, left, right } => {
                let v = f64::from_bits(self.read_d(left)) * f64::from_bits(self.read_d(right));
                self.write_d(dest, v.to_bits());
            }
            AInst::Fdiv { dest, left, right } => {
                let v = f64::from_bits(self.read_d(left)) / f64::from_bits(self.read_d(right));
                self.write_d(dest, v.to_bits());
            }
            AInst::Frintz { dest, src } => {
                self.write_d(dest, f64::from_bits(self.read_d(src)).trunc().to_bits());
            }
            AInst::Fneg { dest, src } => {
                self.write_d(dest, self.read_d(src) ^ (1_u64 << 63));
            }
            AInst::Fabs { dest, src } => {
                self.write_d(dest, self.read_d(src) & !(1_u64 << 63));
            }
            AInst::Fsqrt { dest, src } => {
                self.write_d(dest, f64::from_bits(self.read_d(src)).sqrt().to_bits());
            }
            AInst::Fcmp { left, right } => {
                let a = f64::from_bits(self.read_d(left));
                let b = f64::from_bits(self.read_d(right));
                // ARMv8-A §C7.2.72 FP compare NZCV encoding.
                self.flags = if a.is_nan() || b.is_nan() {
                    CARRY | OVERFLOW
                } else if a < b {
                    NEGATIVE
                } else if a > b {
                    CARRY
                } else {
                    ZERO | CARRY
                };
            }
            AInst::Fcsel {
                dest,
                left,
                right,
                cond,
            } => {
                let v = if self.cond_holds(cond) {
                    self.read_d(left)
                } else {
                    self.read_d(right)
                };
                self.write_d(dest, v);
            }
            AInst::Fcvtzs { dest, src } => self.write_x(dest, fcvtzs(self.read_d(src))),
            AInst::Scvtf { dest, src } => {
                #[allow(clippy::cast_precision_loss)]
                let f = self.read_x(src).cast_signed() as f64;
                self.write_d(dest, f.to_bits());
            }
            AInst::AddV2d { dest, left, right } => {
                let (a0, a1) = split_u128(self.read_q(left));
                let (b0, b1) = split_u128(self.read_q(right));
                self.write_q(dest, join_u128(a0.wrapping_add(b0), a1.wrapping_add(b1)));
            }
            AInst::FaddV2d { dest, left, right } => {
                let (a0, a1) = split_u128(self.read_q(left));
                let (b0, b1) = split_u128(self.read_q(right));
                let r0 = (f64::from_bits(a0) + f64::from_bits(b0)).to_bits();
                let r1 = (f64::from_bits(a1) + f64::from_bits(b1)).to_bits();
                self.write_q(dest, join_u128(r0, r1));
            }
            AInst::EorV16b { dest, left, right } => {
                self.write_q(dest, self.read_q(left) ^ self.read_q(right));
            }
        }
        Ok(StepFlow::Next)
    }

    fn call_target(
        &mut self,
        target: u64,
        env: &EmuEnv<'_>,
        pc_idx: usize,
    ) -> Result<StepFlow, CodegenError> {
        if let Some(&(_, callback)) = env.callbacks.iter().find(|&&(addr, _)| addr == target) {
            let args = [
                self.x[0], self.x[1], self.x[2], self.x[3], self.x[4], self.x[5], self.x[6],
                self.x[7],
            ];
            let res = callback(&args);
            self.x[0] = res;
            return Ok(StepFlow::Next);
        }
        if target < CODE_BASE {
            return Err(fault(pc_idx));
        }
        Ok(StepFlow::JumpAddr(target))
    }

    fn resolve_mem(
        &mut self,
        mem: Arm64Mem,
        access_bytes: u32,
        pc_idx: usize,
    ) -> Result<u64, CodegenError> {
        match mem {
            Arm64Mem::UnsignedOffset { base, offset } => self
                .read_x_or_sp(base)
                .checked_add(u64::from(offset))
                .ok_or(fault(pc_idx)),
            Arm64Mem::UnscaledOffset { base, offset } => {
                add_signed(self.read_x_or_sp(base), i64::from(offset), pc_idx)
            }
            Arm64Mem::PreIndex { base, offset } => {
                let updated = add_signed(self.read_x_or_sp(base), i64::from(offset), pc_idx)?;
                self.write_x_or_sp(base, updated);
                Ok(updated)
            }
            Arm64Mem::PostIndex { base, offset } => {
                let current = self.read_x_or_sp(base);
                let updated = add_signed(current, i64::from(offset), pc_idx)?;
                self.write_x_or_sp(base, updated);
                Ok(current)
            }
            Arm64Mem::RegOffset {
                base,
                index,
                scale_by_size,
            } => {
                let idx_val = self.read_x(index);
                let scaled = if scale_by_size && access_bytes > 1 {
                    idx_val.wrapping_shl(access_bytes.trailing_zeros())
                } else {
                    idx_val
                };
                Ok(self.read_x_or_sp(base).wrapping_add(scaled))
            }
        }
    }

    fn resolve_pair(&mut self, addr: PairAddr, pc_idx: usize) -> Result<u64, CodegenError> {
        match addr {
            PairAddr::SignedOffset { base, offset } => {
                add_signed(self.read_x_or_sp(base), i64::from(offset), pc_idx)
            }
            PairAddr::PreIndex { base, offset } => {
                let updated = add_signed(self.read_x_or_sp(base), i64::from(offset), pc_idx)?;
                self.write_x_or_sp(base, updated);
                Ok(updated)
            }
            PairAddr::PostIndex { base, offset } => {
                let current = self.read_x_or_sp(base);
                let updated = add_signed(current, i64::from(offset), pc_idx)?;
                self.write_x_or_sp(base, updated);
                Ok(current)
            }
        }
    }

    fn load_int(
        &self,
        addr: u64,
        width: MemWidth,
        signed: bool,
        env: &EmuEnv<'_>,
        pc_idx: usize,
    ) -> Result<u64, CodegenError> {
        let mut buf = [0_u8; 8];
        let len = match width {
            MemWidth::Byte => 1,
            MemWidth::Half => 2,
            MemWidth::Word => 4,
            MemWidth::Dword => 8,
        };
        self.read_bytes(addr, &mut buf[..len], env, pc_idx)?;
        Ok(match (width, signed) {
            (MemWidth::Byte, false) => u64::from(buf[0]),
            (MemWidth::Byte, true) => i64::from(buf[0].cast_signed()).cast_unsigned(),
            (MemWidth::Half, false) => u64::from(u16::from_le_bytes([buf[0], buf[1]])),
            (MemWidth::Half, true) => {
                i64::from(i16::from_le_bytes([buf[0], buf[1]])).cast_unsigned()
            }
            (MemWidth::Word, false) => {
                u64::from(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]))
            }
            (MemWidth::Word, true) => {
                i64::from(i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])).cast_unsigned()
            }
            (MemWidth::Dword, _) => u64::from_le_bytes(buf),
        })
    }

    fn store_int(
        &mut self,
        addr: u64,
        width: MemWidth,
        value: u64,
        env: &mut EmuEnv<'_>,
        pc_idx: usize,
    ) -> Result<(), CodegenError> {
        let bytes = value.to_le_bytes();
        let len = match width {
            MemWidth::Byte => 1,
            MemWidth::Half => 2,
            MemWidth::Word => 4,
            MemWidth::Dword => 8,
        };
        self.write_bytes(addr, &bytes[..len], env, pc_idx)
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
        Err(fault(pc_idx))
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
        Err(fault(pc_idx))
    }

    fn read_x(&self, reg: u8) -> u64 {
        self.x.get(usize::from(reg)).copied().unwrap_or(0)
    }

    fn write_x(&mut self, reg: u8, value: u64) {
        if let Some(slot) = self.x.get_mut(usize::from(reg)) {
            *slot = value;
        }
    }

    fn read_x_or_sp(&self, reg: u8) -> u64 {
        if reg == 31 { self.sp } else { self.read_x(reg) }
    }

    fn write_x_or_sp(&mut self, reg: u8, value: u64) {
        if reg == 31 {
            self.sp = value;
        } else {
            self.write_x(reg, value);
        }
    }

    fn read_d(&self, reg: FpReg) -> u64 {
        let raw = self.v.get(usize::from(reg.0)).copied().unwrap_or(0);
        u64::try_from(raw & u128::from(u64::MAX)).unwrap_or(0)
    }

    fn write_d(&mut self, reg: FpReg, value: u64) {
        if let Some(slot) = self.v.get_mut(usize::from(reg.0)) {
            // Scalar double writes zero the upper 64 bits of Vd on ARM64.
            *slot = u128::from(value);
        }
    }

    fn read_q(&self, reg: FpReg) -> u128 {
        self.v.get(usize::from(reg.0)).copied().unwrap_or(0)
    }

    fn write_q(&mut self, reg: FpReg, value: u128) {
        if let Some(slot) = self.v.get_mut(usize::from(reg.0)) {
            *slot = value;
        }
    }

    fn compare(&mut self, left: u64, right: u64) {
        let (result, borrow) = left.overflowing_sub(right);
        let (_, overflow) = left.cast_signed().overflowing_sub(right.cast_signed());
        self.flags = (u8::from(!borrow) * CARRY)
            | (u8::from(result == 0) * ZERO)
            | (u8::from(result & (1_u64 << 63) != 0) * NEGATIVE)
            | (u8::from(overflow) * OVERFLOW);
    }

    fn flag(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    fn cond_holds(&self, cond: Arm64Cond) -> bool {
        match cond {
            Arm64Cond::Eq => self.flag(ZERO),
            Arm64Cond::Ne => !self.flag(ZERO),
            Arm64Cond::Hs => self.flag(CARRY),
            Arm64Cond::Lo => !self.flag(CARRY),
            Arm64Cond::Mi => self.flag(NEGATIVE),
            Arm64Cond::Pl => !self.flag(NEGATIVE),
            Arm64Cond::Vs => self.flag(OVERFLOW),
            Arm64Cond::Vc => !self.flag(OVERFLOW),
            Arm64Cond::Hi => self.flag(CARRY) && !self.flag(ZERO),
            Arm64Cond::Ls => !self.flag(CARRY) || self.flag(ZERO),
            Arm64Cond::Ge => self.flag(NEGATIVE) == self.flag(OVERFLOW),
            Arm64Cond::Lt => self.flag(NEGATIVE) != self.flag(OVERFLOW),
            Arm64Cond::Gt => !self.flag(ZERO) && self.flag(NEGATIVE) == self.flag(OVERFLOW),
            Arm64Cond::Le => self.flag(ZERO) || self.flag(NEGATIVE) != self.flag(OVERFLOW),
            Arm64Cond::Al => true,
        }
    }
}

const fn callee_gpr_sentinel(reg: usize) -> u64 {
    0xA640_CAFE_0000_0000 | (reg as u64)
}

const fn callee_fpr_sentinel(reg: usize) -> u64 {
    0xF640_BEEF_0000_0000 | (reg as u64)
}

const fn arith_u64_fields(imm12: u16, shift12: bool) -> u64 {
    let v = imm12 as u64;
    if shift12 { v << 12 } else { v }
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

fn offset_pc(pc_addr: u64, offset: i32, pc_idx: usize) -> Result<u64, CodegenError> {
    add_signed(pc_addr, i64::from(offset), pc_idx)
}

fn add_signed(base: u64, delta: i64, pc_idx: usize) -> Result<u64, CodegenError> {
    if delta >= 0 {
        base.checked_add(delta.cast_unsigned()).ok_or(fault(pc_idx))
    } else {
        base.checked_sub(delta.unsigned_abs()).ok_or(fault(pc_idx))
    }
}

fn addr_to_index(addr: u64, len: usize) -> Option<usize> {
    let off = addr.checked_sub(CODE_BASE)?;
    if off & 3 != 0 {
        return None;
    }
    let idx = usize::try_from(off >> 2).ok()?;
    (idx < len).then_some(idx)
}

fn split_u128(val: u128) -> (u64, u64) {
    let lo = u64::try_from(val & u128::from(u64::MAX)).unwrap_or(0);
    let hi = u64::try_from(val >> 64).unwrap_or(0);
    (lo, hi)
}

fn join_u128(lo: u64, hi: u64) -> u128 {
    u128::from(lo) | (u128::from(hi) << 64)
}

const fn fault(pc: usize) -> CodegenError {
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
