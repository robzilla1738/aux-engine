//! Aux in a Rune window: tabs, an address field, history, and pages rendered by
//! sandboxed engine processes, shown from their CPU frames.
//!
//! `aux-rune [--automation <socket>] [url …]`
//!
//! `ae-renderer` is taken from beside this program, or from `AUX_RENDERER`.

#![forbid(unsafe_code)]

#[cfg(target_os = "macos")]
mod app;
#[cfg(target_os = "macos")]
mod automation;
#[cfg(target_os = "macos")]
mod chrome;
#[cfg(target_os = "macos")]
mod engine;
#[cfg(target_os = "macos")]
mod input;
#[cfg(target_os = "macos")]
mod page_view;
#[cfg(target_os = "macos")]
mod shell;

#[cfg(target_os = "macos")]
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::cell::RefCell;
#[cfg(target_os = "macos")]
use std::rc::Rc;
#[cfg(target_os = "macos")]
use std::sync::Arc;

#[cfg(target_os = "macos")]
use rune::AppSpec;

#[cfg(target_os = "macos")]
use app::{Core, Window};
#[cfg(target_os = "macos")]
use engine::{Engine, Mailbox};

#[cfg(target_os = "macos")]
struct Arguments {
    automation: Option<PathBuf>,
    urls: Vec<String>,
}

#[cfg(target_os = "macos")]
fn arguments() -> Result<Arguments, String> {
    let mut arguments = Arguments {
        automation: None,
        urls: Vec::new(),
    };
    let mut rest = std::env::args().skip(1);
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--automation" => {
                let path = rest.next().ok_or("--automation needs a socket path")?;
                arguments.automation = Some(PathBuf::from(path));
            }
            flag if flag.starts_with("--") => return Err(format!("unknown option {flag}")),
            url => arguments.urls.push(url.to_owned()),
        }
    }
    Ok(arguments)
}

#[cfg(target_os = "macos")]
fn start() -> Result<Window, String> {
    let arguments = arguments()?;
    let mail = Arc::new(Mailbox::default());
    let mut engine = Engine::start(Arc::clone(&mail))?;
    let mut shell = shell::Shell::default();
    if arguments.urls.is_empty() {
        shell.open(&mut engine, 0, None);
    }
    for url in &arguments.urls {
        shell.open(&mut engine, 0, shell::url_of(url).as_deref());
    }
    let automation = arguments
        .automation
        .map(|path| automation::Automation::listen(&path, Arc::clone(&mail)))
        .transpose()?;
    let core = Core {
        shell,
        engine,
        mail,
        trees: std::collections::BTreeMap::new(),
        automation,
        fixed_extent: None,
        second: None,
    };
    Ok(Window::new(Rc::new(RefCell::new(core)), 0))
}

#[cfg(target_os = "macos")]
fn main() {
    let window = match start() {
        Ok(window) => window,
        Err(error) => {
            eprintln!("aux-rune: {error}");
            std::process::exit(2);
        }
    };
    rune::App::new(AppSpec {
        scenes: &[],
        poll: Some(chrome::poll),
        on_key: Some(chrome::on_key),
        setup: Some(chrome::setup),
        ..AppSpec::without_init("Aux", (1100.0, 760.0), chrome::view)
    })
    .on_ime(|window: &mut Window, event, _| window.ime(event))
    .on_visibility(|window: &mut Window, visible, _| window.visibility(visible))
    .with_state(window)
    .run();
}

/// The window host is AppKit. Linux gets one with RUNE-03 and Windows with
/// PLAT-01; until then the binary says so instead of failing to link.
#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("aux-rune: there is no window host for this platform yet");
    std::process::exit(2);
}
