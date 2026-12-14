#![forbid(unsafe_code)]

//! Reference shell entry point.
//!
//! Without arguments, prints the embed ABI version and the accessible names
//! of a built-in button named by `aria-label` (the original smoke behavior).
//! With arguments, this is a tabbed reference browser over
//! [`ae_embed::sdk`] and [`ae_shell::interactive`]:
//! - `open` loads an HTML file through the address bar into a headed surface
//!   (or a headless fallback when no display server answers),
//! - `demo-tabs` opens several files as tabs and evaluates in the active one,
//! - `eval` evaluates one expression,
//! - `snapshot` prints accessible names, and
//! - `replay` executes the canonical multi-process interactive browser journey
//!   (site assignment, rendering, input, selection, stitched OOPIF accessibility
//!   bounds, session history + `BFCache`, and child renderer crash/restart) with
//!   startup, frame-time, and memory telemetry, and
//! - `window` (macOS arm64 only) opens a real native window presenting a
//!   live document: a click dispatches trusted `mousedown`/`mouseup`/`click`
//!   events and follows link activations over http(s) or file, the wheel
//!   scrolls the painted viewport, typing edits the focused control (DEL
//!   deletes backward, Tab moves focus; no caret movement or IME yet), and a
//!   resize re-renders at the new content size. Other platforms refuse with a
//!   typed error.
//!
//! Headed painting means selecting the session's [`HostSurface`](ae_embed::sdk::HostSurface)
//! through `WAYLAND_DISPLAY` on Linux (Wayland) or the native layer path on
//! macOS; X11 is refused loudly by falling back to headless rendering.

use std::collections::BTreeMap;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use ae_a11y::{Attribute, Snapshot, SnapshotNode};
use ae_embed::Embed;
use ae_embed::sdk::{
    AllowAllDelegate, Engine, EngineConfig, HostSurface, PartitionSpec, StoragePartition, WebView,
};
use ae_embed::{ABI_VERSION, EmbedError};
use ae_shell::{ProcessLauncher, locate_renderer_binary, replay_canonical_journey};

const USAGE: &str = "usage: ae-shell [open <html-file> [--headless] | demo-tabs <html-file>... | \
                     eval <expression> | snapshot <html-file> | \
                     window <html-file> [--timeout-ms N] | \
                     replay [--surface auto|macos|wayland|headless] [--renderer <bin> | --ipc-worker] [--json]]";

