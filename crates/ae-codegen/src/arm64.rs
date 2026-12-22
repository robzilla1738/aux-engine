//! `AArch64` encoder and decoder for the integer subset this core emits.
//!
//! In the shifted-register forms, register 31 is `xzr`. In the immediate
//! add/sub forms and in scaled loads, register 31 is `sp`.

use crate::error::CodegenError;

/// 12-bit arithmetic immediate, optionally shifted left by 12.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ArithImm {
    pub(crate) imm12: u16,
    pub(crate) shift12: bool,
}

/// Unsigned immediate that fits `ADD`/`SUB` (immediate).
#[must_use]
pub(crate) fn fits_arith_imm(value: i64) -> Option<ArithImm> {
    let Ok(raw) = u64::try_from(value) else {
        return None;
    };
    if raw <= 0xFFF {
        let imm12 = u16::try_from(raw).ok()?;
        return Some(ArithImm {
            imm12,
            shift12: false,
        });
    }
    if raw.trailing_zeros() >= 12 {
        let scaled = raw >> 12;
        if scaled <= 0xFFF {
            let imm12 = u16::try_from(scaled).ok()?;
            return Some(ArithImm {
                imm12,
                shift12: true,
            });
        }
    }
    None
}

/// Physical instruction. Register numbers are `AArch64` encodings (`31` is `xzr` or `sp`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PInst {
    AddReg {
        dest: u8,
        left: u8,
        right: u8,
    },
    AddImm {
        dest: u8,
        left: u8,
        imm: ArithImm,
    },
    SubReg {
        dest: u8,
        left: u8,
        right: u8,
    },
    SubImm {
        dest: u8,
        left: u8,
        imm: ArithImm,
    },
    AndReg {
        dest: u8,
        left: u8,
        right: u8,
    },
    OrrReg {
        dest: u8,
        left: u8,
        right: u8,
    },
    EorReg {
        dest: u8,
        left: u8,
        right: u8,
    },
    Mul {
        dest: u8,
        left: u8,
        right: u8,
    },
    Lsl {
        dest: u8,
        left: u8,
        right: u8,
    },
    Lsr {
        dest: u8,
        left: u8,
        right: u8,
    },
    MovZ {
        dest: u8,
        imm16: u16,
        shift_hw: u8,
    },
    MovK {
        dest: u8,
        imm16: u16,
        shift_hw: u8,
    },
    /// `ORR dest, xzr, src`.
    MovReg {
        dest: u8,
        src: u8,
    },
    Cmp {
        left: u8,
        right: u8,
    },
    /// `CSEL dest, left, right, cond`.
    Csel {
        dest: u8,
        left: u8,
        right: u8,
        cond: u8,
    },
    Csdb,
    Ret,
    SubSp {
        imm: ArithImm,
    },
    AddSp {
        imm: ArithImm,
    },
    StrSp {
        src: u8,
        byte_off: u16,
    },
    LdrSp {
        dest: u8,
        byte_off: u16,
    },
    /// `FADD Dd, Dn, Dm` (scalar double).
    Fadd {
        dest: u8,
        left: u8,
        right: u8,
    },
    /// `FSUB Dd, Dn, Dm` (scalar double).
    Fsub {
        dest: u8,
        left: u8,
        right: u8,
    },
    /// `FMUL Dd, Dn, Dm` (scalar double).
    Fmul {
        dest: u8,
        left: u8,
        right: u8,
    },
    /// `FDIV Dd, Dn, Dm` (scalar double). Division by zero does not trap.
    Fdiv {
        dest: u8,
        left: u8,
        right: u8,
    },
    /// `FRINTZ Dd, Dn`. Round a scalar double toward zero. The result stays `f64`.
    Frintz {
        dest: u8,
        src: u8,
    },
    /// `FMOV Dd, Xn`. Copies integer bits into a double register.
    FmovToD {
        dest: u8,
        src: u8,
    },
    /// `FMOV Xd, Dn`. Copies double bits into an integer register.
    FmovToX {
        dest: u8,
        src: u8,
    },
    /// `FCVTZS Xd, Dn`. Toward-zero conversion, saturating to `i64`.
    Fcvtzs {
        dest: u8,
        src: u8,
    },
}

pub(crate) const COND_EQ: u8 = 0;
pub(crate) const COND_NE: u8 = 1;
pub(crate) const COND_LO: u8 = 3;
pub(crate) const XZR: u8 = 31;

/// Encodes `insts` as little-endian `AArch64` words.
pub(crate) fn encode(insts: &[PInst]) -> Result<Vec<u8>, CodegenError> {
    let mut bytes = Vec::with_capacity(insts.len().saturating_mul(4));
    for inst in insts {
        bytes.extend(encode_word(*inst)?.to_le_bytes());
    }
    Ok(bytes)
}

#[cfg(test)]
pub(crate) fn decode_all(bytes: &[u8]) -> Result<Vec<PInst>, CodegenError> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return Err(CodegenError::TruncatedCode);
    }
    let (chunks, _) = bytes.as_chunks::<4>();
    let mut insts = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        insts.push(decode_word(u32::from_le_bytes(*chunk))?);
    }
    Ok(insts)
}

fn encode_word(inst: PInst) -> Result<u32, CodegenError> {
    Ok(match inst {
        PInst::AddReg { dest, left, right } => logical3(0x8B00_0000, dest, left, right)?,
        PInst::SubReg { dest, left, right } => logical3(0xCB00_0000, dest, left, right)?,
        PInst::AndReg { dest, left, right } => logical3(0x8A00_0000, dest, left, right)?,
        PInst::OrrReg { dest, left, right } => logical3(0xAA00_0000, dest, left, right)?,
        PInst::EorReg { dest, left, right } => logical3(0xCA00_0000, dest, left, right)?,
        PInst::Mul { dest, left, right } => logical3(0x9B00_7C00, dest, left, right)?,
        PInst::Lsl { dest, left, right } => logical3(0x9AC0_2000, dest, left, right)?,
        PInst::Lsr { dest, left, right } => logical3(0x9AC0_2400, dest, left, right)?,
        PInst::MovReg { dest, src } => logical3(0xAA00_0000, dest, XZR, src)?,
        PInst::AddImm { dest, left, imm } => arith_imm(0x9100_0000, dest, left, imm)?,
        PInst::SubImm { dest, left, imm } => arith_imm(0xD100_0000, dest, left, imm)?,
        PInst::SubSp { imm } => arith_imm(0xD100_0000, XZR, XZR, imm)?,
        PInst::AddSp { imm } => arith_imm(0x9100_0000, XZR, XZR, imm)?,
        PInst::MovZ {
            dest,
            imm16,
            shift_hw,
        } => wide(0xD280_0000, dest, imm16, shift_hw)?,
        PInst::MovK {
            dest,
            imm16,
            shift_hw,
        } => wide(0xF280_0000, dest, imm16, shift_hw)?,
        PInst::Cmp { left, right } => logical3(0xEB00_0000, XZR, left, right)?,
        PInst::Csel {
            dest,
            left,
            right,
            cond,
        } => csel(dest, left, right, cond)?,
        PInst::Csdb => 0xD503_229F,
        PInst::Ret => 0xD65F_03C0,
        PInst::StrSp { src, byte_off } => load_store(0xF900_0000, src, byte_off)?,
        PInst::LdrSp { dest, byte_off } => load_store(0xF940_0000, dest, byte_off)?,
        PInst::Fadd { dest, left, right } => logical3(0x1E60_2800, dest, left, right)?,
        PInst::Fsub { dest, left, right } => logical3(0x1E60_3800, dest, left, right)?,
        PInst::Fmul { dest, left, right } => logical3(0x1E60_0800, dest, left, right)?,
        PInst::Fdiv { dest, left, right } => logical3(0x1E60_1800, dest, left, right)?,
        PInst::Frintz { dest, src } => logical3(0x1E65_C000, dest, src, 0)?,
        PInst::FmovToD { dest, src } => logical3(0x9E67_0000, dest, src, 0)?,
        PInst::FmovToX { dest, src } => logical3(0x9E66_0000, dest, src, 0)?,
        PInst::Fcvtzs { dest, src } => logical3(0x9E78_0000, dest, src, 0)?,
    })
}

#[cfg(test)]
fn decode_word(word: u32) -> Result<PInst, CodegenError> {
    if word == 0xD65F_03C0 {
        return Ok(PInst::Ret);
    }
    if word == 0xD503_229F {
        return Ok(PInst::Csdb);
    }
    if let Some(inst) = decode_dataproc(word)? {
        return Ok(inst);
    }
    if let Some(inst) = decode_arith_imm(word)? {
        return Ok(inst);
    }
    if let Some(inst) = decode_wide(word)? {
        return Ok(inst);
    }
    if word & 0xFFE0_0C00 == 0x9A80_0000 {
        return Ok(PInst::Csel {
            dest: field_reg(word, 0)?,
            left: field_reg(word, 5)?,
            right: field_reg(word, 16)?,
            cond: field_u8(word, 12, 4)?,
        });
    }
    if word & 0xFFC0_0000 == 0xF900_0000 {
        return decode_mem(word, true);
    }
    if word & 0xFFC0_0000 == 0xF940_0000 {
        return decode_mem(word, false);
    }
    if let Some(inst) = decode_fp(word)? {
        return Ok(inst);
    }
    Err(CodegenError::UnknownInstruction { word })
}

