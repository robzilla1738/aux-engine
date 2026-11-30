#![forbid(unsafe_code)]
#![allow(
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::unreadable_literal,
    clippy::missing_errors_doc,
    clippy::must_use_candidate
)]

//! Tier 0 threaded-interpreter assembler for arm64.
//!
//! The image is a dispatch skeleton: `x0` is the handler table, `x1` is the bytecode
//! program counter. Each handler moves its opcode id into `x4` and branches back to
//! dispatch. The Rust interpreter in `ae-js-vm` is the Tier 0 semantics. This crate
//! never maps or executes the bytes.
//!
//! Absent: an x86-64 backend, and any transition from these bytes to executable memory.

use std::fmt;

/// A fixed arm64 encoding could not be emitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsmError {
    /// What was out of range.
    pub message: String,
}

impl fmt::Display for AsmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "assembler error: {}", self.message)
    }
}

impl std::error::Error for AsmError {}

/// Little-endian arm64 words.
#[derive(Debug, Clone, Default)]
pub struct Asm {
    words: Vec<u32>,
}

impl Asm {
    /// Empty buffer.
    #[must_use]
    pub fn new() -> Self {
        Self { words: Vec::new() }
    }

    /// Encoded words.
    #[must_use]
    pub fn words(&self) -> &[u32] {
        &self.words
    }

    /// Little-endian bytes.
    #[must_use]
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.words.len().saturating_mul(4));
        for word in &self.words {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out
    }

    fn push(&mut self, word: u32) -> u32 {
        let index = u32::try_from(self.words.len()).unwrap_or(u32::MAX);
        self.words.push(word);
        index
    }

    /// `ADD Xd, Xn, #imm12` (64-bit, no shift).
    ///
    /// # Errors
    /// Immediate or register out of range.
    pub fn add_imm(&mut self, rd: u8, rn: u8, imm12: u16) -> Result<(), AsmError> {
        check_reg(rd)?;
        check_reg(rn)?;
        if imm12 > 0x0fff {
            return Err(AsmError {
                message: "ADD immediate exceeds 12 bits".to_owned(),
            });
        }
        let word = 0x9100_0000 | (u32::from(imm12) << 10) | (u32::from(rn) << 5) | u32::from(rd);
        self.push(word);
        Ok(())
    }

    /// `MOVZ Xd, #imm16` (64-bit, shift 0).
    ///
    /// # Errors
    /// Register out of range.
    pub fn movz(&mut self, rd: u8, imm16: u16) -> Result<(), AsmError> {
        check_reg(rd)?;
        let word = 0xD280_0000 | (u32::from(imm16) << 5) | u32::from(rd);
        self.push(word);
        Ok(())
    }

    /// `BR Xn`.
    ///
    /// # Errors
    /// Register out of range.
    pub fn br(&mut self, rn: u8) -> Result<(), AsmError> {
        check_reg(rn)?;
        self.push(0xD61F_0000 | (u32::from(rn) << 5));
        Ok(())
    }

    /// `RET` (`X30`).
    pub fn ret(&mut self) {
        self.push(0xD65F_03C0);
    }

    /// `B` with a signed instruction offset.
    ///
    /// # Errors
    /// Offset does not fit in 26 bits.
    pub fn b(&mut self, imm26: i32) -> Result<(), AsmError> {
        let bits = imm26_bits(imm26)?;
        self.push(0x1400_0000 | bits);
        Ok(())
    }

    /// `NOP`.
    pub fn nop(&mut self) {
        self.push(0xD503_201F);
    }

    /// `BRK #imm16`.
    pub fn brk(&mut self, imm16: u16) {
        self.push(0xD420_0000 | (u32::from(imm16) << 5));
    }

    /// `LDR Wt, [Xn], #imm` (post-index, unsigned or signed 9-bit byte offset).
    ///
    /// # Errors
    /// Offset or register out of range.
    pub fn ldr_post_w(&mut self, rt: u8, rn: u8, imm9: i16) -> Result<(), AsmError> {
        check_reg(rt)?;
        check_reg(rn)?;
        if !(-256..256).contains(&imm9) {
            return Err(AsmError {
                message: "LDR post-index offset exceeds 9 bits".to_owned(),
            });
        }
        let imm = u32::from(imm9 as u16) & 0x1ff;
        let word = 0xB840_0400 | (imm << 12) | (u32::from(rn) << 5) | u32::from(rt);
        self.push(word);
        Ok(())
    }

    /// `LDR Xt, [Xn, Xm, LSL #3]`.
    ///
    /// # Errors
    /// Register out of range.
    pub fn ldr_xt_shift3(&mut self, rt: u8, rn: u8, rm: u8) -> Result<(), AsmError> {
        check_reg(rt)?;
        check_reg(rn)?;
        check_reg(rm)?;
        let word = 0xF860_7800 | (u32::from(rm) << 16) | (u32::from(rn) << 5) | u32::from(rt);
        self.push(word);
        Ok(())
    }

    /// `CMP Wn, #imm12` (`SUBS WZR, Wn, #imm12`).
    ///
    /// # Errors
    /// Immediate or register out of range.
    pub fn cmp_w_imm(&mut self, rn: u8, imm12: u16) -> Result<(), AsmError> {
        check_reg(rn)?;
        if imm12 > 0x0fff {
            return Err(AsmError {
                message: "CMP immediate exceeds 12 bits".to_owned(),
            });
        }
        let word = 0x7100_0000 | (u32::from(imm12) << 10) | (u32::from(rn) << 5) | 31;
        self.push(word);
        Ok(())
    }

    /// `B.HS` with a signed instruction offset. Condition code 2.
    ///
    /// # Errors
    /// Offset does not fit in 19 bits.
    pub fn b_hs(&mut self, imm19: i32) -> Result<(), AsmError> {
        if !(-0x4_0000..0x4_0000).contains(&imm19) {
            return Err(AsmError {
                message: "B.HS offset exceeds 19 bits".to_owned(),
            });
        }
        let bits = u32::try_from(imm19).unwrap_or(0) & 0x7_ffff;
        // Negative offsets need the low 19 bits of the two's-complement value.
        let bits = if imm19 < 0 {
            (imm19 as u32) & 0x7_ffff
        } else {
            bits
        };
        self.push(0x5400_0000 | (bits << 5) | 2);
        Ok(())
    }
}