fn main() -> ExitCode {
    match run(std::env::args_os().skip(1)) {
        Ok(text) => {
            if write_stdout(&text).is_err() {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(message) => {
            let _ = write_stderr(&message);
            ExitCode::FAILURE
        }
    }
}

fn run(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<String, String> {
    let mut args = args.into_iter();
    let Some(raw) = args.next() else {
        return report();
    };
    let command = raw
        .into_string()
        .map_err(|_| "command is not utf-8".to_owned())?;
    match command.as_str() {
        "open" => command_open(args),
        "demo-tabs" => command_demo_tabs(args),
        "eval" => command_eval(args),
        "snapshot" => command_snapshot(args),
        "window" => command_window(args),
        "replay" => command_replay(args),
        other => Err(format!("unknown command {other}\n{USAGE}")),
    }
}

/// What the address bar resolved to.
#[derive(Debug, PartialEq, Eq)]
enum Address {
    /// An HTML file on disk.
    File(PathBuf),
}

/// Resolves address-bar input to an [`Address`].
///
/// Only local HTML files load in this revision: a path naming a readable
/// `.html`/`.htm` file opens it; anything else is a typed error (no silent
/// search fallback, no network fetch).
///
/// # Errors
/// The input is not a readable HTML file path.
fn parse_address(input: &str) -> Result<Address, String> {
    let path = PathBuf::from(input);
    let is_html = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
        });
    if is_html && path.is_file() {
        return Ok(Address::File(path));
    }
    Err(format!(
        "address bar needs a readable .html file, got {input:?}"
    ))
}

/// One open tab: a [`WebView`] plus the URL it shows.
#[derive(Debug)]
struct Tab {
    /// Engine-unique tab identifier.
    id: u64,
    /// The last navigated URL.
    url: String,
    /// The tab's view.
    view: WebView,
}

/// The shell's in-process tab strip over one storage partition.
#[derive(Debug)]
struct ShellTabs {
    /// Tabs by id, in open order.
    tabs: BTreeMap<u64, Tab>,
    /// Next tab identifier.
    next_id: u64,
    /// Currently active tab.
    active: Option<u64>,
    /// Partition every tab renders from.
    partition: StoragePartition,
    /// Surface every tab renders into.
    surface: HostSurface,
}

impl ShellTabs {
    /// Creates an empty tab strip over `partition` rendering into `surface`.
    fn new(partition: StoragePartition, surface: HostSurface) -> Self {
        Self {
            tabs: BTreeMap::new(),
            next_id: 0,
            active: None,
            partition,
            surface,
        }
    }

    /// Opens `url` with `html` in a new tab and activates it.
    ///
    /// # Errors
    /// The backing realm or document could not be built.
    fn open(&mut self, url: &str, html: &str) -> Result<u64, EmbedError> {
        let mut view = self
            .partition
            .create_view(self.surface.clone(), Box::new(AllowAllDelegate))?;
        view.navigate_html(url, html)?;
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.tabs.insert(
            id,
            Tab {
                id,
                url: url.to_owned(),
                view,
            },
        );
        self.active = Some(id);
        Ok(id)
    }

    /// Closes `id`, returning whether a tab was removed.
    fn close(&mut self, id: u64) -> bool {
        let removed = self.tabs.remove(&id).is_some();
        if self.active == Some(id) {
            self.active = self.tabs.keys().next_back().copied();
        }
        removed
    }

    /// Activates `id`, returning whether it names an open tab.
    fn switch(&mut self, id: u64) -> bool {
        if self.tabs.contains_key(&id) {
            self.active = Some(id);
            true
        } else {
            false
        }
    }

    /// Lists open tabs as `(id, url)` in open order.
    #[must_use]
    fn list(&self) -> Vec<(u64, String)> {
        self.tabs
            .values()
            .map(|tab| (tab.id, tab.url.clone()))
            .collect()
    }

    /// Returns the active tab's view, if any tab is open.
    #[must_use]
    fn active_view(&self) -> Option<&WebView> {
        self.active
            .and_then(|id| self.tabs.get(&id))
            .map(|tab| &tab.view)
    }

    /// Returns the active tab's view mutably, if any tab is open.
    fn active_view_mut(&mut self) -> Option<&mut WebView> {
        self.active
            .and_then(|id| self.tabs.get_mut(&id))
            .map(|tab| &mut tab.view)
    }
}

/// Builds an engine, one ephemeral partition, and the session surface.
///
/// `headless` forces [`HostSurface::Headless`]; otherwise the session picks
/// its headed surface or falls back to headless (X11 included: Wayland or
/// nothing on Linux).
///
/// # Errors
/// The engine configuration was rejected.
fn session(headless: bool) -> Result<(Engine, StoragePartition, HostSurface), EmbedError> {
    let mut engine = Engine::new(EngineConfig::default())?;
    let partition = engine.partition(PartitionSpec::ephemeral("shell"));
    let surface = if headless {
        HostSurface::Headless {
            width: 1280,
            height: 800,
        }
    } else {
        HostSurface::detect_or_headless(1280, 800)
    };
    Ok((engine, partition, surface))
}

fn surface_line(surface: &HostSurface) -> String {
    match surface {
        HostSurface::Headless { width, height } => {
            format!("surface=headless {width}x{height}")
        }
        HostSurface::Wayland {
            display,
            surface_id,
        } => {
            let name = display.as_deref().unwrap_or("wayland-0");
            format!("surface=wayland {name} id={surface_id}")
        }
        HostSurface::MacOS { layer_id } => format!("surface=macos layer={layer_id}"),
        HostSurface::Windows { window_id } => format!("surface=windows id={window_id}"),
        HostSurface::Android { surface_id } => format!("surface=android id={surface_id}"),
        HostSurface::OffscreenGpu { width, height } => {
            format!("surface=offscreen-gpu {width}x{height}")
        }
    }
}

fn command_open(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<String, String> {
    let mut file: Option<String> = None;
    let mut headless = false;
    for raw in args {
        let text = raw
            .into_string()
            .map_err(|_| "argument is not utf-8".to_owned())?;
        if text == "--headless" {
            headless = true;
        } else if file.is_none() {
            file = Some(text);
        } else {
            return Err(format!("unexpected open argument {text:?}\n{USAGE}"));
        }
    }
    let Some(input) = file else {
        return Err(format!("open needs an .html file\n{USAGE}"));
    };
    let Address::File(path) = parse_address(&input)?;
    let html = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {display}: {error}", display = path.display()))?;
    let (_engine, partition, surface) = session(headless).map_err(|error| error.to_string())?;
    let mut tabs = ShellTabs::new(partition, surface.clone());
    let url = format!("file://{display}", display = path.display());
    let id = tabs.open(&url, &html).map_err(|error| error.to_string())?;
    let names = visible_names(tabs.active_view());
    let mut lines = vec![surface_line(&surface), format!("tab={id} {url}")];
    lines.extend(names);
    Ok(lines.join("\n"))
}

/// Non-empty accessible names of the active view, in tree order.
///
/// Structural containers report empty names; the shell prints only named
/// views so snapshots stay readable.
fn visible_names(view: Option<&WebView>) -> Vec<String> {
    view.map(WebView::accessible_names)
        .unwrap_or_default()
        .into_iter()
        .filter(|name| !name.is_empty())
        .collect()
}

fn command_demo_tabs(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<String, String> {
    let files: Vec<String> = args
        .into_iter()
        .map(|raw| {
            raw.into_string()
                .map_err(|_| "argument is not utf-8".to_owned())
        })
        .collect::<Result<_, _>>()?;
    if files.is_empty() {
        return Err(format!("demo-tabs needs at least one .html file\n{USAGE}"));
    }
    let (_engine, partition, surface) = session(true).map_err(|error| error.to_string())?;
    let mut tabs = ShellTabs::new(partition, surface.clone());
    for input in &files {
        let Address::File(path) = parse_address(input)?;
        let html = std::fs::read_to_string(&path)
            .map_err(|error| format!("cannot read {display}: {error}", display = path.display()))?;
        let url = format!("file://{display}", display = path.display());
        tabs.open(&url, &html).map_err(|error| error.to_string())?;
    }
    // Prove tab switching and closing inside one process: evaluate in the
    // first tab, close the last one, and report what remains.
    let ids: Vec<u64> = tabs.list().into_iter().map(|(id, _)| id).collect();
    let Some(first) = ids.first().copied() else {
        return Err(format!("demo-tabs opened no tabs\n{USAGE}"));
    };
    if !tabs.switch(first) {
        return Err(format!(
            "demo-tabs could not switch to tab {first}\n{USAGE}"
        ));
    }
    let value = tabs
        .active_view_mut()
        .map(|view| view.evaluate("1+2"))
        .transpose()
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    if let Some(last) = ids.last().copied()
        && last != first
    {
        tabs.close(last);
    }
    let mut lines = vec![surface_line(&surface)];
    for (id, url) in tabs.list() {
        lines.push(format!("tab={id} {url}"));
    }
    lines.push(format!("first-tab-eval={value}"));
    Ok(lines.join("\n"))
}

fn command_eval(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<String, String> {
    let expressions: Vec<String> = args
        .into_iter()
        .map(|raw| {
            raw.into_string()
                .map_err(|_| "argument is not utf-8".to_owned())
        })
        .collect::<Result<_, _>>()?;
    if expressions.len() != 1 {
        return Err(format!("eval needs exactly one expression\n{USAGE}"));
    }
    let Some(expression) = expressions.into_iter().next() else {
        return Err(format!("eval needs exactly one expression\n{USAGE}"));
    };
    let (_engine, partition, surface) = session(true).map_err(|error| error.to_string())?;
    let mut tabs = ShellTabs::new(partition, surface);
    tabs.open("about:blank", "<!doctype html><html><body></body></html>")
        .map_err(|error| error.to_string())?;
    tabs.active_view_mut()
        .map(|view| view.evaluate(&expression))
        .transpose()
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "no tab is open".to_owned())
}

fn command_snapshot(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<String, String> {
    let files: Vec<String> = args
        .into_iter()
        .map(|raw| {
            raw.into_string()
                .map_err(|_| "argument is not utf-8".to_owned())
        })
        .collect::<Result<_, _>>()?;
    if files.len() != 1 {
        return Err(format!("snapshot needs exactly one .html file\n{USAGE}"));
    }
    let Some(input) = files.into_iter().next() else {
        return Err(format!("snapshot needs exactly one .html file\n{USAGE}"));
    };
    let Address::File(path) = parse_address(&input)?;
    let html = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {display}: {error}", display = path.display()))?;
    let (_engine, partition, surface) = session(true).map_err(|error| error.to_string())?;
    let mut tabs = ShellTabs::new(partition, surface);
    let url = format!("file://{display}", display = path.display());
    tabs.open(&url, &html).map_err(|error| error.to_string())?;
    Ok(visible_names(tabs.active_view()).join("\n"))
}

/// Parsed `window` arguments.
#[derive(Debug, PartialEq, Eq)]
struct WindowArgs {
    /// HTML file position argument, as given.
    file: String,
    /// Optional run bound in milliseconds; absent means run until closed.
    timeout_ms: Option<u64>,
}

/// Parses `window <html-file> [--timeout-ms N]` arguments.
///
/// # Errors
/// No file argument, a second positional argument, an unknown flag, or a
/// `--timeout-ms` value that is missing or not a non-negative integer.
fn parse_window_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<WindowArgs, String> {
    let mut file: Option<String> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut iter = args.into_iter();
    while let Some(raw) = iter.next() {
        let text = raw
            .into_string()
            .map_err(|_| "argument is not utf-8".to_owned())?;
        if text == "--timeout-ms" {
            let value = iter
                .next()
                .ok_or_else(|| format!("--timeout-ms needs a value\n{USAGE}"))?
                .into_string()
                .map_err(|_| "--timeout-ms value is not utf-8".to_owned())?;
            timeout_ms = Some(parse_timeout_ms(&value)?);
        } else if let Some(value) = text.strip_prefix("--timeout-ms=") {
            timeout_ms = Some(parse_timeout_ms(value)?);
        } else if text.starts_with('-') {
            return Err(format!("unexpected window argument {text:?}\n{USAGE}"));
        } else if file.is_none() {
            file = Some(text);
        } else {
            return Err(format!("unexpected window argument {text:?}\n{USAGE}"));
        }
    }
    let Some(file) = file else {
        return Err(format!("window needs an .html file\n{USAGE}"));
    };
    Ok(WindowArgs { file, timeout_ms })
}

/// Parses one `--timeout-ms` value.
///
/// # Errors
/// The value is not a non-negative integer.
fn parse_timeout_ms(value: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .map_err(|_| format!("--timeout-ms needs a non-negative integer, got {value:?}\n{USAGE}"))
}

/// `window <file.html> [--timeout-ms N]`: open the file in a live
/// interactive browser session and present it in a real native window,
/// re-rendering after handled input. Input limits, stated plainly: click
/// focuses only (no DOM click events yet); scroll is state-only (no visual
/// scroll yet); typing appends printable text (no caret, no backspace, no
/// IME). Resize re-renders at the new content size, presented at points
/// size (the layer stretches; no device-scale raster path exists yet).
///
/// Spec: Aux Engine SPEC §21 (`ae-shell` headed reference browser).
///
/// # Errors
/// Bad arguments, an unreadable/non-HTML file, a render failure, or — off
/// macOS arm64 — the honest unsupported-platform message. This command never
/// pretends a text-only run presented a window.
fn command_window(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<String, String> {
    let parsed = parse_window_args(args)?;
    let Address::File(path) = parse_address(&parsed.file)?;
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        run_native_window(&path, parsed.timeout_ms)
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        let _ = &path;
        Err("native window unsupported here; use replay/headless".to_owned())
    }
}

/// CSS-pixel coordinate for the interactive APIs, which take `f32`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[allow(clippy::cast_possible_truncation)]
fn window_css_px(value: f64) -> f32 {
    value as f32
}

/// A window content size in points as a non-zero `u32` pixel count for the
/// interactive viewport (rounded, clamped to a sane range; non-finite
/// values become 1 rather than panicking).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn window_pts_to_u32(value: f64) -> u32 {
    if !value.is_finite() {
        return 1;
    }
    (value.round().clamp(1.0, 16_384.0) as u32).max(1)
}

/// Records the first handler error for reporting once the pump ends (the
/// pump handler itself cannot return an error).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn record_window_error(slot: &std::cell::RefCell<Option<String>>, message: String) {
    if let Ok(mut guard) = slot.try_borrow_mut()
        && guard.is_none()
    {
        *guard = Some(message);
    }
}

/// Rasterizes the browser's live root document at `options`' viewport.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn render_live_image(
    browser: &ae_shell::InteractiveBrowser,
    options: &ae_shell_headless::render::RenderOptions,
) -> Result<ae_raster::Image, String> {
    browser
        .with_root_document(|document| {
            ae_shell_headless::render::render_live_document(document, options)
        })
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

/// Per-run window counters shared between the pump handler and the receipt.
///
/// Interior mutability keeps the handler a `FnMut` over one shared record: the
/// pump calls it synchronously on the main thread, so no locking is needed.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(Debug, Default)]
struct WindowCounters {
    /// First internal handler failure, reported after the pump ends.
    first_error: std::cell::RefCell<Option<String>>,
    /// Control characters refused by the text-input path.
    refused_chars: std::cell::Cell<u64>,
    /// Successful link navigations.
    navigations: std::cell::Cell<u64>,
    /// Most recent failed navigation (a dead link keeps the session alive).
    navigation_failure: std::cell::RefCell<Option<String>>,
}

/// Re-renders the live document and presents it in `window`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn render_and_present(
    browser: &ae_shell::InteractiveBrowser,
    options: &ae_shell_headless::render::RenderOptions,
    window: &mut ae_appkit::Window,
) -> Result<(), String> {
    let image = render_live_image(browser, options)?;
    window
        .present_rgba(&image.pixels, image.width, image.height)
        .map_err(|error| error.to_string())
}

/// Handles one classified window event against the live browser session:
/// mouse-down dispatches a full trusted click at the hit element and follows a
/// link activation through the network or file loader, scroll-wheel moves the
/// document scroll offset (negated, because `AppKit` reports content motion)
/// and repaints, resize re-renders at the new content size, and key-down types
/// printable text, treats DEL/backspace as a backward delete, and moves focus
/// on Tab. The first internal error is recorded in the counters; navigation
/// failures are counted and reported without ending the run.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn handle_window_event(
    event: ae_appkit::WindowEvent,
    browser: &mut ae_shell::InteractiveBrowser,
    options: &mut ae_shell_headless::render::RenderOptions,
    viewport: &mut (u32, u32),
    handle: &mut ae_appkit::Window,
    counters: &WindowCounters,
) {
    use ae_appkit::{WindowEvent, content_point_to_css};

    match event {
        WindowEvent::MouseDown { point } => {
            let (css_x, css_y) = content_point_to_css(point, f64::from(viewport.1));
            match browser.click_at(window_css_px(css_x), window_css_px(css_y)) {
                Ok(outcome) => {
                    if let Some(url) = outcome.navigation {
                        match browser.navigate_to_url(&url) {
                            Ok(_) => {
                                counters
                                    .navigations
                                    .set(counters.navigations.get().saturating_add(1));
                            }
                            Err(error) => {
                                // A dead link is page content, not a shell
                                // failure: keep the session alive and report.
                                if let Ok(mut slot) = counters.navigation_failure.try_borrow_mut() {
                                    *slot = Some(error.to_string());
                                }
                            }
                        }
                    }
                    if let Err(error) = render_and_present(browser, options, handle) {
                        record_window_error(&counters.first_error, error);
                    }
                }
                Err(error) => record_window_error(&counters.first_error, error.to_string()),
            }
        }
        WindowEvent::MouseUp { .. } => {
            // The whole click sequence runs on mouse-down; a native mouse-up
            // carries no separate DOM action in this pump.
        }
        WindowEvent::KeyDown { text } => {
            let mut consumed = false;
            for ch in text.chars() {
                match ch {
                    '\u{7f}' | '\u{8}' => {
                        consumed = true;
                        if let Err(error) = browser.backspace_in_focused() {
                            record_window_error(&counters.first_error, error.to_string());
                            break;
                        }
                    }
                    '\t' => {
                        consumed = true;
                        if let Err(error) = browser.focus_next() {
                            record_window_error(&counters.first_error, error.to_string());
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let printable = ae_shell::printable_key_text(&text);
            let refused = text
                .chars()
                .filter(|ch| ch.is_control() && !matches!(ch, '\u{7f}' | '\u{8}' | '\t'))
                .count();
            counters.refused_chars.set(
                counters
                    .refused_chars
                    .get()
                    .saturating_add(u64::try_from(refused).unwrap_or(u64::MAX)),
            );
            if !printable.is_empty()
                && let Err(error) = browser.type_into_focused(&printable)
            {
                record_window_error(&counters.first_error, error.to_string());
                return;
            }
            if (consumed || !printable.is_empty())
                && let Err(error) = render_and_present(browser, options, handle)
            {
                record_window_error(&counters.first_error, error);
            }
        }
        WindowEvent::ScrollWheel { point, dx, dy } => {
            let (css_x, css_y) = content_point_to_css(point, f64::from(viewport.1));
            // `NSEvent.scrollingDeltaY` is content motion; the scroll offset
            // moves the other way (the same sign rule `NSScrollView` uses).
            if let Err(error) = browser.scroll_at(
                window_css_px(css_x),
                window_css_px(css_y),
                window_css_px(-dx),
                window_css_px(-dy),
            ) {
                record_window_error(&counters.first_error, error.to_string());
            } else if let Err(error) = render_and_present(browser, options, handle) {
                record_window_error(&counters.first_error, error);
            }
        }
        WindowEvent::Resized { content_pts } => {
            let new_w = window_pts_to_u32(content_pts.0);
            let new_h = window_pts_to_u32(content_pts.1);
            *viewport = (new_w, new_h);
            options.viewport_width = f64::from(new_w);
            options.viewport_height = f64::from(new_h);
            if let Err(error) = browser.resize_root_frame(new_w, new_h) {
                record_window_error(&counters.first_error, error.to_string());
            } else if let Err(error) = render_and_present(browser, options, handle) {
                record_window_error(&counters.first_error, error);
            }
        }
    }
}

/// Opens `path` in a live interactive browser, presents it in a native
/// window, and pumps input until close/timeout, returning receipt lines
/// (`window=created ...`, `frames_presented=...`, `close_reason=...`,
/// `events_handled=...`, `clicks=...`, `keys=...`, `resizes=...`,
/// `typed_refused=...`, `backing_scale=...`).
///
/// Honest input limits: click focuses only (no DOM click events yet);
/// scroll is state-only (no visual scroll yet); typing appends printable
/// text (no caret, no backspace, no IME).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn run_native_window(path: &std::path::Path, timeout_ms: Option<u64>) -> Result<String, String> {
    use std::time::Duration;

    use ae_shell::InteractiveBrowser;

    let html = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {display}: {error}", display = path.display()))?;
    // Same launcher pattern as `replay`: a sandboxed `ae-renderer` binary
    // located next to/above this executable. Missing binary is a typed
    // error, never a silent launcher fallback.
    let renderer = locate_renderer_binary().map_err(|error| error.to_string())?;
    let url = format!("file://{}", path.display());
    let base_dir = path.parent().map(std::path::PathBuf::from);
    let mut browser = InteractiveBrowser::open_with_base(
        HostSurface::MacOS { layer_id: 0 },
        ProcessLauncher::SandboxedRenderer(renderer),
        &url,
        &html,
        base_dir.clone(),
    )
    .map_err(|error| error.to_string())?;

    let (viewport_w, viewport_h) = browser.root_viewport().map_err(|error| error.to_string())?;
    let mut options = ae_shell_headless::render::RenderOptions::new(f64::from(viewport_w));
    options.viewport_height = f64::from(viewport_h);
    options.canvas_covers_viewport = true;
    options.document_dir = base_dir;

    let image = render_live_image(&browser, &options)?;
    let (image_w, image_h) = (image.width, image.height);
    let title = path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    let mut window =
        ae_appkit::Window::open(image_w, image_h, &title).map_err(|error| error.to_string())?;
    window
        .present_rgba(&image.pixels, image_w, image_h)
        .map_err(|error| error.to_string())?;
    let backing_scale = window
        .backing_scale_factor()
        .map_err(|error| error.to_string())?;

    // The handler presents re-renders through a cloned window handle; the
    // pump never holds the platform borrow across the handler call.
    let mut handle = window.clone();
    let counters = WindowCounters::default();
    let mut viewport = (viewport_w, viewport_h);
    let mut handler = |event: ae_appkit::WindowEvent| {
        handle_window_event(
            event,
            &mut browser,
            &mut options,
            &mut viewport,
            &mut handle,
            &counters,
        );
    };
    let receipt = window
        .run_until_closed_with(timeout_ms.map(Duration::from_millis), &mut handler)
        .map_err(|error| error.to_string())?;
    if let Ok(mut slot) = counters.first_error.try_borrow_mut()
        && let Some(message) = slot.take()
    {
        return Err(format!("window input failed: {message}"));
    }
    let navigation_failure = counters
        .navigation_failure
        .try_borrow()
        .ok()
        .and_then(|slot| slot.clone())
        .unwrap_or_default();
    Ok([
        format!("window=created {image_w}x{image_h} title={title}"),
        format!("frames_presented={}", receipt.frames_presented),
        format!("close_reason={}", receipt.close_reason),
        format!("events_handled={}", receipt.events_handled),
        format!("clicks={}", receipt.clicks),
        format!("keys={}", receipt.keys),
        format!("resizes={}", receipt.resizes),
        format!("typed_refused={}", counters.refused_chars.get()),
        format!("navigations={}", counters.navigations.get()),
        format!("navigation_failure={navigation_failure}"),
        format!("scripts_executed={}", browser.scripts_executed()),
        format!("script_errors={}", browser.script_errors().len()),
        format!("backing_scale={backing_scale}"),
    ]
    .join("\n"))
}

fn command_replay(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<String, String> {
    let mut surface = HostSurface::detect_or_headless(1024, 768);
    let mut renderer_override: Option<PathBuf> = None;
    let mut use_ipc_worker = false;
    let mut emit_json = false;

    let mut iter = args.into_iter();
    while let Some(raw) = iter.next() {
        let flag = raw
            .into_string()
            .map_err(|_| "argument is not utf-8".to_owned())?;
        match flag.as_str() {
            "--surface" => {
                let value = iter
                    .next()
                    .ok_or_else(|| format!("--surface needs a value\n{USAGE}"))?
                    .into_string()
                    .map_err(|_| "--surface value is not utf-8".to_owned())?;
                surface = parse_replay_surface(&value)?;
            }
            "--renderer" => {
                let value = iter
                    .next()
                    .ok_or_else(|| format!("--renderer needs a path\n{USAGE}"))?
                    .into_string()
                    .map_err(|_| "--renderer path is not utf-8".to_owned())?;
                renderer_override = Some(PathBuf::from(value));
            }
            "--ipc-worker" => {
                use_ipc_worker = true;
            }
            "--json" => {
                emit_json = true;
            }
            other => {
                return Err(format!("unexpected replay argument {other:?}\n{USAGE}"));
            }
        }
    }
    if renderer_override.is_some() && use_ipc_worker {
        return Err(format!(
            "--renderer and --ipc-worker are mutually exclusive\n{USAGE}"
        ));
    }

    let launcher = if use_ipc_worker {
        ProcessLauncher::UnixSocketWorker
    } else if let Some(bin) = renderer_override {
        ProcessLauncher::SandboxedRenderer(bin)
    } else {
        let bin = locate_renderer_binary().map_err(|err| err.to_string())?;
        ProcessLauncher::SandboxedRenderer(bin)
    };

    let trace = replay_canonical_journey(surface, launcher).map_err(|err| err.to_string())?;
    if emit_json {
        Ok(trace.to_json())
    } else {
        Ok(trace.to_summary_lines())
    }
}

fn parse_replay_surface(value: &str) -> Result<HostSurface, String> {
    match value {
        "auto" => Ok(HostSurface::detect_or_headless(1024, 768)),
        "macos" => Ok(HostSurface::MacOS { layer_id: 0 }),
        "wayland" => Ok(HostSurface::Wayland {
            display: Some("wayland-0".to_owned()),
            surface_id: 0,
        }),
        "headless" => Ok(HostSurface::Headless {
            width: 1024,
            height: 768,
        }),
        other => Err(format!(
            "unknown --surface {other:?} (expected auto, macos, wayland, or headless)\n{USAGE}"
        )),
    }
}

fn report() -> Result<String, String> {
    let snapshot = builtin_snapshot()?;
    let embed = Embed::new(snapshot).map_err(|error| error.to_string())?;
    let names = embed.accessible_names();
    let mut lines = Vec::with_capacity(1 + names.len());
    lines.push(ABI_VERSION.to_string());
    lines.extend(names);
    Ok(lines.join("\n"))
}

fn builtin_snapshot() -> Result<Snapshot, String> {
    Snapshot::new(vec![
        SnapshotNode {
            id: 1,
            parent: None,
            local_name: "button".to_owned(),
            attributes: vec![Attribute {
                name: "aria-label".to_owned(),
                value: "Save".to_owned(),
            }],
            text: String::new(),
        },
        SnapshotNode {
            id: 2,
            parent: Some(1),
            local_name: "#text".to_owned(),
            attributes: Vec::new(),
            text: "Click".to_owned(),
        },
    ])
    .map_err(|error| error.to_string())
}

fn write_stdout(text: &str) -> Result<(), io::Error> {
    writeln!(io::stdout().lock(), "{text}")
}

fn write_stderr(text: &str) -> Result<(), io::Error> {
    writeln!(io::stderr().lock(), "{text}")
}

#[cfg(test)]
mod tests {
    use super::{Address, ShellTabs, parse_address, parse_window_args, report, run};
    use ae_embed::sdk::{Engine, EngineConfig, HostSurface, PartitionSpec};
    use std::ffi::OsString;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn headless_tabs() -> Result<ShellTabs, String> {
        let mut engine = Engine::new(EngineConfig::default()).map_err(|error| error.to_string())?;
        let partition = engine.partition(PartitionSpec::ephemeral("test"));
        Ok(ShellTabs::new(
            partition,
            HostSurface::Headless {
                width: 800,
                height: 600,
            },
        ))
    }

    fn temp_html(body: &str) -> Result<std::path::PathBuf, String> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("ae-shell-{}_{id}.html", std::process::id()));
        std::fs::write(
            &path,
            format!("<!doctype html><html><body>{body}</body></html>"),
        )
        .map_err(|error| error.to_string())?;
        Ok(path)
    }

    #[test]
    fn prints_abi_version_and_aria_label() -> Result<(), String> {
        let text = report()?;
        assert_eq!(text, "1\nSave");
        Ok(())
    }

    #[test]
    fn address_bar_opens_html_files_only() -> Result<(), String> {
        let path = temp_html("<p>hi</p>")?;
        let address = parse_address(&path.to_string_lossy())?;
        assert_eq!(address, Address::File(path.clone()));
        let _ = std::fs::remove_file(&path);
        assert!(parse_address("https://example.com").is_err());
        assert!(parse_address("notes.txt").is_err());
        Ok(())
    }

    #[test]
    fn tabs_open_switch_and_close() -> Result<(), String> {
        let mut tabs = headless_tabs()?;
        let first = tabs
            .open("about:one", "<!doctype html><html><body></body></html>")
            .map_err(|error| error.to_string())?;
        let second = tabs
            .open("about:two", "<!doctype html><html><body></body></html>")
            .map_err(|error| error.to_string())?;
        assert_eq!(tabs.list().len(), 2);
        assert!(tabs.switch(first));
        assert!(!tabs.switch(999));
        assert!(tabs.close(first));
        assert!(!tabs.close(first));
        assert_eq!(tabs.list().len(), 1);
        assert_eq!(tabs.list()[0].0, second);
        Ok(())
    }

    #[test]
    fn tabs_share_one_partition_surface() -> Result<(), String> {
        let mut tabs = headless_tabs()?;
        tabs.open(
            "about:a",
            "<!doctype html><html><body><button aria-label=\"Go\">x</button></body></html>",
        )
        .map_err(|error| error.to_string())?;
        let names = tabs
            .active_view()
            .map(super::WebView::accessible_names)
            .unwrap_or_default();
        assert!(names.contains(&"Go".to_owned()));
        let value = tabs
            .active_view_mut()
            .map(|view| view.evaluate("1+2"))
            .transpose()
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        assert_eq!(value, "3");
        Ok(())
    }

    #[test]
    fn run_open_reports_surface_tab_and_names() -> Result<(), String> {
        let path = temp_html("<button aria-label=\"Save\">Click</button>")?;
        let text = run([
            OsString::from("open"),
            path.clone().into_os_string(),
            OsString::from("--headless"),
        ])?;
        let _ = std::fs::remove_file(&path);
        assert!(text.contains("surface=headless"), "{text}");
        assert!(text.contains("tab=0"), "{text}");
        assert!(text.contains("Save"), "{text}");
        Ok(())
    }

    #[test]
    fn run_replay_executes_across_surfaces_and_emits_json() -> Result<(), String> {
        for surface in ["macos", "wayland", "headless"] {
            let summary = run([
                OsString::from("replay"),
                OsString::from("--surface"),
                OsString::from(surface),
                OsString::from("--ipc-worker"),
            ])?;
            assert!(
                summary
                    .contains("isolation=process:true state:true crash_recovery:true bfcache:true"),
                "unexpected replay summary for {surface}:\n{summary}"
            );
        }
        let json = run([
            OsString::from("replay"),
            OsString::from("--surface"),
            OsString::from("headless"),
            OsString::from("--ipc-worker"),
            OsString::from("--json"),
        ])?;
        assert!(json.contains("\"bfcache_round_trip\": true"), "{json}");
        assert!(json.contains("\"startup_us\":"), "{json}");
        Ok(())
    }

    #[test]
    fn window_args_parse_file_and_timeout() -> Result<(), String> {
        let plain = parse_window_args([OsString::from("page.html")])?;
        assert_eq!(plain.file, "page.html");
        assert_eq!(plain.timeout_ms, None);
        let spaced = parse_window_args([
            OsString::from("page.html"),
            OsString::from("--timeout-ms"),
            OsString::from("250"),
        ])?;
        assert_eq!(spaced.timeout_ms, Some(250));
        let equals = parse_window_args([
            OsString::from("--timeout-ms=2000"),
            OsString::from("page.html"),
        ])?;
        assert_eq!(equals.file, "page.html");
        assert_eq!(equals.timeout_ms, Some(2000));
        assert!(parse_window_args([OsString::from("--timeout-ms")]).is_err());
        assert!(
            parse_window_args([
                OsString::from("page.html"),
                OsString::from("--timeout-ms"),
                OsString::from("abc"),
            ])
            .is_err()
        );
        assert!(
            parse_window_args([
                OsString::from("page.html"),
                OsString::from("--timeout-ms"),
                OsString::from("-1"),
            ])
            .is_err()
        );
        assert!(
            parse_window_args([OsString::from("page.html"), OsString::from("other.html"),])
                .is_err()
        );
        assert!(parse_window_args([OsString::from("--bogus")]).is_err());
        assert!(parse_window_args([] as [OsString; 0]).is_err());
        Ok(())
    }

    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    #[test]
    fn window_refuses_honestly_off_macos() -> Result<(), String> {
        let path = temp_html("<p>hi</p>")?;
        let result = run([OsString::from("window"), path.into_os_string()]);
        assert_eq!(
            result,
            Err("native window unsupported here; use replay/headless".to_owned())
        );
        Ok(())
    }

    #[test]
    fn run_rejects_unknown_commands_and_bad_addresses() {
        assert!(run([OsString::from("nope")]).is_err());
        assert!(run([OsString::from("open")]).is_err());
        assert!(
            run([
                OsString::from("open"),
                OsString::from("https://example.com")
            ])
            .is_err()
        );
        assert!(run([OsString::from("eval")]).is_err());
        assert!(
            run([
                OsString::from("replay"),
                OsString::from("--surface"),
                OsString::from("x11"),
            ])
            .is_err()
        );
    }
}
