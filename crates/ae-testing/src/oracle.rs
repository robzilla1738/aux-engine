//! Differential oracle outcome types, comparisons, and deterministic RGBA8 pixel diffing.
//!
//! Spec: Aux Engine SPEC §13 (GPU versus deterministic CPU raster tolerance) and §24
//! (Automated Differential Oracles).

use std::fmt;

/// Tightly packed RGBA8 image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgba8Image {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Row-major RGBA bytes, exactly `width * height * 4` long.
    pub pixels: Vec<u8>,
}

impl Rgba8Image {
    /// Constructs and validates an RGBA8 image.
    ///
    /// # Errors
    /// Returns [`OracleError`] when dimensions overflow or byte length is incorrect.
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, OracleError> {
        let expected = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| OracleError::InvalidImage("image dimensions overflow".to_owned()))?;
        if pixels.len() != expected {
            return Err(OracleError::InvalidImage(format!(
                "RGBA8 byte length {} does not match expected {expected}",
                pixels.len()
            )));
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }
}

/// One channel mismatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelMismatch {
    /// Zero-based x coordinate.
    pub x: u32,
    /// Zero-based y coordinate.
    pub y: u32,
    /// Channel index (`0=R`, `1=G`, `2=B`, `3=A`).
    pub channel: u8,
    /// Reference value.
    pub reference: u8,
    /// Actual value.
    pub actual: u8,
    /// Absolute channel delta.
    pub delta: u8,
}

/// Pixel diff report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixelDiffReport {
    /// Compared width.
    pub width: u32,
    /// Compared height.
    pub height: u32,
    /// Total differing channel bytes.
    pub mismatch_count: u64,
    /// Maximum per-channel absolute delta.
    pub max_channel_delta: u8,
    /// First mismatches in deterministic scan order, capped for report size.
    pub first_mismatches: Vec<PixelMismatch>,
}

impl PixelDiffReport {
    /// Aux Engine GPU/CPU tolerance: no missing geometry and at most one least-significant bit
    /// per channel.
    ///
    /// Spec: Aux Engine SPEC §13 (Exact Deterministic CPU Rasterizer).
    #[must_use]
    pub const fn within_one_lsb(&self) -> bool {
        self.max_channel_delta <= 1
    }
}

/// Oracle input error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OracleError {
    /// Invalid image shape.
    InvalidImage(String),
    /// Dimension mismatch.
    DimensionMismatch {
        /// Reference dimensions.
        reference: (u32, u32),
        /// Actual dimensions.
        actual: (u32, u32),
    },
    /// Differential outcome set is incomplete or inconsistent.
    DifferentialInput(String),
}

impl fmt::Display for OracleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidImage(msg) => write!(f, "invalid oracle image: {msg}"),
            Self::DimensionMismatch { reference, actual } => write!(
                f,
                "oracle image dimension mismatch: reference {}x{}, actual {}x{}",
                reference.0, reference.1, actual.0, actual.1
            ),
            Self::DifferentialInput(msg) => write!(f, "differential oracle input error: {msg}"),
        }
    }
}

impl std::error::Error for OracleError {}

/// Compares two same-size RGBA8 images byte-by-byte.
///
/// Spec: Aux Engine SPEC §13 (strictly `<= 1 LSB` GPU/CPU raster tolerance).
///
/// # Errors
/// Returns [`OracleError::DimensionMismatch`] when dimensions differ.
pub fn diff_rgba8(
    reference: &Rgba8Image,
    actual: &Rgba8Image,
    mismatch_cap: usize,
) -> Result<PixelDiffReport, OracleError> {
    if (reference.width, reference.height) != (actual.width, actual.height) {
        return Err(OracleError::DimensionMismatch {
            reference: (reference.width, reference.height),
            actual: (actual.width, actual.height),
        });
    }
    let mut mismatch_count = 0u64;
    let mut max_delta = 0u8;
    let mut first = Vec::new();
    for index in 0..reference.pixels.len() {
        let left = reference.pixels[index];
        let right = actual.pixels[index];
        if left == right {
            continue;
        }
        mismatch_count += 1;
        let delta = left.abs_diff(right);
        max_delta = max_delta.max(delta);
        if first.len() < mismatch_cap {
            let pixel = index / 4;
            let width = usize::try_from(reference.width).unwrap_or(0);
            first.push(PixelMismatch {
                x: u32::try_from(pixel.checked_rem(width).unwrap_or(0)).unwrap_or(0),
                y: u32::try_from(pixel.checked_div(width).unwrap_or(0)).unwrap_or(0),
                channel: u8::try_from(index % 4).unwrap_or(0),
                reference: left,
                actual: right,
                delta,
            });
        }
    }
    Ok(PixelDiffReport {
        width: reference.width,
        height: reference.height,
        mismatch_count,
        max_channel_delta: max_delta,
        first_mismatches: first,
    })
}

