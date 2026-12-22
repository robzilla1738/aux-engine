#![forbid(unsafe_code)]

//! Thin CLI and test-compatibility surface over [`ae_page`].

pub use ae_page::{net_loader, progressive, render};

#[cfg(test)]
mod web_animation_paint;
