//! Native macOS window: a tabbed browsing session with engine-rendered chrome.
//!
//! Spec: Aux Engine SPEC §21 (`ae-shell`: minimal headed reference browser) and
//! SPEC §1 (a headed browser requires a real native window surface).
//!
//! Layout: the window content is a chrome band ([`CHROME_HEIGHT`] CSS pixels)
//! above the page viewport. Both are rendered by the engine and composited
//! into one RGBA frame, so the window never needs a second UI toolkit:
//!
//! - the page comes from [`render_live_document`] over the active tab's live
//!   document (scripts already ran in its realm),
//! - the chrome comes from [`render_html`] over [`chrome_html`],
//! - input in the chrome band drives tabs, back/forward, reload, and an
//!   editable address bar; input below it drives the page (`click_at`,
//!   `scroll_at`, focus, typing).
//!
//! Every tab owns one [`InteractiveBrowser`] (its own partition, kernel
//! session, and site-isolated renderer), so switching tabs is a display
//! change, not a reload. Navigation reuses the browser's session history, so
//! back/forward restore from `BFCache` like the replay path.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ae_embed::sdk::HostSurface;
use ae_raster::Image;
use ae_shell::window_chrome::{
    AddressAction, CHROME_HEIGHT, CHROME_HEIGHT_PX, ChromeHit, ChromeState, ChromeTab,
    SCROLLBAR_WIDTH, SCROLLBAR_WIDTH_PX, address_action, chrome_html, hit_test,
    scrollbar_offset_for_click, scrollbar_thumb, truncate,
};
use ae_shell::{ClickNavigation, InteractiveBrowser, ProcessLauncher, locate_renderer_binary};

/// Default page viewport width for a new window.
const DEFAULT_WIDTH: u32 = 1024;
/// Default total content height (page viewport plus chrome).
const DEFAULT_HEIGHT: u32 = 768;

/// One open tab.
struct Tab {
    browser: InteractiveBrowser,
    url: String,
    /// Directory the document came from, for relative subresources.
    base_dir: Option<PathBuf>,
}

impl Tab {
    /// The tab's document title, falling back to the URL's last path segment.
    fn title(&self) -> String {
        let from_document = self
            .browser
            .with_root_document(document_title)
            .ok()
            .flatten()
            .filter(|title| !title.is_empty());
        if let Some(title) = from_document {
            return title;
        }
        let trimmed = self.url.trim_end_matches('/');
        trimmed
            .rsplit('/')
            .next()
            .filter(|segment| !segment.is_empty() && *segment != "about:blank")
            .unwrap_or("New Tab")
            .to_owned()
    }

    fn script_errors(&self) -> usize {
        self.browser.script_errors().len()
    }
}

/// Per-run counters and status, shared with the receipt.
#[derive(Debug, Default)]
struct Counters {
    refused_chars: u64,
    navigations: u64,
    navigation_failures: Vec<String>,
}

struct Session {
    tabs: Vec<Tab>,
    active: usize,
    launcher: ProcessLauncher,
    width: u32,
    page_height: u32,
    address: String,
    editing: bool,
    status: String,
    counters: Counters,
    /// Content height of the last presented frame, for scrollbar clicks.
    content_height: std::cell::Cell<f64>,
    /// Whether the last presented frame carried a running CSS animation.
    animated: std::cell::Cell<bool>,
}

impl Session {
    fn active(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn active_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    fn chrome_state(&self) -> ChromeState {
        ChromeState {
            width: f64::from(self.width),
            tabs: self
                .tabs
                .iter()
                .map(|tab| ChromeTab {
                    title: truncate(&tab.title(), 40),
                    has_error: tab.script_errors() > 0,
                })
                .collect(),
            active: self.active,
            address: self.address.clone(),
            editing: self.editing,
            status: self.status.clone(),
            can_go_back: self.active().browser.history().can_go_back(),
            can_go_forward: self.active().browser.history().can_go_forward(),
        }
    }

    /// Renders the active page at the current viewport, with its extent.
    fn page_image(&self) -> Result<ae_shell_headless::render::LiveFrame, String> {
        let tab = self.active();
        let mut options = ae_shell_headless::render::RenderOptions::new(f64::from(self.width));
        options.viewport_height = f64::from(self.page_height);
        options.canvas_covers_viewport = true;
        // A headed window is a user-facing surface: real faces, not the
        // deterministic builtins that conformance renders compare.
        options.system_fonts = true;
        options.document_dir.clone_from(&tab.base_dir);
        tab.browser
            .with_root_document(|document| {
                ae_shell_headless::render::render_live_document_view(document, &options)
            })
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())
    }

