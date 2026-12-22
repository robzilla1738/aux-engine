#![forbid(unsafe_code)]

//! Page load, scripting, frame, style, layout, paint, and settle pipeline.
//!
//! Embedders and standalone shells drive documents through this crate instead of
//! linking against a test shell.

pub(crate) mod fetch_pool;
pub mod net_loader;
pub(crate) mod page_loader;
pub mod progressive;
pub mod render;
