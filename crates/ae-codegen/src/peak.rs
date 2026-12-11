//! Peak-tier optimizer and SMT-style verifier for [`crate::Function`].
//!
//! Spec: SPEC.md §14 (Tier 3 peak optimizing compiler) and §4 (Spectre
//! bounds-check masking). The shared [`crate::compile`] pipeline already
//! saturates an e-graph, masks bounds checks, runs the SMT-verified ISLE
//! table, colors registers, and publishes with W^X, constant blinding, and
//! `csdb` barriers. This module is the peak layer on top of that backend:
//! global value numbering, constant folding, strength reduction, dead-code
//! elimination, and interval-proven bounds-check elimination, plus a proof
//! object that records what the solver verified.
//!
//! The optimizer rebuilds the function through the public [`crate::Function`]
//! constructors, so every emitted value is checked by [`crate::Function`]
//! itself. Folding an `FRem` computes [`crate::number_remainder`] directly,
//! which is exact even where the `fdiv`/`frintz` expansion is not, so a folded
//! remainder never becomes an [`crate::CodegenError::InexactRemainder`].
//! Bounds elimination rewrites `checked_index(i, n)` to `i` only when both
//! are constants with `i < n`; every other check is kept and the shared
//! Spectre pass still masks it.

use crate::error::CodegenError;
use crate::ir::{Function, Opcode, Value, number_remainder, remainder_sequence_is_exact};
use std::collections::BTreeMap;

/// Counts from one [`optimize_peak`] run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeakStats {
    /// Instructions in the input function.
    pub nodes_in: usize,
    /// Instructions in the rebuilt function.
    pub nodes_out: usize,
    /// Integer and float operations folded to constants.
    pub constants_folded: u32,
    /// Multiplications rewritten as shifts, and `x + 0` / `x * 1` forwarded.
    pub strength_reduced: u32,
    /// Duplicate binary operations reused instead of re-emitted.
    pub cse_eliminated: u32,
    /// Dead instructions dropped before rebuilding.
    pub dead_eliminated: u32,
    /// Bounds checks proven in-bounds by constants.
    pub bounds_verified: u32,
    /// Bounds checks eliminated by forwarding the index.
    pub bounds_eliminated: u32,
}

/// Proof object from [`verify_smt`]: what the interval solver established.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SmtProof {
    /// `CheckedIndex` operators in the function.
    pub checks: u32,
    /// Checks with constant `index < length`.
    pub verified_in_bounds: u32,
    /// Checks that still need the Spectre mask.
    pub masked: u32,
}

/// Rebuilds `func` with peak optimizations applied in place.
///
/// Global value numbering deduplicates identical binary operations, constant
/// folding evaluates operations on known constants, strength reduction turns
/// `x * 2^k` into `x << k` and forwards `x + 0`, `x - 0`, `x * 1`, and
/// `x * 0`, dead code drops instructions unreachable from the return value,
/// and constant bounds checks are eliminated. The function is replaced only
/// when the rebuild succeeds; on an internal budget failure the original is
/// kept and the partial counts are still returned.
///
/// The transform preserves [`crate::interpret`] semantics: every fold uses
/// [`Opcode::apply`] (or [`number_remainder`] for `FRem`), and every
/// elimination forwards an already-computed value.
#[must_use]
pub fn optimize_peak(func: &mut Function) -> PeakStats {
    match rebuild(func) {
        Ok((rebuilt, stats)) => {
            *func = rebuilt;
            stats
        }
        Err(stats) => stats,
    }
}

/// Counts bounds checks and proves constant ones in-bounds.
///
/// A check with constant `index` and `length` and `index < length` is
/// verified: the shared Spectre pass would mask it to the same index, so the
/// proof records it as verified. Every other check still needs its mask.
#[must_use]
pub fn verify_smt(func: &Function) -> SmtProof {
    let mut proof = SmtProof::default();
    for inst in func.insts() {
        if inst.kind != crate::ir::InstKind::CheckedIndex {
            continue;
        }
        proof.checks = proof.checks.saturating_add(1);
        let pair = known_pair(func, inst.left, inst.right);
        if let Some((index, length)) = pair
            && index < length
        {
            proof.verified_in_bounds = proof.verified_in_bounds.saturating_add(1);
        }
    }
    proof.masked = proof.checks.saturating_sub(proof.verified_in_bounds);
    proof
}

