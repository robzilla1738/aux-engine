//! `perf-lab` subcommand: drives this shipping multi-process browser for the
//! external measurement lab (`ae-testing` memory and cold-start gates).
//!
//! The lab process launches `ae-shell perf-lab`, reads line events from
//! stdout, and measures this process tree from outside (wall clock around the
//! spawn, PSS over `/proc/<pid>/smaps_rollup` or `footprint`). Every tab is a
//! real kernel tab: one shared [`ae_kernel::BrowserKernel`], OS-sandboxed
//! `ae-renderer` children, per-tab document fetch over the network loader,
//! and a composited first frame before the tab is reported ready.
//!
//! Stdout protocol, one flushed line per event:
//! - `perf-lab first-frame elapsed_ns=<n> surface=headless` after the first
//!   tab presents. The frame goes to an offscreen surface: this lab opens no
//!   window.
//! - `perf-lab tab-ready index=<i> renderer_pid=<p|unknown>` per tab.
//! - `perf-lab ready tabs=<n> shell_pid=<pid>` once every tab presented.
//!
//! `--tabs-per-partition <n>` gives every `n` tabs their own storage
//! partition, and so their own renderer process; without it all tabs share
//! one.
//!
//! With `--hold`, stdin then accepts one command per line:
//! - `grow` calls the page's own `window.__aePerfLabGrow` hook inside every
//!   tab's renderer (the lab fixture builds its article content there, since
//!   document markup over IPC is capped), answered by
//!   `perf-lab grown tabs=<n> built_bytes=<sum> laid_out_px=<h> repainted=<r>`,
//!   where `h` is the smallest height the built content was laid out at in any
//!   tab and `r` counts the tabs whose pixels the content changed.
//! - `check-last` scrolls every tab to its last built paragraph and back,
//!   answered by `perf-lab checked tabs=<n> last_painted=<l>`, where `l`
//!   counts the tabs whose frame showed that paragraph's text. The lab sends it
//!   after sampling memory, which the scrolling would otherwise move.
//! - `leak` opens a second copy of every tab's document, builds its content
//!   and keeps it, in partitions of its own: a browser that failed to free one
//!   document a tab. It is the lab's negative control, never on a page-driven
//!   path, answered by `perf-lab leaked tabs=<n> documents=<m>`.
//! - `exit` shuts every renderer down cleanly, answered by `perf-lab exit`.

use std::io::{BufRead as _, Write as _};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ae_base::StoragePartitionId;
use ae_embed::sdk::HostSurface;
use ae_kernel::BrowserKernel;
use ae_shell::{InteractiveBrowser, ProcessLauncher, locate_renderer_binary};
use ae_shell_headless::net_loader::{NetworkPolicy, NetworkProfile, fetch_document_with_profile};

/// Viewport of every lab tab, device pixels.
const LAB_VIEWPORT: (u32, u32) = (1024, 768);

/// First storage partition of the leaked documents, apart from every tab's.
const LEAKED_PARTITION_BASE: u64 = 1 << 32;

/// Calls the lab page's own content hook once; a page without one builds
/// nothing. One call builds at most one slice, so every renderer evaluation
/// stays inside the kernel's request deadline.
const GROW_CONTENT_JS: &str = "(window.__aePerfLabGrow ? String(window.__aePerfLabGrow()) : '0')";

/// Reads the height the built content is laid out at, forcing layout.
const LAID_OUT_HEIGHT_JS: &str =
    "String(window.__aePerfLabStore ? window.__aePerfLabStore.offsetHeight : 0)";

/// Colours the text of the built content's last paragraph and reads where it
/// ends in the document. Text, not a background: its lines differ in width, so
/// a repaint has to report many bands of damage, as real content does.
const TINT_LAST_JS: &str =
    "String(window.__aePerfLabTintLast ? window.__aePerfLabTintLast() : '0')";

/// Undoes [`TINT_LAST_JS`].
const UNTINT_JS: &str = "String(window.__aePerfLabUntint ? window.__aePerfLabUntint() : '0')";

/// The tint, as it reaches a frame.
const LAST_PARAGRAPH_RGBA: [u8; 4] = [0x01, 0x80, 0xff, 0xff];

/// Reads how much content the page wants built in total.
const GROW_TARGET_JS: &str = "String(window.__aePerfLabTarget || 0)";

