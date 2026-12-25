#![forbid(unsafe_code)]

//! Page load, scripting, frame, style, layout, paint, and settle pipeline.
//!
//! Embedders and standalone shells drive documents through this crate instead of
//! linking against a test shell.

mod color_glyph;
mod font_display;
pub mod frames;
pub mod glyph_text;
pub mod layout;
pub mod load;
pub mod net_fetch;
pub mod paint;
pub mod render;
pub mod script;
pub mod settle;