    /// Renders the chrome band.
    fn chrome_image(&self) -> Result<Image, String> {
        let html = chrome_html(&self.chrome_state());
        let mut options = ae_shell_headless::render::RenderOptions::new(f64::from(self.width));
        options.viewport_height = CHROME_HEIGHT;
        options.canvas_covers_viewport = true;
        options.system_fonts = true;
        let page = ae_shell_headless::render::render_html(&html, &options)
            .map_err(|error| format!("chrome render failed: {error}"))?;
        let image = ae_codec::decode_png(&page.png)
            .map_err(|error| format!("chrome decode failed: {error}"))?;
        Image::new(image.width(), image.height(), image.rgba().to_vec())
            .map_err(|error| error.to_string())
    }

    /// Renders page and chrome, composites them, paints the scrollbar, and
    /// presents one frame.
    fn present(&self, window: &mut ae_appkit::Window) -> Result<(), String> {
        let page = self.page_image()?;
        self.content_height.set(page.content_height);
        self.animated.set(page.has_active_animations);
        let chrome = self.chrome_image()?;
        let mut frame = composite(&page.image, &chrome, self.width)?;
        paint_scrollbar(&mut frame, f64::from(self.page_height), &page);
        window
            .present_rgba(&frame.pixels, frame.width, frame.height)
            .map_err(|error| error.to_string())
    }

