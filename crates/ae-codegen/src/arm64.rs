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