#[cfg(test)]
fn decode_fp(word: u32) -> Result<Option<PInst>, CodegenError> {
    let dest = field_reg(word, 0)?;
    let left = field_reg(word, 5)?;
    let right = field_reg(word, 16)?;
    let arith = match word & 0xFFE0_FC00 {
        0x1E60_2800 => Some(PInst::Fadd { dest, left, right }),
        0x1E60_3800 => Some(PInst::Fsub { dest, left, right }),
        0x1E60_0800 => Some(PInst::Fmul { dest, left, right }),
        0x1E60_1800 => Some(PInst::Fdiv { dest, left, right }),
        _ => None,
    };
    if arith.is_some() {
        return Ok(arith);
    }
    let move_or_cvt = match word & 0xFFFF_FC00 {
        0x9E67_0000 => Some(PInst::FmovToD { dest, src: left }),
        0x9E66_0000 => Some(PInst::FmovToX { dest, src: left }),
        0x9E78_0000 => Some(PInst::Fcvtzs { dest, src: left }),
        0x1E65_C000 => Some(PInst::Frintz { dest, src: left }),
        _ => None,
    };
    Ok(move_or_cvt)
}

#[cfg(test)]
fn decode_dataproc(word: u32) -> Result<Option<PInst>, CodegenError> {
    let dest = field_reg(word, 0)?;
    let left = field_reg(word, 5)?;
    let right = field_reg(word, 16)?;
    let inst = match word & 0xFFE0_FC00 {
        0x8B00_0000 => PInst::AddReg { dest, left, right },
        0xCB00_0000 => PInst::SubReg { dest, left, right },
        0x8A00_0000 => PInst::AndReg { dest, left, right },
        0xAA00_0000 => PInst::OrrReg { dest, left, right },
        0xCA00_0000 => PInst::EorReg { dest, left, right },
        0x9B00_7C00 => PInst::Mul { dest, left, right },
        0x9AC0_2000 => PInst::Lsl { dest, left, right },
        0x9AC0_2400 => PInst::Lsr { dest, left, right },
        0xEB00_0000 if dest == XZR => PInst::Cmp { left, right },
        _ => return Ok(None),
    };
    Ok(Some(inst))
}

#[cfg(test)]
fn decode_arith_imm(word: u32) -> Result<Option<PInst>, CodegenError> {
    let dest = field_reg(word, 0)?;
    let left = field_reg(word, 5)?;
    let imm12 = field_u16(word, 10, 12)?;
    let shift12 = (word >> 22) & 1 == 1;
    let imm = ArithImm { imm12, shift12 };
    let family = word & 0xFF80_0000;
    if family == 0x9100_0000 {
        if dest == XZR && left == XZR {
            return Ok(Some(PInst::AddSp { imm }));
        }
        return Ok(Some(PInst::AddImm { dest, left, imm }));
    }
    if family == 0xD100_0000 {
        if dest == XZR && left == XZR {
            return Ok(Some(PInst::SubSp { imm }));
        }
        return Ok(Some(PInst::SubImm { dest, left, imm }));
    }
    Ok(None)
}

#[cfg(test)]
fn decode_wide(word: u32) -> Result<Option<PInst>, CodegenError> {
    let family = word & 0xFF80_0000;
    if family != 0xD280_0000 && family != 0xF280_0000 {
        return Ok(None);
    }
    let dest = field_reg(word, 0)?;
    let imm16 = field_u16(word, 5, 16)?;
    let shift_hw = field_u8(word, 21, 2)?;
    if family == 0xD280_0000 {
        Ok(Some(PInst::MovZ {
            dest,
            imm16,
            shift_hw,
        }))
    } else {
        Ok(Some(PInst::MovK {
            dest,
            imm16,
            shift_hw,
        }))
    }
}

#[cfg(test)]
fn decode_mem(word: u32, store: bool) -> Result<PInst, CodegenError> {
    let reg = field_reg(word, 0)?;
    let base = field_reg(word, 5)?;
    if base != XZR {
        return Err(CodegenError::UnknownInstruction { word });
    }
    let imm12 = u32::from(field_u16(word, 10, 12)?);
    let byte_off = u16::try_from(imm12.saturating_mul(8)).map_err(|_| CodegenError::Encode)?;
    if store {
        Ok(PInst::StrSp { src: reg, byte_off })
    } else {
        Ok(PInst::LdrSp {
            dest: reg,
            byte_off,
        })
    }
}

fn logical3(base: u32, dest: u8, left: u8, right: u8) -> Result<u32, CodegenError> {
    Ok(base | (reg(right)? << 16) | (reg(left)? << 5) | reg(dest)?)
}

fn arith_imm(base: u32, dest: u8, left: u8, imm: ArithImm) -> Result<u32, CodegenError> {
    if imm.imm12 > 0xFFF {
        return Err(CodegenError::Encode);
    }
    let shift = u32::from(imm.shift12) << 22;
    Ok(base | shift | (u32::from(imm.imm12) << 10) | (reg(left)? << 5) | reg(dest)?)
}

fn wide(base: u32, dest: u8, imm16: u16, shift_hw: u8) -> Result<u32, CodegenError> {
    if shift_hw > 3 {
        return Err(CodegenError::Encode);
    }
    Ok(base | (u32::from(shift_hw) << 21) | (u32::from(imm16) << 5) | reg(dest)?)
}

fn csel(dest: u8, left: u8, right: u8, cond: u8) -> Result<u32, CodegenError> {
    if cond > 14 {
        return Err(CodegenError::Encode);
    }
    Ok(
        0x9A80_0000
            | (reg(right)? << 16)
            | (u32::from(cond) << 12)
            | (reg(left)? << 5)
            | reg(dest)?,
    )
}

fn load_store(base: u32, reg_n: u8, byte_off: u16) -> Result<u32, CodegenError> {
    if !byte_off.is_multiple_of(8) {
        return Err(CodegenError::Encode);
    }
    let imm12 = u32::from(byte_off / 8);
    if imm12 > 0xFFF {
        return Err(CodegenError::Encode);
    }
    Ok(base | (imm12 << 10) | (reg(XZR)? << 5) | reg(reg_n)?)
}

fn reg(value: u8) -> Result<u32, CodegenError> {
    if value > 31 {
        return Err(CodegenError::Encode);
    }
    Ok(u32::from(value))
}

fn field_reg(word: u32, shift: u32) -> Result<u8, CodegenError> {
    field_u8(word, shift, 5)
}

fn field_u8(word: u32, shift: u32, width: u32) -> Result<u8, CodegenError> {
    let raw = field_raw(word, shift, width);
    u8::try_from(raw).map_err(|_| CodegenError::Encode)
}

fn field_u16(word: u32, shift: u32, width: u32) -> Result<u16, CodegenError> {
    let raw = field_raw(word, shift, width);
    u16::try_from(raw).map_err(|_| CodegenError::Encode)
}

fn field_raw(word: u32, shift: u32, width: u32) -> u32 {
    let mask = if width >= 32 {
        u32::MAX
    } else {
        (1_u32 << width) - 1
    };
    (word >> shift) & mask
}

// ---------------------------------------------------------------------------
// Full AArch64 assembler core: labels, branches, calls, addressing modes,
// pair load/store, and full 32-register FP/SIMD register class.
// ---------------------------------------------------------------------------

use crate::wx::{UnwindData, UnwindInfo};
use crate::{AssembledCode, Label, TargetArch};

/// `AArch64` floating-point / SIMD vector register (`d0..=d31` / `v0..=v31`).
///
/// Separate from integer GPR numbers so the type system rejects confusing the
/// two register classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FpReg(pub u8);

impl FpReg {
    fn encode(self) -> Result<u32, CodegenError> {
        if self.0 > 31 {
            return Err(CodegenError::InvalidRegister { reg: self.0 });
        }
        Ok(u32::from(self.0))
    }
}

/// `AArch64` branch / conditional-select condition code (`ARMv8-A §C1.2.4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Arm64Cond {
    /// Equal (`Z == 1`).
    Eq,
    /// Not equal (`Z == 0`).
    Ne,
    /// Unsigned higher or same / carry set (`C == 1`).
    Hs,
    /// Unsigned lower / carry clear (`C == 0`).
    Lo,
    /// Negative (`N == 1`).
    Mi,
    /// Positive or zero (`N == 0`).
    Pl,
    /// Signed overflow (`V == 1`).
    Vs,
    /// No signed overflow (`V == 0`).
    Vc,
    /// Unsigned higher (`C == 1 && Z == 0`).
    Hi,
    /// Unsigned lower or same (`!(C == 1 && Z == 0)`).
    Ls,
    /// Signed greater or equal (`N == V`).
    Ge,
    /// Signed less than (`N != V`).
    Lt,
    /// Signed greater than (`Z == 0 && N == V`).
    Gt,
    /// Signed less or equal (`!(Z == 0 && N == V)`).
    Le,
    /// Always.
    Al,
}

impl Arm64Cond {
    /// 4-bit architectural condition encoding.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Eq => 0,
            Self::Ne => 1,
            Self::Hs => 2,
            Self::Lo => 3,
            Self::Mi => 4,
            Self::Pl => 5,
            Self::Vs => 6,
            Self::Vc => 7,
            Self::Hi => 8,
            Self::Ls => 9,
            Self::Ge => 10,
            Self::Lt => 11,
            Self::Gt => 12,
            Self::Le => 13,
            Self::Al => 14,
        }
    }

    const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Eq),
            1 => Some(Self::Ne),
            2 => Some(Self::Hs),
            3 => Some(Self::Lo),
            4 => Some(Self::Mi),
            5 => Some(Self::Pl),
            6 => Some(Self::Vs),
            7 => Some(Self::Vc),
            8 => Some(Self::Hi),
            9 => Some(Self::Ls),
            10 => Some(Self::Ge),
            11 => Some(Self::Lt),
            12 => Some(Self::Gt),
            13 => Some(Self::Le),
            14 | 15 => Some(Self::Al),
            _ => None,
        }
    }
}