    fn set_active(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.active = index;
            self.address = self.tabs[index].url.clone();
            self.editing = false;
            self.status.clear();
        }
    }

    fn open_blank_tab(&mut self, window: &mut ae_appkit::Window) -> Result<(), String> {
        let browser = new_browser(
            &self.launcher,
            "about:blank",
            "<!doctype html><html><body></body></html>",
            None,
            self.width,
            self.page_height,
        )?;
        self.tabs.push(Tab {
            browser,
            url: "about:blank".to_owned(),
            base_dir: None,
        });
        self.active = self.tabs.len().saturating_sub(1);
        self.address.clear();
        self.editing = true;
        self.status.clear();
        self.present(window)
    }

    fn close_tab(&mut self, index: usize) {
        if self.tabs.len() <= 1 || index >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(index);
        let _ = tab.browser.shutdown();
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        self.address = self.active().url.clone();
        self.editing = false;
    }

    /// Navigates the active tab to `url` and refreshes its cached URL.
    fn navigate_active(&mut self, url: &str) -> Result<(), String> {
        self.navigate_active_to(ClickNavigation::Load(url.to_owned()))
    }

    /// Performs one activation navigation (link, form GET, or form POST).
    fn navigate_active_to(&mut self, navigation: ClickNavigation) -> Result<(), String> {
        let tab = self.active_mut();
        tab.browser
            .navigate(navigation)
            .map_err(|error| error.to_string())?;
        tab.url = tab.browser.current_url();
        tab.base_dir = base_dir_for_url(&tab.url);
        self.counters.navigations = self.counters.navigations.saturating_add(1);
        self.address = self.active().url.clone();
        Ok(())
    }

    fn commit_address(&mut self, window: &mut ae_appkit::Window) -> Result<(), String> {
        match address_action(&self.address) {
            AddressAction::Navigate(url) => {
                if let Err(error) = self.navigate_active(&url) {
                    self.status = truncate(&error, 90);
                    self.counters.navigation_failures.push(error);
                } else {
                    self.editing = false;
                    self.status.clear();
                }
            }
            AddressAction::Refuse(reason) => self.status = reason,
        }
        self.present(window)
    }

    fn go_back(&mut self, window: &mut ae_appkit::Window) -> Result<(), String> {
        let tab = self.active_mut();
        match tab.browser.go_back() {
            Ok(_) => {
                tab.url = tab.browser.current_url();
                self.address = tab.url.clone();
                self.status.clear();
            }
            Err(error) => self.status = truncate(&format!("back: {error}"), 90),
        }
        self.present(window)
    }

    fn go_forward(&mut self, window: &mut ae_appkit::Window) -> Result<(), String> {
        let tab = self.active_mut();
        match tab.browser.go_forward() {
            Ok(_) => {
                tab.url = tab.browser.current_url();
                self.address = tab.url.clone();
                self.status.clear();
            }
            Err(error) => self.status = truncate(&format!("forward: {error}"), 90),
        }
        self.present(window)
    }

    fn reload(&mut self, window: &mut ae_appkit::Window) -> Result<(), String> {
        let url = self.active().url.clone();
        if url.starts_with("about:") {
            return self.present(window);
        }
        if let Err(error) = self.navigate_active(&url) {
            self.status = truncate(&format!("reload: {error}"), 90);
        }
        self.present(window)
    }

    /// Routes one chrome-band click.
    fn chrome_click(
        &mut self,
        x: f64,
        y: f64,
        window: &mut ae_appkit::Window,
    ) -> Result<(), String> {
        match hit_test(f64::from(self.width), x, y, self.tabs.len(), self.active) {
            Some(ChromeHit::Tab(index)) => {
                self.set_active(index);
                self.present(window)
            }
            Some(ChromeHit::CloseTab(index)) => {
                self.close_tab(index);
                self.present(window)
            }
            Some(ChromeHit::NewTab) => self.open_blank_tab(window),
            Some(ChromeHit::Back) => {
                if self.active().browser.history().can_go_back() {
                    self.go_back(window)
                } else {
                    "no back entry".clone_into(&mut self.status);
                    self.present(window)
                }
            }
            Some(ChromeHit::Forward) => {
                if self.active().browser.history().can_go_forward() {
                    self.go_forward(window)
                } else {
                    "no forward entry".clone_into(&mut self.status);
                    self.present(window)
                }
            }
            Some(ChromeHit::Reload) => self.reload(window),
            Some(ChromeHit::Address) => {
                self.editing = true;
                self.status.clear();
                self.present(window)
            }
            None => Ok(()),
        }
    }

    /// Routes one page click (window coordinates, chrome removed).
    fn page_click(&mut self, x: f32, y: f32, window: &mut ae_appkit::Window) -> Result<(), String> {
        if self.editing {
            self.editing = false;
            self.address = self.active().url.clone();
        }
        if f64::from(x) >= f64::from(self.width) - SCROLLBAR_WIDTH {
            // A click in the scrollbar columns jumps to the proportional
            // position; the page underneath does not see it.
            let content = self.content_height.get();
            if let Some(offset) =
                scrollbar_offset_for_click(f64::from(self.page_height), content, f64::from(y))
            {
                #[allow(clippy::cast_possible_truncation)]
                let offset = offset.round() as i32;
                self.active_mut()
                    .browser
                    .scroll_to(0, offset)
                    .map_err(|error| error.to_string())?;
            }
            return self.present(window);
        }
        let outcome = self
            .active_mut()
            .browser
            .click_at(x, y)
            .map_err(|error| error.to_string())?;
        if let Some(navigation) = outcome.navigation {
            if let Err(error) = self.navigate_active_to(navigation) {
                self.status = truncate(&error, 90);
                self.counters.navigation_failures.push(error);
            } else {
                self.status.clear();
            }
        }
        self.present(window)
    }

    /// Applies one key-down to the address bar or the page.
    fn key_down(&mut self, text: &str, window: &mut ae_appkit::Window) -> Result<(), String> {
        if self.editing {
            for ch in text.chars() {
                match ch {
                    '\r' | '\n' => return self.commit_address(window),
                    '\u{1b}' => {
                        self.editing = false;
                        self.address = self.active().url.clone();
                        return self.present(window);
                    }
                    '\u{7f}' | '\u{8}' => {
                        self.address.pop();
                    }
                    control if control.is_control() => {
                        self.counters.refused_chars = self.counters.refused_chars.saturating_add(1);
                    }
                    printable => self.address.push(printable),
                }
            }
            return self.present(window);
        }
        let mut consume = false;
        for ch in text.chars() {
            match ch {
                '\u{7f}' | '\u{8}' => {
                    consume = true;
                    if let Err(error) = self.active_mut().browser.backspace_in_focused() {
                        self.status = truncate(&error.to_string(), 90);
                    }
                }
                '\t' => {
                    consume = true;
                    if let Err(error) = self.active_mut().browser.focus_next() {
                        self.status = truncate(&error.to_string(), 90);
                    }
                }
                '\r' | '\n' => {
                    consume = true;
                    self.submit_enter();
                }
                _ => {}
            }
        }
        let printable = ae_shell::printable_key_text(text);
        if !printable.is_empty()
            && let Err(error) = self.active_mut().browser.type_into_focused(&printable)
        {
            self.status = truncate(&error.to_string(), 90);
        }
        if consume || !printable.is_empty() {
            return self.present(window);
        }
        Ok(())
    }

    /// Runs implicit submission for Enter in the focused field.
    fn submit_enter(&mut self) {
        let navigation = self
            .active_mut()
            .browser
            .submit_focused_form()
            .ok()
            .flatten();
        if let Some(navigation) = navigation
            && let Err(error) = self.navigate_active_to(navigation)
        {
            self.status = truncate(&error, 90);
            self.counters.navigation_failures.push(error);
        }
    }

    fn resize(
        &mut self,
        width: u32,
        height: u32,
        window: &mut ae_appkit::Window,
    ) -> Result<(), String> {
        self.width = width;
        self.page_height = height.saturating_sub(CHROME_HEIGHT_PX).max(1);
        let (width, height) = (self.width, self.page_height);
        self.active_mut()
            .browser
            .resize_root_frame(width, height)
            .map_err(|error| error.to_string())?;
        self.present(window)
    }
}

