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
mod ax;
mod chrome;
mod driver;
mod engine;
mod host;
mod objc;
mod page_view;
mod pages;
mod second;
mod shell;
mod timing;

use rune::{AppSpec, Tx};

use app::App;

fn main() {
    std::panic::set_hook(Box::new(|info| {
        eprintln!("PANIC: {info}");
    }));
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
    let trace = std::env::var_os("AUX_RUNE_TRACE").is_some();
    if trace {
        eprintln!("  poll enter");
    }
    let dirty = state.pump(tx);
    if trace {
        eprintln!("  poll exit");
    }
    if state.driver_finished() {
        after_finish(state, tx);
        return dirty;
    }
    // Real work is answered now; a finished scenario with an animated page waits for the display.
    if state.needs_frame() {
        tx.request_poll();
    } else if state.shell().wants_display_frame() {
        // A shown page steps its own animation from the display frame, not a timer.
        tx.wake_after(std::time::Duration::ZERO);
    } else if !state.driver_finished() {
        tx.request_poll();
    }
    dirty
}

/// Runs once after the scenario: evidence, then the AX dump served by the live run loop.
fn after_finish(state: &mut App, tx: &mut Tx) {
    if !state.afterwards_started() {
        state.start_afterwards();
        write_evidence(state);
        if std::env::var_os("AUX_RUNE_TRACE").is_some() {
            let shell = state.shell();
            let tab = shell.active();
            eprintln!(
                "  ax-ready: active={:?} handles={} view_a11y={:?}",
                tab,
                tab.and_then(|tab| shell.pane(tab))
                    .map_or(0, |pane| pane.a11y().len()),
                tab.map(|tab| state.a11y_children(tab))
            );
        }
    }
    tx.request_poll();
    let grown = state.frames_since_afterwards();
    if let Ok(path) = std::env::var("AUX_RUNE_AX_DUMP")
        && grown == 30
    {
        // Wait a few frames so the accessibility server has synced the published tree.
        std::thread::spawn(move || {
            // The accessibility server fills the tree as the run loop serves it: retry briefly.
            let mut best = String::new();
            for _ in 0..12 {
                let mut text = String::from("depth,element\n");
                for line in ax::dump() {
                    text.push_str(&format!("{},{}\n", line.depth, line.text.replace(',', ";")));
                }
                if text.lines().count() > best.lines().count() {
                    best = text;
                }
                if best.lines().count() > 3 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            match std::fs::write(&path, best) {
                Ok(()) => eprintln!("aux-rune: AX tree written to {path}"),
                Err(error) => eprintln!("aux-rune: cannot write {path}: {error}"),
            }
        });
    }
    let hold = std::env::var_os("AUX_RUNE_HOLD").is_some();
    if grown > 180 && !hold {
        finish(state);
    }
}

fn write_evidence(state: &mut App) {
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
    eprintln!("aux-rune: evidence done");
}

/// Reports the tally and exits with the failure count.
fn finish(state: &mut App) -> ! {
    let (passed, failed) = state.driver_mut().tally();
    eprintln!(
        "aux-rune: {passed} checks, {failed} failed; {} presented, {} rejected, {} stale events",
        state.shell().paints(),
        state.shell().rejected_frames(),
        state.shell().stale_events()
    );
    std::process::exit(i32::from(failed > 0))
}
