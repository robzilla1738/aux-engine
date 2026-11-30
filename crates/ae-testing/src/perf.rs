//! Noise-aware performance regression gate using median + MAD bands.
//!
//! Spec: Aux Engine SPEC §23 (Noise-Aware Regression Blocking) and §24 (perf gates).

use std::fmt;

/// Direction in which a benchmark improves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerfDirection {
    /// Lower values are better (time, memory, energy).
    LowerIsBetter,
    /// Higher values are better (throughput, score).
    HigherIsBetter,
}

/// Configuration for the noise band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseBandConfig {
    /// Multiplier applied to the normal-consistent scaled MAD (`1.4826 * MAD`).
    pub mad_multiplier: f64,
    /// Minimum relative half-width as a fraction of baseline median.
    pub relative_floor: f64,
    /// Minimum absolute half-width in benchmark units.
    pub absolute_floor: f64,
}

impl Default for NoiseBandConfig {
    fn default() -> Self {
        Self {
            mad_multiplier: 3.0,
            relative_floor: 0.005,
            absolute_floor: 0.0,
        }
    }
}

/// Measured baseline noise band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseBand {
    /// Baseline median.
    pub median: f64,
    /// Median absolute deviation.
    pub mad: f64,
    /// Normal-consistent scaled MAD (`1.4826 * MAD`).
    pub scaled_mad: f64,
    /// Final regression half-width after configured floors.
    pub half_width: f64,
}

/// Regression gate outcome.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerfGateReport {
    /// Baseline noise band.
    pub baseline: NoiseBand,
    /// Current-run median.
    pub current_median: f64,
    /// Signed regression magnitude in the regression direction.
    pub regression_delta: f64,
    /// Whether the regression exceeds the noise band.
    pub regression_blocked: bool,
}

/// Perf gate input error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PerfError {
    /// Empty sample set.
    EmptySamples,
    /// NaN or infinite sample/config value.
    NonFinite,
}

impl fmt::Display for PerfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptySamples => f.write_str("performance samples may not be empty"),
            Self::NonFinite => f.write_str("performance values must be finite"),
        }
    }
}

impl std::error::Error for PerfError {}

/// Computes the median of finite samples.
///
/// # Errors
/// Returns [`PerfError`] for empty or non-finite input.
pub fn median(samples: &[f64]) -> Result<f64, PerfError> {
    validate_samples(samples)?;
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        return sorted.get(mid).copied().ok_or(PerfError::EmptySamples);
    }
    let left = sorted
        .get(mid - 1)
        .copied()
        .ok_or(PerfError::EmptySamples)?;
    let right = sorted.get(mid).copied().ok_or(PerfError::EmptySamples)?;
    Ok(f64::midpoint(left, right))
}

/// Computes a median+MAD noise band.
///
/// # Errors
/// Returns [`PerfError`] for invalid samples or non-finite/negative configuration.
pub fn compute_noise_band(
    baseline_samples: &[f64],
    config: NoiseBandConfig,
) -> Result<NoiseBand, PerfError> {
    if !config.mad_multiplier.is_finite()
        || !config.relative_floor.is_finite()
        || !config.absolute_floor.is_finite()
        || config.mad_multiplier < 0.0
        || config.relative_floor < 0.0
        || config.absolute_floor < 0.0
    {
        return Err(PerfError::NonFinite);
    }
    let baseline_median = median(baseline_samples)?;
    let deviations: Vec<f64> = baseline_samples
        .iter()
        .map(|sample| (sample - baseline_median).abs())
        .collect();
    let mad = median(&deviations)?;
    let scaled_mad = mad * 1.4826;
    let half_width = (scaled_mad * config.mad_multiplier)
        .max(baseline_median.abs() * config.relative_floor)
        .max(config.absolute_floor);
    Ok(NoiseBand {
        median: baseline_median,
        mad,
        scaled_mad,
        half_width,
    })
}

/// Evaluates current samples against baseline median+MAD noise.
///
/// # Errors
/// Returns [`PerfError`] for empty/non-finite samples or invalid config.
pub fn evaluate_perf_gate(
    baseline_samples: &[f64],
    current_samples: &[f64],
    direction: PerfDirection,
    config: NoiseBandConfig,
) -> Result<PerfGateReport, PerfError> {
    let baseline = compute_noise_band(baseline_samples, config)?;
    let current_median = median(current_samples)?;
    let regression_delta = match direction {
        PerfDirection::LowerIsBetter => current_median - baseline.median,
        PerfDirection::HigherIsBetter => baseline.median - current_median,
    };
    Ok(PerfGateReport {
        baseline,
        current_median,
        regression_delta,
        regression_blocked: regression_delta > baseline.half_width,
    })
}

fn validate_samples(samples: &[f64]) -> Result<(), PerfError> {
    if samples.is_empty() {
        return Err(PerfError::EmptySamples);
    }
    if samples.iter().any(|sample| !sample.is_finite()) {
        return Err(PerfError::NonFinite);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_and_mad_are_robust() -> Result<(), PerfError> {
        assert_eq!(median(&[3.0, 1.0, 2.0])?, 2.0);
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0])?, 2.5);
        let band = compute_noise_band(
            &[10.0, 10.2, 9.8, 10.1, 9.9],
            NoiseBandConfig {
                mad_multiplier: 3.0,
                relative_floor: 0.0,
                absolute_floor: 0.0,
            },
        )?;
        assert_eq!(band.median, 10.0);
        assert!(band.mad > 0.0);
        assert!(band.half_width > band.scaled_mad);
        Ok(())
    }

    #[test]
    fn gate_blocks_only_regressions_beyond_noise() -> Result<(), PerfError> {
        let baseline = [100.0, 101.0, 99.0, 100.5, 99.5];
        let config = NoiseBandConfig {
            mad_multiplier: 3.0,
            relative_floor: 0.01,
            absolute_floor: 0.0,
        };
        let inside = evaluate_perf_gate(
            &baseline,
            &[100.4, 100.6, 100.5],
            PerfDirection::LowerIsBetter,
            config,
        )?;
        assert!(!inside.regression_blocked);
        let outside = evaluate_perf_gate(
            &baseline,
            &[103.0, 103.1, 103.2],
            PerfDirection::LowerIsBetter,
            config,
        )?;
        assert!(outside.regression_blocked);
        let throughput = evaluate_perf_gate(
            &baseline,
            &[97.0, 96.9, 96.8],
            PerfDirection::HigherIsBetter,
            config,
        )?;
        assert!(throughput.regression_blocked);
        Ok(())
    }

    #[test]
    fn rejects_empty_and_nonfinite_inputs() {
        assert_eq!(median(&[]), Err(PerfError::EmptySamples));
        assert_eq!(median(&[f64::NAN]), Err(PerfError::NonFinite));
    }
}