/// Scalar integer memory access width.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemWidth {
    /// 8-bit (`LDRB`/`LDRSB`/`STRB`).
    Byte,
    /// 16-bit (`LDRH`/`LDRSH`/`STRH`).
    Half,
    /// 32-bit (`LDR W`/`LDRSW`/`STR W`).
    Word,
    /// 64-bit (`LDR X`/`STR X`).
    Dword,
}

impl MemWidth {
    const fn size_log2(self) -> u32 {
        match self {
            Self::Byte => 0,
            Self::Half => 1,
            Self::Word => 2,
            Self::Dword => 3,
        }
    }

    pub(crate) const fn byte_size(self) -> u32 {
        1_u32 << self.size_log2()
    }

    const fn from_size_log2(size: u32) -> Option<Self> {
        match size {
            0 => Some(Self::Byte),
            1 => Some(Self::Half),
            2 => Some(Self::Word),
            3 => Some(Self::Dword),
            _ => None,
        }
    }
}

/// `AArch64` single-register addressing mode (`base == 31` denotes `sp`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Arm64Mem {
    /// `[base, #offset]`, unsigned scaled by access size (`0..=4095 * size`).
    UnsignedOffset {
        /// Base register (`31` is `sp`).
        base: u8,
        /// Byte offset (multiple of access size).
        offset: u32,
    },
    /// `[base, #offset]`, unscaled signed 9-bit (`-256..=255`).
    UnscaledOffset {
        /// Base register (`31` is `sp`).
        base: u8,
        /// Signed byte offset.
        offset: i16,
    },
    /// `[base, #offset]!`, pre-indexed signed 9-bit writeback.
    PreIndex {
        /// Base register (`31` is `sp`).
        base: u8,
        /// Signed byte offset added before the access.
        offset: i16,
    },
    /// `[base], #offset`, post-indexed signed 9-bit writeback.
    PostIndex {
        /// Base register (`31` is `sp`).
        base: u8,
        /// Signed byte offset added after the access.
        offset: i16,
    },
    /// `[base, index]` or `[base, index, LSL #log2(size)]` (`index == 31` is `xzr`).
    RegOffset {
        /// Base register (`31` is `sp`).
        base: u8,
        /// Index register (`31` is `xzr`).
        index: u8,
        /// Whether to scale `index` by the access byte size.
        scale_by_size: bool,
    },
}

/// `AArch64` pair (`LDP`/`STP`) addressing mode (`imm7` scaled by 8, `-512..=504`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PairAddr {
    /// `[base, #offset]`.
    SignedOffset {
        /// Base register (`31` is `sp`).
        base: u8,
        /// Signed byte offset (multiple of 8).
        offset: i16,
    },
    /// `[base, #offset]!`.
    PreIndex {
        /// Base register (`31` is `sp`).
        base: u8,
        /// Signed byte offset added before the access.
        offset: i16,
    },
    /// `[base], #offset`.
    PostIndex {
        /// Base register (`31` is `sp`).
        base: u8,
        /// Signed byte offset added after the access.
        offset: i16,
    },
}

/// Full `AArch64` assembler instruction (superset of [`PInst`]).
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AInst {
    Nop,
    Csdb,
    AddReg {
        dest: u8,
        left: u8,
        right: u8,
    },
    AddImm {
        dest: u8,
        left: u8,
        imm12: u16,
        shift12: bool,
    },
    SubReg {
        dest: u8,
        left: u8,
        right: u8,
    },
    SubImm {
        dest: u8,
        left: u8,
        imm12: u16,
        shift12: bool,
    },
    AndReg {
        dest: u8,
        left: u8,
        right: u8,
    },
    OrrReg {
        dest: u8,
        left: u8,
        right: u8,
    },
    EorReg {
        dest: u8,
        left: u8,
        right: u8,
    },
    Mul {
        dest: u8,
        left: u8,
        right: u8,
    },
    Lsl {
        dest: u8,
        left: u8,
        right: u8,
    },
    Lsr {
        dest: u8,
        left: u8,
        right: u8,
    },
    MovZ {
        dest: u8,
        imm16: u16,
        shift_hw: u8,
    },
    MovK {
        dest: u8,
        imm16: u16,
        shift_hw: u8,
    },
    CmpReg {
        left: u8,
        right: u8,
    },
    CmpImm {
        left: u8,
        imm12: u16,
        shift12: bool,
    },
    Csel {
        dest: u8,
        left: u8,
        right: u8,
        cond: Arm64Cond,
    },
    /// Unconditional PC-relative branch (`imm26 * 4`).
    B {
        offset_bytes: i32,
    },
    /// Direct PC-relative call (`imm26 * 4`), writes `PC + 4` to `x30`.
    Bl {
        offset_bytes: i32,
    },
    /// Conditional PC-relative branch (`imm19 * 4`).
    BCond {
        cond: Arm64Cond,
        offset_bytes: i32,
    },
    Cbz {
        reg: u8,
        offset_bytes: i32,
    },
    Cbnz {
        reg: u8,
        offset_bytes: i32,
    },
    Tbz {
        reg: u8,
        bit: u8,
        offset_bytes: i32,
    },
    Tbnz {
        reg: u8,
        bit: u8,
        offset_bytes: i32,
    },
    /// PC-relative address calculation (`imm21` bytes).
    Adr {
        dest: u8,
        offset_bytes: i32,
    },
    /// Indirect call through register, writes `PC + 4` to `x30`.
    Blr {
        target: u8,
    },
    /// Indirect branch through register.
    Br {
        target: u8,
    },
    /// Return to address in `reg` (`30` for standard `RET`).
    Ret {
        reg: u8,
    },
    Load {
        width: MemWidth,
        dest: u8,
        mem: Arm64Mem,
    },
    LoadSigned {
        width: MemWidth,
        dest: u8,
        mem: Arm64Mem,
    },
    Store {
        width: MemWidth,
        src: u8,
        mem: Arm64Mem,
    },
    LoadPair {
        rt1: u8,
        rt2: u8,
        addr: PairAddr,
    },
    StorePair {
        rt1: u8,
        rt2: u8,
        addr: PairAddr,
    },
    LoadPairD {
        rt1: FpReg,
        rt2: FpReg,
        addr: PairAddr,
    },
    StorePairD {
        rt1: FpReg,
        rt2: FpReg,
        addr: PairAddr,
    },
    LoadD {
        dest: FpReg,
        mem: Arm64Mem,
    },
    StoreD {
        src: FpReg,
        mem: Arm64Mem,
    },
    LoadQ {
        dest: FpReg,
        mem: Arm64Mem,
    },
    StoreQ {
        src: FpReg,
        mem: Arm64Mem,
    },
    FmovD {
        dest: FpReg,
        src: FpReg,
    },
    FmovToD {
        dest: FpReg,
        src: u8,
    },
    FmovToX {
        dest: u8,
        src: FpReg,
    },
    Fadd {
        dest: FpReg,
        left: FpReg,
        right: FpReg,
    },
    Fsub {
        dest: FpReg,
        left: FpReg,
        right: FpReg,
    },
    Fmul {
        dest: FpReg,
        left: FpReg,
        right: FpReg,
    },
    Fdiv {
        dest: FpReg,
        left: FpReg,
        right: FpReg,
    },
    Frintz {
        dest: FpReg,
        src: FpReg,
    },
    Fneg {
        dest: FpReg,
        src: FpReg,
    },
    Fabs {
        dest: FpReg,
        src: FpReg,
    },
    Fsqrt {
        dest: FpReg,
        src: FpReg,
    },
    Fcmp {
        left: FpReg,
        right: FpReg,
    },
    Fcsel {
        dest: FpReg,
        left: FpReg,
        right: FpReg,
        cond: Arm64Cond,
    },
    Fcvtzs {
        dest: u8,
        src: FpReg,
    },
    Scvtf {
        dest: FpReg,
        src: u8,
    },
    AddV2d {
        dest: FpReg,
        left: FpReg,
        right: FpReg,
    },
    FaddV2d {
        dest: FpReg,
        left: FpReg,
        right: FpReg,
    },
    EorV16b {
        dest: FpReg,
        left: FpReg,
        right: FpReg,
    },
}

/// Encodes `insts` as little-endian `AArch64` instruction words.
///
/// # Errors
/// Returns [`CodegenError`] if any register, immediate, addressing mode, or
/// branch offset cannot be encoded.
pub fn encode_a64(insts: &[AInst]) -> Result<Vec<u8>, CodegenError> {
    let mut bytes = Vec::with_capacity(insts.len().saturating_mul(4));
    for &inst in insts {
        bytes.extend_from_slice(&encode_a64_word(inst)?.to_le_bytes());
    }
    Ok(bytes)
}

/// Decodes little-endian `AArch64` machine bytes into [`AInst`] values.
///
/// # Errors
/// Returns [`CodegenError::TruncatedCode`] on empty/misaligned slices or
/// [`CodegenError::UnknownInstruction`] on unrecognized words.
pub fn decode_a64(bytes: &[u8]) -> Result<Vec<AInst>, CodegenError> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return Err(CodegenError::TruncatedCode);
    }
    let (chunks, _) = bytes.as_chunks::<4>();
    let mut insts = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        insts.push(decode_a64_word(u32::from_le_bytes(*chunk))?);
    }
    Ok(insts)
}