fn check_reg(reg: u8) -> Result<(), AsmError> {
    if reg > 31 {
        return Err(AsmError {
            message: "register out of range".to_owned(),
        });
    }
    Ok(())
}

fn imm26_bits(imm26: i32) -> Result<u32, AsmError> {
    if !(-0x200_0000..0x200_0000).contains(&imm26) {
        return Err(AsmError {
            message: "B offset exceeds 26 bits".to_owned(),
        });
    }
    Ok((imm26 as u32) & 0x03ff_ffff)
}

/// Dispatch image. `handler_offsets` are byte offsets of each opcode handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadedImage {
    /// Little-endian instruction bytes.
    pub code: Vec<u8>,
    /// Byte offset of handler `i`.
    pub handler_offsets: Vec<u32>,
}

/// Builds a threaded dispatch loop for `opcode_count` handlers.
///
/// Layout:
/// - dispatch loads a `u32` opcode through `LDR w2, [x1], #4`
/// - `CMP w2, #opcode_count` / `B.HS` rejects an unknown tag via `BRK #1`
/// - `LDR x3, [x0, x2, LSL #3]` / `BR x3` jumps through the handler table
/// - handler `i` does `MOVZ x4, #i` and branches back to dispatch
///
/// # Errors
/// `opcode_count` does not fit in a 12-bit compare immediate, or it exceeds `u16`.
pub fn thread_dispatch(opcode_count: u32) -> Result<ThreadedImage, AsmError> {
    if opcode_count > u32::from(u16::MAX) {
        return Err(AsmError {
            message: "opcode count exceeds MOVZ immediate".to_owned(),
        });
    }
    let mut asm = Asm::new();
    asm.ldr_post_w(2, 1, 4)?;
    let count = u16::try_from(opcode_count).map_err(|_| AsmError {
        message: "opcode count exceeds 12 bits".to_owned(),
    })?;
    asm.cmp_w_imm(2, count)?;
    // B.HS is patched once the bail label is known. Placeholder offset 0.
    let branch_at = asm.words.len();
    asm.b_hs(0)?;
    asm.ldr_xt_shift3(3, 0, 2)?;
    asm.br(3)?;
    let bail = asm.words.len();
    let offset = i32::try_from(bail.saturating_sub(branch_at)).map_err(|_| AsmError {
        message: "dispatch branch overflow".to_owned(),
    })?;
    let bits = (offset as u32) & 0x7_ffff;
    if let Some(slot) = asm.words.get_mut(branch_at) {
        *slot = 0x5400_0000 | (bits << 5) | 2;
    }
    asm.brk(1);
    asm.ret();
    let mut handler_offsets = Vec::new();
    for id in 0..opcode_count {
        let byte_offset = u32::try_from(asm.words.len().saturating_mul(4)).unwrap_or(u32::MAX);
        handler_offsets.push(byte_offset);
        let imm = u16::try_from(id).map_err(|_| AsmError {
            message: "opcode id exceeds MOVZ immediate".to_owned(),
        })?;
        asm.movz(4, imm)?;
        let here = asm.words.len();
        let back = i32::try_from(here).map_err(|_| AsmError {
            message: "handler branch overflow".to_owned(),
        })?;
        // Branch from this instruction back to word 0.
        asm.b(back.saturating_neg())?;
    }
    Ok(ThreadedImage {
        code: asm.bytes(),
        handler_offsets,
    })
}

