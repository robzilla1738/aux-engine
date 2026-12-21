//! Forced four-tier policy for a live page realm.
//!
//! Spec: SPEC.md §14 (four-tier pipeline, bidirectional OSR/deopt) and §24
//! (forced-tier conformance matrix). This module is the single place where the
//! runtime, devtools session, and headed embedding surface select a real
//! execution tier for a realm. It wires only mechanisms that actually execute
//! compiled `ae-jit`/`ae-codegen` leaves:
//!
//! * Tier 0 runs the bytecode interpreter with no loop compiler.
//! * Tier 1 installs [`NumericLoopCompiler`] for loop OSR and plans
//!   realm-integrated guarded regions (the entry function plus baseline return
//!   templates in helper functions).
//! * Tier 2 installs [`NumericLoopCompiler`] for loop OSR and plans every
//!   guarded region from [`crate::tier2_regions`].
//! * Tier 3 installs [`PeakLoopCompiler`] for peak-optimized loop OSR and plans
//!   every peak region from [`crate::tier3::tier3_regions`].
//!
//! Compilation and W^X publication happen before script execution starts, so
//! they never contribute to measured native or interpreted script time. The
//! regions are installed for one script evaluation epoch; the loop compiler
//! persists in the realm and covers later timers, animation callbacks, module
//! evaluations, and event listeners for loops that reach the OSR threshold.
//!
//! # Honest reach
//!
//! Full-function machine-code lowering does not exist in `ae-jit`; page
//! scripts reach native code through the guarded region subset and pure
//! numeric loop OSR. Calls, property access, control flow outside the guarded
//! shapes, non-numeric operators, `with`/global accessors, and other refused
//! shapes stay interpreted and are reported by the ordinary `OsrReport`/region
//! bailout paths. Module evaluation has loop OSR but no per-module guarded
//! region planning because the region installer takes classic script source.

use std::fmt;

use ae_js_vm::{EvalOutcome, Realm, VmError};

use crate::loop_osr::{NumericLoopCompiler, PeakLoopCompiler};
use crate::tier3::{eval_tier3_programs_report, tier3_regions};
use crate::{Tier1Options, eval_tier1_programs_report, tier1, tier1_returns, tier2_regions};

/// One forced execution tier for a page realm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum ScriptTier {
    /// Tier 0: bytecode interpreter reference.
    #[default]
    Tier0Interpreter,
    /// Tier 1: baseline loop OSR plus baseline return templates.
    Tier1BaselineJit,
    /// Tier 2: guarded regions plus numeric loop OSR.
    Tier2FastOptimizingJit,
    /// Tier 3: peak-optimized regions and loop bodies.
    Tier3PeakOptimizingCompiler,
}

impl ScriptTier {
    /// Every tier in ascending order.
    pub const ALL: [Self; 4] = [
        Self::Tier0Interpreter,
        Self::Tier1BaselineJit,
        Self::Tier2FastOptimizingJit,
        Self::Tier3PeakOptimizingCompiler,
    ];

    /// Stable hyphenated label used in phase-trace and report receipts.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tier0Interpreter => "tier0-interpreter",
            Self::Tier1BaselineJit => "tier1-baseline-jit",
            Self::Tier2FastOptimizingJit => "tier2-fast-optimizing-jit",
            Self::Tier3PeakOptimizingCompiler => "tier3-peak-optimizing-compiler",
        }
    }

    /// Parses a numeric (`0`–`3`) or stable-label tier selection.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "0" | "tier0" | "tier0-interpreter" | "interpreter" => Some(Self::Tier0Interpreter),
            "1" | "tier1" | "tier1-baseline-jit" | "baseline" => Some(Self::Tier1BaselineJit),
            "2" | "tier2" | "tier2-fast-optimizing-jit" | "optimizing" => {
                Some(Self::Tier2FastOptimizingJit)
            }
            "3" | "tier3" | "tier3-peak-optimizing-compiler" | "peak" => {
                Some(Self::Tier3PeakOptimizingCompiler)
            }
            _ => None,
        }
    }
}