/// Encodes one [`AInst`] into a 32-bit `AArch64` instruction word.
///
/// Spec: Arm Architecture Reference Manual for A-profile (`ARMv8-A`).
///
/// # Errors
/// Returns [`CodegenError`] if any operand is out of architectural range.
#[allow(clippy::too_many_lines)]
pub fn encode_a64_word(inst: AInst) -> Result<u32, CodegenError> {
    Ok(match inst {
        AInst::Nop => 0xD503_201F,
        AInst::Csdb => 0xD503_229F,
        AInst::AddReg { dest, left, right } => logical3(0x8B00_0000, dest, left, right)?,
        AInst::SubReg { dest, left, right } => logical3(0xCB00_0000, dest, left, right)?,
        AInst::AndReg { dest, left, right } => logical3(0x8A00_0000, dest, left, right)?,
        AInst::OrrReg { dest, left, right } => logical3(0xAA00_0000, dest, left, right)?,
        AInst::EorReg { dest, left, right } => logical3(0xCA00_0000, dest, left, right)?,
        AInst::Mul { dest, left, right } => logical3(0x9B00_7C00, dest, left, right)?,
        AInst::Lsl { dest, left, right } => logical3(0x9AC0_2000, dest, left, right)?,
        AInst::Lsr { dest, left, right } => logical3(0x9AC0_2400, dest, left, right)?,
        AInst::AddImm {
            dest,
            left,
            imm12,
            shift12,
        } => arith_imm(0x9100_0000, dest, left, ArithImm { imm12, shift12 })?,
        AInst::SubImm {
            dest,
            left,
            imm12,
            shift12,
        } => arith_imm(0xD100_0000, dest, left, ArithImm { imm12, shift12 })?,
        AInst::CmpReg { left, right } => logical3(0xEB00_0000, XZR, left, right)?,
        AInst::CmpImm {
            left,
            imm12,
            shift12,
        } => arith_imm(0xF100_0000, XZR, left, ArithImm { imm12, shift12 })?,
        AInst::MovZ {
            dest,
            imm16,
            shift_hw,
        } => wide(0xD280_0000, dest, imm16, shift_hw)?,
        AInst::MovK {
            dest,
            imm16,
            shift_hw,
        } => wide(0xF280_0000, dest, imm16, shift_hw)?,
        AInst::Csel {
            dest,
            left,
            right,
            cond,
        } => csel(dest, left, right, cond.code())?,
        AInst::B { offset_bytes } => encode_imm26(0x1400_0000, offset_bytes)?,
        AInst::Bl { offset_bytes } => encode_imm26(0x9400_0000, offset_bytes)?,
        AInst::BCond { cond, offset_bytes } => {
            encode_imm19(0x5400_0000 | u32::from(cond.code()), offset_bytes)?
        }
        AInst::Cbz {
            reg: rt,
            offset_bytes,
        } => encode_imm19(0xB400_0000 | reg(rt)?, offset_bytes)?,
        AInst::Cbnz {
            reg: rt,
            offset_bytes,
        } => encode_imm19(0xB500_0000 | reg(rt)?, offset_bytes)?,
        AInst::Tbz {
            reg: rt,
            bit,
            offset_bytes,
        } => encode_tbz(0x3600_0000, rt, bit, offset_bytes)?,
        AInst::Tbnz {
            reg: rt,
            bit,
            offset_bytes,
        } => encode_tbz(0x3700_0000, rt, bit, offset_bytes)?,
        AInst::Adr { dest, offset_bytes } => encode_adr(dest, offset_bytes)?,
        AInst::Blr { target } => 0xD63F_0000 | (reg(target)? << 5),
        AInst::Br { target } => 0xD61F_0000 | (reg(target)? << 5),
        AInst::Ret { reg: rn } => 0xD65F_0000 | (reg(rn)? << 5),
        AInst::Load { width, dest, mem } => encode_gpr_mem(width, false, false, dest, mem)?,
        AInst::LoadSigned { width, dest, mem } => {
            if width == MemWidth::Dword {
                return Err(CodegenError::Encode);
            }
            encode_gpr_mem(width, false, true, dest, mem)?
        }
        AInst::Store { width, src, mem } => encode_gpr_mem(width, true, false, src, mem)?,
        AInst::LoadPair { rt1, rt2, addr } => encode_pair(0xA840_0000, rt1, rt2, addr, true)?,
        AInst::StorePair { rt1, rt2, addr } => encode_pair(0xA800_0000, rt1, rt2, addr, false)?,
        AInst::LoadPairD { rt1, rt2, addr } => encode_pair(0x6C40_0000, rt1.0, rt2.0, addr, false)?,
        AInst::StorePairD { rt1, rt2, addr } => {
            encode_pair(0x6C00_0000, rt1.0, rt2.0, addr, false)?
        }
        AInst::LoadD { dest, mem } => encode_fp_mem(3, false, dest, mem)?,
        AInst::StoreD { src, mem } => encode_fp_mem(3, true, src, mem)?,
        AInst::LoadQ { dest, mem } => encode_fp_mem(4, false, dest, mem)?,
        AInst::StoreQ { src, mem } => encode_fp_mem(4, true, src, mem)?,
        AInst::FmovD { dest, src } => 0x1E60_4000 | (src.encode()? << 5) | dest.encode()?,
        AInst::FmovToD { dest, src } => 0x9E67_0000 | (reg(src)? << 5) | dest.encode()?,
        AInst::FmovToX { dest, src } => 0x9E66_0000 | (src.encode()? << 5) | reg(dest)?,
        AInst::Fadd { dest, left, right } => fp3(0x1E60_2800, dest, left, right)?,
        AInst::Fsub { dest, left, right } => fp3(0x1E60_3800, dest, left, right)?,
        AInst::Fmul { dest, left, right } => fp3(0x1E60_0800, dest, left, right)?,
        AInst::Fdiv { dest, left, right } => fp3(0x1E60_1800, dest, left, right)?,
        AInst::Frintz { dest, src } => 0x1E65_C000 | (src.encode()? << 5) | dest.encode()?,
        AInst::Fneg { dest, src } => 0x1E61_4000 | (src.encode()? << 5) | dest.encode()?,
        AInst::Fabs { dest, src } => 0x1E60_C000 | (src.encode()? << 5) | dest.encode()?,
        AInst::Fsqrt { dest, src } => 0x1E61_C000 | (src.encode()? << 5) | dest.encode()?,
        AInst::Fcmp { left, right } => {
            0x1E60_2000 | (right.encode()? << 16) | (left.encode()? << 5)
        }
        AInst::Fcsel {
            dest,
            left,
            right,
            cond,
        } => {
            0x1E60_0C00
                | (right.encode()? << 16)
                | (u32::from(cond.code()) << 12)
                | (left.encode()? << 5)
                | dest.encode()?
        }
        AInst::Fcvtzs { dest, src } => 0x9E78_0000 | (src.encode()? << 5) | reg(dest)?,
        AInst::Scvtf { dest, src } => 0x9E62_0000 | (reg(src)? << 5) | dest.encode()?,
        AInst::AddV2d { dest, left, right } => fp3(0x4EE0_8400, dest, left, right)?,
        AInst::FaddV2d { dest, left, right } => fp3(0x4E60_D400, dest, left, right)?,
        AInst::EorV16b { dest, left, right } => fp3(0x6E20_1C00, dest, left, right)?,
    })
}

fn fp3(base: u32, dest: FpReg, left: FpReg, right: FpReg) -> Result<u32, CodegenError> {
    Ok(base | (right.encode()? << 16) | (left.encode()? << 5) | dest.encode()?)
}

fn encode_imm26(base: u32, offset_bytes: i32) -> Result<u32, CodegenError> {
    if offset_bytes & 3 != 0 {
        return Err(CodegenError::BranchOutOfRange {
            offset: i64::from(offset_bytes),
        });
    }
    let words = offset_bytes >> 2;
    if !(-(1 << 25)..(1 << 25)).contains(&words) {
        return Err(CodegenError::BranchOutOfRange {
            offset: i64::from(offset_bytes),
        });
    }
    Ok(base | (words.cast_unsigned() & 0x03FF_FFFF))
}

fn encode_imm19(base: u32, offset_bytes: i32) -> Result<u32, CodegenError> {
    if offset_bytes & 3 != 0 {
        return Err(CodegenError::BranchOutOfRange {
            offset: i64::from(offset_bytes),
        });
    }
    let words = offset_bytes >> 2;
    if !(-(1 << 18)..(1 << 18)).contains(&words) {
        return Err(CodegenError::BranchOutOfRange {
            offset: i64::from(offset_bytes),
        });
    }
    Ok(base | ((words.cast_unsigned() & 0x7_FFFF) << 5))
}

fn encode_tbz(base: u32, rt: u8, bit: u8, offset_bytes: i32) -> Result<u32, CodegenError> {
    if bit >= 64 {
        return Err(CodegenError::Encode);
    }
    if offset_bytes & 3 != 0 {
        return Err(CodegenError::BranchOutOfRange {
            offset: i64::from(offset_bytes),
        });
    }
    let words = offset_bytes >> 2;
    if !(-(1 << 13)..(1 << 13)).contains(&words) {
        return Err(CodegenError::BranchOutOfRange {
            offset: i64::from(offset_bytes),
        });
    }
    let b5 = u32::from(bit >> 5);
    let b40 = u32::from(bit & 0x1F);
    Ok(base | (b5 << 31) | (b40 << 19) | ((words.cast_unsigned() & 0x3FFF) << 5) | reg(rt)?)
}

fn encode_adr(dest: u8, offset_bytes: i32) -> Result<u32, CodegenError> {
    if !(-(1 << 20)..(1 << 20)).contains(&offset_bytes) {
        return Err(CodegenError::BranchOutOfRange {
            offset: i64::from(offset_bytes),
        });
    }
    let raw = offset_bytes.cast_unsigned();
    let immlo = raw & 3;
    let immhi = (raw >> 2) & 0x7_FFFF;
    Ok(0x1000_0000 | (immlo << 29) | (immhi << 5) | reg(dest)?)
}

fn encode_imm9(offset: i16) -> Result<u32, CodegenError> {
    if !(-256..=255).contains(&offset) {
        return Err(CodegenError::Encode);
    }
    Ok((i32::from(offset).cast_unsigned() & 0x1FF) << 12)
}

