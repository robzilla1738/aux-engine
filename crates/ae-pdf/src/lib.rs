#![forbid(unsafe_code)]

//! Clean-room PDF parser, display-list builder, and software vector renderer.
//!
//! Spec: ISO 32000-1 §7.3 (objects), §7.4 (filters and predictors), §7.5
//! (xref tables, xref streams, object streams), §8 (graphics operators), §9
//! (text showing), and §9.4.3 (`Tj`/`TJ`). The reader extracts text and
//! renders filled/stroked paths from a page tree. It does not fill forms,
//! extract embedded images, or fetch remote files. Streams are inflated only
//! up to [`MAX_DECOMPRESSED_BYTES`].

mod bytestr;
mod content;
mod document;
mod error;
mod render;

pub use document::{MAX_DECOMPRESSED_BYTES, MAX_PDF_BYTES, extract_text};
pub use error::PdfError;
pub use render::{
    DisplayList, DrawOp, MAX_DISPLAY_ITEMS, MAX_RASTER_EDGE, MAX_RASTER_PIXELS, Path, PathCommand,
    Point, RasterPage, TextRun, page_count, page_display_list, render_page,
};