/// Paints the page scrollbar over the composited frame's page area.
fn paint_scrollbar(
    frame: &mut Image,
    viewport_height: f64,
    page: &ae_shell_headless::render::LiveFrame,
) {
    let Some((thumb_top, thumb_height)) = scrollbar_thumb(
        viewport_height,
        page.content_height,
        f64::from(page.scroll.1),
    ) else {
        return;
    };
    let Some(width) = std::num::NonZeroU32::new(frame.width) else {
        return;
    };
    let left = width.get().saturating_sub(SCROLLBAR_WIDTH_PX);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let chrome_rows = CHROME_HEIGHT_PX;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let top = chrome_rows.saturating_add(thumb_top.max(0.0) as u32);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let height = thumb_height.max(1.0) as u32;
    // Track: a light translucent strip down the page area.
    for y in chrome_rows..frame.height {
        for x in left..frame.width {
            blend_pixel(frame, x, y, [232, 232, 232, 120]);
        }
    }
    // Thumb: a darker grip over the track.
    for y in top..top.saturating_add(height).min(frame.height) {
        for x in left..frame.width {
            blend_pixel(frame, x, y, [104, 104, 104, 220]);
        }
    }
}

/// Alpha-composites `color` over one frame pixel.
fn blend_pixel(frame: &mut Image, x: u32, y: u32, color: [u8; 4]) {
    if x >= frame.width || y >= frame.height {
        return;
    }
    let index = (usize::try_from(y).unwrap_or(0) * usize::try_from(frame.width).unwrap_or(0)
        + usize::try_from(x).unwrap_or(0))
    .saturating_mul(4);
    let Some(chunk) = frame.pixels.get_mut(index..index.saturating_add(4)) else {
        return;
    };
    let destination = [chunk[0], chunk[1], chunk[2], chunk[3]];
    let source_alpha = f64::from(color[3]) / 255.0;
    let destination_alpha = f64::from(destination[3]) / 255.0;
    let out_alpha = source_alpha + destination_alpha * (1.0 - source_alpha);
    if out_alpha <= 0.0 {
        chunk.fill(0);
        return;
    }
    for channel in 0..3 {
        let source = f64::from(color[channel]) / 255.0;
        let below = f64::from(destination[channel]) / 255.0;
        let value =
            (source * source_alpha + below * destination_alpha * (1.0 - source_alpha)) / out_alpha;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let encoded = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        chunk[channel] = encoded;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let alpha = (out_alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    chunk[3] = alpha;
}

/// Composites `page` below `chrome` into one `width`-wide frame.
///
/// # Errors
/// A source image is not the expected width or the chrome does not cover its
/// band.
fn composite(page: &Image, chrome: &Image, width: u32) -> Result<Image, String> {
    let chrome_height = CHROME_HEIGHT_PX;
    if page.width != width || chrome.width != width {
        return Err(format!(
            "frame width mismatch: page {}, chrome {}, window {width}",
            page.width, chrome.width
        ));
    }
    if chrome.height < chrome_height {
        return Err(format!(
            "chrome is {} rows, expected {chrome_height}",
            chrome.height
        ));
    }
    let total_height = chrome_height.saturating_add(page.height);
    let mut pixels =
        vec![
            0_u8;
            usize::try_from(width).unwrap_or(0) * usize::try_from(total_height).unwrap_or(0) * 4
        ];
    let row_bytes = usize::try_from(width).unwrap_or(0) * 4;
    let chrome_rows = usize::try_from(chrome_height).unwrap_or(0);
    for row in 0..chrome_rows.min(usize::try_from(chrome.height).unwrap_or(0)) {
        let start = row * row_bytes;
        pixels[start..start + row_bytes].copy_from_slice(&chrome.pixels[start..start + row_bytes]);
    }
    let page_rows = usize::try_from(page.height).unwrap_or(0);
    for row in 0..page_rows {
        let source = row * row_bytes;
        let destination = (chrome_rows + row) * row_bytes;
        if destination + row_bytes > pixels.len() {
            break;
        }
        pixels[destination..destination + row_bytes]
            .copy_from_slice(&page.pixels[source..source + row_bytes]);
    }
    Image::new(width, total_height, pixels).map_err(|error| error.to_string())
}

/// The document's `<title>` text, if any.
fn document_title(document: &ae_dom::Document) -> Option<String> {
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot).ok()? == 1 && document.element_local_name(slot).ok()? == "title"
        {
            return document.text_content(slot).ok();
        }
        let mut child = document.first_child(slot).ok()?;
        while let Some(node) = child {
            stack.push(node);
            child = document.next_sibling(node).ok()?;
        }
    }
    None
}

