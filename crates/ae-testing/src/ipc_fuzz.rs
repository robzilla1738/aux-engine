//! Deterministic IPC schema mutation/totality smoke suite.
//!
//! Complements continuous structure-aware fuzzing with a deterministic merge-gate corpus:
//! every bit flip, every truncation, and seeded PRNG byte strings must produce a total
//! `Result` from both decoders, never a panic or non-canonical accepted re-encode.
//!
//! Spec: Aux Engine SPEC §4 (Capability-Based IPC) and §24 (schema-generated IPC fuzzers).

use std::panic::{AssertUnwindSafe, catch_unwind};

use ae_base::{CapabilityToken, ProcessId, SiteKey, StoragePartitionId};
use ae_ipc_schema::{
    KernelToRenderer, PROTOCOL_VERSION, RendererToKernel, WireError, decode_kernel_message,
    decode_renderer_message, encode_kernel_message, encode_renderer_message,
};

/// Configuration for deterministic IPC totality execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpcFuzzConfig {
    /// PRNG seed.
    pub seed: u64,
    /// Number of deterministic pseudo-random buffers per direction.
    pub random_cases: usize,
    /// Maximum random buffer length.
    pub max_random_len: usize,
    /// Whether to run every single-bit flip.
    pub bit_flips: bool,
    /// Whether to run every truncation.
    pub truncations: bool,
}

impl Default for IpcFuzzConfig {
    fn default() -> Self {
        Self {
            seed: 0xAE01_5EED_10C5_0001,
            random_cases: 256,
            max_random_len: 96,
            bit_flips: true,
            truncations: true,
        }
    }
}

/// Decode classification for one arbitrary input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeTotality {
    /// Decoder accepted and re-encoding is byte-identical canonical form.
    AcceptedCanonical,
    /// Decoder accepted a non-canonical representation whose canonical re-encode decodes to the same message.
    AcceptedNonCanonical,
    /// Decoder rejected with a total structured error.
    Rejected,
    /// Decoder panicked (a totality failure).
    Panicked,
    /// Decoder accepted but re-encoding differed (a canonicality failure).
    NonCanonicalRoundTrip,
}

/// Aggregate deterministic IPC fuzz report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcFuzzReport {
    /// Valid seed frames tested.
    pub seed_frames: usize,
    /// Total mutated/arbitrary inputs tested.
    pub cases_tested: u64,
    /// Inputs rejected cleanly.
    pub rejected: u64,
    /// Inputs accepted with exact canonical round-trip.
    pub accepted_canonical: u64,
    /// Inputs accepted in non-canonical representation with exact semantic fixed-point.
    /// These are canonicality failures because the wire contract is byte-exact round-trip.
    pub accepted_noncanonical: u64,
    /// Panic count (must be zero).
    pub panics: u64,
    /// Accepted non-canonical count (must be zero).
    pub noncanonical: u64,
}

impl IpcFuzzReport {
    /// Whether the deterministic totality gate passes.
    #[must_use]
    pub const fn passes(&self) -> bool {
        self.panics == 0
            && self.noncanonical == 0
            && self.accepted_noncanonical == 0
            && self.cases_tested > 0
    }
}

/// Runs deterministic bit-flip, truncation, and seeded PRNG totality tests over both IPC decoder
/// directions.
#[must_use]
pub fn run_ipc_totality_suite(config: IpcFuzzConfig) -> IpcFuzzReport {
    let seeds = valid_seed_frames();
    let mut report = IpcFuzzReport {
        seed_frames: seeds.len(),
        cases_tested: 0,
        rejected: 0,
        accepted_canonical: 0,
        accepted_noncanonical: 0,
        panics: 0,
        noncanonical: 0,
    };
    for seed in &seeds {
        if config.bit_flips {
            for bit in 0..seed.len() * 8 {
                let mut mutated = seed.clone();
                let byte = bit / 8;
                let mask = 1u8 << (bit % 8);
                if let Some(target) = mutated.get_mut(byte) {
                    *target ^= mask;
                }
                record_decode(&mut report, &mutated);
            }
        }
        if config.truncations {
            for len in 0..seed.len() {
                record_decode(&mut report, &seed[..len]);
            }
        }
    }

    let mut rng = XorShift64Star::new(config.seed);
    for _ in 0..config.random_cases {
        let len = if config.max_random_len == 0 {
            0
        } else {
            usize::try_from(rng.next() % u64::try_from(config.max_random_len).unwrap_or(1))
                .unwrap_or(0)
        };
        let mut bytes = vec![0u8; len];
        for byte in &mut bytes {
            *byte = (rng.next() & 0xff) as u8;
        }
        record_decode(&mut report, &bytes);
    }
    report
}

/// Decodes one input in both directions and classifies totality/canonicality.
#[must_use]
pub fn decode_both_total(bytes: &[u8]) -> (DecodeTotality, DecodeTotality) {
    (decode_kernel_total(bytes), decode_renderer_total(bytes))
}