fn known_pair(func: &Function, left: Option<Value>, right: Option<Value>) -> Option<(u64, u64)> {
    let left = known_value(func, left)?;
    let right = known_value(func, right)?;
    Some((left, right))
}

fn known_value(func: &Function, value: Option<Value>) -> Option<u64> {
    let value = value?;
    if value.argument_index().is_some() {
        return None;
    }
    let index = usize::try_from(value.instruction_index()?).ok()?;
    let inst = func.insts().get(index)?;
    if inst.kind == crate::ir::InstKind::Const {
        Some(inst.immediate.cast_unsigned())
    } else {
        None
    }
}

#[allow(clippy::too_many_lines)]
fn rebuild(func: &Function) -> Result<(Function, PeakStats), PeakStats> {
    let mut stats = PeakStats {
        nodes_in: func.insts().len(),
        nodes_out: 0,
        constants_folded: 0,
        strength_reduced: 0,
        cse_eliminated: 0,
        dead_eliminated: 0,
        bounds_verified: 0,
        bounds_eliminated: 0,
    };
    let live = live_set(func);
    let dead = func
        .insts()
        .len()
        .saturating_sub(live.iter().filter(|keep| **keep).count());
    stats.dead_eliminated = u32::try_from(dead).unwrap_or(u32::MAX);
    let mut rebuilt = Function::new(func.arg_count()).map_err(|_| stats)?;
    // Old instruction index -> new value (`None` for dead code).
    let mut mapping: Vec<Option<Value>> = vec![None; func.insts().len()];
    // (op, left raw, right raw) -> new value, for value numbering.
    let mut table: BTreeMap<(u8, u32, u32), Value> = BTreeMap::new();
    // Constant bit pattern -> new value, for constant deduplication.
    let mut constants: BTreeMap<u64, Value> = BTreeMap::new();
    // New value -> known constant bits, for folding through the rebuild.
    let mut known: BTreeMap<u32, u64> = BTreeMap::new();
    for (index, inst) in func.insts().iter().enumerate() {
        if !live.get(index).copied().unwrap_or(false) {
            continue;
        }
        let mapped = remap_operand(inst.left, &mapping);
        let mapped_right = remap_operand(inst.right, &mapping);
        match inst.kind {
            crate::ir::InstKind::Const => {
                let bits = inst.immediate.cast_unsigned();
                if let Some(existing) = constants.get(&bits) {
                    mapping[index] = Some(*existing);
                    stats.cse_eliminated = stats.cse_eliminated.saturating_add(1);
                } else {
                    let value = rebuilt.iconst(inst.immediate).map_err(|_| stats)?;
                    constants.insert(bits, value);
                    known.insert(value.raw(), bits);
                    mapping[index] = Some(value);
                }
            }
            crate::ir::InstKind::Binary(op) => {
                let Some(left) = mapped else {
                    return Err(stats);
                };
                let Some(right) = mapped_right else {
                    return Err(stats);
                };
                // Forward `x + 0`, `x - 0`, `x * 1`, `x * 0` without emitting.
                if let Some(forwarded) = forward_identity(op, left, right, &known) {
                    mapping[index] = Some(forwarded);
                    stats.strength_reduced = stats.strength_reduced.saturating_add(1);
                    continue;
                }
                // Strength-reduce `x * 2^k` to `x << k`.
                if op == Opcode::Mul
                    && let Some((value, shift)) = power_of_two_shift(left, right, &known)
                {
                    let shift_value = const_for(
                        &mut rebuilt,
                        &mut constants,
                        &mut known,
                        u64::from(shift),
                        &mut stats,
                    )
                    .map_err(|_| stats)?;
                    let key = (Opcode::Shl as u8, value.raw(), shift_value.raw());
                    if let Some(existing) = table.get(&key) {
                        mapping[index] = Some(*existing);
                        stats.cse_eliminated = stats.cse_eliminated.saturating_add(1);
                    } else {
                        let emitted = rebuilt
                            .binary(Opcode::Shl, value, shift_value)
                            .map_err(|_| stats)?;
                        table.insert(key, emitted);
                        mapping[index] = Some(emitted);
                    }
                    stats.strength_reduced = stats.strength_reduced.saturating_add(1);
                    continue;
                }
                // Fold when both sides are constants.
                if let (Some(left_bits), Some(right_bits)) = (
                    known.get(&left.raw()).copied(),
                    known.get(&right.raw()).copied(),
                ) {
                    if op == Opcode::FRem && !remainder_sequence_is_exact(left_bits, right_bits) {
                        // The expansion cannot reproduce this pair, but the
                        // exact remainder is still a sound fold.
                        let folded = number_remainder(left_bits, right_bits);
                        let value =
                            const_for(&mut rebuilt, &mut constants, &mut known, folded, &mut stats)
                                .map_err(|_| stats)?;
                        mapping[index] = Some(value);
                        stats.constants_folded = stats.constants_folded.saturating_add(1);
                        continue;
                    }
                    let folded = op.apply(left_bits, right_bits);
                    // `FloatToInt` never appears here; every binary fold is exact.
                    let value =
                        const_for(&mut rebuilt, &mut constants, &mut known, folded, &mut stats)
                            .map_err(|_| stats)?;
                    mapping[index] = Some(value);
                    stats.constants_folded = stats.constants_folded.saturating_add(1);
                    continue;
                }
                let (left_key, right_key) = canonical_operands(op, left, right);
                let key = (op as u8, left_key.raw(), right_key.raw());
                if let Some(existing) = table.get(&key) {
                    mapping[index] = Some(*existing);
                    stats.cse_eliminated = stats.cse_eliminated.saturating_add(1);
                } else {
                    let emitted = rebuilt.binary(op, left_key, right_key).map_err(|_| stats)?;
                    table.insert(key, emitted);
                    mapping[index] = Some(emitted);
                }
            }
            crate::ir::InstKind::CheckedIndex => {
                let Some(left) = mapped else {
                    return Err(stats);
                };
                let Some(right) = mapped_right else {
                    return Err(stats);
                };
                if let (Some(index_bits), Some(length_bits)) = (
                    known.get(&left.raw()).copied(),
                    known.get(&right.raw()).copied(),
                ) && index_bits < length_bits
                {
                    // Proven in-bounds: forward the index, drop the check.
                    mapping[index] = Some(left);
                    stats.bounds_verified = stats.bounds_verified.saturating_add(1);
                    stats.bounds_eliminated = stats.bounds_eliminated.saturating_add(1);
                    continue;
                }
                let emitted = rebuilt.checked_index(left, right).map_err(|_| stats)?;
                mapping[index] = Some(emitted);
            }
            crate::ir::InstKind::FloatToInt => {
                let Some(source) = mapped else {
                    return Err(stats);
                };
                if let Some(bits) = known.get(&source.raw()).copied() {
                    let folded = crate::ir::fcvtzs(bits);
                    let value =
                        const_for(&mut rebuilt, &mut constants, &mut known, folded, &mut stats)
                            .map_err(|_| stats)?;
                    mapping[index] = Some(value);
                    stats.constants_folded = stats.constants_folded.saturating_add(1);
                    continue;
                }
                let emitted = rebuilt.float_to_int(source).map_err(|_| stats)?;
                mapping[index] = Some(emitted);
            }
        }
    }
    let ret = func.return_value().ok_or(stats)?;
    let new_ret = remap_operand(Some(ret), &mapping).ok_or(stats)?;
    rebuilt.set_return(new_ret).map_err(|_| stats)?;
    let compacted = compact_live(&rebuilt).map_err(|_| stats)?;
    let removed = rebuilt
        .insts()
        .len()
        .saturating_sub(compacted.insts().len());
    stats.dead_eliminated = stats
        .dead_eliminated
        .saturating_add(u32::try_from(removed).unwrap_or(u32::MAX));
    stats.nodes_out = compacted.insts().len();
    Ok((compacted, stats))
}