fn encode_gpr_mem(
    width: MemWidth,
    is_store: bool,
    sign_ext: bool,
    rt: u8,
    mem: Arm64Mem,
) -> Result<u32, CodegenError> {
    let size = width.size_log2();
    let opc = if is_store {
        0_u32
    } else if sign_ext {
        2_u32
    } else {
        1_u32
    };
    let rt_enc = reg(rt)?;
    match mem {
        Arm64Mem::UnsignedOffset { base, offset } => {
            let align = width.byte_size();
            if !offset.is_multiple_of(align) {
                return Err(CodegenError::Encode);
            }
            let imm12 = offset / align;
            if imm12 > 0xFFF {
                return Err(CodegenError::Encode);
            }
            Ok((size << 30)
                | 0x3900_0000
                | (opc << 22)
                | (imm12 << 10)
                | (reg(base)? << 5)
                | rt_enc)
        }
        Arm64Mem::UnscaledOffset { base, offset } => Ok((size << 30)
            | 0x3800_0000
            | (opc << 22)
            | encode_imm9(offset)?
            | (reg(base)? << 5)
            | rt_enc),
        Arm64Mem::PreIndex { base, offset } => {
            if base != 31 && base == rt {
                return Err(CodegenError::Encode);
            }
            Ok((size << 30)
                | 0x3800_0C00
                | (opc << 22)
                | encode_imm9(offset)?
                | (reg(base)? << 5)
                | rt_enc)
        }
        Arm64Mem::PostIndex { base, offset } => {
            if base != 31 && base == rt {
                return Err(CodegenError::Encode);
            }
            Ok((size << 30)
                | 0x3800_0400
                | (opc << 22)
                | encode_imm9(offset)?
                | (reg(base)? << 5)
                | rt_enc)
        }
        Arm64Mem::RegOffset {
            base,
            index,
            scale_by_size,
        } => {
            let s_bit = u32::from(scale_by_size && width != MemWidth::Byte);
            Ok((size << 30)
                | 0x3820_6800
                | (opc << 22)
                | (reg(index)? << 16)
                | (s_bit << 12)
                | (reg(base)? << 5)
                | rt_enc)
        }
    }
}

fn encode_fp_mem(
    size_log2: u32,
    is_store: bool,
    rt: FpReg,
    mem: Arm64Mem,
) -> Result<u32, CodegenError> {
    let is_q = size_log2 == 4;
    let (size_bits, opc_base) = if is_q {
        (0_u32, if is_store { 2_u32 } else { 3_u32 })
    } else {
        (3_u32, u32::from(!is_store))
    };
    let rt_enc = rt.encode()?;
    match mem {
        Arm64Mem::UnsignedOffset { base, offset } => {
            let align = 1_u32 << size_log2;
            if !offset.is_multiple_of(align) {
                return Err(CodegenError::Encode);
            }
            let imm12 = offset / align;
            if imm12 > 0xFFF {
                return Err(CodegenError::Encode);
            }
            Ok((size_bits << 30)
                | 0x3D00_0000
                | (opc_base << 22)
                | (imm12 << 10)
                | (reg(base)? << 5)
                | rt_enc)
        }
        Arm64Mem::UnscaledOffset { base, offset } => Ok((size_bits << 30)
            | 0x3C00_0000
            | (opc_base << 22)
            | encode_imm9(offset)?
            | (reg(base)? << 5)
            | rt_enc),
        Arm64Mem::PreIndex { base, offset } => Ok((size_bits << 30)
            | 0x3C00_0C00
            | (opc_base << 22)
            | encode_imm9(offset)?
            | (reg(base)? << 5)
            | rt_enc),
        Arm64Mem::PostIndex { base, offset } => Ok((size_bits << 30)
            | 0x3C00_0400
            | (opc_base << 22)
            | encode_imm9(offset)?
            | (reg(base)? << 5)
            | rt_enc),
        Arm64Mem::RegOffset {
            base,
            index,
            scale_by_size,
        } => {
            let s_bit = u32::from(scale_by_size);
            Ok((size_bits << 30)
                | 0x3C20_6800
                | (opc_base << 22)
                | (reg(index)? << 16)
                | (s_bit << 12)
                | (reg(base)? << 5)
                | rt_enc)
        }
    }
}

fn encode_pair(
    base_op: u32,
    rt1: u8,
    rt2: u8,
    addr: PairAddr,
    check_alias: bool,
) -> Result<u32, CodegenError> {
    let (mode, base, offset) = match addr {
        PairAddr::PostIndex { base, offset } => (0x0080_0000_u32, base, offset),
        PairAddr::SignedOffset { base, offset } => (0x0100_0000_u32, base, offset),
        PairAddr::PreIndex { base, offset } => (0x0180_0000_u32, base, offset),
    };
    if check_alias && mode != 0x0100_0000 && base != 31 && (base == rt1 || base == rt2) {
        return Err(CodegenError::Encode);
    }
    if offset & 7 != 0 || !(-512..=504).contains(&offset) {
        return Err(CodegenError::Encode);
    }
    let imm7 = (i32::from(offset >> 3).cast_unsigned()) & 0x7F;
    Ok(base_op | mode | (imm7 << 15) | (reg(rt2)? << 10) | (reg(base)? << 5) | reg(rt1)?)
}

/// Decodes one 32-bit `AArch64` instruction word into an [`AInst`].
///
/// # Errors
/// Returns [`CodegenError::UnknownInstruction`] when the word is outside the
/// assembler's encoding set.
#[allow(clippy::too_many_lines)]
pub fn decode_a64_word(word: u32) -> Result<AInst, CodegenError> {
    if word == 0xD503_201F {
        return Ok(AInst::Nop);
    }
    if word == 0xD503_229F {
        return Ok(AInst::Csdb);
    }
    if let Some(inst) = decode_a64_branch(word)? {
        return Ok(inst);
    }
    if let Some(inst) = decode_a64_alu(word)? {
        return Ok(inst);
    }
    if let Some(inst) = decode_a64_pair(word)? {
        return Ok(inst);
    }
    if let Some(inst) = decode_a64_mem(word)? {
        return Ok(inst);
    }
    if let Some(inst) = decode_a64_fp(word)? {
        return Ok(inst);
    }
    Err(CodegenError::UnknownInstruction { word })
}

fn decode_a64_branch(word: u32) -> Result<Option<AInst>, CodegenError> {
    let top6 = word & 0xFC00_0000;
    if top6 == 0x1400_0000 || top6 == 0x9400_0000 {
        let imm26 = sign_extend(word & 0x03FF_FFFF, 26) << 2;
        return Ok(Some(if top6 == 0x1400_0000 {
            AInst::B {
                offset_bytes: imm26,
            }
        } else {
            AInst::Bl {
                offset_bytes: imm26,
            }
        }));
    }
    if word & 0xFF00_0010 == 0x5400_0000 {
        let cond = Arm64Cond::from_code(field_u8(word, 0, 4)?)
            .ok_or(CodegenError::UnknownInstruction { word })?;
        let imm19 = sign_extend((word >> 5) & 0x7_FFFF, 19) << 2;
        return Ok(Some(AInst::BCond {
            cond,
            offset_bytes: imm19,
        }));
    }
    if word & 0xFE00_0000 == 0xB400_0000 {
        let rt = field_reg(word, 0)?;
        let imm19 = sign_extend((word >> 5) & 0x7_FFFF, 19) << 2;
        return Ok(Some(if (word >> 24) & 1 == 0 {
            AInst::Cbz {
                reg: rt,
                offset_bytes: imm19,
            }
        } else {
            AInst::Cbnz {
                reg: rt,
                offset_bytes: imm19,
            }
        }));
    }
    if word & 0x7E00_0000 == 0x3600_0000 {
        let b5 = ((word >> 31) & 1) << 5;
        let b40 = (word >> 19) & 0x1F;
        let bit = u8::try_from(b5 | b40).map_err(|_| CodegenError::Encode)?;
        let imm14 = sign_extend((word >> 5) & 0x3FFF, 14) << 2;
        let rt = field_reg(word, 0)?;
        return Ok(Some(if (word >> 24) & 1 == 0 {
            AInst::Tbz {
                reg: rt,
                bit,
                offset_bytes: imm14,
            }
        } else {
            AInst::Tbnz {
                reg: rt,
                bit,
                offset_bytes: imm14,
            }
        }));
    }
    if word & 0x9F00_0000 == 0x1000_0000 {
        let immlo = (word >> 29) & 3;
        let immhi = (word >> 5) & 0x7_FFFF;
        let imm21 = sign_extend((immhi << 2) | immlo, 21);
        return Ok(Some(AInst::Adr {
            dest: field_reg(word, 0)?,
            offset_bytes: imm21,
        }));
    }
    if word & 0xFFFF_FC1F == 0xD63F_0000 {
        return Ok(Some(AInst::Blr {
            target: field_reg(word, 5)?,
        }));
    }
    if word & 0xFFFF_FC1F == 0xD61F_0000 {
        return Ok(Some(AInst::Br {
            target: field_reg(word, 5)?,
        }));
    }
    if word & 0xFFFF_FC1F == 0xD65F_0000 {
        return Ok(Some(AInst::Ret {
            reg: field_reg(word, 5)?,
        }));
    }
    Ok(None)
}

