//! Aux ⇄ Rune browser controls (node U).
//!
//! One Rune window hosts chrome and a native page surface. Every page belongs to an
//! `ae_embed::host` view (contract version 1); the surface is an Aux-owned `NSView` inside Rune's
//! `NativeView` container. Tabs, back/forward/reload/stop, the address field with a committed
//! origin, focus ownership, surface detachment and recovery are all driven from host events.
//!
//! Run with `cargo run --release`. The scenario writes evidence to `$AUX_RUNE_EVIDENCE` when set
//! (else stdout) and the process exits non-zero if any check failed.

#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(target_os = "macos")]
mod app;
#[cfg(target_os = "macos")]
mod ax;
#[cfg(target_os = "macos")]
mod chrome;
#[cfg(target_os = "macos")]
mod desktop;
#[cfg(target_os = "macos")]
mod driver;
#[cfg(target_os = "macos")]
mod engine;
#[cfg(target_os = "macos")]
mod host;
#[cfg(target_os = "macos")]
mod objc;
#[cfg(target_os = "macos")]
mod page_view;
#[cfg(target_os = "macos")]
mod pages;
#[cfg(target_os = "macos")]
mod second;
#[cfg(target_os = "macos")]
mod shell;
#[cfg(target_os = "macos")]
mod timing;

#[cfg(target_os = "macos")]
fn main() {
    desktop::run();
}

/// The window host is AppKit. Linux gets one with RUNE-03 and Windows with
/// PLAT-01; until then the binary says so instead of failing to link.
#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("aux-rune: there is no window host for this platform yet");
    std::process::exit(2);
}