impl fmt::Display for ScriptTier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// Whether the running host can publish and execute native `ae-codegen`
/// machine-code leaves with strict W^X (macOS arm64, Linux arm64/x86-64).
///
/// On other hosts page script tiers stay on the Tier 0 interpreter instead of
/// installing leaves that cannot execute natively.
#[must_use]
pub const fn host_can_publish_native() -> bool {
    ae_codegen::TargetArch::host_can_publish_wx()
}

/// Installs the tier's persistent loop compiler in `realm`.
///
/// Switching tiers replaces the compiler and clears cached loop decisions so
/// future backedges are classified under the selected tier. Guarded regions
/// are planned per evaluation by [`eval_script`]. On a host that cannot
/// publish W^X native pages every tier stays on Tier 0 without configuring a
/// compiler, so no emulated leaf is reported as native.
pub fn configure_script_tier(realm: &mut Realm, tier: ScriptTier) {
    if !host_can_publish_native() {
        realm.clear_loop_compiler();
        return;
    }
    match tier {
        ScriptTier::Tier0Interpreter => realm.clear_loop_compiler(),
        ScriptTier::Tier1BaselineJit | ScriptTier::Tier2FastOptimizingJit => {
            realm.set_loop_compiler(Box::new(NumericLoopCompiler));
        }
        ScriptTier::Tier3PeakOptimizingCompiler => {
            realm.set_loop_compiler(Box::new(PeakLoopCompiler));
        }
    }
}

/// Evaluates one classic page script under `tier` in an already-prepared
/// realm. The caller configures the persistent loop compiler with
/// [`configure_script_tier`] when the tier is selected.
///
/// The result is exactly [`Realm::eval`]'s completion. A source outside a
/// tier's compiled subset, a planning refusal, or a syntax error falls back to
/// the same ordinary evaluation the interpreter performs; a public `eval_tier1*`
/// call is made only when real compiled regions exist to install.
///
/// # Errors
/// Returns [`VmError`] for a parse, compile, link, host, or interpreter failure
/// exactly as [`Realm::eval`] does.
pub fn eval_script(
    realm: &mut Realm,
    source: &str,
    tier: ScriptTier,
) -> Result<EvalOutcome, VmError> {
    if tier == ScriptTier::Tier0Interpreter || !host_can_publish_native() {
        return realm.eval(source);
    }
    match tier {
        ScriptTier::Tier0Interpreter => realm.eval(source),
        ScriptTier::Tier1BaselineJit => {
            let mut programs = Vec::new();
            if let Ok(Ok(program)) = tier1(source) {
                programs.push(program);
            }
            if let Ok((returns, _refused)) = tier1_returns(source) {
                programs.extend(returns);
            }
            if programs.is_empty() {
                realm.eval(source)
            } else {
                eval_tier1_programs_report(programs, realm, source, Tier1Options::default()).outcome
            }
        }
        ScriptTier::Tier2FastOptimizingJit => match tier2_regions(source) {
            Ok((programs, _refused)) if !programs.is_empty() => {
                eval_tier1_programs_report(programs, realm, source, Tier1Options::default()).outcome
            }
            _ => realm.eval(source),
        },
        ScriptTier::Tier3PeakOptimizingCompiler => match tier3_regions(source) {
            Ok((programs, _refused)) if !programs.is_empty() => {
                eval_tier3_programs_report(programs, realm, source, Tier1Options::default()).outcome
            }
            _ => realm.eval(source),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::ScriptTier;

    #[test]
    fn tier_labels_and_parse_round_trip() {
        for (index, tier) in ScriptTier::ALL.into_iter().enumerate() {
            assert_eq!(ScriptTier::parse(tier.label()), Some(tier));
            assert_eq!(ScriptTier::parse(&index.to_string()), Some(tier));
            assert_eq!(tier.to_string(), tier.label());
        }
        assert_eq!(ScriptTier::parse("unknown"), None);
        assert_eq!(ScriptTier::default(), ScriptTier::Tier0Interpreter);
    }
}