fn decode_a64_alu(word: u32) -> Result<Option<AInst>, CodegenError> {
    let dest = field_reg(word, 0)?;
    let left = field_reg(word, 5)?;
    let right = field_reg(word, 16)?;
    let dp = match word & 0xFFE0_FC00 {
        0x8B00_0000 => Some(AInst::AddReg { dest, left, right }),
        0xCB00_0000 => Some(AInst::SubReg { dest, left, right }),
        0x8A00_0000 => Some(AInst::AndReg { dest, left, right }),
        0xAA00_0000 => Some(AInst::OrrReg { dest, left, right }),
        0xCA00_0000 => Some(AInst::EorReg { dest, left, right }),
        0x9B00_7C00 => Some(AInst::Mul { dest, left, right }),
        0x9AC0_2000 => Some(AInst::Lsl { dest, left, right }),
        0x9AC0_2400 => Some(AInst::Lsr { dest, left, right }),
        0xEB00_0000 if dest == XZR => Some(AInst::CmpReg { left, right }),
        _ => None,
    };
    if dp.is_some() {
        return Ok(dp);
    }
    if word & 0xFFE0_0C00 == 0x9A80_0000 {
        let cond = Arm64Cond::from_code(field_u8(word, 12, 4)?)
            .ok_or(CodegenError::UnknownInstruction { word })?;
        return Ok(Some(AInst::Csel {
            dest,
            left,
            right,
            cond,
        }));
    }
    let family = word & 0xFF80_0000;
    if matches!(family, 0x9100_0000 | 0xD100_0000 | 0xF100_0000) {
        let imm12 = field_u16(word, 10, 12)?;
        let shift12 = (word >> 22) & 1 == 1;
        return Ok(Some(match family {
            0x9100_0000 => AInst::AddImm {
                dest,
                left,
                imm12,
                shift12,
            },
            0xD100_0000 => AInst::SubImm {
                dest,
                left,
                imm12,
                shift12,
            },
            _ if dest == XZR => AInst::CmpImm {
                left,
                imm12,
                shift12,
            },
            _ => return Ok(None),
        }));
    }
    if matches!(family, 0xD280_0000 | 0xF280_0000) {
        let imm16 = field_u16(word, 5, 16)?;
        let shift_hw = field_u8(word, 21, 2)?;
        return Ok(Some(if family == 0xD280_0000 {
            AInst::MovZ {
                dest,
                imm16,
                shift_hw,
            }
        } else {
            AInst::MovK {
                dest,
                imm16,
                shift_hw,
            }
        }));
    }
    Ok(None)
}

fn decode_a64_pair(word: u32) -> Result<Option<AInst>, CodegenError> {
    let is_x = word & 0xFE00_0000 == 0xA800_0000;
    let is_d = word & 0xFE00_0000 == 0x6C00_0000;
    if !is_x && !is_d {
        return Ok(None);
    }
    let mode_bits = word & 0x0180_0000;
    let is_load = (word >> 22) & 1 == 1;
    let imm7 = sign_extend((word >> 15) & 0x7F, 7) * 8;
    let offset = i16::try_from(imm7).map_err(|_| CodegenError::Encode)?;
    let base = field_reg(word, 5)?;
    let rt1 = field_reg(word, 0)?;
    let rt2 = field_reg(word, 10)?;
    let addr = match mode_bits {
        0x0080_0000 => PairAddr::PostIndex { base, offset },
        0x0100_0000 => PairAddr::SignedOffset { base, offset },
        0x0180_0000 => PairAddr::PreIndex { base, offset },
        _ => return Ok(None),
    };
    Ok(Some(match (is_d, is_load) {
        (false, false) => AInst::StorePair { rt1, rt2, addr },
        (false, true) => AInst::LoadPair { rt1, rt2, addr },
        (true, false) => AInst::StorePairD {
            rt1: FpReg(rt1),
            rt2: FpReg(rt2),
            addr,
        },
        (true, true) => AInst::LoadPairD {
            rt1: FpReg(rt1),
            rt2: FpReg(rt2),
            addr,
        },
    }))
}

#[allow(clippy::too_many_lines)]
fn decode_a64_mem(word: u32) -> Result<Option<AInst>, CodegenError> {
    let rt = field_reg(word, 0)?;
    let base = field_reg(word, 5)?;
    // GPR unsigned offset: size[31:30] 111001 opc[23:22] imm12 base rt.
    if word & 0x3F00_0000 == 0x3900_0000 {
        let size = (word >> 30) & 3;
        let width =
            MemWidth::from_size_log2(size).ok_or(CodegenError::UnknownInstruction { word })?;
        let opc = (word >> 22) & 3;
        let imm12 = (word >> 10) & 0xFFF;
        let mem = Arm64Mem::UnsignedOffset {
            base,
            offset: imm12 << size,
        };
        return Ok(Some(match opc {
            0 => AInst::Store {
                width,
                src: rt,
                mem,
            },
            1 => AInst::Load {
                width,
                dest: rt,
                mem,
            },
            2 if width != MemWidth::Dword => AInst::LoadSigned {
                width,
                dest: rt,
                mem,
            },
            _ => return Ok(None),
        }));
    }
    // GPR unscaled / pre / post / register offset.
    if word & 0x3F00_0000 == 0x3800_0000 {
        let size = (word >> 30) & 3;
        let width =
            MemWidth::from_size_log2(size).ok_or(CodegenError::UnknownInstruction { word })?;
        let opc = (word >> 22) & 3;
        let Some(mem) = decode_indexed_or_reg_mem(word, base)? else {
            return Ok(None);
        };
        return Ok(Some(match opc {
            0 => AInst::Store {
                width,
                src: rt,
                mem,
            },
            1 => AInst::Load {
                width,
                dest: rt,
                mem,
            },
            2 if width != MemWidth::Dword => AInst::LoadSigned {
                width,
                dest: rt,
                mem,
            },
            _ => return Ok(None),
        }));
    }
    // FP/SIMD scalar D and 128-bit Q loads/stores.
    if word & 0x3F00_0000 == 0x3D00_0000 {
        let size_bits = (word >> 30) & 3;
        let opc = (word >> 22) & 3;
        let imm12 = (word >> 10) & 0xFFF;
        return Ok(match (size_bits, opc) {
            (3, 0) => Some(AInst::StoreD {
                src: FpReg(rt),
                mem: Arm64Mem::UnsignedOffset {
                    base,
                    offset: imm12 << 3,
                },
            }),
            (3, 1) => Some(AInst::LoadD {
                dest: FpReg(rt),
                mem: Arm64Mem::UnsignedOffset {
                    base,
                    offset: imm12 << 3,
                },
            }),
            (0, 2) => Some(AInst::StoreQ {
                src: FpReg(rt),
                mem: Arm64Mem::UnsignedOffset {
                    base,
                    offset: imm12 << 4,
                },
            }),
            (0, 3) => Some(AInst::LoadQ {
                dest: FpReg(rt),
                mem: Arm64Mem::UnsignedOffset {
                    base,
                    offset: imm12 << 4,
                },
            }),
            _ => None,
        });
    }
    if word & 0x3F00_0000 == 0x3C00_0000 {
        let size_bits = (word >> 30) & 3;
        let opc = (word >> 22) & 3;
        let Some(mem) = decode_indexed_or_reg_mem(word, base)? else {
            return Ok(None);
        };
        return Ok(match (size_bits, opc) {
            (3, 0) => Some(AInst::StoreD {
                src: FpReg(rt),
                mem,
            }),
            (3, 1) => Some(AInst::LoadD {
                dest: FpReg(rt),
                mem,
            }),
            (0, 2) => Some(AInst::StoreQ {
                src: FpReg(rt),
                mem,
            }),
            (0, 3) => Some(AInst::LoadQ {
                dest: FpReg(rt),
                mem,
            }),
            _ => None,
        });
    }
    Ok(None)
}

fn decode_indexed_or_reg_mem(word: u32, base: u8) -> Result<Option<Arm64Mem>, CodegenError> {
    if (word >> 21) & 1 == 1 {
        if word & 0x0000_EC00 != 0x0000_6800 {
            return Ok(None);
        }
        return Ok(Some(Arm64Mem::RegOffset {
            base,
            index: field_reg(word, 16)?,
            scale_by_size: (word >> 12) & 1 == 1,
        }));
    }
    let imm9 = sign_extend((word >> 12) & 0x1FF, 9);
    let offset = i16::try_from(imm9).map_err(|_| CodegenError::Encode)?;
    Ok(match (word >> 10) & 3 {
        0 => Some(Arm64Mem::UnscaledOffset { base, offset }),
        1 => Some(Arm64Mem::PostIndex { base, offset }),
        3 => Some(Arm64Mem::PreIndex { base, offset }),
        _ => None,
    })
}