struct LabArgs {
    url: String,
    tabs: usize,
    tabs_per_partition: Option<std::num::NonZeroUsize>,
    renderer: Option<PathBuf>,
    hold: bool,
}

fn parse_lab_args(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<LabArgs, String> {
    let mut url = None;
    let mut tabs = 1_usize;
    let mut tabs_per_partition = None;
    let mut renderer = None;
    let mut hold = false;
    let mut iter = args.into_iter();
    while let Some(raw) = iter.next() {
        let flag = raw
            .into_string()
            .map_err(|_| "perf-lab argument is not utf-8".to_owned())?;
        match flag.as_str() {
            "--url" => {
                url = Some(next_string(&mut iter, "--url")?);
            }
            "--tabs" => {
                let value = next_string(&mut iter, "--tabs")?;
                tabs = value
                    .parse::<usize>()
                    .map_err(|_| format!("--tabs must be a positive integer, got {value:?}"))?;
                if tabs == 0 {
                    return Err("--tabs must be at least 1".to_owned());
                }
            }
            "--tabs-per-partition" => {
                let value = next_string(&mut iter, "--tabs-per-partition")?;
                tabs_per_partition = Some(value.parse().map_err(|_| {
                    format!("--tabs-per-partition must be a positive integer, got {value:?}")
                })?);
            }
            "--renderer" => {
                renderer = Some(PathBuf::from(next_string(&mut iter, "--renderer")?));
            }
            "--hold" => {
                hold = true;
            }
            other => return Err(format!("unexpected perf-lab argument {other:?}")),
        }
    }
    Ok(LabArgs {
        url: url.ok_or("perf-lab needs --url <http(s) url>")?,
        tabs,
        tabs_per_partition,
        renderer,
        hold,
    })
}

fn next_string(
    iter: &mut impl Iterator<Item = std::ffi::OsString>,
    flag: &str,
) -> Result<String, String> {
    iter.next()
        .ok_or_else(|| format!("{flag} needs a value"))?
        .into_string()
        .map_err(|_| format!("{flag} value is not utf-8"))
}

/// Runs the `perf-lab` subcommand; the returned string is printed by `main`.
///
/// # Errors
/// Returns a diagnostic when arguments, fetch, kernel setup, tab rendering,
/// or shutdown fails.
pub(crate) fn run(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<String, String> {
    let started = Instant::now();
    let parsed = parse_lab_args(args)?;
    let renderer_binary = match parsed.renderer {
        Some(path) => path,
        None => locate_renderer_binary().map_err(|err| err.to_string())?,
    };
    let launcher = ProcessLauncher::SandboxedRenderer(renderer_binary.clone());
    let kernel = Arc::new(Mutex::new(BrowserKernel::new(renderer_binary)));
    let profile = NetworkProfile::new().map_err(|err| format!("network profile: {err}"))?;

    let session = LabSession {
        url: parsed.url,
        tabs_per_partition: parsed.tabs_per_partition,
        launcher,
        kernel,
        profile,
    };
    let mut tabs = Vec::with_capacity(parsed.tabs);
    for index in 0..parsed.tabs {
        let browser = session.open_tab(index, 1)?;
        if index == 0 {
            emit(&format!(
                "perf-lab first-frame elapsed_ns={} surface=headless",
                started.elapsed().as_nanos()
            ))?;
        }
        let root = browser.root_frame();
        let renderer_pid = browser
            .renderer_os_pid(root)
            .map_or_else(|| "unknown".to_owned(), |pid| pid.to_string());
        emit(&format!(
            "perf-lab tab-ready index={index} renderer_pid={renderer_pid}"
        ))?;
        tabs.push(browser);
    }
    emit(&format!(
        "perf-lab ready tabs={} shell_pid={}",
        tabs.len(),
        std::process::id()
    ))?;

    if parsed.hold {
        hold_loop(&session, &mut tabs)?;
    }
    for browser in tabs {
        browser.shutdown().map_err(|err| err.to_string())?;
    }
    Ok("perf-lab exit".to_owned())
}

/// What every document of the run is opened with.
struct LabSession {
    url: String,
    tabs_per_partition: Option<std::num::NonZeroUsize>,
    launcher: ProcessLauncher,
    kernel: Arc<Mutex<BrowserKernel>>,
    profile: NetworkProfile,
}

impl LabSession {
    /// Opens the document of tab `index`, its partition counted from
    /// `first_partition`.
    fn open_tab(&self, index: usize, first_partition: u64) -> Result<InteractiveBrowser, String> {
        // Each tab carries a distinct deterministic seed so a lab page that
        // builds its content builds distinct bytes per tab.
        let separator = if self.url.contains('?') { '&' } else { '?' };
        let url = format!("{}{separator}seed={}", self.url, 1_000_003 * (index + 1));
        let group = self.tabs_per_partition.map_or(0, |size| index / size.get());
        let group =
            u64::try_from(group).map_err(|_| "tab index overflows the partition id".to_owned())?;
        let partition = StoragePartitionId::new(first_partition + group);
        open_lab_tab(&url, &self.launcher, &self.kernel, partition, &self.profile)
    }
}

/// Fetches `url` through the shared network profile and opens one kernel tab
/// the way the window does, host system fonts attached where the platform can
/// list them, returning after its first frame has been composited and
/// presented.
fn open_lab_tab(
    url: &str,
    launcher: &ProcessLauncher,
    kernel: &Arc<Mutex<BrowserKernel>>,
    partition: StoragePartitionId,
    profile: &NetworkProfile,
) -> Result<InteractiveBrowser, String> {
    let fetched =
        fetch_document_with_profile(profile, url, NetworkPolicy::default().document_timeout)
            .map_err(|err| format!("fetch {url}: {err}"))?;
    let surface = HostSurface::Headless {
        width: LAB_VIEWPORT.0,
        height: LAB_VIEWPORT.1,
    };
    InteractiveBrowser::open_for_window_with_kernel(
        surface,
        launcher.clone(),
        Arc::clone(kernel),
        partition,
        &fetched.final_url,
        &fetched.html,
        None,
        LAB_VIEWPORT,
    )
    .map_err(|err| format!("open tab for {url}: {err}"))
}

/// Serves stdin commands until `exit`; see the module doc for the protocol.
fn hold_loop(session: &LabSession, tabs: &mut [InteractiveBrowser]) -> Result<(), String> {
    let mut leaked = Vec::new();
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line.map_err(|err| format!("perf-lab stdin: {err}"))?;
        match line.trim() {
            "exit" => break,
            "grow" => emit(&grow_tabs(tabs)?)?,
            "check-last" => emit(&check_last_paragraphs(tabs)?)?,
            "leak" => {
                for index in 0..tabs.len() {
                    let mut document = session.open_tab(index, LEAKED_PARTITION_BASE)?;
                    grow_tab_content(&mut document)?;
                    leaked.push(document);
                }
                emit(&format!(
                    "perf-lab leaked tabs={} documents={}",
                    tabs.len(),
                    leaked.len()
                ))?;
            }
            "" => {}
            other => return Err(format!("unknown perf-lab command {other:?}")),
        }
    }
    // `exit`, or stdin closed because the lab died: shut down cleanly.
    for document in leaked {
        document.shutdown().map_err(|err| err.to_string())?;
    }
    Ok(())
}

/// Builds every tab's content and reports, from the pixels and layout of the
/// renderers, that it is really on the page.
fn grow_tabs(tabs: &mut [InteractiveBrowser]) -> Result<String, String> {
    let mut built: u64 = 0;
    let mut laid_out: Option<u64> = None;
    let mut repainted = 0_usize;
    for browser in tabs.iter_mut() {
        let before = root_pixels(browser)?;
        built = built.saturating_add(grow_tab_content(browser)?);
        let height = eval_u64(browser, LAID_OUT_HEIGHT_JS, "content height")?;
        laid_out = Some(laid_out.map_or(height, |least| least.min(height)));
        repainted += usize::from(root_pixels(browser)? != before);
    }
    Ok(format!(
        "perf-lab grown tabs={} built_bytes={built} laid_out_px={} repainted={repainted}",
        tabs.len(),
        laid_out.unwrap_or(0)
    ))
}

/// Counts the tabs that paint their last built paragraph.
fn check_last_paragraphs(tabs: &mut [InteractiveBrowser]) -> Result<String, String> {
    let mut painted = 0_usize;
    for browser in tabs.iter_mut() {
        painted += usize::from(last_paragraph_painted(browser)?);
    }
    Ok(format!(
        "perf-lab checked tabs={} last_painted={painted}",
        tabs.len()
    ))
}

/// Whether the frame the window holds shows the text of the last built
/// paragraph, down to its last lines, once the user has scrolled to it.
fn last_paragraph_painted(browser: &mut InteractiveBrowser) -> Result<bool, String> {
    let bottom = eval_u64(browser, TINT_LAST_JS, "tint the last paragraph")?;
    if bottom == 0 {
        return Ok(false);
    }
    let bottom = i32::try_from(bottom).map_err(|_| format!("paragraph ends at {bottom} px"))?;
    let view = i32::try_from(LAB_VIEWPORT.1).map_err(|_| "viewport height".to_owned())?;
    scroll_root(browser, bottom.saturating_sub(view))?;
    let pixels = root_pixels(browser)?;
    let bottom_quarter = &pixels[pixels.len() / 4 * 3..];
    let tinted = bottom_quarter
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| **pixel == LAST_PARAGRAPH_RGBA)
        .count();
    scroll_root(browser, 0)?;
    eval_u64(browser, UNTINT_JS, "remove the tint")?;
    // A few lines of glyphs; an unpainted region has none.
    Ok(tinted > 1000)
}

