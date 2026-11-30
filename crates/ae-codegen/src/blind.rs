//! Constant blinding for multi-lane immediates.
//!
//! A constant whose bit pattern occupies more than one 16-bit lane cannot be a
//! single `MOVZ`. Those are the attacker-controlled literals JIT spraying looks
//! for. The pass runs after extraction so equality saturation still sees the
//! real constant, and it replaces `Const(c)` with `Materialize(c xor key) xor
//! Materialize(key)`. The raw `c` is not reintroduced as an immediate.
//!
//! Spec: SPEC.md §4 (constant blinding on attacker-controlled immediates).

use crate::error::CodegenError;
use crate::program::{Scheduled, VInst, VOp};

/// Returns true when `immediate` needs more than one move-wide lane.
#[must_use]
pub(crate) fn needs_blinding(immediate: i64) -> bool {
    lane_count(immediate.cast_unsigned()) > 1
}

/// Reads eight bytes from `/dev/urandom` and forces the key to be non-zero.
///
/// # Errors
/// Returns [`CodegenError::RandomSource`] when the OS random device cannot be read.
pub fn random_blinding_key() -> Result<u64, CodegenError> {
    use std::io::Read;
    let mut bytes = [0_u8; 8];
    let mut source = std::fs::File::open("/dev/urandom").map_err(|_| CodegenError::RandomSource)?;
    source
        .read_exact(&mut bytes)
        .map_err(|_| CodegenError::RandomSource)?;
    Ok(u64::from_ne_bytes(bytes) | 1)
}

pub(crate) fn blind(mut program: Scheduled, key: u64) -> Result<Scheduled, CodegenError> {
    let needs_key = program
        .insts
        .iter()
        .any(|inst| matches!(inst.op, VOp::Const(value) if needs_blinding(value)));
    if !needs_key {
        return Ok(program);
    }
    if key == 0 {
        return Err(CodegenError::BlindingKeyRequired);
    }
    let key_bits = key.cast_signed();
    let mut key_reg = None;
    let original = std::mem::take(&mut program.insts);
    for inst in original {
        let VOp::Const(immediate) = inst.op else {
            program.insts.push(inst);
            continue;
        };
        if !needs_blinding(immediate) {
            program.insts.push(inst);
            continue;
        }
        let shared_key = if let Some(reg) = key_reg {
            reg
        } else {
            let reg = program.fresh()?;
            program.insts.push(VInst {
                dst: reg,
                op: VOp::Materialize(key_bits),
                left: None,
                right: None,
            });
            key_reg = Some(reg);
            reg
        };
        let blinded = immediate.cast_unsigned() ^ key;
        let blinded_reg = program.fresh()?;
        program.insts.push(VInst {
            dst: blinded_reg,
            op: VOp::Materialize(blinded.cast_signed()),
            left: None,
            right: None,
        });
        program.insts.push(VInst {
            dst: inst.dst,
            op: VOp::Binary(crate::ir::Opcode::Xor),
            left: Some(blinded_reg),
            right: Some(shared_key),
        });
    }
    Ok(program)
}

fn lane_count(value: u64) -> u32 {
    let mut count = 0_u32;
    for lane in 0..4_u32 {
        let shift = lane.saturating_mul(16);
        if (value >> shift) & 0xFFFF != 0 {
            count = count.saturating_add(1);
        }
    }
    count
}
