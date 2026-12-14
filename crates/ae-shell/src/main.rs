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
//! - `window` (macOS arm64 only) opens a real native window presenting the
//!   headless CPU raster as pixels; display-only v1 (input beyond the close
//!   button is not wired). Other platforms refuse with a typed error.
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

/// `window <file.html> [--timeout-ms N]`: render the file with the headless
/// CPU pipeline and present it in a real native window (display-only v1:
/// input beyond the close button is not wired, and resize re-presents the
/// same texture without re-rendering).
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

/// Renders `path` and presents it in a native window, returning receipt
/// lines (`window=created ...`, `frames_presented=...`, `close_reason=...`).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn run_native_window(path: &std::path::Path, timeout_ms: Option<u64>) -> Result<String, String> {
    use std::time::Duration;

    let html = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {display}: {error}", display = path.display()))?;
    let mut options = ae_shell_headless::render::RenderOptions::new(1024.0);
    options.viewport_height = 768.0;
    options.canvas_covers_viewport = true;
    options.document_dir = path.parent().map(std::path::PathBuf::from);
    let page = ae_shell_headless::render::render_html(&html, &options)
        .map_err(|error| error.to_string())?;
    // The headless pipeline's seam is a PNG; decode it back to the exact CPU
    // RGBA raster it just produced so the window presents identical pixels.
    let image = ae_codec::decode_png(&page.png).map_err(|error| error.to_string())?;
    let title = path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    let mut window = ae_appkit::Window::open(image.width(), image.height(), &title)
        .map_err(|error| error.to_string())?;
    window
        .present_rgba(image.rgba(), image.width(), image.height())
        .map_err(|error| error.to_string())?;
    let receipt = window
        .run_until_closed(timeout_ms.map(Duration::from_millis))
        .map_err(|error| error.to_string())?;
    Ok([
        format!(
            "window=created {}x{} title={title}",
            image.width(),
            image.height()
        ),
        format!("frames_presented={}", receipt.frames_presented),
        format!("close_reason={}", receipt.close_reason),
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
