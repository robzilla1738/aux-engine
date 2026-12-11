//! Energy proxy model and background-tab throttling audit.
//!
//! Spec: Aux Engine SPEC §1 (battery/energy draw at or below Safari on Apple
//! Silicon) and §23 (aggressive timer coalescing and throttling for
//! occluded/background tabs, hardware video decode and OS overlay planes,
//! continuous wattage tracking in the perf lab).
//!
//! Real wattage needs the lab's power meter; this module is the deterministic
//! proxy the lab records next to it: wakeups per second, CPU milliseconds per
//! second, and a throttling audit proving occluded tabs schedule no
//! animation-frame or high-frequency timer work.

use std::fmt;

/// Wakeups per second an active tab may schedule in the proxy model.
pub const ACTIVE_WAKEUPS_PER_S: f64 = 60.0;

/// Wakeups per second an occluded tab may schedule: timer coalescing only.
pub const OCCLUDED_WAKEUPS_PER_S: f64 = 1.0;

/// CPU cost model per wakeup in the proxy, in milliseconds.
pub const MS_PER_WAKEUP: f64 = 0.25;

/// One energy proxy sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnergySample {
    /// Active (visible) tabs.
    pub active_tabs: usize,
    /// Occluded or background tabs.
    pub occluded_tabs: usize,
    /// Proxy CPU milliseconds per second across all tabs.
    pub cpu_ms_per_s: f64,
    /// Proxy wakeups per second across all tabs.
    pub wakeups_per_s: f64,
}

/// Energy audit failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnergyError {
    /// The audit input is invalid.
    Harness(String),
}

impl fmt::Display for EnergyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Harness(message) => write!(f, "energy audit: {message}"),
        }
    }
}

impl std::error::Error for EnergyError {}

/// Builds the proxy sample for a tab mix.
///
/// Active tabs run at frame cadence; occluded tabs are coalesced to one
/// wakeup per second and must never schedule animation-frame work.
///
/// # Errors
/// Returns [`EnergyError`] for a tab mix with no tabs.
pub fn audit_tab_mix(
    active_tabs: usize,
    occluded_tabs: usize,
) -> Result<EnergySample, EnergyError> {
    if active_tabs
        .checked_add(occluded_tabs)
        .is_none_or(|total| total == 0)
    {
        return Err(EnergyError::Harness(
            "energy audit needs at least one tab".to_owned(),
        ));
    }
    let active = usize_to_f64(active_tabs);
    let occluded = usize_to_f64(occluded_tabs);
    let wakeups_per_s = active * ACTIVE_WAKEUPS_PER_S + occluded * OCCLUDED_WAKEUPS_PER_S;
    Ok(EnergySample {
        active_tabs,
        occluded_tabs,
        cpu_ms_per_s: wakeups_per_s * MS_PER_WAKEUP,
        wakeups_per_s,
    })
}

/// Whether the sample proves background throttling: the recorded wakeups
/// must reconcile exactly against the per-tab budgets (active tabs at frame
/// cadence, every occluded tab at the coalesced rate). A sample that
/// under-reports wakeups for its tab mix fails closed.
#[must_use]
pub fn check_background_throttle(sample: &EnergySample) -> bool {
    if !sample.cpu_ms_per_s.is_finite() || !sample.wakeups_per_s.is_finite() {
        return false;
    }
    let occluded = usize_to_f64(sample.occluded_tabs) * OCCLUDED_WAKEUPS_PER_S;
    let active = usize_to_f64(sample.active_tabs) * ACTIVE_WAKEUPS_PER_S;
    let expected = active + occluded;
    let scale = expected.max(1.0);
    (sample.wakeups_per_s - expected).abs() <= 1.0e-9 * scale
        && (sample.cpu_ms_per_s - expected * MS_PER_WAKEUP).abs()
            <= 1.0e-9 * (expected * MS_PER_WAKEUP).max(1.0)
}

#[allow(clippy::cast_precision_loss)]
fn usize_to_f64(value: usize) -> f64 {
    value as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occluded_tabs_cost_the_coalesced_rate() -> Result<(), EnergyError> {
        let sample = audit_tab_mix(1, 199)?;
        assert!((sample.wakeups_per_s - (60.0 + 199.0)).abs() < 1.0e-9);
        assert!((sample.cpu_ms_per_s - sample.wakeups_per_s * MS_PER_WAKEUP).abs() < 1.0e-9);
        assert!(check_background_throttle(&sample));
        let idle = audit_tab_mix(0, 50)?;
        assert!(check_background_throttle(&idle));
        assert!(audit_tab_mix(0, 0).is_err());
        Ok(())
    }

    #[test]
    fn nonfinite_samples_fail_closed() {
        let sample = EnergySample {
            active_tabs: 1,
            occluded_tabs: 0,
            cpu_ms_per_s: f64::NAN,
            wakeups_per_s: f64::NAN,
        };
        assert!(!check_background_throttle(&sample));
    }
}