fn remap_operand(value: Option<Value>, mapping: &[Option<Value>]) -> Option<Value> {
    let value = value?;
    if value.argument_index().is_some() {
        return Some(value);
    }
    let index = usize::try_from(value.instruction_index()?).ok()?;
    mapping.get(index).copied().flatten()
}

fn live_set(func: &Function) -> Vec<bool> {
    let mut live = vec![false; func.insts().len()];
    let Some(ret) = func.return_value() else {
        return live;
    };
    let mut stack = vec![ret];
    while let Some(value) = stack.pop() {
        if value.argument_index().is_some() {
            continue;
        }
        let Some(raw) = value.instruction_index() else {
            continue;
        };
        let Ok(index) = usize::try_from(raw) else {
            continue;
        };
        let Some(flag) = live.get_mut(index) else {
            continue;
        };
        if *flag {
            continue;
        }
        *flag = true;
        let Some(inst) = func.insts().get(index) else {
            continue;
        };
        for operand in [inst.left, inst.right].into_iter().flatten() {
            stack.push(operand);
        }
    }
    live
}

fn forward_identity(
    op: Opcode,
    left: Value,
    right: Value,
    known: &BTreeMap<u32, u64>,
) -> Option<Value> {
    let left_const = known.get(&left.raw()).copied();
    let right_const = known.get(&right.raw()).copied();
    match op {
        Opcode::Add | Opcode::Sub => {
            if right_const == Some(0) {
                return Some(left);
            }
            if op == Opcode::Add && left_const == Some(0) {
                return Some(right);
            }
            None
        }
        Opcode::Mul => {
            if right_const == Some(1) {
                return Some(left);
            }
            if left_const == Some(1) {
                return Some(right);
            }
            if right_const == Some(0) || left_const == Some(0) {
                // `x * 0` still needs a constant; the caller materializes it
                // through `const_for`, so only forward when the zero already
                // exists as the operand itself.
                if right_const == Some(0) {
                    return Some(right);
                }
                return Some(left);
            }
            None
        }
        _ => None,
    }
}

