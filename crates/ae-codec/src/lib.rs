#![forbid(unsafe_code)]

//! Clean-room PNG decoder, JPEG/GIF/WebP/BMP/ICO container dispatch, and
//! bounded zlib inflater.
//!
//! Spec: PNG Specification (Second Edition); RFC 1950; RFC 1951; ITU-T T.81;
//! `GIF89a`; WebP Container Specification; Microsoft BMP and ICO formats.
//! Tier 0: no unchecked byte reads. JPEG, GIF, and WebP delegate to pure-Rust
//! crates that expose no C dependencies and no `unsafe` API.

mod bmp;
mod brotli;
mod error;
mod gif_image;
mod icc;
mod ico;
mod image;
mod inflate;
mod jpeg;
mod png;
mod webp;

pub use brotli::decompress_brotli;
pub use error::CodecError;
pub use icc::{IccMatrixProfile, MAX_PROFILE_BYTES, extract_icc_profile, parse_icc_profile};
pub use image::decode_image;
pub use inflate::{inflate_gzip, inflate_http_deflate, inflate_raw, inflate_zlib};
pub use png::{Image, MAX_CHUNK_BYTES, MAX_IMAGE_BYTES, decode_png};