fn record_decode(report: &mut IpcFuzzReport, bytes: &[u8]) {
    let (kernel, renderer) = decode_both_total(bytes);
    for outcome in [kernel, renderer] {
        report.cases_tested += 1;
        match outcome {
            DecodeTotality::AcceptedCanonical => report.accepted_canonical += 1,
            DecodeTotality::AcceptedNonCanonical => report.accepted_noncanonical += 1,
            DecodeTotality::Rejected => report.rejected += 1,
            DecodeTotality::Panicked => report.panics += 1,
            DecodeTotality::NonCanonicalRoundTrip => report.noncanonical += 1,
        }
    }
}

fn decode_kernel_total(bytes: &[u8]) -> DecodeTotality {
    match catch_unwind(AssertUnwindSafe(|| decode_kernel_message(bytes))) {
        Err(_) => DecodeTotality::Panicked,
        Ok(Err(
            WireError::FrameTooLarge
            | WireError::StringTooLong
            | WireError::UnexpectedEof
            | WireError::UnsupportedVersion(_)
            | WireError::UnknownTag(_)
            | WireError::InvalidUtf8
            | WireError::InvalidDomainValue
            | WireError::TrailingBytes
            | WireError::BlobTooLong
            | WireError::EmptyVersionRange
            | WireError::UnknownVariant(_),
        )) => DecodeTotality::Rejected,
        Ok(Ok(msg)) => match encode_kernel_message(&msg) {
            Ok(encoded) if encoded == bytes => DecodeTotality::AcceptedCanonical,
            Ok(encoded) if decode_kernel_message(&encoded) == Ok(msg) => {
                DecodeTotality::AcceptedNonCanonical
            }
            Ok(_) | Err(_) => DecodeTotality::NonCanonicalRoundTrip,
        },
    }
}

fn decode_renderer_total(bytes: &[u8]) -> DecodeTotality {
    match catch_unwind(AssertUnwindSafe(|| decode_renderer_message(bytes))) {
        Err(_) => DecodeTotality::Panicked,
        Ok(Err(
            WireError::FrameTooLarge
            | WireError::StringTooLong
            | WireError::UnexpectedEof
            | WireError::UnsupportedVersion(_)
            | WireError::UnknownTag(_)
            | WireError::InvalidUtf8
            | WireError::InvalidDomainValue
            | WireError::TrailingBytes
            | WireError::BlobTooLong
            | WireError::EmptyVersionRange
            | WireError::UnknownVariant(_),
        )) => DecodeTotality::Rejected,
        Ok(Ok(msg)) => match encode_renderer_message(&msg) {
            Ok(encoded) if encoded == bytes => DecodeTotality::AcceptedCanonical,
            Ok(encoded) if decode_renderer_message(&encoded) == Ok(msg) => {
                DecodeTotality::AcceptedNonCanonical
            }
            Ok(_) | Err(_) => DecodeTotality::NonCanonicalRoundTrip,
        },
    }
}

fn valid_seed_frames() -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    if let Ok(site) = SiteKey::new("https", "example.test")
        && let Some(token) = CapabilityToken::new(0xAE55_0000_0000_0001)
    {
        let kernel = [
            KernelToRenderer::InitRenderer {
                process_id: ProcessId::new(7),
                protocol_version: PROTOCOL_VERSION,
            },
            KernelToRenderer::AssignSite {
                partition_id: StoragePartitionId::new(3),
                site: site.clone(),
                capability_token: token,
            },
            KernelToRenderer::Ping { nonce: 99 },
            KernelToRenderer::Shutdown {
                reason: ae_ipc_schema::ShutdownReason::Clean,
            },
        ];
        for msg in kernel {
            if let Ok(encoded) = encode_kernel_message(&msg) {
                frames.push(encoded);
            }
        }
        let renderer = [
            RendererToKernel::RendererReady {
                process_id: ProcessId::new(7),
                sandbox_enforced: true,
            },
            RendererToKernel::SiteAssigned { site },
            RendererToKernel::Pong { nonce: 99 },
            RendererToKernel::ShuttingDown {
                reason: ae_ipc_schema::ShutdownReason::Clean,
            },
        ];
        for msg in renderer {
            if let Ok(encoded) = encode_renderer_message(&msg) {
                frames.push(encoded);
            }
        }
    }
    frames
}

struct XorShift64Star(u64);

