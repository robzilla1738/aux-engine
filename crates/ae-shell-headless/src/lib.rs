#![forbid(unsafe_code)]

//! Thin CLI and test-compatibility surface over [`ae_page`].

pub use ae_page::load::{net_loader, progressive};
pub use ae_page::render;

#[cfg(test)]
mod web_animation_paint;