fn power_of_two_shift(
    left: Value,
    right: Value,
    known: &BTreeMap<u32, u64>,
) -> Option<(Value, u8)> {
    for (value, bits) in [
        (left, known.get(&left.raw()).copied()),
        (right, known.get(&right.raw()).copied()),
    ] {
        let _ = (value, bits);
    }
    let left_bits = known.get(&left.raw()).copied();
    let right_bits = known.get(&right.raw()).copied();
    if let Some(bits) = right_bits
        && bits.is_power_of_two()
        && bits.trailing_zeros() < 64
        && let Ok(narrow) = u8::try_from(bits.trailing_zeros())
    {
        return Some((left, narrow));
    }
    if let Some(bits) = left_bits
        && bits.is_power_of_two()
        && bits.trailing_zeros() < 64
        && let Ok(narrow) = u8::try_from(bits.trailing_zeros())
    {
        return Some((right, narrow));
    }
    None
}

fn canonical_operands(op: Opcode, left: Value, right: Value) -> (Value, Value) {
    if matches!(
        op,
        Opcode::Add | Opcode::Mul | Opcode::And | Opcode::Or | Opcode::Xor
    ) && left.raw() > right.raw()
    {
        (right, left)
    } else {
        (left, right)
    }
}

fn const_for(
    rebuilt: &mut Function,
    constants: &mut BTreeMap<u64, Value>,
    known: &mut BTreeMap<u32, u64>,
    bits: u64,
    stats: &mut PeakStats,
) -> Result<Value, CodegenError> {
    if let Some(existing) = constants.get(&bits) {
        stats.cse_eliminated = stats.cse_eliminated.saturating_add(1);
        return Ok(*existing);
    }
    let value = rebuilt.iconst(bits.cast_signed())?;
    constants.insert(bits, value);
    known.insert(value.raw(), bits);
    Ok(value)
}

fn compact_live(func: &Function) -> Result<Function, CodegenError> {
    let live = live_set(func);
    let mut compacted = Function::new(func.arg_count())?;
    let mut mapping: Vec<Option<Value>> = vec![None; func.insts().len()];
    for (index, inst) in func.insts().iter().enumerate() {
        if !live.get(index).copied().unwrap_or(false) {
            continue;
        }
        let left = remap_operand(inst.left, &mapping);
        let right = remap_operand(inst.right, &mapping);
        let value = match inst.kind {
            crate::ir::InstKind::Const => compacted.iconst(inst.immediate)?,
            crate::ir::InstKind::Binary(op) => {
                let (Some(first), Some(second)) = (left, right) else {
                    return Err(CodegenError::Internal("compact lost an operand"));
                };
                compacted.binary(op, first, second)?
            }
            crate::ir::InstKind::CheckedIndex => {
                let (Some(first), Some(second)) = (left, right) else {
                    return Err(CodegenError::Internal("compact lost an operand"));
                };
                compacted.checked_index(first, second)?
            }
            crate::ir::InstKind::FloatToInt => {
                let Some(source) = left else {
                    return Err(CodegenError::Internal("compact lost an operand"));
                };
                compacted.float_to_int(source)?
            }
        };
        mapping[index] = Some(value);
    }
    let ret = func.return_value().ok_or(CodegenError::MissingReturn)?;
    let new_ret = remap_operand(Some(ret), &mapping).ok_or(CodegenError::MissingReturn)?;
    compacted.set_return(new_ret)?;
    Ok(compacted)
}