/// The document directory for a `file:` URL, if it names one.
fn base_dir_for_url(url: &str) -> Option<PathBuf> {
    let parsed = ae_url::Url::parse(url).ok()?;
    if parsed.protocol() != "file:" {
        return None;
    }
    let decoded = ae_url::percent_decode_str(parsed.pathname().trim_start_matches('/'));
    Path::new(&format!("/{decoded}"))
        .parent()
        .map(Path::to_path_buf)
}

/// Opens one browser session for a document.
fn new_browser(
    launcher: &ProcessLauncher,
    url: &str,
    html: &str,
    base_dir: Option<PathBuf>,
    width: u32,
    page_height: u32,
) -> Result<InteractiveBrowser, String> {
    let mut browser = InteractiveBrowser::open_with_base(
        HostSurface::MacOS { layer_id: 0 },
        launcher.clone(),
        url,
        html,
        base_dir,
    )
    .map_err(|error| error.to_string())?;
    // `HostSurface::MacOS` has no intrinsic size, so the session's viewport is
    // set explicitly to match the page area the chrome leaves.
    browser
        .resize_root_frame(width, page_height)
        .map_err(|error| error.to_string())?;
    Ok(browser)
}

/// Opens one tab per path, each with its own site-isolated browser session.
fn open_initial_tabs(
    paths: &[PathBuf],
    launcher: &ProcessLauncher,
    page_height: u32,
) -> Result<Vec<Tab>, String> {
    let mut tabs = Vec::with_capacity(paths.len());
    for path in paths {
        let html = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let url = format!("file://{}", path.display());
        let base_dir = path.parent().map(Path::to_path_buf);
        let browser = new_browser(
            launcher,
            &url,
            &html,
            base_dir.clone(),
            DEFAULT_WIDTH,
            page_height,
        )?;
        tabs.push(Tab {
            browser,
            url,
            base_dir,
        });
    }
    Ok(tabs)
}

/// Coalesced wheel state: pointer point and accumulated deltas, in page
/// (chrome-removed) CSS pixels. `None` means nothing is pending.
type PendingScroll = std::rc::Rc<std::cell::Cell<Option<(f32, f32, f32, f32)>>>;