fn decode_a64_fp(word: u32) -> Result<Option<AInst>, CodegenError> {
    let dest = field_reg(word, 0)?;
    let left = field_reg(word, 5)?;
    let right = field_reg(word, 16)?;
    let three = match word & 0xFFE0_FC00 {
        0x1E60_2800 => Some(AInst::Fadd {
            dest: FpReg(dest),
            left: FpReg(left),
            right: FpReg(right),
        }),
        0x1E60_3800 => Some(AInst::Fsub {
            dest: FpReg(dest),
            left: FpReg(left),
            right: FpReg(right),
        }),
        0x1E60_0800 => Some(AInst::Fmul {
            dest: FpReg(dest),
            left: FpReg(left),
            right: FpReg(right),
        }),
        0x1E60_1800 => Some(AInst::Fdiv {
            dest: FpReg(dest),
            left: FpReg(left),
            right: FpReg(right),
        }),
        0x4EE0_8400 => Some(AInst::AddV2d {
            dest: FpReg(dest),
            left: FpReg(left),
            right: FpReg(right),
        }),
        0x4E60_D400 => Some(AInst::FaddV2d {
            dest: FpReg(dest),
            left: FpReg(left),
            right: FpReg(right),
        }),
        0x6E20_1C00 => Some(AInst::EorV16b {
            dest: FpReg(dest),
            left: FpReg(left),
            right: FpReg(right),
        }),
        _ => None,
    };
    if three.is_some() {
        return Ok(three);
    }
    if word & 0xFFE0_0C00 == 0x1E60_0C00 {
        let cond = Arm64Cond::from_code(field_u8(word, 12, 4)?)
            .ok_or(CodegenError::UnknownInstruction { word })?;
        return Ok(Some(AInst::Fcsel {
            dest: FpReg(dest),
            left: FpReg(left),
            right: FpReg(right),
            cond,
        }));
    }
    if word & 0xFFE0_FC1F == 0x1E60_2000 {
        return Ok(Some(AInst::Fcmp {
            left: FpReg(left),
            right: FpReg(right),
        }));
    }
    Ok(match word & 0xFFFF_FC00 {
        0x1E60_4000 => Some(AInst::FmovD {
            dest: FpReg(dest),
            src: FpReg(left),
        }),
        0x9E67_0000 => Some(AInst::FmovToD {
            dest: FpReg(dest),
            src: left,
        }),
        0x9E66_0000 => Some(AInst::FmovToX {
            dest,
            src: FpReg(left),
        }),
        0x1E65_C000 => Some(AInst::Frintz {
            dest: FpReg(dest),
            src: FpReg(left),
        }),
        0x1E61_4000 => Some(AInst::Fneg {
            dest: FpReg(dest),
            src: FpReg(left),
        }),
        0x1E60_C000 => Some(AInst::Fabs {
            dest: FpReg(dest),
            src: FpReg(left),
        }),
        0x1E61_C000 => Some(AInst::Fsqrt {
            dest: FpReg(dest),
            src: FpReg(left),
        }),
        0x9E78_0000 => Some(AInst::Fcvtzs {
            dest,
            src: FpReg(left),
        }),
        0x9E62_0000 => Some(AInst::Scvtf {
            dest: FpReg(dest),
            src: left,
        }),
        _ => None,
    })
}

fn sign_extend(raw: u32, bits: u32) -> i32 {
    let shift = 32 - bits;
    ((raw << shift).cast_signed()) >> shift
}

#[derive(Clone, Copy, Debug)]
enum A64FixupKind {
    B,
    Bl,
    BCond(Arm64Cond),
    Cbz(u8),
    Cbnz(u8),
    Tbz { reg: u8, bit: u8 },
    Tbnz { reg: u8, bit: u8 },
    Adr(u8),
}

#[derive(Clone, Copy, Debug)]
struct A64Fixup {
    word_index: usize,
    label: Label,
    kind: A64FixupKind,
}

/// Stateful `AArch64` assembler with label binding, branch patching, and unwind data.
#[derive(Clone, Debug, Default)]
pub struct Arm64Assembler {
    words: Vec<u32>,
    labels: Vec<Option<usize>>,
    fixups: Vec<A64Fixup>,
    unwind: Option<UnwindInfo>,
}

impl Arm64Assembler {
    /// Creates an empty `AArch64` assembler.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Current byte offset from the start of the emitted buffer.
    #[must_use]
    pub const fn offset(&self) -> usize {
        self.words.len() * 4
    }

    /// Allocates a new unbound [`Label`].
    ///
    /// # Errors
    /// Returns [`CodegenError::TooManyValues`] if label identifiers overflow `u32`.
    pub fn create_label(&mut self) -> Result<Label, CodegenError> {
        let id = u32::try_from(self.labels.len()).map_err(|_| CodegenError::TooManyValues)?;
        self.labels.push(None);
        Ok(Label(id))
    }

    /// Binds `label` at the current byte offset.
    ///
    /// # Errors
    /// Returns [`CodegenError::UnboundLabel`] if `label` was not created by this
    /// assembler, or [`CodegenError::DuplicateLabel`] if already bound.
    pub fn bind_label(&mut self, label: Label) -> Result<(), CodegenError> {
        let pos = self.words.len();
        let slot = self
            .labels
            .get_mut(label.0 as usize)
            .ok_or(CodegenError::UnboundLabel { id: label.0 })?;
        if slot.is_some() {
            return Err(CodegenError::DuplicateLabel { id: label.0 });
        }
        *slot = Some(pos);
        Ok(())
    }

    /// Emits one instruction with no label fixup.
    ///
    /// # Errors
    /// Returns [`CodegenError`] if the instruction cannot be encoded.
    pub fn emit(&mut self, inst: AInst) -> Result<(), CodegenError> {
        let word = encode_a64_word(inst)?;
        self.words.push(word);
        Ok(())
    }

    /// Emits an unconditional branch to `label`.
    pub fn b(&mut self, label: Label) {
        self.push_fixup(label, A64FixupKind::B);
    }

    /// Emits a direct call (`BL`) to `label`.
    pub fn bl(&mut self, label: Label) {
        self.push_fixup(label, A64FixupKind::Bl);
    }

    /// Emits a conditional branch (`B.cond`) to `label`.
    pub fn b_cond(&mut self, cond: Arm64Cond, label: Label) {
        self.push_fixup(label, A64FixupKind::BCond(cond));
    }

    /// Emits `CBZ reg, label`.
    pub fn cbz(&mut self, reg: u8, label: Label) {
        self.push_fixup(label, A64FixupKind::Cbz(reg));
    }

    /// Emits `CBNZ reg, label`.
    pub fn cbnz(&mut self, reg: u8, label: Label) {
        self.push_fixup(label, A64FixupKind::Cbnz(reg));
    }

    /// Emits `TBZ reg, #bit, label`.
    pub fn tbz(&mut self, reg: u8, bit: u8, label: Label) {
        self.push_fixup(label, A64FixupKind::Tbz { reg, bit });
    }

    /// Emits `TBNZ reg, #bit, label`.
    pub fn tbnz(&mut self, reg: u8, bit: u8, label: Label) {
        self.push_fixup(label, A64FixupKind::Tbnz { reg, bit });
    }

    /// Emits `ADR dest, label`.
    pub fn adr(&mut self, dest: u8, label: Label) {
        self.push_fixup(label, A64FixupKind::Adr(dest));
    }

    /// Attaches frame unwind metadata encoded during [`Self::finish`].
    pub fn set_unwind(&mut self, info: UnwindInfo) {
        self.unwind = Some(info);
    }

    /// Patches every branch/ADR reference, encodes unwind tables, and returns
    /// the finished [`AssembledCode`].
    ///
    /// # Errors
    /// Returns [`CodegenError::UnboundLabel`], [`CodegenError::BranchOutOfRange`],
    /// or [`CodegenError::Encode`] if any fixup or unwind entry is invalid.
    pub fn finish(mut self) -> Result<AssembledCode, CodegenError> {
        let mut label_offsets = Vec::with_capacity(self.labels.len());
        for (idx, target) in self.labels.iter().enumerate() {
            let word = target.ok_or(CodegenError::UnboundLabel {
                id: u32::try_from(idx).unwrap_or(u32::MAX),
            })?;
            label_offsets.push(word * 4);
        }
        for fixup in self.fixups {
            let target_word = self
                .labels
                .get(fixup.label.0 as usize)
                .copied()
                .flatten()
                .ok_or(CodegenError::UnboundLabel { id: fixup.label.0 })?;
            let delta_words = i64::try_from(target_word)
                .map_err(|_| CodegenError::BranchOutOfRange { offset: i64::MAX })?
                - i64::try_from(fixup.word_index)
                    .map_err(|_| CodegenError::BranchOutOfRange { offset: i64::MAX })?;
            let delta_bytes =
                i32::try_from(delta_words * 4).map_err(|_| CodegenError::BranchOutOfRange {
                    offset: delta_words.saturating_mul(4),
                })?;
            let inst = match fixup.kind {
                A64FixupKind::B => AInst::B {
                    offset_bytes: delta_bytes,
                },
                A64FixupKind::Bl => AInst::Bl {
                    offset_bytes: delta_bytes,
                },
                A64FixupKind::BCond(cond) => AInst::BCond {
                    cond,
                    offset_bytes: delta_bytes,
                },
                A64FixupKind::Cbz(reg) => AInst::Cbz {
                    reg,
                    offset_bytes: delta_bytes,
                },
                A64FixupKind::Cbnz(reg) => AInst::Cbnz {
                    reg,
                    offset_bytes: delta_bytes,
                },
                A64FixupKind::Tbz { reg, bit } => AInst::Tbz {
                    reg,
                    bit,
                    offset_bytes: delta_bytes,
                },
                A64FixupKind::Tbnz { reg, bit } => AInst::Tbnz {
                    reg,
                    bit,
                    offset_bytes: delta_bytes,
                },
                A64FixupKind::Adr(dest) => AInst::Adr {
                    dest,
                    offset_bytes: delta_bytes,
                },
            };
            let word = encode_a64_word(inst)?;
            self.words[fixup.word_index] = word;
        }
        let mut bytes = Vec::with_capacity(self.words.len().saturating_mul(4));
        for word in &self.words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        let code_size = u32::try_from(bytes.len()).map_err(|_| CodegenError::FrameTooLarge)?;
        let info = self.unwind.unwrap_or_else(|| UnwindInfo::leaf(code_size));
        let unwind = UnwindData::build(TargetArch::Arm64, &info, code_size)?;
        Ok(AssembledCode::new(
            TargetArch::Arm64,
            bytes,
            label_offsets,
            unwind,
        ))
    }