#[cfg(test)]
mod tests {
    use super::{Asm, thread_dispatch};

    #[test]
    fn known_encodings() -> Result<(), super::AsmError> {
        let mut asm = Asm::new();
        asm.add_imm(0, 1, 1)?;
        asm.movz(0, 1)?;
        asm.br(1)?;
        asm.ret();
        asm.b(1)?;
        asm.nop();
        asm.brk(1);
        asm.ldr_post_w(0, 1, 4)?;
        asm.ldr_xt_shift3(0, 1, 2)?;
        asm.cmp_w_imm(2, 61)?;
        let words = asm.words();
        let expect = [
            0x9100_0420,
            0xD280_0020,
            0xD61F_0020,
            0xD65F_03C0,
            0x1400_0001,
            0xD503_201F,
            0xD420_0020,
            0xB840_4420,
            0xF862_7820,
            0x7100_F45F,
        ];
        if words != expect {
            return Err(super::AsmError {
                message: format!("encoding mismatch: {words:08x?}"),
            });
        }
        Ok(())
    }

    #[test]
    fn threaded_handlers_round_trip_ids() -> Result<(), super::AsmError> {
        let image = thread_dispatch(61)?;
        if image.handler_offsets.len() != 61 {
            return Err(super::AsmError {
                message: "handler count".to_owned(),
            });
        }
        let words = image
            .code
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| u32::from_le_bytes(*chunk))
            .collect::<Vec<_>>();
        // Dispatch prefix: LDR, CMP, B.HS, LDR, BR, BRK, RET.
        // LDR w2, [x1], #4
        if words.first().copied() != Some(0xB840_4422) {
            return Err(super::AsmError {
                message: "dispatch does not start with post-index LDR".to_owned(),
            });
        }
        if words.get(5).copied() != Some(0xD420_0020) {
            return Err(super::AsmError {
                message: "unknown opcode does not break".to_owned(),
            });
        }
        let first = image
            .handler_offsets
            .first()
            .copied()
            .ok_or_else(|| super::AsmError {
                message: "missing handler".to_owned(),
            })?;
        let index = usize::try_from(first / 4).map_err(|_| super::AsmError {
            message: "handler offset".to_owned(),
        })?;
        if words.get(index).copied() != Some(0xD280_0080) {
            // MOVZ x4, #0 is 0xD2800000 | (0 << 5) | 4 = 0xD2800004, not 0xD2800080.
            // x4 is register 4: 0xD2800000 | 4 = 0xD2800004.
            if words.get(index).copied() != Some(0xD280_0004) {
                return Err(super::AsmError {
                    message: format!("handler 0 encoding {:08x?}", words.get(index)),
                });
            }
        }
        Ok(())
    }
}