/// Runs the tabbed window until the user closes it or `timeout_ms` elapses.
///
/// # Errors
/// A missing renderer binary, unreadable document, window creation failure, or
/// the first render/present failing.
pub(crate) fn run(paths: &[PathBuf], timeout_ms: Option<u64>) -> Result<String, String> {
    if paths.is_empty() {
        return Err("window needs at least one .html file".to_owned());
    }
    let launcher = ProcessLauncher::SandboxedRenderer(
        locate_renderer_binary().map_err(|error| error.to_string())?,
    );
    let content_height = DEFAULT_HEIGHT;
    let page_height = content_height.saturating_sub(CHROME_HEIGHT_PX).max(1);
    let tabs = open_initial_tabs(paths, &launcher, page_height)?;
    pump_window(tabs, launcher, page_height, content_height, timeout_ms)
}

/// Opens the native window for `tabs` and pumps it until close or timeout.
fn pump_window(
    tabs: Vec<Tab>,
    launcher: ProcessLauncher,
    page_height: u32,
    content_height: u32,
    timeout_ms: Option<u64>,
) -> Result<String, String> {
    let session = std::rc::Rc::new(std::cell::RefCell::new(Session {
        address: tabs[0].url.clone(),
        tabs,
        active: 0,
        launcher,
        width: DEFAULT_WIDTH,
        page_height,
        editing: false,
        status: String::new(),
        counters: Counters::default(),
        content_height: std::cell::Cell::new(0.0),
        animated: std::cell::Cell::new(false),
    }));
    let title = session.borrow().active().title();
    let mut window = ae_appkit::Window::open(DEFAULT_WIDTH, content_height, &title)
        .map_err(|error| error.to_string())?;
    session.borrow().present(&mut window)?;
    let backing_scale = window
        .backing_scale_factor()
        .map_err(|error| error.to_string())?;

    // Wheel events are coalesced: the handler only accumulates deltas, and the
    // idle tick applies them with one scroll and one repaint per pump slice.
    let pending_scroll: PendingScroll = std::rc::Rc::new(std::cell::Cell::new(None));
    let error: std::rc::Rc<std::cell::RefCell<Option<String>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));
    let started = std::time::Instant::now();

    // The handler presents re-renders through a cloned window handle; the
    // pump never holds the platform borrow across a handler call.
    let mut handle = window.clone();
    let handler_session = std::rc::Rc::clone(&session);
    let handler_scroll = std::rc::Rc::clone(&pending_scroll);
    let handler_error = std::rc::Rc::clone(&error);
    let mut handler = move |event: ae_appkit::WindowEvent| {
        let Ok(mut session) = handler_session.try_borrow_mut() else {
            return;
        };
        if let Err(problem) = handle_event(&mut session, event, &mut handle, &handler_scroll)
            && let Ok(mut slot) = handler_error.try_borrow_mut()
            && slot.is_none()
        {
            *slot = Some(problem);
        }
    };

    // The idle tick runs page timers and animation-frame callbacks, applies
    // coalesced scrolling, and repaints once per slice when anything moved.
    let mut idle_handle = window.clone();
    let idle_session = std::rc::Rc::clone(&session);
    let idle_scroll = std::rc::Rc::clone(&pending_scroll);
    let idle_error = std::rc::Rc::clone(&error);
    let mut idle = move || {
        let Ok(mut session) = idle_session.try_borrow_mut() else {
            return;
        };
        if let Err(problem) = idle_tick(&mut session, &mut idle_handle, started, &idle_scroll)
            && let Ok(mut slot) = idle_error.try_borrow_mut()
            && slot.is_none()
        {
            *slot = Some(problem);
        }
    };
    let pump_receipt = window
        .run_until_closed_with_idle(
            timeout_ms.map(Duration::from_millis),
            &mut handler,
            &mut idle,
        )
        .map_err(|error| error.to_string())?;
    let pending = error.try_borrow().ok().and_then(|slot| slot.clone());
    if let Some(problem) = pending {
        return Err(format!("window input failed: {problem}"));
    }
    let session = session.borrow();
    Ok(receipt(
        &session,
        &receipt_data(content_height, title, backing_scale, &pump_receipt),
    ))
}