/// Scrolls the page as the window's scrollbar does.
fn scroll_root(browser: &mut InteractiveBrowser, y: i32) -> Result<(), String> {
    browser
        .scroll_to(0, y)
        .map_err(|err| format!("scroll to {y}: {err}"))
}

/// The root frame's pixels as the window shows them.
fn root_pixels(browser: &mut InteractiveBrowser) -> Result<Vec<u8>, String> {
    let root = browser.root_frame();
    browser
        .frame_raster(root)
        .map(|raster| raster.pixels)
        .map_err(|err| format!("read frame pixels: {err}"))
}

/// Builds the page's whole content target in one tab, slice by slice.
fn grow_tab_content(browser: &mut InteractiveBrowser) -> Result<u64, String> {
    let root = browser.root_frame();
    let target = eval_u64(browser, GROW_TARGET_JS, "grow target")?;
    let mut built: u64 = 0;
    loop {
        let root_eval = browser
            .evaluate_in_frame(root, GROW_CONTENT_JS)
            .map_err(|err| format!("grow eval: {err}"))?;
        let now = parse_eval_u64(&root_eval, "grow")?;
        if now >= target || now <= built {
            return Ok(now);
        }
        built = now;
    }
}

/// Evaluates `expression` in the tab's root frame as a number.
fn eval_u64(browser: &mut InteractiveBrowser, expression: &str, what: &str) -> Result<u64, String> {
    let root = browser.root_frame();
    let value = browser
        .evaluate_in_frame(root, expression)
        .map_err(|err| format!("{what} eval: {err}"))?;
    parse_eval_u64(&value, what)
}