impl XorShift64Star {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

/// Deterministically mutates a valid schema frame using structure-aware field operations rather
/// than treating the input as an opaque byte string. The first bytes select the seed frame, field,
/// operation, and operand; trailing bytes may replace string bytes.
///
/// This is not yet generated from a future Vest schema. It is an explicit schema-model mutation
/// layer over the currently hand-maintained wire format and is used by both the smoke suite and
/// the libFuzzer target.
#[must_use]
pub fn mutate_valid_frame_structured(input: &[u8]) -> Vec<u8> {
    let seeds = valid_seed_frames();
    if seeds.is_empty() {
        return input.to_vec();
    }
    let selector = input.first().copied().unwrap_or(0);
    let mut frame = seeds
        .get(usize::from(selector) % seeds.len())
        .cloned()
        .unwrap_or_default();
    let field = input.get(1).copied().unwrap_or(0) % 5;
    let operation = input.get(2).copied().unwrap_or(0) % 4;
    let operand = input.get(3).copied().unwrap_or(0);
    match field {
        // Header version/tag.
        0 => mutate_range(&mut frame, 0, 3, operation, operand),
        // Fixed-width scalar tail fields.
        1 => {
            let end = frame.len();
            mutate_range(&mut frame, 3, end, operation, operand);
        }
        // First string length field, when present.
        2 => mutate_length_prefixed_string(&mut frame, 3, operation, operand),
        // Second string length field, when present.
        3 => mutate_second_length_prefixed_string(&mut frame, operation, operand),
        // Controlled trailing-byte violation.
        _ => match operation {
            0 => {
                frame.push(operand);
            }
            1 if !frame.is_empty() => {
                frame.pop();
            }
            2 => frame.truncate(usize::from(operand) % (frame.len() + 1)),
            _ => frame.clear(),
        },
    }
    frame
}

fn mutate_range(frame: &mut [u8], start: usize, end: usize, operation: u8, operand: u8) {
    let end = end.min(frame.len());
    let Some(index) = (start..end).nth(usize::from(operand) % end.saturating_sub(start).max(1))
    else {
        return;
    };
    match operation {
        0 => frame[index] ^= 1 << (operand % 8),
        1 => frame[index] = operand,
        2 => frame[index] = frame[index].wrapping_add(1),
        _ => frame[index] = 0,
    }
}

fn mutate_length_prefixed_string(frame: &mut [u8], offset: usize, operation: u8, operand: u8) {
    if frame.len() < offset + 2 {
        return;
    }
    match operation {
        0 => frame[offset] ^= 1 << (operand % 8),
        1 => frame[offset + 1] ^= 1 << (operand % 8),
        2 => {
            let len = usize::from(u16::from_le_bytes([frame[offset], frame[offset + 1]]));
            let text_start = offset + 2;
            if text_start + len <= frame.len() && len > 0 {
                frame[text_start + usize::from(operand) % len] = operand;
            }
        }
        _ => frame[offset] = operand,
    }
}

fn mutate_second_length_prefixed_string(frame: &mut [u8], operation: u8, operand: u8) {
    if frame.len() < 5 {
        return;
    }
    let first_len = usize::from(u16::from_le_bytes([frame[3], frame[4]]));
    let second_offset = 3 + 2 + first_len;
    mutate_length_prefixed_string(frame, second_offset, operation, operand);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_totality_suite_has_no_panics_or_noncanonical_accepts() {
        let report = run_ipc_totality_suite(IpcFuzzConfig {
            random_cases: 32,
            ..IpcFuzzConfig::default()
        });
        assert!(report.cases_tested > 100);
        assert!(report.passes(), "{report:?}");
        assert_eq!(report.panics, 0);
        assert_eq!(report.noncanonical, 0);
    }

    #[test]
    fn decoders_classify_valid_truncated_and_flipped_inputs() {
        let valid = encode_kernel_message(&KernelToRenderer::Ping { nonce: 1 });
        assert!(valid.is_ok());
        if let Ok(valid) = valid {
            assert_eq!(
                decode_kernel_total(&valid),
                DecodeTotality::AcceptedCanonical
            );
            assert_eq!(decode_kernel_total(&valid[..3]), DecodeTotality::Rejected);
            let mut flipped = valid.clone();
            if let Some(byte) = flipped.get_mut(2) {
                *byte ^= 0xff;
            }
            assert_eq!(decode_kernel_total(&flipped), DecodeTotality::Rejected);
        }
    }

    #[test]
    fn prng_is_deterministic() {
        let mut left = XorShift64Star::new(42);
        let mut right = XorShift64Star::new(42);
        for _ in 0..16 {
            assert_eq!(left.next(), right.next());
        }
    }

    #[test]
    fn canonicality_failures_block_passing() {
        let report = IpcFuzzReport {
            seed_frames: 1,
            cases_tested: 1,
            rejected: 0,
            accepted_canonical: 0,
            accepted_noncanonical: 1,
            panics: 0,
            noncanonical: 0,
        };
        assert!(!report.passes());
    }

    #[test]
    fn structured_mutator_is_deterministic_and_schema_seeded() {
        let input = [0, 1, 0, 3, 99];
        assert_eq!(
            mutate_valid_frame_structured(&input),
            mutate_valid_frame_structured(&input)
        );
        assert_ne!(mutate_valid_frame_structured(&input).len(), 0);
    }
}