/// Routes one classified window event to the session.
fn handle_event(
    session: &mut Session,
    event: ae_appkit::WindowEvent,
    handle: &mut ae_appkit::Window,
    pending_scroll: &PendingScroll,
) -> Result<(), String> {
    match event {
        ae_appkit::WindowEvent::MouseDown { point } => {
            let (x, y) = ae_appkit::content_point_to_css(
                point,
                f64::from(session.page_height + CHROME_HEIGHT_PX),
            );
            if y < CHROME_HEIGHT {
                session.chrome_click(x, y, handle)
            } else {
                #[allow(clippy::cast_possible_truncation)]
                session.page_click(x as f32, (y - CHROME_HEIGHT) as f32, handle)
            }
        }
        ae_appkit::WindowEvent::ScrollWheel { point, dx, dy } => {
            let (x, y) = ae_appkit::content_point_to_css(
                point,
                f64::from(session.page_height + CHROME_HEIGHT_PX),
            );
            if y < CHROME_HEIGHT {
                return Ok(());
            }
            #[allow(clippy::cast_possible_truncation)]
            let (x, y) = (x as f32, (y - CHROME_HEIGHT) as f32);
            #[allow(clippy::cast_possible_truncation)]
            let (delta_x, delta_y) = (-dx as f32, -dy as f32);
            let (_, _, acc_x, acc_y) = pending_scroll.get().unwrap_or((x, y, 0.0, 0.0));
            pending_scroll.set(Some((x, y, acc_x + delta_x, acc_y + delta_y)));
            Ok(())
        }
        ae_appkit::WindowEvent::KeyDown { text } => session.key_down(&text, handle),
        ae_appkit::WindowEvent::Resized { content_pts } => {
            let (w, h) = (pts_to_u32(content_pts.0), pts_to_u32(content_pts.1));
            session.resize(w, h, handle)
        }
        ae_appkit::WindowEvent::MouseUp { .. } => Ok(()),
    }
}

/// Runs one idle tick: page timers and animation frames, coalesced scrolling,
/// and one repaint when anything moved or an animation is live.
fn idle_tick(
    session: &mut Session,
    handle: &mut ae_appkit::Window,
    started: std::time::Instant,
    pending_scroll: &PendingScroll,
) -> Result<(), String> {
    let now_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    let ticked = session.active_mut().browser.tick(now_ms).unwrap_or(false);
    let mut scrolled = false;
    if let Some((x, y, dx, dy)) = pending_scroll.take()
        && (dx != 0.0 || dy != 0.0)
    {
        scrolled = session.active_mut().browser.scroll_at(x, y, dx, dy).is_ok();
    }
    if ticked || scrolled || session.animated.get() {
        session.present(handle)?;
    }
    Ok(())
}

/// Values the receipt needs from the run.
struct ReceiptData {
    content_height: u32,
    title: String,
    backing_scale: f64,
    frames_presented: u64,
    close_reason: String,
    events_handled: u64,
    clicks: u64,
    keys: u64,
    resizes: u64,
}

fn receipt_data(
    content_height: u32,
    title: String,
    backing_scale: f64,
    receipt: &ae_appkit::Receipt,
) -> ReceiptData {
    ReceiptData {
        content_height,
        title,
        backing_scale,
        frames_presented: receipt.frames_presented,
        close_reason: receipt.close_reason.to_string(),
        events_handled: receipt.events_handled,
        clicks: receipt.clicks,
        keys: receipt.keys,
        resizes: receipt.resizes,
    }
}

/// Formats the run receipt.
fn receipt(session: &Session, data: &ReceiptData) -> String {
    let failures = session
        .counters
        .navigation_failures
        .last()
        .map_or_else(String::new, |failure| truncate(failure, 120));
    let scripts: usize = session
        .tabs
        .iter()
        .map(|tab| tab.browser.scripts_executed())
        .sum();
    let script_errors: usize = session.tabs.iter().map(Tab::script_errors).sum();
    [
        format!(
            "window=created {DEFAULT_WIDTH}x{} title={} chrome={CHROME_HEIGHT}",
            data.content_height, data.title
        ),
        format!("tabs={}", session.tabs.len()),
        format!("frames_presented={}", data.frames_presented),
        format!("close_reason={}", data.close_reason),
        format!("events_handled={}", data.events_handled),
        format!("clicks={}", data.clicks),
        format!("keys={}", data.keys),
        format!("resizes={}", data.resizes),
        format!("typed_refused={}", session.counters.refused_chars),
        format!("navigations={}", session.counters.navigations),
        format!("navigation_failure={failures}"),
        format!("scripts_executed={scripts}"),
        format!("script_errors={script_errors}"),
        format!("backing_scale={}", data.backing_scale),
    ]
    .join("\n")
}