fn parse_eval_u64(value: &str, what: &str) -> Result<u64, String> {
    value
        .trim()
        .trim_matches('"')
        .parse::<u64>()
        .map_err(|_| format!("{what} eval returned {value:?}, expected a length"))
}

/// Writes one flushed protocol line so the lab's reader never waits on a
/// buffered event.
fn emit(line: &str) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}").map_err(|err| format!("perf-lab stdout: {err}"))?;
    out.flush().map_err(|err| format!("perf-lab stdout: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flags_and_rejects_bad_input() -> Result<(), String> {
        let parsed = parse_lab_args([
            std::ffi::OsString::from("--url"),
            "http://127.0.0.1:9/page".into(),
            "--tabs".into(),
            "10".into(),
            "--hold".into(),
        ])?;
        assert_eq!(parsed.url, "http://127.0.0.1:9/page");
        assert_eq!(parsed.tabs, 10);
        assert!(parsed.hold);
        assert_eq!(parsed.tabs_per_partition, None);
        let spread = parse_lab_args(
            ["--url", "http://h/p", "--tabs-per-partition", "12"].map(std::ffi::OsString::from),
        )?;
        assert_eq!(
            spread.tabs_per_partition.map(std::num::NonZeroUsize::get),
            Some(12)
        );
        assert!(
            parse_lab_args(["--tabs-per-partition", "0"].map(std::ffi::OsString::from)).is_err()
        );
        assert!(parse_lab_args([std::ffi::OsString::from("--tabs"), "0".into()]).is_err());
        assert!(parse_lab_args([std::ffi::OsString::from("--bogus")]).is_err());
        assert!(parse_lab_args(std::iter::empty()).is_err());
        Ok(())
    }
}