/// Reference or subject engine identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OracleEngine {
    /// Aux Engine under test.
    AuxEngine,
    /// Chromium/Blink/V8 reference.
    Chromium,
    /// Gecko/SpiderMonkey reference.
    Gecko,
    /// WebKit/JavaScriptCore reference.
    WebKit,
    /// V8 standalone reference.
    V8,
    /// `JavaScriptCore` standalone reference.
    JavaScriptCore,
    /// `SpiderMonkey` standalone reference.
    SpiderMonkey,
    /// Wasmtime/Cranelift reference.
    Wasmtime,
    /// `libwebrtc` reference.
    LibWebRtc,
}

/// Differential oracle domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OracleKind {
    /// Rendered pixels.
    RenderedPixels,
    /// Layout fragment geometry canonical form.
    LayoutGeometry,
    /// Accessibility tree canonical form.
    AccessibilityTree,
    /// Network/CORS decision canonical form.
    NetworkDecision,
    /// JavaScript completion canonical form.
    JsCompletion,
    /// WebRTC behavior canonical form.
    WebRtcBehavior,
}

/// Canonical outcome payload. Non-pixel payloads are adapter-normalized byte-exact canonical forms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OraclePayload {
    /// RGBA8 pixels.
    Pixels(Box<Rgba8Image>),
    /// Canonical structured text/bytes for non-pixel outcomes.
    CanonicalBytes(Vec<u8>),
}

/// One engine outcome for one case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceEngineOutcome {
    /// Engine identity.
    pub engine: OracleEngine,
    /// Stable corpus case id supplied by the caller.
    pub case_id: String,
    /// Oracle kind.
    pub kind: OracleKind,
    /// Canonical payload.
    pub payload: OraclePayload,
    /// Optional exact specification citation proving the behavior, when a discrepancy is disputed.
    pub spec_citation: Option<String>,
}

/// One cross-engine discrepancy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OracleDiscrepancy {
    /// Case id.
    pub case_id: String,
    /// Oracle kind.
    pub kind: OracleKind,
    /// Reference engine compared against Aux.
    pub reference_engine: OracleEngine,
    /// Human-readable difference description.
    pub detail: String,
    /// Exact spec citation supplied with Aux evidence. Presence does not self-accept the
    /// discrepancy; it marks it for independent verifier audit.
    pub aux_spec_citation: Option<String>,
}

/// Differential comparison report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DifferentialReport {
    /// Number of reference comparisons.
    pub comparisons: usize,
    /// Comparisons in agreement.
    pub agreements: usize,
    /// Discrepancies treated as bugs unless independently proven spec-correct.
    pub discrepancies: Vec<OracleDiscrepancy>,
}