/// Rounds a window content extent in points to a positive pixel count.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn pts_to_u32(value: f64) -> u32 {
    if !value.is_finite() {
        return 1;
    }
    (value.round().clamp(1.0, 16_384.0) as u32).max(1)
}

#[cfg(test)]
mod tests {
    use super::{CHROME_HEIGHT_PX, composite, document_title, paint_scrollbar};
    use ae_raster::Image;
    use ae_shell_headless::render::LiveFrame;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn image(width: u32, height: u32, color: [u8; 4]) -> TestResult2<Image> {
        let pixels_len =
            usize::try_from(width).unwrap_or(0) * usize::try_from(height).unwrap_or(0) * 4;
        let mut pixels = Vec::with_capacity(pixels_len);
        for _ in 0..width * height {
            pixels.extend_from_slice(&color);
        }
        Ok(Image::new(width, height, pixels)?)
    }

    type TestResult2<T> = Result<T, Box<dyn std::error::Error>>;

    #[test]
    fn composite_places_chrome_above_the_page() -> TestResult {
        let page = image(4, 6, [10, 20, 30, 255])?;
        let chrome = image(4, CHROME_HEIGHT_PX, [200, 0, 0, 255])?;
        let frame = composite(&page, &chrome, 4)?;
        assert_eq!((frame.width, frame.height), (4, CHROME_HEIGHT_PX + 6));
        assert_eq!(frame.pixel(0, 0), Some([200, 0, 0, 255]));
        assert_eq!(frame.pixel(0, CHROME_HEIGHT_PX - 1), Some([200, 0, 0, 255]));
        assert_eq!(frame.pixel(0, CHROME_HEIGHT_PX), Some([10, 20, 30, 255]));
        assert_eq!(
            frame.pixel(0, CHROME_HEIGHT_PX + 5),
            Some([10, 20, 30, 255])
        );
        Ok(())
    }

    #[test]
    fn composite_rejects_mismatched_widths() -> TestResult {
        let page = image(4, 6, [0, 0, 0, 255])?;
        let chrome = image(5, CHROME_HEIGHT_PX, [0, 0, 0, 255])?;
        assert!(composite(&page, &chrome, 4).is_err());
        Ok(())
    }

    #[test]
    fn scrollbar_paints_only_when_the_document_overflows() -> TestResult {
        let page = image(40, 100, [255, 255, 255, 255])?;
        let chrome = image(40, CHROME_HEIGHT_PX, [220, 220, 220, 255])?;
        let mut frame = composite(&page, &chrome, 40)?;
        let scrolled = LiveFrame {
            image: image(40, 100, [255, 255, 255, 255])?,
            content_height: 400.0,
            scroll: (0, 50),
            has_active_animations: false,
        };
        paint_scrollbar(&mut frame, 100.0, &scrolled);
        // The rightmost column is the darker thumb/track, the rest stays white.
        let thumb = frame
            .pixel(39, CHROME_HEIGHT_PX + 20)
            .unwrap_or([255, 255, 255, 255]);
        assert!(thumb[0] < 250, "scrollbar overlay changes the right column");
        let body = frame
            .pixel(10, CHROME_HEIGHT_PX + 60)
            .unwrap_or([255, 255, 255, 255]);
        assert_eq!(body, [255, 255, 255, 255]);

        // A fitting document leaves every page pixel untouched.
        let mut fitted = composite(&image(40, 100, [255, 255, 255, 255])?, &chrome, 40)?;
        let fitting = LiveFrame {
            image: image(40, 100, [255, 255, 255, 255])?,
            content_height: 80.0,
            scroll: (0, 0),
            has_active_animations: false,
        };
        paint_scrollbar(&mut fitted, 100.0, &fitting);
        assert_eq!(
            fitted.pixel(39, CHROME_HEIGHT_PX + 20),
            Some([255, 255, 255, 255])
        );
        Ok(())
    }

    #[test]
    fn document_title_reads_the_title_element() -> TestResult {
        let mut document = ae_dom::Document::new()?;
        document.set_document_html(
            "<!doctype html><html><head><title> Hello </title></head><body></body></html>",
        )?;
        assert_eq!(document_title(&document).as_deref(), Some(" Hello "));
        document.set_document_html("<!doctype html><html><body>no title</body></html>")?;
        assert_eq!(document_title(&document), None);
        Ok(())
    }
}