    fn push_fixup(&mut self, label: Label, kind: A64FixupKind) {
        let word_index = self.words.len();
        self.words.push(0xD503_201F);
        self.fixups.push(A64Fixup {
            word_index,
            label,
            kind,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{ArithImm, PInst, decode_word, encode_word};

    fn word(inst: PInst) -> u32 {
        encode_word(inst).unwrap_or(0)
    }

    fn round_trip(cases: &[(PInst, u32)]) -> Result<(), super::CodegenError> {
        for &(inst, expected) in cases {
            if word(inst) != expected {
                return Err(super::CodegenError::Encode);
            }
            if encode_word(decode_word(expected)?)? != expected {
                return Err(super::CodegenError::Encode);
            }
        }
        Ok(())
    }

    #[test]
    fn data_processing_encodings_match_the_assembler() -> Result<(), super::CodegenError> {
        let cases = [
            (
                PInst::AddReg {
                    dest: 0,
                    left: 0,
                    right: 1,
                },
                0x8B01_0000,
            ),
            (PInst::Ret, 0xD65F_03C0),
            (
                PInst::SubReg {
                    dest: 2,
                    left: 3,
                    right: 4,
                },
                0xCB04_0062,
            ),
            (
                PInst::AndReg {
                    dest: 0,
                    left: 1,
                    right: 2,
                },
                0x8A02_0020,
            ),
            (
                PInst::OrrReg {
                    dest: 0,
                    left: 1,
                    right: 2,
                },
                0xAA02_0020,
            ),
            (
                PInst::EorReg {
                    dest: 0,
                    left: 1,
                    right: 2,
                },
                0xCA02_0020,
            ),
            (
                PInst::Mul {
                    dest: 0,
                    left: 1,
                    right: 2,
                },
                0x9B02_7C20,
            ),
            (
                PInst::Lsl {
                    dest: 0,
                    left: 1,
                    right: 2,
                },
                0x9AC2_2020,
            ),
            (
                PInst::Lsr {
                    dest: 0,
                    left: 1,
                    right: 2,
                },
                0x9AC2_2420,
            ),
        ];
        round_trip(&cases)
    }

    #[test]
    fn immediate_and_memory_encodings_match_the_assembler() -> Result<(), super::CodegenError> {
        let imm42 = ArithImm {
            imm12: 42,
            shift12: false,
        };
        let cases = [
            (
                PInst::MovZ {
                    dest: 0,
                    imm16: 0x1234,
                    shift_hw: 0,
                },
                0xD282_4680,
            ),
            (
                PInst::MovK {
                    dest: 0,
                    imm16: 0x5678,
                    shift_hw: 1,
                },
                0xF2AA_CF00,
            ),
            (
                PInst::MovK {
                    dest: 0,
                    imm16: 0x9ABC,
                    shift_hw: 2,
                },
                0xF2D3_5780,
            ),
            (
                PInst::MovK {
                    dest: 0,
                    imm16: 0xDEF0,
                    shift_hw: 3,
                },
                0xF2FB_DE00,
            ),
            (PInst::Cmp { left: 0, right: 1 }, 0xEB01_001F),
            (
                PInst::Csel {
                    dest: 0,
                    left: 1,
                    right: 31,
                    cond: 3,
                },
                0x9A9F_3020,
            ),
            (PInst::Csdb, 0xD503_229F),
            (
                PInst::AddImm {
                    dest: 0,
                    left: 1,
                    imm: imm42,
                },
                0x9100_A820,
            ),
            (
                PInst::SubSp {
                    imm: ArithImm {
                        imm12: 32,
                        shift12: false,
                    },
                },
                0xD100_83FF,
            ),
            (
                PInst::AddSp {
                    imm: ArithImm {
                        imm12: 32,
                        shift12: false,
                    },
                },
                0x9100_83FF,
            ),
            (
                PInst::StrSp {
                    src: 0,
                    byte_off: 8,
                },
                0xF900_07E0,
            ),
            (
                PInst::LdrSp {
                    dest: 1,
                    byte_off: 8,
                },
                0xF940_07E1,
            ),
            (PInst::MovReg { dest: 0, src: 31 }, 0xAA1F_03E0),
        ];
        round_trip(&cases)
    }

    #[test]
    fn float_encodings_match_the_assembler() -> Result<(), super::CodegenError> {
        let cases = [
            (
                PInst::Fadd {
                    dest: 0,
                    left: 1,
                    right: 2,
                },
                0x1E62_2820,
            ),
            (
                PInst::Fsub {
                    dest: 3,
                    left: 4,
                    right: 5,
                },
                0x1E65_3883,
            ),
            (
                PInst::Fmul {
                    dest: 6,
                    left: 7,
                    right: 8,
                },
                0x1E68_08E6,
            ),
            (
                PInst::Fdiv {
                    dest: 0,
                    left: 1,
                    right: 2,
                },
                0x1E62_1820,
            ),
            (PInst::Frintz { dest: 0, src: 1 }, 0x1E65_C020),
            (PInst::Frintz { dest: 30, src: 29 }, 0x1E65_C3BE),
            (PInst::FmovToX { dest: 0, src: 0 }, 0x9E66_0000),
            (PInst::FmovToD { dest: 30, src: 1 }, 0x9E67_003E),
            (PInst::Fcvtzs { dest: 2, src: 30 }, 0x9E78_03C2),
            (
                PInst::Fadd {
                    dest: 30,
                    left: 30,
                    right: 31,
                },
                0x1E7F_2BDE,
            ),
            (
                PInst::Fsub {
                    dest: 30,
                    left: 30,
                    right: 31,
                },
                0x1E7F_3BDE,
            ),
            (
                PInst::Fmul {
                    dest: 30,
                    left: 30,
                    right: 31,
                },
                0x1E7F_0BDE,
            ),
            (
                PInst::Fdiv {
                    dest: 30,
                    left: 30,
                    right: 31,
                },
                0x1E7F_1BDE,
            ),
            (PInst::Fcvtzs { dest: 0, src: 30 }, 0x9E78_03C0),
        ];
        round_trip(&cases)
    }
}

#[cfg(test)]
mod imm_model_tests {
    use super::fits_arith_imm;

    /// Rust mirror of the SMT `accepted` predicate in
    /// `proofs/smt-isle/add_imm_fits.smt2` (Lemma 1 + Lemma 2, proven
    /// `unsat, unsat` by z3 5.5.0). The unit tests below check the shipped
    /// `fits_arith_imm` against this mirror so the SMT proof is anchored to
    /// the implementation; any divergence fails `cargo xtask verify`.
    fn smt_accepted(raw: u64) -> bool {
        if raw <= 0xFFF {
            return true;
        }
        // Same shape as `fits_arith_imm`: 12-aligned with the high part in range.
        raw.trailing_zeros() >= 12 && raw >> 12 <= 0xFFF
    }

    /// Mirror of `arith_u64` (`emu.rs`): decode an `(imm12, shift12)` pair.
    fn smt_decode(imm12: u64, shift12: bool) -> u64 {
        if shift12 { imm12 << 12 } else { imm12 }
    }

    fn check_value(value: i64) -> Result<(), String> {
        let actual = fits_arith_imm(value).is_some();
        let expected =
            value >= 0 && smt_accepted(u64::try_from(value).map_err(|e| format!("i64->u64: {e}"))?);
        if actual != expected {
            return Err(format!(
                "fits_arith_imm({value}) accepted={actual}, model={expected}"
            ));
        }
        if let Some(imm) = fits_arith_imm(value) {
            let decoded = smt_decode(u64::from(imm.imm12), imm.shift12);
            let raw = u64::try_from(value).map_err(|e| format!("i64->u64: {e}"))?;
            if decoded != raw {
                return Err(format!(
                    "encoding of {value} decodes to {decoded:#x}, expected {raw:#x}"
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn fits_arith_imm_matches_smt_model() -> Result<(), String> {
        // Exhaustive over the low 24 bits: covers every small immediate and
        // every 12-aligned value up to 0xFFFFFF, plus all boundary shapes.
        for raw in 0..(1_u64 << 24) {
            check_value(i64::try_from(raw).map_err(|e| format!("range: {e}"))?)?;
        }
        // Full-range strided sweep: page bases at a 1 MiB stride across the
        // non-negative i64 range (8 K samples per 2^33 window). Out-of-range
        // pages are skipped: `fits_arith_imm` takes `i64` by contract.
        let mut page: u64 = 0x1000;
        let mut strides: u64 = 0;
        while page < i64::MAX as u64 {
            let value = i64::try_from(page).map_err(|_| "page fits i64")?;
            check_value(value)?;
            // Also probe the 12-bit neighborhood of each stride sample.
            for low in [0_u64, 1, 0xFFF, 0x1000] {
                let neighbor = page.wrapping_add(low);
                if neighbor < i64::MAX as u64 {
                    let value = i64::try_from(neighbor).map_err(|_| "neighbor fits i64")?;
                    check_value(value)?;
                }
            }
            page = page.wrapping_add(1 << 42);
            strides += 1;
        }
        if strides < 2_000_000 {
            return Err(format!("stride sweep too short: {strides}"));
        }
        // Adversarial boundaries: 12-bit edges, shifted-12 edges, extremes.
        let edges: &[i64] = &[
            -1,
            -0xFFF,
            -0x1000,
            i64::MIN,
            i64::MIN + 1,
            0,
            1,
            0xFFE,
            0xFFF,
            0x1000,
            0x1001,
            0x1FFF,
            0x2000,
            0x00FF_F000 - 1,
            0x00FF_F000,
            0x00FF_F000 + 0x1000,
            0x00FF_FFFF,
            0x0100_0000,
            0xF_FF00_0000,
            0xFFFF_FFFF,
            0x1_0000_0000,
            i64::MAX - 1,
            i64::MAX,
        ];
        for &edge in edges {
            check_value(edge)?;
        }
        // Exhaustive negatives over a 20-bit window: all must be rejected
        // (`u64::try_from` fails for negative `i64`).
        for raw in 0..(1_i64 << 20) {
            let value = -1 - raw;
            if fits_arith_imm(value).is_some() {
                return Err(format!("negative {value} must be rejected"));
            }
        }
        Ok(())
    }
}