/// Compares one Aux outcome against every reference outcome for the same case/kind.
///
/// # Errors
/// Returns [`OracleError`] if the outcome set is incomplete, contains mixed cases/kinds, lacks
/// exactly one Aux outcome, or pixel dimensions mismatch.
pub fn compare_differential_outcomes(
    outcomes: &[ReferenceEngineOutcome],
) -> Result<DifferentialReport, OracleError> {
    if outcomes.len() < 2 {
        return Err(OracleError::DifferentialInput(
            "at least Aux and one reference outcome are required".to_owned(),
        ));
    }
    let case_id = &outcomes[0].case_id;
    let kind = outcomes[0].kind;
    if outcomes
        .iter()
        .any(|o| o.case_id != *case_id || o.kind != kind)
    {
        return Err(OracleError::DifferentialInput(
            "all outcomes must share one case_id and oracle kind".to_owned(),
        ));
    }
    let aux: Vec<_> = outcomes
        .iter()
        .filter(|o| o.engine == OracleEngine::AuxEngine)
        .collect();
    if aux.len() != 1 {
        return Err(OracleError::DifferentialInput(
            "exactly one AuxEngine outcome is required".to_owned(),
        ));
    }
    let aux = aux[0];
    let mut agreements = 0usize;
    let mut discrepancies = Vec::new();
    for reference in outcomes
        .iter()
        .filter(|o| o.engine != OracleEngine::AuxEngine)
    {
        let detail = payload_difference(&aux.payload, &reference.payload)?;
        if let Some(detail) = detail {
            discrepancies.push(OracleDiscrepancy {
                case_id: case_id.clone(),
                kind,
                reference_engine: reference.engine,
                detail,
                aux_spec_citation: aux.spec_citation.clone(),
            });
        } else {
            agreements += 1;
        }
    }
    Ok(DifferentialReport {
        comparisons: outcomes.len() - 1,
        agreements,
        discrepancies,
    })
}

fn payload_difference(
    aux: &OraclePayload,
    reference: &OraclePayload,
) -> Result<Option<String>, OracleError> {
    match (aux, reference) {
        (OraclePayload::Pixels(left), OraclePayload::Pixels(right)) => {
            let diff = diff_rgba8(right, left, 8)?;
            Ok((!diff.within_one_lsb()).then(|| {
                format!(
                    "pixel mismatch count {}, max channel delta {} LSB",
                    diff.mismatch_count, diff.max_channel_delta
                )
            }))
        }
        (OraclePayload::CanonicalBytes(left), OraclePayload::CanonicalBytes(right)) => {
            Ok((left != right).then(|| {
                format!(
                    "canonical payload differs (aux {} bytes, reference {} bytes)",
                    left.len(),
                    right.len()
                )
            }))
        }
        _ => Err(OracleError::DifferentialInput(
            "payload representations differ between engines".to_owned(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_diff_enforces_one_lsb_tolerance() -> Result<(), OracleError> {
        let reference = Rgba8Image::new(1, 1, vec![10, 20, 30, 255])?;
        let within = Rgba8Image::new(1, 1, vec![11, 20, 30, 255])?;
        let outside = Rgba8Image::new(1, 1, vec![12, 20, 30, 255])?;
        assert!(diff_rgba8(&reference, &within, 4)?.within_one_lsb());
        let diff = diff_rgba8(&reference, &outside, 4)?;
        assert!(!diff.within_one_lsb());
        assert_eq!(diff.max_channel_delta, 2);
        assert_eq!(diff.first_mismatches[0].x, 0);
        Ok(())
    }

    #[test]
    fn differential_comparison_reports_reference_discrepancy() -> Result<(), OracleError> {
        let outcomes = vec![
            ReferenceEngineOutcome {
                engine: OracleEngine::AuxEngine,
                case_id: "case".to_owned(),
                kind: OracleKind::JsCompletion,
                payload: OraclePayload::CanonicalBytes(b"throw:TypeError".to_vec()),
                spec_citation: Some("ECMA-262 §6.2.4".to_owned()),
            },
            ReferenceEngineOutcome {
                engine: OracleEngine::V8,
                case_id: "case".to_owned(),
                kind: OracleKind::JsCompletion,
                payload: OraclePayload::CanonicalBytes(b"normal:undefined".to_vec()),
                spec_citation: None,
            },
        ];
        let report = compare_differential_outcomes(&outcomes)?;
        assert_eq!(report.comparisons, 1);
        assert_eq!(report.agreements, 0);
        assert_eq!(report.discrepancies.len(), 1);
        assert_eq!(
            report.discrepancies[0].aux_spec_citation.as_deref(),
            Some("ECMA-262 §6.2.4")
        );
        Ok(())
    }

    #[test]
    fn rejects_incomplete_or_inconsistent_inputs() {
        assert!(compare_differential_outcomes(&[]).is_err());
        assert!(Rgba8Image::new(2, 2, vec![0]).is_err());
    }
}
