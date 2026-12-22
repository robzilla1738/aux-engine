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

/// Canonical completion record for one JavaScript differential case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsCompletionOutcome {
    /// Normalized values passed to `print(...)`.
    pub prints: Vec<String>,
    /// Completion kind (`"normal"`, `"throw"`, or `"engine-error"`).
    pub outcome: String,
    /// ECMA-262 error constructor name when `outcome == "throw"`, else empty.
    pub error_class: String,
}

/// Audited explanation entry permitting one specific known JS discrepancy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplainedJsDifference {
    /// Stable unique identifier.
    pub id: String,
    /// Case id scope, or empty if scoped solely by `source_substring`.
    pub case_id: String,
    /// Non-empty concrete source snippet that must appear in the failing program.
    pub source_substring: String,
    /// Reference engine names covered by this explanation (e.g. `"chrome-v8"`, `"javascriptcore"`).
    pub engines: Vec<String>,
    /// Exact specification section documenting the divergence.
    pub spec_citation: String,
    /// Concise root-cause note.
    pub reason: String,
}

/// One generated JS case compared against one reference engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsDifferentialCase {
    /// Stable generated case identifier.
    pub case_id: String,
    /// JavaScript source executed by both engines.
    pub source: String,
    /// Reference engine label (e.g. `"chrome-v8"` or `"javascriptcore"`).
    pub reference_engine: String,
    /// Aux Engine outcome.
    pub aux: JsCompletionOutcome,
    /// Reference engine outcome.
    pub reference: JsCompletionOutcome,
}

/// Classified JS discrepancy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsBatchDifference {
    /// Failing case identifier.
    pub case_id: String,
    /// Reference engine that disagreed with Aux Engine.
    pub reference_engine: String,
    /// Aux Engine outcome.
    pub aux: JsCompletionOutcome,
    /// Reference outcome.
    pub reference: JsCompletionOutcome,
    /// Matching explanation id, or `None` when unexplained (must fail CI).
    pub explanation_id: Option<String>,
}

/// Summary of a broad JS differential batch run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsBatchSummary {
    /// Total case/reference comparisons inspected.
    pub total_cases: usize,
    /// Discrepancies matched by an audited [`ExplainedJsDifference`] entry.
    pub explained: Vec<JsBatchDifference>,
    /// Discrepancies with no valid explanation (gate requires empty).
    pub unexplained: Vec<JsBatchDifference>,
}

/// Validates audited explanation entries so no catch-all wildcard can mask bugs.
///
/// # Errors
/// Returns [`OracleError::DifferentialInput`] if an entry has a duplicate id,
/// empty or wildcard snippet, empty engine list, or missing citation/reason.
pub fn validate_explained_differences(
    explanations: &[ExplainedJsDifference],
) -> Result<(), OracleError> {
    let mut seen_ids = std::collections::BTreeSet::new();
    for entry in explanations {
        if entry.id.trim().is_empty() || !seen_ids.insert(entry.id.as_str()) {
            return Err(OracleError::DifferentialInput(format!(
                "invalid or duplicate explanation id '{}'",
                entry.id
            )));
        }
        let snippet = entry.source_substring.trim();
        if snippet.len() < 3 || matches!(snippet, "*" | "any" | "all") {
            return Err(OracleError::DifferentialInput(format!(
                "explanation '{}' requires a specific non-wildcard source_substring",
                entry.id
            )));
        }
        if entry.engines.is_empty() || entry.engines.iter().any(|e| e.trim().is_empty()) {
            return Err(OracleError::DifferentialInput(format!(
                "explanation '{}' requires non-empty engines",
                entry.id
            )));
        }
        if entry.spec_citation.trim().is_empty() || entry.reason.trim().is_empty() {
            return Err(OracleError::DifferentialInput(format!(
                "explanation '{}' requires spec_citation and reason",
                entry.id
            )));
        }
    }
    Ok(())
}

