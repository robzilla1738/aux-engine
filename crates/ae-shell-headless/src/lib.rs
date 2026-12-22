#![forbid(unsafe_code)]

//! Library surface of the headless shell.
//!
//! The binary adds the expression evaluator and the command line; the offline render
//! pipeline lives here so other embedders and tools can render a document without a
//! process boundary.

mod fetch_pool;
pub mod net_loader;
mod page_loader;
pub mod progressive;

pub mod render;

#[cfg(test)]
mod web_animation_paint;
