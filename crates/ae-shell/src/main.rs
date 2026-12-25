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
//! - `window` (macOS arm64 only) opens a real native window with engine-built
//!   chrome (tab strip, back/forward, reload, editable address bar) above a
//!   live page: a click dispatches trusted `mousedown`/`mouseup`/`click`
//!   events and follows link activations over http(s) or file, the wheel
//!   scrolls the painted viewport, typing edits the address bar or the focused
//!   control (DEL deletes backward, Tab moves focus; no caret movement or IME
//!   yet), and a resize re-renders at the new content size. Other platforms
//!   refuse with a typed error.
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

mod perf_lab_cmd;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod window_journey;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod window_ui;

const USAGE: &str = "usage: ae-shell [open <html-file> [--headless] | demo-tabs <html-file>... | \
                     eval <expression> | snapshot <html-file> | \
                     window [<html-file|url>...] [--timeout-ms N] [--width N] [--height N] [--theme light|dark] [--script <path>] [--profile-dir <dir>] [--allow-unsandboxed-web] | \
                     replay [--surface auto|macos|wayland|headless] [--renderer <bin>] [--window] [--json] | \
                     perf-lab --url <url> [--tabs N] [--renderer <bin>] [--hold] | \
                     webdriver [--host <ip>] [--port <n>] | \
                     (--remote-debugging-port=<n> | --remote-debugging-pipe) [--remote-debugging-host=<ip>] [<url>]]";

