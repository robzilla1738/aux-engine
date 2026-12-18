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

mod app;
mod chrome;
mod driver;
mod engine;
mod host;
mod objc;
mod page_view;
mod pages;
mod shell;
mod timing;

use rune::{AppSpec, Tx};

use app::App;

fn main() {
    AppSpec {
        scenes: &[],
        poll: Some(poll),
        ..AppSpec::without_init("Aux ⇄ Rune controls", (1100.0, 760.0), chrome::view)
    }
    .with_state(init())
    .run();
}

fn init() -> App {
    App::new().unwrap_or_else(|error| die(&error))
}

fn die(message: &str) -> ! {
    eprintln!("aux-rune: {message}");
    std::process::exit(2);
}

fn poll(state: &mut App, _dt: f64, tx: &mut Tx) -> bool {
    let dirty = state.pump(tx);
    if state.shell().work_immediate() {
        tx.request_poll();
    } else if state.shell().wants_display_frame() {
        // A shown page steps its own animation from the display frame, not a timer.
        tx.wake_after(std::time::Duration::ZERO);
    } else if !state.driver_finished() {
        tx.request_poll();
    }
    if state.driver_mut().finished() {
        finish(state);
    }
    dirty
}

fn finish(state: &mut App) {
    let report = {
        let driver = std::mem::take(state.driver_mut());
        let report = driver.report(state);
        *state.driver_mut() = driver;
        report
    };
    match std::env::var("AUX_RUNE_EVIDENCE") {
        Ok(path) => {
            if let Err(error) = std::fs::write(&path, &report) {
                eprintln!("aux-rune: cannot write {path}: {error}");
            } else {
                eprintln!("aux-rune: evidence written to {path}");
            }
        }
        Err(_) => println!("{report}"),
    }
    let (passed, failed) = state.driver_mut().tally();
    eprintln!(
        "aux-rune: {passed} checks, {failed} failed; {} presented, {} rejected, {} stale events",
        state.shell().paints(),
        state.shell().rejected_frames(),
        state.shell().stale_events()
    );
    std::process::exit(i32::from(failed > 0));
}