/// Classifies all mismatches in a JS differential batch against audited explanations.
///
/// # Errors
/// Returns [`OracleError::DifferentialInput`] if `explanations` fails validation.
pub fn classify_js_differences(
    cases: &[JsDifferentialCase],
    explanations: &[ExplainedJsDifference],
) -> Result<JsBatchSummary, OracleError> {
    validate_explained_differences(explanations)?;
    let mut explained = Vec::new();
    let mut unexplained = Vec::new();
    for case in cases {
        if case.aux == case.reference {
            continue;
        }
        let matched = explanations.iter().find(|entry| {
            entry.engines.contains(&case.reference_engine)
                && (entry.case_id.is_empty() || entry.case_id == case.case_id)
                && case.source.contains(&entry.source_substring)
        });
        let diff = JsBatchDifference {
            case_id: case.case_id.clone(),
            reference_engine: case.reference_engine.clone(),
            aux: case.aux.clone(),
            reference: case.reference.clone(),
            explanation_id: matched.map(|entry| entry.id.clone()),
        };
        if matched.is_some() {
            explained.push(diff);
        } else {
            unexplained.push(diff);
        }
    }
    Ok(JsBatchSummary {
        total_cases: cases.len(),
        explained,
        unexplained,
    })
}

/// Delta-minimizes (`ddmin`) a failing statement list to a 1-minimal subset
/// for which `still_fails` continues to return `true`.
pub fn minimize_js_statements<F>(statements: &[String], mut still_fails: F) -> Vec<String>
where
    F: FnMut(&[String]) -> bool,
{
    let mut current: Vec<String> = statements.to_vec();
    if current.len() <= 1 || !still_fails(&current) {
        return current;
    }
    let mut granularity = 2usize;
    while current.len() >= 2 {
        let chunk_size = current.len().div_ceil(granularity);
        let mut reduced = false;
        let mut start = 0usize;
        while start < current.len() {
            let end = (start + chunk_size).min(current.len());
            let mut candidate = Vec::with_capacity(current.len() - (end - start));
            candidate.extend_from_slice(&current[..start]);
            candidate.extend_from_slice(&current[end..]);
            if !candidate.is_empty() && still_fails(&candidate) {
                current = candidate;
                granularity = (granularity - 1).max(2);
                reduced = true;
                break;
            }
            start = end;
        }
        if !reduced {
            if granularity >= current.len() {
                break;
            }
            granularity = (granularity * 2).min(current.len());
        }
    }
    current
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

    #[test]
    fn rejects_wildcard_or_undocumented_js_explanations() {
        let wildcard = ExplainedJsDifference {
            id: "bad-1".to_owned(),
            case_id: String::new(),
            source_substring: "*".to_owned(),
            engines: vec!["chrome-v8".to_owned()],
            spec_citation: "ECMA-262 §1".to_owned(),
            reason: "too broad".to_owned(),
        };
        assert!(validate_explained_differences(&[wildcard]).is_err());

        let missing_spec = ExplainedJsDifference {
            id: "bad-2".to_owned(),
            case_id: String::new(),
            source_substring: "Math.imul(".to_owned(),
            engines: vec!["chrome-v8".to_owned()],
            spec_citation: String::new(),
            reason: "missing spec".to_owned(),
        };
        assert!(validate_explained_differences(&[missing_spec]).is_err());
    }

    #[test]
    fn seeded_builtin_mismatch_is_flagged_and_minimized() -> Result<(), OracleError> {
        let statements = vec![
            "print(1 + 2);".to_owned(),
            "print('abc'.toUpperCase());".to_owned(),
            "print(Math.floor(3.7));".to_owned(),
            "print([1, 2].join('-'));".to_owned(),
            "print(Object.keys({a: 1}).length);".to_owned(),
        ];
        let full_source = statements.join("\n");
        let case = JsDifferentialCase {
            case_id: "gen-0001".to_owned(),
            source: full_source,
            reference_engine: "chrome-v8".to_owned(),
            aux: JsCompletionOutcome {
                prints: vec![
                    "3".to_owned(),
                    "\"ABC\"".to_owned(),
                    "999".to_owned(),
                    "\"1-2\"".to_owned(),
                    "1".to_owned(),
                ],
                outcome: "normal".to_owned(),
                error_class: String::new(),
            },
            reference: JsCompletionOutcome {
                prints: vec![
                    "3".to_owned(),
                    "\"ABC\"".to_owned(),
                    "3".to_owned(),
                    "\"1-2\"".to_owned(),
                    "1".to_owned(),
                ],
                outcome: "normal".to_owned(),
                error_class: String::new(),
            },
        };
        let summary = classify_js_differences(&[case], &[])?;
        assert_eq!(summary.total_cases, 1);
        assert_eq!(summary.explained, Vec::new());
        assert_eq!(summary.unexplained.len(), 1);

        let minimized = minimize_js_statements(&statements, |subset| {
            subset.iter().any(|s| s.contains("Math.floor(3.7)"))
        });
        assert_eq!(minimized, vec!["print(Math.floor(3.7));".to_owned()]);
        Ok(())
    }
}