fn main() -> ExitCode {
    ae_base::stack::declare_main_thread();
    // HOST-12: parse raster images in the OS-sandboxed `ae-decoder` child
    // when its binary is built alongside this shell.
    let sandboxed = std::env::current_exe()
        .is_ok_and(|exe| ae_shell_headless::install_sandboxed_image_decoding_near(&exe));
    if !sandboxed {
        let _ = write_stderr(
            "warning: ae-decoder is missing, so images are decoded in this process without its sandbox",
        );
    }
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

fn is_app_bundle_exe(exe: &std::path::Path) -> bool {
    let mut comps = exe.components().rev();
    let _bin = comps.next();
    let Some(macos_dir) = comps.next() else {
        return false;
    };
    let Some(contents_dir) = comps.next() else {
        return false;
    };
    let Some(bundle_dir) = comps.next() else {
        return false;
    };
    macos_dir.as_os_str() == "MacOS"
        && contents_dir.as_os_str() == "Contents"
        && bundle_dir.as_os_str().to_str().is_some_and(|name| {
            std::path::Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        })
}

fn run(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<String, String> {
    let collected: Vec<std::ffi::OsString> = args.into_iter().collect();
    if ae_shell_headless::cdp_backend::has_remote_debugging_flag(&collected) {
        return ae_shell_headless::cdp_backend::run_cdp_cli(collected);
    }
    if std::env::current_exe().is_ok_and(|exe| is_app_bundle_exe(&exe)) {
        let first = collected.first().and_then(|s| s.to_str());
        if !matches!(
            first,
            Some("open" | "demo-tabs" | "eval" | "snapshot" | "window" | "replay" | "perf-lab")
        ) {
            return command_window(collected);
        }
    }
    let mut iter = collected.into_iter();
    let Some(raw) = iter.next() else {
        return report();
    };
    let command = raw
        .into_string()
        .map_err(|_| "command is not utf-8".to_owned())?;
    match command.as_str() {
        "open" => command_open(iter),
        "demo-tabs" => command_demo_tabs(iter),
        "eval" => command_eval(iter),
        "snapshot" => command_snapshot(iter),
        "window" => command_window(iter),
        "replay" => command_replay(iter),
        "perf-lab" => perf_lab_cmd::run(iter),
        "webdriver" => ae_shell_headless::webdriver_backend::run_webdriver_cli(iter, "aux"),
        other => Err(format!("unknown command {other}\n{USAGE}")),
    }
}

/// What the address bar resolved to.
#[derive(Debug, PartialEq, Eq)]
enum Address {
    /// An HTML file on disk.
    File(PathBuf),
}

/// Resolves address-bar input for file-only commands (`open`, `demo-tabs`, `snapshot`).
///
/// A path naming a readable `.html`/`.htm` file opens it; anything else is a
/// typed error (no silent search fallback, no network fetch). `window` accepts
/// `http://`/`https://` URLs via `parse_window_target`.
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

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum WindowThemeArg {
    Light,
    Dark,
}

/// Parsed `window` arguments.
#[derive(Debug, PartialEq, Eq)]
struct WindowArgs {
    /// HTML file or URL positional arguments, as given; one tab each (empty = New Tab Page).
    files: Vec<String>,
    /// Optional run bound in milliseconds; absent means run until closed.
    timeout_ms: Option<u64>,
    /// Optional initial window width in CSS points.
    width: Option<u32>,
    /// Optional initial window height in CSS points.
    height: Option<u32>,
    /// Optional forced light/dark appearance.
    theme: Option<WindowThemeArg>,
    /// Optional native-input journey script file.
    script: Option<PathBuf>,
    /// Directory that keeps the pages' databases across browser restarts.
    profile_dir: Option<PathBuf>,
    /// Explicit opt-in required to open `http://`/`https://` URLs when the OS
    /// kernel sandbox is not enforced on this platform (Linux until HOST-05).
    allow_unsandboxed_web: bool,
}

fn take_flag_value(
    flag: &str,
    iter: &mut impl Iterator<Item = std::ffi::OsString>,
) -> Result<String, String> {
    iter.next()
        .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?
        .into_string()
        .map_err(|_| format!("{flag} value is not utf-8"))
}

fn parse_window_dim(flag: &str, value: &str) -> Result<u32, String> {
    value
        .parse::<u32>()
        .ok()
        .filter(|&n| n >= 200)
        .ok_or_else(|| format!("{flag} needs an integer >= 200, got {value:?}\n{USAGE}"))
}

fn parse_window_theme(value: &str) -> Result<WindowThemeArg, String> {
    if value.eq_ignore_ascii_case("light") {
        Ok(WindowThemeArg::Light)
    } else if value.eq_ignore_ascii_case("dark") {
        Ok(WindowThemeArg::Dark)
    } else {
        Err(format!(
            "--theme needs light or dark, got {value:?}\n{USAGE}"
        ))
    }
}

/// Parses `window [<html-file|url>...] [--timeout-ms N] [--width N] [--height N] [--theme light|dark]` arguments.
///
/// # Errors
/// An unknown flag, or a flag value that is missing or malformed.
fn parse_window_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<WindowArgs, String> {
    let mut files: Vec<String> = Vec::new();
    let mut timeout_ms: Option<u64> = None;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut theme: Option<WindowThemeArg> = None;
    let mut script: Option<PathBuf> = None;
    let mut profile_dir: Option<PathBuf> = None;
    let mut allow_unsandboxed_web = false;
    let mut iter = args.into_iter();
    while let Some(raw) = iter.next() {
        let text = raw
            .into_string()
            .map_err(|_| "argument is not utf-8".to_owned())?;
        if text == "--timeout-ms" {
            timeout_ms = Some(parse_timeout_ms(&take_flag_value(
                "--timeout-ms",
                &mut iter,
            )?)?);
        } else if let Some(value) = text.strip_prefix("--timeout-ms=") {
            timeout_ms = Some(parse_timeout_ms(value)?);
        } else if text == "--width" {
            width = Some(parse_window_dim(
                "--width",
                &take_flag_value("--width", &mut iter)?,
            )?);
        } else if let Some(value) = text.strip_prefix("--width=") {
            width = Some(parse_window_dim("--width", value)?);
        } else if text == "--height" {
            height = Some(parse_window_dim(
                "--height",
                &take_flag_value("--height", &mut iter)?,
            )?);
        } else if let Some(value) = text.strip_prefix("--height=") {
            height = Some(parse_window_dim("--height", value)?);
        } else if text == "--theme" {
            theme = Some(parse_window_theme(&take_flag_value("--theme", &mut iter)?)?);
        } else if let Some(value) = text.strip_prefix("--theme=") {
            theme = Some(parse_window_theme(value)?);
        } else if text == "--script" {
            script = Some(PathBuf::from(take_flag_value("--script", &mut iter)?));
        } else if let Some(value) = text.strip_prefix("--script=") {
            script = Some(PathBuf::from(value));
        } else if text == "--profile-dir" {
            profile_dir = Some(PathBuf::from(take_flag_value("--profile-dir", &mut iter)?));
        } else if let Some(value) = text.strip_prefix("--profile-dir=") {
            profile_dir = Some(PathBuf::from(value));
        } else if text == ALLOW_UNSANDBOXED_WEB_FLAG {
            allow_unsandboxed_web = true;
        } else if text.starts_with("-psn_") {
            // Ignore macOS LaunchServices process serial number when launched as an app.
        } else if text.starts_with('-') {
            return Err(format!("unexpected window argument {text:?}\n{USAGE}"));
        } else {
            files.push(text);
        }
    }
    Ok(WindowArgs {
        files,
        timeout_ms,
        width,
        height,
        theme,
        script,
        profile_dir,
        allow_unsandboxed_web,
    })
}

/// Explicit opt-in flag mirroring `ae_sandbox::ALLOW_UNSANDBOXED_WEB_FLAG`
/// (kept local to avoid adding a new `ae-shell` Cargo dependency in HOST-00).
const ALLOW_UNSANDBOXED_WEB_FLAG: &str = "--allow-unsandboxed-web";

/// Mirrors `ae_sandbox::is_sandbox_enforced()` until `ae-shell` links
/// `ae-sandbox` directly or HOST-05 enforces the Linux kernel sandbox.
const fn is_sandbox_enforced() -> bool {
    cfg!(target_os = "macos")
}

/// Checks whether opening web (`http://`/`https://`) URLs is permitted under
/// the current platform's sandbox enforcement state.
///
/// On platforms where the kernel sandbox is not enforced yet (Linux until
/// HOST-05), web content is refused unless `--allow-unsandboxed-web` is given.
fn check_web_sandbox_gate(
    sandbox_enforced: bool,
    has_web_target: bool,
    allow_unsandboxed_web: bool,
) -> Result<Option<&'static str>, String> {
    if sandbox_enforced {
        return Ok(None);
    }
    let notice = "WARNING: sandbox is not enforced on this platform yet (Linux namespaces, seccomp-BPF, and Landlock land in HOST-05).";
    if has_web_target && !allow_unsandboxed_web {
        return Err(format!(
            "{notice} Refusing to open http(s) web content without {ALLOW_UNSANDBOXED_WEB_FLAG}."
        ));
    }
    Ok(Some(notice))
}

fn is_web_target(input: &str) -> bool {
    let lower = input.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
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

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn parse_window_target(input: &str) -> Result<window_ui::LaunchTarget, String> {
    let lower = input.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let parsed =
            ae_url::Url::parse(input).map_err(|error| format!("invalid URL {input:?}: {error}"))?;
        return Ok(window_ui::LaunchTarget::Url(parsed.href()));
    }
    let Address::File(path) = parse_address(input)?;
    Ok(window_ui::LaunchTarget::File(path))
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn parse_window_target(input: &str) -> Result<(), String> {
    let lower = input.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let _ =
            ae_url::Url::parse(input).map_err(|error| format!("invalid URL {input:?}: {error}"))?;
        return Ok(());
    }
    let _ = parse_address(input)?;
    Ok(())
}

/// `window [<file.html|url>...] [--timeout-ms N]`: open each target as a tab in a
/// live interactive browser session and present it in a real native window,
/// re-rendering after handled input.
///
/// Spec: Aux Engine SPEC §21 (`ae-shell` headed reference browser).
///
/// # Errors
/// Bad arguments, an unreadable/non-HTML file, a render failure, or — off
/// macOS arm64 — the honest unsupported-platform message. This command never
/// pretends a text-only run presented a window.
fn command_window(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<String, String> {
    let parsed = parse_window_args(args)?;
    let has_web = parsed.files.iter().any(|target| is_web_target(target));
    if let Some(notice) =
        check_web_sandbox_gate(is_sandbox_enforced(), has_web, parsed.allow_unsandboxed_web)?
    {
        let _ = write_stderr(notice);
    }
    let mut targets = Vec::with_capacity(parsed.files.len());
    for file in &parsed.files {
        targets.push(parse_window_target(file)?);
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        use ae_shell::window_chrome::ThemeMode;
        let theme = parsed.theme.map(|t| match t {
            WindowThemeArg::Light => ThemeMode::Light,
            WindowThemeArg::Dark => ThemeMode::Dark,
        });
        let config = window_ui::WindowLaunchConfig {
            targets,
            timeout_ms: parsed.timeout_ms,
            width: parsed.width,
            height: parsed.height,
            theme,
            script: parsed.script,
            profile_dir: parsed.profile_dir,
        };
        window_ui::run(&config)
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        let _ = (
            &targets,
            parsed.timeout_ms,
            parsed.width,
            parsed.height,
            parsed.theme,
            &parsed.script,
            &parsed.profile_dir,
        );
        Err("native window unsupported here; use replay/headless".to_owned())
    }
}

/// `replay` arguments: which surface, how to launch renderers, and whether to
/// drive a real native window.
///
/// `--window` runs the canonical journey through the real `AppKit` event loop
/// (synthesized `NSEvent`s on a live `NSWindow`, `--surface macos` only) instead
/// of the synthetic replay, and emits the per-step measurements described by
/// `live_replay`. A live run whose steps do not hold prints its receipt to
/// stderr and exits nonzero, naming every failing step.
fn command_replay(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<String, String> {
    let mut surface = HostSurface::detect_or_headless(1024, 768);
    let mut renderer_override: Option<PathBuf> = None;
    let mut emit_json = false;
    let mut live_window = false;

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
            "--json" => {
                emit_json = true;
            }
            "--window" => {
                live_window = true;
            }
            other => {
                return Err(format!("unexpected replay argument {other:?}\n{USAGE}"));
            }
        }
    }
    let launcher = if let Some(bin) = renderer_override {
        ProcessLauncher::SandboxedRenderer(bin)
    } else {
        let bin = locate_renderer_binary().map_err(|err| err.to_string())?;
        ProcessLauncher::SandboxedRenderer(bin)
    };

    if live_window {
        // The live path posts synthesized `NSEvent`s into a real `NSWindow` and
        // needs a WindowServer session, so it never silently degrades to the
        // synthetic journey.
        if !matches!(surface, HostSurface::MacOS { .. }) {
            return Err(format!(
                "--window needs --surface macos; {surface:?} has no native event loop\n{USAGE}"
            ));
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            return window_ui::run_live_replay(launcher, emit_json);
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            let _ = (launcher, emit_json);
            return Err("native window unsupported here; drop --window".to_owned());
        }
    }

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
    use super::{ABI_VERSION, Address, ShellTabs, parse_address, parse_window_args, report, run};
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
        assert_eq!(text, format!("{ABI_VERSION}\nSave"));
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
            OsString::from("--json"),
        ])?;
        assert!(json.contains("\"bfcache_round_trip\": true"), "{json}");
        assert!(json.contains("\"startup_us\":"), "{json}");
        Ok(())
    }

    #[test]
    fn window_args_parse_file_and_timeout() -> Result<(), String> {
        let plain = parse_window_args([OsString::from("page.html")])?;
        assert_eq!(plain.files, vec!["page.html".to_owned()]);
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
        assert_eq!(equals.files, vec!["page.html".to_owned()]);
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
        let two = parse_window_args([OsString::from("page.html"), OsString::from("other.html")])?;
        assert_eq!(two.files.len(), 2);
        assert!(parse_window_args([OsString::from("--bogus")]).is_err());
        let profile = parse_window_args(["--profile-dir", "p"].map(OsString::from))?;
        assert_eq!(profile.profile_dir, Some("p".into()));
        let empty = parse_window_args([] as [OsString; 0])?;
        assert_eq!(empty.files, Vec::<String>::new());
        assert_eq!(empty.timeout_ms, None);
        let themed = parse_window_args([
            OsString::from("--width=420"),
            OsString::from("--height"),
            OsString::from("760"),
            OsString::from("--theme=light"),
            OsString::from("--script=journey.txt"),
            OsString::from("-psn_0_12345"),
        ])?;
        assert_eq!(themed.width, Some(420));
        assert_eq!(themed.height, Some(760));
        assert_eq!(themed.theme, Some(super::WindowThemeArg::Light));
        assert_eq!(themed.script, Some(std::path::PathBuf::from("journey.txt")));
        assert!(parse_window_args([OsString::from("--theme=sepia")]).is_err());
        assert!(parse_window_args([OsString::from("--width=50")]).is_err());
        assert!(super::is_app_bundle_exe(std::path::Path::new(
            "/Applications/Aux Engine Preview.app/Contents/MacOS/ae-shell"
        )));
        assert!(!super::is_app_bundle_exe(std::path::Path::new(
            "/Volumes/1TB/aux-engine/target-shell-ui/release/ae-shell"
        )));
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
    fn web_navigation_requires_flag_when_sandbox_not_enforced() -> Result<(), String> {
        // Enforced platform allows web content without the flag.
        assert_eq!(super::check_web_sandbox_gate(true, true, false)?, None);
        // Unenforced platform refuses web content without the flag and names it.
        let denied = super::check_web_sandbox_gate(false, true, false);
        assert!(
            denied.as_ref().is_err_and(|msg| {
                msg.contains("sandbox is not enforced")
                    && msg.contains(super::ALLOW_UNSANDBOXED_WEB_FLAG)
            }),
            "expected explicit sandbox-not-enforced refusal, got {denied:?}"
        );
        // Unenforced platform allows web content only with the explicit flag,
        // and still reports the warning notice.
        let allowed = super::check_web_sandbox_gate(false, true, true)?;
        assert!(
            allowed.is_some_and(|msg| msg.contains("sandbox is not enforced")),
            "expected sandbox warning notice, got {allowed:?}"
        );
        // Local-only targets warn without failing.
        assert!(super::check_web_sandbox_gate(false, false, false)?.is_some());
        let parsed = parse_window_args([
            OsString::from(super::ALLOW_UNSANDBOXED_WEB_FLAG),
            OsString::from("https://example.com"),
        ])?;
        assert!(parsed.allow_unsandboxed_web);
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
