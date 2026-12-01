#![forbid(unsafe_code)]

//! Clean-room PDF content-stream reader.
//!
//! Spec: ISO 32000-1 §7.3, §7.5, and §9.4.3. The reader extracts shown text from
//! a minimal page tree. It does not render, fill forms, or fetch remote files.
//! Flate streams are inflated only up to [`MAX_DECOMPRESSED_BYTES`].

mod bytestr;
mod content;
mod document;
mod error;

pub use document::{MAX_DECOMPRESSED_BYTES, MAX_PDF_BYTES, extract_text};
pub use error::PdfError;