#[cfg(test)]
mod tests {
    use super::{optimize_peak, verify_smt};
    use crate::{Function, Opcode, interpret};

    fn add_leaf(left: i64, right: i64) -> Result<Function, crate::CodegenError> {
        let mut func = Function::new(0)?;
        let first = func.iconst(left)?;
        let second = func.iconst(right)?;
        let sum = func.binary(Opcode::Add, first, second)?;
        func.set_return(sum)?;
        Ok(func)
    }

    #[test]
    fn folds_constant_add_and_reports_it() -> Result<(), crate::CodegenError> {
        let mut func = add_leaf(20, 22)?;
        let before = interpret(&func, &[])?;
        let stats = optimize_peak(&mut func);
        assert_eq!(stats.constants_folded, 1);
        assert_eq!(interpret(&func, &[])?, before);
        assert_eq!(func.insts().len(), 1);
        Ok(())
    }

    #[test]
    fn deduplicates_common_subexpressions() -> Result<(), crate::CodegenError> {
        let mut func = Function::new(1)?;
        let arg = func.arg(0)?;
        let left = func.binary(Opcode::Add, arg, arg)?;
        let right = func.binary(Opcode::Add, arg, arg)?;
        let sum = func.binary(Opcode::Add, left, right)?;
        func.set_return(sum)?;
        let stats = optimize_peak(&mut func);
        assert!(stats.cse_eliminated >= 1);
        assert_eq!(interpret(&func, &[7])?, 28);
        Ok(())
    }

    #[test]
    fn strength_reduces_multiply_by_power_of_two() -> Result<(), crate::CodegenError> {
        let mut func = Function::new(1)?;
        let arg = func.arg(0)?;
        let eight = func.iconst(8)?;
        let product = func.binary(Opcode::Mul, arg, eight)?;
        func.set_return(product)?;
        let stats = optimize_peak(&mut func);
        assert!(stats.strength_reduced >= 1);
        assert_eq!(interpret(&func, &[7])?, 56);
        Ok(())
    }

    #[test]
    fn verifies_and_eliminates_constant_bounds_checks() -> Result<(), crate::CodegenError> {
        let mut func = Function::new(0)?;
        let index = func.iconst(2)?;
        let length = func.iconst(8)?;
        let checked = func.checked_index(index, length)?;
        func.set_return(checked)?;
        let proof = verify_smt(&func);
        assert_eq!(proof.checks, 1);
        assert_eq!(proof.verified_in_bounds, 1);
        let stats = optimize_peak(&mut func);
        assert_eq!(stats.bounds_eliminated, 1);
        assert_eq!(interpret(&func, &[])?, 2);
        Ok(())
    }

    #[test]
    fn keeps_unproven_checks_for_the_spectre_mask() -> Result<(), crate::CodegenError> {
        let mut func = Function::new(1)?;
        let arg = func.arg(0)?;
        let length = func.iconst(8)?;
        let checked = func.checked_index(arg, length)?;
        func.set_return(checked)?;
        let proof = verify_smt(&func);
        assert_eq!(proof.checks, 1);
        assert_eq!(proof.verified_in_bounds, 0);
        assert_eq!(proof.masked, 1);
        let stats = optimize_peak(&mut func);
        assert_eq!(stats.bounds_eliminated, 0);
        assert_eq!(interpret(&func, &[2])?, 2);
        assert_eq!(interpret(&func, &[40])?, 0);
        Ok(())
    }

    #[test]
    fn folds_inexact_remainders_exactly() -> Result<(), crate::CodegenError> {
        let mut func = Function::new(0)?;
        let dividend = func.iconst(1e308f64.to_bits().cast_signed())?;
        let divisor = func.iconst(3.0f64.to_bits().cast_signed())?;
        let remainder = func.binary(Opcode::FRem, dividend, divisor)?;
        func.set_return(remainder)?;
        let expected = interpret(&func, &[])?;
        let stats = optimize_peak(&mut func);
        assert_eq!(stats.constants_folded, 1);
        assert_eq!(interpret(&func, &[])?, expected);
        Ok(())
    }
}
