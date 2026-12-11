#![forbid(unsafe_code)]

//! Clean-room PNG decoder and bounded zlib inflater.
//!
//! Spec: PNG Specification (Second Edition); RFC 1950; RFC 1951.
//! Tier 0: no foreign image crates and no unchecked byte reads.

mod error;
mod icc;
mod inflate;
mod png;

pub use error::CodecError;
pub use icc::{IccMatrixProfile, MAX_PROFILE_BYTES, extract_icc_profile, parse_icc_profile};
pub use inflate::inflate_zlib;
pub use png::{Image, MAX_CHUNK_BYTES, MAX_IMAGE_BYTES, decode_png};
