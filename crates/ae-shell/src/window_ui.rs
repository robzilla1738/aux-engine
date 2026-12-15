//! Native macOS browser window ("Aux Engine Preview"): integrated titlebar
//! tabs, vector chrome, light/dark appearance, 2x Retina rendering, shortcuts,
//! find-in-page, zoom, OS clipboard, New Tab Page, and crash/error recovery.
//!
//! Spec: Aux Engine SPEC §21 (`ae-shell`: headed reference browser) and SPEC §1.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use ae_appkit::{Appearance, EventDisposition, KeyCode, Modifiers, MouseButton, RichEvent, Window};
use ae_base::NodeSlot;
use ae_embed::sdk::HostSurface;
use ae_raster::Image;
use ae_shell::clipboard;
use ae_shell::window_chrome::{
    CHROME_HEIGHT, ChromeHit, ChromeState, ChromeTab, FindBarState, OmniboxAction,
    OmniboxEditState, SecurityKind, ThemeMode, about_page_html, badge_char_for_url,
    chrome_html_scaled, compute_tab_strip_layout, crash_page_html, error_page_html, hit_test_state,
    new_tab_html, paint_chrome_overlays, paint_overlay_scrollbar, resolve_omnibox_input,
    scrollbar_offset_for_click, truncate,
};
use ae_shell::{ClickNavigation, InteractiveBrowser, ProcessLauncher, locate_renderer_binary};
use ae_shell_headless::render::SharedSubresourceCache;

const DEFAULT_WIDTH: u32 = 1120;
const DEFAULT_HEIGHT: u32 = 760;
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const BUILD_COMMIT: &str = match option_env!("AE_BUILD_COMMIT") {
    Some(commit) => commit,
    None => "preview",
};
const MAX_CLOSED_TABS: usize = 16;

/// Initial tab target passed on the CLI or from app launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LaunchTarget {
    File(PathBuf),
    Url(String),
    NewTab,
}

/// Configuration for [`run`].
#[derive(Debug, Clone, Default)]
pub(crate) struct WindowLaunchConfig {
    pub(crate) targets: Vec<LaunchTarget>,
    pub(crate) timeout_ms: Option<u64>,
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
    pub(crate) theme: Option<ThemeMode>,
}

#[derive(Debug, Clone)]
struct ClosedTab {
    url: String,
    base_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct CachedPage {
    frame: ae_shell_headless::render::LiveFrame,
    zoom_percent: u32,
    width: u32,
    page_height: u32,
    dpr_bits: u64,
}

struct Tab {
    browser: InteractiveBrowser,
    url: String,
    /// Original URL requested when showing an error/crash page (`Reload` target).
    pending_reload_url: Option<String>,
    base_dir: Option<PathBuf>,
    loading: bool,
    crashed: bool,
    zoom_percent: u32,
    cached_page: Option<CachedPage>,
    subresource_cache: SharedSubresourceCache,
}

impl Tab {
    fn title(&self) -> String {
        if self.crashed {
            return "Tab Crashed".to_owned();
        }
        let from_document = self
            .browser
            .with_root_document(document_title)
            .ok()
            .flatten()
            .map(|t| t.trim().to_owned())
            .filter(|title| !title.is_empty());
        if let Some(title) = from_document {
            return title;
        }
        if self.url == "about:newtab" {
            return "New Tab".to_owned();
        }
        if self.url == "about:aux" {
            return "About Aux Engine".to_owned();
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

    fn invalidate_cache(&mut self) {
        self.cached_page = None;
    }
}

#[derive(Debug, Default)]
struct Counters {
    refused_chars: u64,
    navigations: u64,
    navigation_failures: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
struct TabDrag {
    index: usize,
    start_x: f64,
    moved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum InputFocus {
    #[default]
    Page,
    Omnibox,
    FindBar,
}

#[derive(Debug, Clone)]
struct CachedChrome {
    state: ChromeState,
    dpr_bits: u64,
    image: Image,
}

#[derive(Debug, Default)]
struct FindMatches {
    hits: Vec<(NodeSlot, u32, u32)>,
    current: usize,
}

struct Session {
    tabs: Vec<Tab>,
    closed_tabs: Vec<ClosedTab>,
    active: usize,
    tab_scroll: usize,
    hovered: Option<ChromeHit>,
    dragging_tab: Option<TabDrag>,
    launcher: ProcessLauncher,
    width: u32,
    height: u32,
    dpr: f64,
    theme: ThemeMode,
    theme_locked: bool,
    focus: InputFocus,
    omnibox: OmniboxEditState,
    find_open: bool,
    find_query: String,
    find_matches: FindMatches,
    status: String,
    loading_progress: Option<f64>,
    spinner_phase: f32,
    counters: Counters,
    cached_chrome: Option<CachedChrome>,
    content_height: Cell<f64>,
    animated: Cell<bool>,
    last_anim_present: Instant,
    last_window_title: String,
    /// Set by `Cmd+Q` / closing last tab.
    should_close: bool,
}

impl Session {
    fn active(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn active_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    fn chrome_height_pts(&self) -> f64 {
        if self.find_open {
            CHROME_HEIGHT + ae_shell::window_chrome::FIND_BAR_HEIGHT
        } else {
            CHROME_HEIGHT
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn chrome_height_px_pts(&self) -> u32 {
        self.chrome_height_pts().round() as u32
    }

    fn page_height_pts(&self) -> u32 {
        self.height
            .saturating_sub(self.chrome_height_px_pts())
            .max(1)
    }

    fn chrome_state(&self) -> ChromeState {
        let active_tab = self.active();
        let editing = self.focus == InputFocus::Omnibox;
        let display_address = if editing {
            self.omnibox.text.clone()
        } else if active_tab.url == "about:newtab" {
            String::new()
        } else {
            active_tab.url.clone()
        };
        let active_match = if self.find_matches.hits.is_empty() {
            0
        } else {
            self.find_matches.current + 1
        };
        ChromeState {
            width: f64::from(self.width),
            tabs: self
                .tabs
                .iter()
                .map(|tab| ChromeTab {
                    title: truncate(&tab.title(), 44),
                    has_error: tab.script_errors() > 0,
                    loading: tab.loading,
                    crashed: tab.crashed,
                    badge_char: badge_char_for_url(&tab.url),
                })
                .collect(),
            active: self.active,
            tab_scroll: self.tab_scroll,
            hovered: self.hovered,
            address: display_address,
            editing,
            caret: self.omnibox.caret,
            selection: self.omnibox.selection_range(),
            security: SecurityKind::from_url(&active_tab.url),
            status: self.status.clone(),
            can_go_back: active_tab.browser.history().can_go_back(),
            can_go_forward: active_tab.browser.history().can_go_forward(),
            loading_progress: self.loading_progress,
            spinner_phase: self.spinner_phase,
            zoom_percent: active_tab.zoom_percent,
            theme: self.theme,
            find: FindBarState {
                open: self.find_open,
                focused: self.focus == InputFocus::FindBar,
                query: self.find_query.clone(),
                active_match,
                total_matches: self.find_matches.hits.len(),
            },
        }
    }

    fn ensure_active_page(&mut self) -> Result<ae_shell_headless::render::LiveFrame, String> {
        let width = self.width;
        let page_h = self.page_height_pts();
        let zoom = self.active().zoom_percent;
        let dpr = self.dpr;
        let dpr_bits = dpr.to_bits();
        if let Some(cached) = &self.active().cached_page
            && cached.width == width
            && cached.page_height == page_h
            && cached.zoom_percent == zoom
            && cached.dpr_bits == dpr_bits
        {
            return Ok(cached.frame.clone());
        }
        let (logical_w, logical_h, device_scale) = page_render_dimensions(width, page_h, dpr, zoom);
        let tab = self.active();
        let mut options = ae_shell_headless::render::RenderOptions::new(logical_w);
        options.viewport_height = logical_h;
        options.device_scale = device_scale;
        options.canvas_covers_viewport = true;
        options.system_fonts = true;
        if tab.url.starts_with("http://") || tab.url.starts_with("https://") {
            options.document_url = Some(tab.url.clone());
            options.subresource_cache = Some(tab.subresource_cache.clone());
        } else {
            options.document_dir.clone_from(&tab.base_dir);
        }
        let frame = tab
            .browser
            .with_root_document(|document| {
                ae_shell_headless::render::render_live_document_view(document, &options)
            })
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        self.active_mut().cached_page = Some(CachedPage {
            frame: frame.clone(),
            zoom_percent: zoom,
            width,
            page_height: page_h,
            dpr_bits,
        });
        Ok(frame)
    }

    fn chrome_image(&mut self, state: &ChromeState) -> Result<Image, String> {
        let dpr = self.dpr;
        let dpr_bits = dpr.to_bits();
        if let Some(cached) = &self.cached_chrome
            && cached.dpr_bits == dpr_bits
            && &cached.state == state
        {
            return Ok(cached.image.clone());
        }
        let html = chrome_html_scaled(state, dpr);
        let mut options = ae_shell_headless::render::RenderOptions::new(state.width * dpr);
        options.viewport_height = state.total_height() * dpr;
        options.canvas_covers_viewport = true;
        options.system_fonts = true;
        let page = ae_shell_headless::render::render_html(&html, &options)
            .map_err(|error| format!("chrome render failed: {error}"))?;
        let decoded = ae_codec::decode_png(&page.png)
            .map_err(|error| format!("chrome decode failed: {error}"))?;
        let mut img = Image::new(decoded.width(), decoded.height(), decoded.rgba().to_vec())
            .map_err(|error| error.to_string())?;
        paint_chrome_overlays(&mut img, state, dpr);
        self.cached_chrome = Some(CachedChrome {
            state: state.clone(),
            dpr_bits,
            image: img.clone(),
        });
        Ok(img)
    }

    fn present(&mut self, window: &mut Window) -> Result<(), String> {
        self.sync_window_title(window);
        let page_h_pts = self.page_height_pts();
        let page = self.ensure_active_page()?;
        let zoom = f64::from(self.active().zoom_percent) / 100.0;
        self.content_height.set(page.content_height * zoom);
        self.animated.set(page.has_active_animations);

        let state = self.chrome_state();
        let chrome = self.chrome_image(&state)?;
        let target_w = scale_u32(self.width, self.dpr);
        let target_page_h = scale_u32(page_h_pts, self.dpr);
        let mut frame = composite_retina(&page.image, &chrome, target_w, target_page_h)?;
        paint_overlay_scrollbar(
            &mut frame,
            chrome.height,
            f64::from(page_h_pts),
            page.content_height * zoom,
            f64::from(page.scroll.1) * zoom,
            self.dpr,
            self.theme,
        );
        window
            .present_rgba(&frame.pixels, frame.width, frame.height)
            .map_err(|error| error.to_string())
    }

    fn sync_window_title(&mut self, window: &mut Window) {
        let title = format!("{} — Aux Engine Preview", self.active().title());
        if title != self.last_window_title {
            let _ = window.set_title(&title);
            self.last_window_title = title;
        }
    }

    fn ensure_active_tab_visible(&mut self) {
        let layout =
            compute_tab_strip_layout(f64::from(self.width), self.tabs.len(), self.tab_scroll);
        if self.active < layout.first_visible {
            self.tab_scroll = self.active;
        } else if self.active >= layout.first_visible + layout.visible_count {
            self.tab_scroll = (self.active + 1).saturating_sub(layout.visible_count);
        }
    }

    fn set_active(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.active = index;
            self.focus = InputFocus::Page;
            self.status.clear();
            self.ensure_active_tab_visible();
        }
    }

    fn open_new_tab(&mut self, window: &mut Window) -> Result<(), String> {
        let html = new_tab_html(self.theme, BUILD_COMMIT);
        let browser = new_browser(
            &self.launcher,
            "about:newtab",
            &html,
            None,
            self.width,
            self.page_height_pts(),
        )?;
        self.tabs.push(Tab {
            browser,
            url: "about:newtab".to_owned(),
            pending_reload_url: None,
            base_dir: None,
            loading: false,
            crashed: false,
            zoom_percent: 100,
            cached_page: None,
            subresource_cache: SharedSubresourceCache::new(),
        });
        self.active = self.tabs.len().saturating_sub(1);
        self.focus = InputFocus::Omnibox;
        self.omnibox.focus_and_select_all("");
        self.status.clear();
        self.ensure_active_tab_visible();
        self.present(window)
    }

    fn close_tab(&mut self, index: usize, window: &mut Window) -> Result<(), String> {
        if index >= self.tabs.len() {
            return Ok(());
        }
        if self.tabs.len() <= 1 {
            self.should_close = true;
            let _ = window.request_close();
            return Ok(());
        }
        let tab = self.tabs.remove(index);
        if tab.url != "about:newtab" {
            self.closed_tabs.push(ClosedTab {
                url: tab.pending_reload_url.unwrap_or(tab.url),
                base_dir: tab.base_dir,
            });
            if self.closed_tabs.len() > MAX_CLOSED_TABS {
                let _ = self.closed_tabs.remove(0);
            }
        }
        let _ = tab.browser.shutdown();
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        self.focus = InputFocus::Page;
        self.ensure_active_tab_visible();
        self.present(window)
    }

    fn reopen_closed_tab(&mut self, window: &mut Window) -> Result<(), String> {
        let Some(closed) = self.closed_tabs.pop() else {
            "No recently closed tab".clone_into(&mut self.status);
            return self.present(window);
        };
        let html = new_tab_html(self.theme, BUILD_COMMIT);
        let browser = new_browser(
            &self.launcher,
            "about:newtab",
            &html,
            closed.base_dir.clone(),
            self.width,
            self.page_height_pts(),
        )?;
        self.tabs.push(Tab {
            browser,
            url: "about:newtab".to_owned(),
            pending_reload_url: None,
            base_dir: closed.base_dir,
            loading: false,
            crashed: false,
            zoom_percent: 100,
            cached_page: None,
            subresource_cache: SharedSubresourceCache::new(),
        });
        self.active = self.tabs.len().saturating_sub(1);
        self.ensure_active_tab_visible();
        self.load_url_in_active(&closed.url, window)
    }

    fn load_internal_page(&mut self, url: &str) -> Result<(), String> {
        let html = match url {
            "about:aux" => about_page_html(APP_VERSION, BUILD_COMMIT, self.theme),
            _ => new_tab_html(self.theme, BUILD_COMMIT),
        };
        let tab = self.active_mut();
        tab.browser
            .navigate_root(url, &html)
            .map_err(|error| error.to_string())?;
        url.clone_into(&mut tab.url);
        tab.pending_reload_url = None;
        tab.base_dir = None;
        tab.crashed = false;
        tab.invalidate_cache();
        Ok(())
    }

    fn show_error_page(&mut self, target_url: &str, err: &str) {
        let html = error_page_html(target_url, err, self.theme);
        let tab = self.active_mut();
        let _ = tab.browser.navigate_root("about:error", &html);
        target_url.clone_into(&mut tab.url);
        tab.pending_reload_url = Some(target_url.to_owned());
        tab.crashed = false;
        tab.loading = false;
        tab.invalidate_cache();
        self.status = truncate(err, 64);
        self.counters.navigation_failures.push(err.to_owned());
    }

    fn recover_into_crash_page(&mut self, url: &str, reason: &str) {
        let html = crash_page_html(url, reason, self.theme);
        if let Ok(fresh) = new_browser(
            &self.launcher,
            "about:crash",
            &html,
            None,
            self.width,
            self.page_height_pts(),
        ) {
            let tab = self.active_mut();
            let old = std::mem::replace(&mut tab.browser, fresh);
            let _ = old.shutdown();
            url.clone_into(&mut tab.url);
            tab.pending_reload_url = Some(url.to_owned());
            tab.crashed = true;
            tab.loading = false;
            tab.invalidate_cache();
        }
    }

    fn load_url_in_active(&mut self, url: &str, window: &mut Window) -> Result<(), String> {
        if url == "about:reload" {
            let reload_target = self
                .active()
                .pending_reload_url
                .clone()
                .unwrap_or_else(|| self.active().url.clone());
            return self.load_url_in_active(&reload_target, window);
        }
        if matches!(url, "about:newtab" | "about:aux" | "about:blank") {
            let canonical = if url == "about:blank" {
                "about:newtab"
            } else {
                url
            };
            self.load_internal_page(canonical)?;
            self.focus = InputFocus::Page;
            self.status.clear();
            return self.present(window);
        }

        // Present immediate loading indicator before synchronous network fetch.
        self.active_mut().loading = true;
        self.loading_progress = Some(0.28);
        self.focus = InputFocus::Page;
        self.status.clear();
        let _ = self.present(window);

        let result = self.navigate_active_to(ClickNavigation::Load(url.to_owned()));
        self.active_mut().loading = false;
        self.loading_progress = None;
        if let Err(err) = result {
            if err.contains("kernel") || err.contains("channel") || err.contains("renderer") {
                self.recover_into_crash_page(url, &err);
            } else {
                self.show_error_page(url, &err);
            }
        }
        self.present(window)
    }

    fn navigate_active_to(&mut self, navigation: ClickNavigation) -> Result<(), String> {
        let tab = self.active_mut();
        tab.browser
            .navigate(navigation)
            .map_err(|error| error.to_string())?;
        tab.url = tab.browser.current_url();
        tab.pending_reload_url = None;
        tab.base_dir = base_dir_for_url(&tab.url);
        tab.crashed = false;
        tab.invalidate_cache();
        self.counters.navigations = self.counters.navigations.saturating_add(1);
        Ok(())
    }

    fn commit_address(&mut self, window: &mut Window) -> Result<(), String> {
        let input = self.omnibox.text.clone();
        match resolve_omnibox_input(&input) {
            OmniboxAction::Internal(url) | OmniboxAction::Navigate(url) => {
                self.focus = InputFocus::Page;
                self.load_url_in_active(&url, window)
            }
            OmniboxAction::Refuse(reason) => {
                self.status = reason;
                self.present(window)
            }
        }
    }

    fn go_back(&mut self, window: &mut Window) -> Result<(), String> {
        let tab = self.active_mut();
        match tab.browser.go_back() {
            Ok(_) => {
                tab.url = tab.browser.current_url();
                tab.pending_reload_url = None;
                tab.crashed = false;
                tab.invalidate_cache();
                self.status.clear();
            }
            Err(error) => self.status = truncate(&format!("back: {error}"), 64),
        }
        self.present(window)
    }

    fn go_forward(&mut self, window: &mut Window) -> Result<(), String> {
        let tab = self.active_mut();
        match tab.browser.go_forward() {
            Ok(_) => {
                tab.url = tab.browser.current_url();
                tab.pending_reload_url = None;
                tab.crashed = false;
                tab.invalidate_cache();
                self.status.clear();
            }
            Err(error) => self.status = truncate(&format!("forward: {error}"), 64),
        }
        self.present(window)
    }

    fn reload(&mut self, bypass_cache: bool, window: &mut Window) -> Result<(), String> {
        if bypass_cache {
            self.active().subresource_cache.clear();
        }
        let url = self
            .active()
            .pending_reload_url
            .clone()
            .unwrap_or_else(|| self.active().url.clone());
        self.load_url_in_active(&url, window)
    }

    fn adjust_zoom(&mut self, delta: i32, reset: bool, window: &mut Window) -> Result<(), String> {
        let tab = self.active_mut();
        tab.zoom_percent = next_zoom_percent(tab.zoom_percent, delta, reset);
        tab.invalidate_cache();
        self.present(window)
    }

    fn run_find(&mut self, forward: bool, step: bool) {
        let query = self.find_query.trim().to_ascii_lowercase();
        if query.is_empty() {
            self.find_matches = FindMatches::default();
            let _ = self.active_mut().browser.set_root_selection(None);
            self.active_mut().invalidate_cache();
            return;
        }
        let hits = self
            .active()
            .browser
            .with_root_document(|doc| collect_text_matches(doc, &query))
            .unwrap_or_default();
        if hits.is_empty() {
            self.find_matches = FindMatches::default();
            let _ = self.active_mut().browser.set_root_selection(None);
            self.active_mut().invalidate_cache();
            return;
        }
        let next_idx = if step && !self.find_matches.hits.is_empty() {
            if forward {
                (self.find_matches.current + 1) % hits.len()
            } else if self.find_matches.current == 0 {
                hits.len() - 1
            } else {
                self.find_matches.current - 1
            }
        } else {
            0
        };
        let target = hits.get(next_idx).copied();
        let _ = self.active_mut().browser.set_root_selection(target);
        self.find_matches = FindMatches {
            hits,
            current: next_idx,
        };
        self.active_mut().invalidate_cache();
    }

    fn focus_omnibox_select_all(&mut self, window: &mut Window) -> Result<(), String> {
        let url = if self.active().url == "about:newtab" {
            String::new()
        } else {
            self.active().url.clone()
        };
        self.omnibox.focus_and_select_all(&url);
        self.focus = InputFocus::Omnibox;
        self.status.clear();
        self.present(window)
    }

    fn handle_chrome_click(
        &mut self,
        x: f64,
        y: f64,
        click_count: usize,
        window: &mut Window,
    ) -> Result<EventDisposition, String> {
        let state = self.chrome_state();
        let Some(hit) = hit_test_state(&state, x, y) else {
            return Ok(EventDisposition::Handled);
        };
        match hit {
            ChromeHit::TrafficLights => Ok(EventDisposition::ForwardToAppKit),
            ChromeHit::TitlebarDrag => Ok(if click_count >= 2 {
                EventDisposition::PerformZoom
            } else {
                EventDisposition::StartWindowDrag
            }),
            ChromeHit::Tab(_)
            | ChromeHit::CloseTab(_)
            | ChromeHit::NewTab
            | ChromeHit::TabScrollLeft
            | ChromeHit::TabScrollRight => {
                self.handle_tab_strip_click(hit, x, window)?;
                Ok(EventDisposition::Handled)
            }
            _ => {
                self.handle_toolbar_click(hit, window)?;
                Ok(EventDisposition::Handled)
            }
        }
    }

    fn handle_tab_strip_click(
        &mut self,
        hit: ChromeHit,
        x: f64,
        window: &mut Window,
    ) -> Result<(), String> {
        match hit {
            ChromeHit::Tab(idx) => {
                self.set_active(idx);
                self.dragging_tab = Some(TabDrag {
                    index: idx,
                    start_x: x,
                    moved: false,
                });
                self.present(window)
            }
            ChromeHit::CloseTab(idx) => self.close_tab(idx, window),
            ChromeHit::NewTab => self.open_new_tab(window),
            ChromeHit::TabScrollLeft => {
                self.tab_scroll = self.tab_scroll.saturating_sub(1);
                self.present(window)
            }
            ChromeHit::TabScrollRight => {
                self.tab_scroll = self.tab_scroll.saturating_add(1);
                self.present(window)
            }
            _ => Ok(()),
        }
    }

    fn handle_toolbar_click(&mut self, hit: ChromeHit, window: &mut Window) -> Result<(), String> {
        match hit {
            ChromeHit::Back if self.active().browser.history().can_go_back() => {
                self.go_back(window)
            }
            ChromeHit::Forward if self.active().browser.history().can_go_forward() => {
                self.go_forward(window)
            }
            ChromeHit::Reload => self.reload(false, window),
            ChromeHit::SecurityBadge => {
                SecurityKind::from_url(&self.active().url)
                    .summary_note()
                    .clone_into(&mut self.status);
                self.present(window)
            }
            ChromeHit::ZoomReset => self.adjust_zoom(0, true, window),
            ChromeHit::Address => self.focus_omnibox_select_all(window),
            ChromeHit::About => {
                let _ = window.open_about_panel();
                self.load_url_in_active("about:aux", window)
            }
            ChromeHit::FindInput => {
                self.focus = InputFocus::FindBar;
                self.present(window)
            }
            ChromeHit::FindNext => {
                self.run_find(true, true);
                self.present(window)
            }
            ChromeHit::FindPrev => {
                self.run_find(false, true);
                self.present(window)
            }
            ChromeHit::FindClose => {
                self.find_open = false;
                self.focus = InputFocus::Page;
                self.find_matches = FindMatches::default();
                let _ = self.active_mut().browser.set_root_selection(None);
                self.active_mut().invalidate_cache();
                self.present(window)
            }
            _ => Ok(()),
        }
    }

    fn handle_page_click(&mut self, x: f64, y: f64, window: &mut Window) -> Result<(), String> {
        self.focus = InputFocus::Page;
        if x >= f64::from(self.width) - ae_shell::window_chrome::SCROLLBAR_WIDTH {
            let content = self.content_height.get();
            let page_h = f64::from(self.page_height_pts());
            if let Some(offset) = scrollbar_offset_for_click(page_h, content, y) {
                let zoom = f64::from(self.active().zoom_percent) / 100.0;
                #[allow(clippy::cast_possible_truncation)]
                let target_y = (offset / zoom).round() as i32;
                self.active_mut()
                    .browser
                    .scroll_to(0, target_y)
                    .map_err(|error| error.to_string())?;
                self.active_mut().invalidate_cache();
            }
            return self.present(window);
        }
        let zoom = f64::from(self.active().zoom_percent) / 100.0;
        #[allow(clippy::cast_possible_truncation)]
        let (lx, ly) = ((x / zoom) as f32, (y / zoom) as f32);
        let outcome = self
            .active_mut()
            .browser
            .click_at(lx, ly)
            .map_err(|error| error.to_string())?;
        self.active_mut().invalidate_cache();
        if let Some(navigation) = outcome.navigation {
            match navigation {
                ClickNavigation::Load(target) => {
                    return self.load_url_in_active(&target, window);
                }
                ClickNavigation::Post { .. } => {
                    self.active_mut().loading = true;
                    let _ = self.present(window);
                    if let Err(err) = self.navigate_active_to(navigation) {
                        self.show_error_page(&self.active().url.clone(), &err);
                    }
                    self.active_mut().loading = false;
                }
            }
        }
        self.present(window)
    }

    fn handle_key_down(
        &mut self,
        text: &str,
        unmodified: &str,
        key_code: KeyCode,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<(), String> {
        if modifiers.command() {
            return self.handle_command_shortcut(unmodified, key_code, modifiers, window);
        }
        if modifiers.control() && key_code == KeyCode::Tab {
            let len = self.tabs.len();
            if len > 1 {
                let next = if modifiers.shift() {
                    (self.active + len - 1) % len
                } else {
                    (self.active + 1) % len
                };
                self.set_active(next);
                return self.present(window);
            }
            return Ok(());
        }
        match self.focus {
            InputFocus::FindBar => self.handle_find_key(text, key_code, modifiers, window),
            InputFocus::Omnibox => self.handle_omnibox_key(text, key_code, modifiers, window),
            InputFocus::Page => self.handle_page_key(text, key_code, modifiers, window),
        }
    }

    fn handle_command_shortcut(
        &mut self,
        unmodified: &str,
        key_code: KeyCode,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<(), String> {
        let lower = unmodified.to_ascii_lowercase();
        let ch = lower.chars().next();
        match (ch, key_code) {
            (Some('q'), _) => {
                self.should_close = true;
                let _ = window.request_close();
                Ok(())
            }
            (Some('h'), _) => {
                let _ = window.hide_app();
                Ok(())
            }
            (Some('m'), _) => {
                let _ = window.miniaturize();
                Ok(())
            }
            (Some('l'), _) => self.focus_omnibox_select_all(window),
            (Some('t'), _) if modifiers.shift() => self.reopen_closed_tab(window),
            (Some('t'), _) => self.open_new_tab(window),
            (Some('n'), _) => {
                spawn_new_window();
                Ok(())
            }
            (Some('w'), _) => {
                let idx = self.active;
                self.close_tab(idx, window)
            }
            (Some('r'), _) => self.reload(modifiers.shift(), window),
            (Some('f'), _) => {
                self.find_open = true;
                self.focus = InputFocus::FindBar;
                self.present(window)
            }
            (Some('=' | '+'), _) => self.adjust_zoom(10, false, window),
            (Some('-'), _) => self.adjust_zoom(-10, false, window),
            (Some('0'), _) => self.adjust_zoom(0, true, window),
            (Some('['), _) | (_, KeyCode::Left)
                if self.active().browser.history().can_go_back() =>
            {
                self.go_back(window)
            }
            (Some(']'), _) | (_, KeyCode::Right)
                if self.active().browser.history().can_go_forward() =>
            {
                self.go_forward(window)
            }
            (Some(digit @ '1'..='9'), _) => {
                let idx = if digit == '9' {
                    self.tabs.len().saturating_sub(1)
                } else {
                    usize::from(digit as u8 - b'1')
                };
                if idx < self.tabs.len() {
                    self.set_active(idx);
                    return self.present(window);
                }
                Ok(())
            }
            (Some('a'), _) => {
                if self.focus == InputFocus::Omnibox {
                    self.omnibox.select_all();
                    return self.present(window);
                }
                Ok(())
            }
            (Some('c'), _) => self.handle_copy(window),
            (Some('x'), _) => self.handle_cut(window),
            (Some('v'), _) => self.handle_paste(window),
            _ => Ok(()),
        }
    }

    fn handle_copy(&mut self, window: &mut Window) -> Result<(), String> {
        if self.focus == InputFocus::Omnibox {
            let text = self
                .omnibox
                .selected_text()
                .unwrap_or_else(|| self.omnibox.text.clone());
            if let Err(err) = clipboard::write_text(&text) {
                self.status = truncate(&err, 64);
                return self.present(window);
            }
            return Ok(());
        }
        if self.focus == InputFocus::FindBar && !self.find_query.is_empty() {
            let _ = clipboard::write_text(&self.find_query);
            return Ok(());
        }
        let copied = self
            .active_mut()
            .browser
            .copy_root_selection_or_control()
            .unwrap_or_default();
        if !copied.is_empty() {
            let _ = clipboard::write_text(&copied);
        }
        Ok(())
    }

    fn handle_cut(&mut self, window: &mut Window) -> Result<(), String> {
        if self.focus == InputFocus::Omnibox {
            let text = self
                .omnibox
                .selected_text()
                .unwrap_or_else(|| self.omnibox.text.clone());
            if !text.is_empty() {
                let _ = clipboard::write_text(&text);
                if !self.omnibox.delete_selection() {
                    self.omnibox.text.clear();
                    self.omnibox.caret = 0;
                }
                return self.present(window);
            }
        }
        Ok(())
    }

    fn handle_paste(&mut self, window: &mut Window) -> Result<(), String> {
        let Ok(pasted) = clipboard::read_text() else {
            return Ok(());
        };
        let clean: String = pasted.chars().filter(|c| !c.is_control()).collect();
        if clean.is_empty() {
            return Ok(());
        }
        match self.focus {
            InputFocus::Omnibox => {
                self.omnibox.insert_str(&clean);
                self.present(window)
            }
            InputFocus::FindBar => {
                self.find_query.push_str(&clean);
                self.run_find(true, false);
                self.present(window)
            }
            InputFocus::Page => {
                if self.active_mut().browser.type_into_focused(&clean).is_ok() {
                    self.active_mut().invalidate_cache();
                    return self.present(window);
                }
                Ok(())
            }
        }
    }

    fn handle_find_key(
        &mut self,
        text: &str,
        key_code: KeyCode,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<(), String> {
        match key_code {
            KeyCode::Escape => {
                self.find_open = false;
                self.focus = InputFocus::Page;
                self.find_matches = FindMatches::default();
                let _ = self.active_mut().browser.set_root_selection(None);
                self.active_mut().invalidate_cache();
                return self.present(window);
            }
            KeyCode::Enter => {
                self.run_find(!modifiers.shift(), true);
                return self.present(window);
            }
            KeyCode::Backspace => {
                self.find_query.pop();
                self.run_find(true, false);
                return self.present(window);
            }
            _ => {
                let printable = ae_shell::printable_key_text(text);
                if !printable.is_empty() {
                    self.find_query.push_str(&printable);
                    self.run_find(true, false);
                    return self.present(window);
                }
            }
        }
        Ok(())
    }

    fn handle_omnibox_key(
        &mut self,
        text: &str,
        key_code: KeyCode,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<(), String> {
        let extend = modifiers.shift();
        match key_code {
            KeyCode::Enter => return self.commit_address(window),
            KeyCode::Escape => {
                self.focus = InputFocus::Page;
                self.status.clear();
                return self.present(window);
            }
            KeyCode::Backspace => {
                self.omnibox.backspace();
                return self.present(window);
            }
            KeyCode::ForwardDelete => {
                self.omnibox.delete_forward();
                return self.present(window);
            }
            KeyCode::Left => {
                self.omnibox.move_left(extend);
                return self.present(window);
            }
            KeyCode::Right => {
                self.omnibox.move_right(extend);
                return self.present(window);
            }
            KeyCode::Home | KeyCode::Up => {
                self.omnibox.move_home(extend);
                return self.present(window);
            }
            KeyCode::End | KeyCode::Down => {
                self.omnibox.move_end(extend);
                return self.present(window);
            }
            _ => {
                let printable = ae_shell::printable_key_text(text);
                let control_count = text.chars().filter(|c| c.is_control()).count();
                self.counters.refused_chars = self
                    .counters
                    .refused_chars
                    .saturating_add(u64::try_from(control_count).unwrap_or(0));
                if !printable.is_empty() {
                    self.omnibox.insert_str(&printable);
                    return self.present(window);
                }
            }
        }
        Ok(())
    }

    fn handle_page_key(
        &mut self,
        text: &str,
        key_code: KeyCode,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<(), String> {
        match key_code {
            KeyCode::Escape if self.find_open => {
                self.find_open = false;
                self.find_matches = FindMatches::default();
                self.active_mut().invalidate_cache();
                return self.present(window);
            }
            KeyCode::Tab => {
                let res = if modifiers.shift() {
                    self.active_mut().browser.tab_prev()
                } else {
                    self.active_mut().browser.tab_next()
                };
                if let Err(err) = res {
                    self.status = truncate(&err.to_string(), 64);
                }
                self.active_mut().invalidate_cache();
                return self.present(window);
            }
            KeyCode::Backspace => {
                if self.active_mut().browser.backspace_in_focused().is_ok() {
                    self.active_mut().invalidate_cache();
                    return self.present(window);
                }
                return Ok(());
            }
            KeyCode::Enter => {
                let nav = self
                    .active_mut()
                    .browser
                    .submit_focused_form()
                    .ok()
                    .flatten();
                if let Some(navigation) = nav {
                    match navigation {
                        ClickNavigation::Load(url) => return self.load_url_in_active(&url, window),
                        ClickNavigation::Post { .. } => {
                            if let Err(err) = self.navigate_active_to(navigation) {
                                self.show_error_page(&self.active().url.clone(), &err);
                            }
                            return self.present(window);
                        }
                    }
                }
                return Ok(());
            }
            _ => {}
        }

        let printable = ae_shell::printable_key_text(text);
        if !printable.is_empty()
            && self
                .active_mut()
                .browser
                .type_into_focused(&printable)
                .is_ok()
        {
            self.active_mut().invalidate_cache();
            return self.present(window);
        }

        // Scroll shortcuts when not typing into a form field.
        let page_step =
            (f32::from(u16::try_from(self.page_height_pts()).unwrap_or(600)) * 0.85).max(120.0);
        let dy = match key_code {
            KeyCode::Space => {
                if modifiers.shift() {
                    -page_step
                } else {
                    page_step
                }
            }
            KeyCode::PageDown => page_step,
            KeyCode::PageUp => -page_step,
            KeyCode::Down => 64.0,
            KeyCode::Up => -64.0,
            KeyCode::Home => {
                let _ = self.active_mut().browser.scroll_to(0, 0);
                self.active_mut().invalidate_cache();
                return self.present(window);
            }
            KeyCode::End => {
                #[allow(clippy::cast_possible_truncation)]
                let max_y = self.content_height.get().round() as i32;
                let _ = self.active_mut().browser.scroll_to(0, max_y);
                self.active_mut().invalidate_cache();
                return self.present(window);
            }
            _ => return Ok(()),
        };
        if self
            .active_mut()
            .browser
            .scroll_at(20.0, 20.0, 0.0, dy)
            .is_ok()
        {
            self.active_mut().invalidate_cache();
            return self.present(window);
        }
        Ok(())
    }

    fn scroll_tab_strip(&mut self, dx: f64, dy: f64, window: &mut Window) -> Result<(), String> {
        let layout =
            compute_tab_strip_layout(f64::from(self.width), self.tabs.len(), self.tab_scroll);
        if layout.has_overflow {
            let delta = if dx.abs() > dy.abs() { dx } else { dy };
            let max_scroll = self.tabs.len().saturating_sub(layout.visible_count);
            if delta < -2.0 && self.tab_scroll < max_scroll {
                self.tab_scroll += 1;
                self.present(window)?;
            } else if delta > 2.0 && self.tab_scroll > 0 {
                self.tab_scroll -= 1;
                self.present(window)?;
            }
        }
        Ok(())
    }

    fn handle_drag(&mut self, x: f64, window: &mut Window) -> Result<(), String> {
        let Some(mut drag) = self.dragging_tab else {
            return Ok(());
        };
        if !drag.moved && (x - drag.start_x).abs() < 8.0 {
            return Ok(());
        }
        drag.moved = true;
        let layout =
            compute_tab_strip_layout(f64::from(self.width), self.tabs.len(), self.tab_scroll);
        let rel = ((x - layout.strip_left) / (layout.tab_width + 4.0)).floor();
        #[allow(clippy::cast_possible_truncation)]
        let rel_i = rel as isize;
        let max_idx = self.tabs.len().saturating_sub(1).cast_signed();
        #[allow(clippy::cast_sign_loss)]
        let target = (layout.first_visible.cast_signed() + rel_i).clamp(0, max_idx) as usize;
        if target != drag.index && target < self.tabs.len() {
            self.tabs.swap(drag.index, target);
            self.active = target;
            drag.index = target;
            self.dragging_tab = Some(drag);
            return self.present(window);
        }
        self.dragging_tab = Some(drag);
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32, window: &mut Window) -> Result<(), String> {
        self.width = width.max(320);
        self.height = height.max(160);
        let page_h = self.page_height_pts();
        let zoom = f64::from(self.active().zoom_percent) / 100.0;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lw = ((f64::from(self.width) / zoom).round() as u32).max(64);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lh = ((f64::from(page_h) / zoom).round() as u32).max(64);
        self.active_mut()
            .browser
            .resize_root_frame(lw, lh)
            .map_err(|error| error.to_string())?;
        self.active_mut().invalidate_cache();
        self.ensure_active_tab_visible();
        self.present(window)
    }
}

fn page_render_dimensions(width: u32, page_h: u32, dpr: f64, zoom_percent: u32) -> (f64, f64, f64) {
    let scale = (f64::from(zoom_percent) / 100.0).clamp(0.5, 2.5);
    let logical_w = (f64::from(width) / scale).max(64.0);
    let logical_h = (f64::from(page_h) / scale).max(64.0);
    let effective_dpr = if dpr.is_finite() && dpr >= 1.0 {
        dpr
    } else {
        1.0
    };
    let device_scale = (effective_dpr * scale).clamp(1.0, 4.0);
    (logical_w, logical_h, device_scale)
}

/// Resizes/upscales `page` (`1x` or `zoom`-sized) into `(target_w, target_h)` and
/// stacks it directly below `chrome`.
fn composite_retina(
    page: &Image,
    chrome: &Image,
    target_w: u32,
    target_page_h: u32,
) -> Result<Image, String> {
    if chrome.width != target_w {
        return Err(format!(
            "chrome width {} does not match target {target_w}",
            chrome.width
        ));
    }
    let total_h = chrome.height.saturating_add(target_page_h);
    let row_bytes = usize::try_from(target_w).unwrap_or(0) * 4;
    let mut pixels = vec![0_u8; row_bytes * usize::try_from(total_h).unwrap_or(0)];
    let chrome_bytes = row_bytes * usize::try_from(chrome.height).unwrap_or(0);
    if chrome.pixels.len() >= chrome_bytes {
        pixels[..chrome_bytes].copy_from_slice(&chrome.pixels[..chrome_bytes]);
    }

    let sw = u32_to_f32(page.width);
    let sh = u32_to_f32(page.height);
    let tw = u32_to_f32(target_w);
    let th = u32_to_f32(target_page_h);
    let chrome_rows = usize::try_from(chrome.height).unwrap_or(0);
    let sw_usize = usize::try_from(page.width).unwrap_or(0);
    let src_row_bytes = sw_usize * 4;
    if page.width == target_w && page.height == target_page_h {
        let page_bytes = row_bytes * usize::try_from(target_page_h).unwrap_or(0);
        let dst_end = chrome_bytes + page_bytes;
        if dst_end <= pixels.len() && page.pixels.len() >= page_bytes {
            pixels[chrome_bytes..dst_end].copy_from_slice(&page.pixels[..page_bytes]);
        }
    } else if page.width.saturating_mul(2) == target_w
        && page.height.saturating_mul(2) == target_page_h
        && page.pixels.len() >= src_row_bytes * usize::try_from(page.height).unwrap_or(0)
    {
        for sy in 0..usize::try_from(page.height).unwrap_or(0) {
            let src_row = &page.pixels[sy * src_row_bytes..(sy + 1) * src_row_bytes];
            let dst_y0 = chrome_rows + sy * 2;
            let row0_start = dst_y0 * row_bytes;
            let row1_start = row0_start + row_bytes;
            {
                let dst0 = &mut pixels[row0_start..row0_start + row_bytes];
                for (sx, px) in src_row.as_chunks::<4>().0.iter().enumerate() {
                    let dx = sx * 8;
                    dst0[dx..dx + 4].copy_from_slice(px);
                    dst0[dx + 4..dx + 8].copy_from_slice(px);
                }
            }
            pixels.copy_within(row0_start..row0_start + row_bytes, row1_start);
        }
    } else {
        for dy in 0..target_page_h {
            let sy = (((u32_to_f32(dy)) + 0.5) * sh / th - 0.5).clamp(0.0, (sh - 1.0).max(0.0));
            let y0 = f32_to_u32(sy.floor());
            let y1 = (y0 + 1).min(page.height.saturating_sub(1));
            let fy = sy - u32_to_f32(y0);
            let dst_row = (chrome_rows + usize::try_from(dy).unwrap_or(0)) * row_bytes;
            for dx in 0..target_w {
                let sx = (((u32_to_f32(dx)) + 0.5) * sw / tw - 0.5).clamp(0.0, (sw - 1.0).max(0.0));
                let x0 = f32_to_u32(sx.floor());
                let x1 = (x0 + 1).min(page.width.saturating_sub(1));
                let fx = sx - u32_to_f32(x0);
                let c00 = page.pixel(x0, y0).unwrap_or([255, 255, 255, 255]);
                let c10 = page.pixel(x1, y0).unwrap_or(c00);
                let c01 = page.pixel(x0, y1).unwrap_or(c00);
                let c11 = page.pixel(x1, y1).unwrap_or(c00);
                let off = dst_row + usize::try_from(dx).unwrap_or(0) * 4;
                for ch in 0..4 {
                    let top = f32::from(c00[ch]) * (1.0 - fx) + f32::from(c10[ch]) * fx;
                    let bot = f32::from(c01[ch]) * (1.0 - fx) + f32::from(c11[ch]) * fx;
                    let val = top * (1.0 - fy) + bot * fy;
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    {
                        pixels[off + ch] = val.round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
    }
    Image::new(target_w, total_h, pixels).map_err(|error| error.to_string())
}

#[allow(clippy::cast_precision_loss)]
const fn u32_to_f32(val: u32) -> f32 {
    val as f32
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn f32_to_u32(val: f32) -> u32 {
    if !val.is_finite() || val <= 0.0 {
        0
    } else {
        val as u32
    }
}

fn collect_text_matches(
    document: &ae_dom::Document,
    query_lower: &str,
) -> Vec<(NodeSlot, u32, u32)> {
    let mut matches = Vec::new();
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if let Ok(3) = document.node_type(slot)
            && let Ok(raw) = document.character_data(slot)
        {
            let lower = raw.to_ascii_lowercase();
            let mut offset = 0;
            while let Some(found) = lower[offset..].find(query_lower) {
                let start_byte = offset + found;
                let end_byte = start_byte + query_lower.len();
                let start_u16 =
                    u32::try_from(raw[..start_byte].encode_utf16().count()).unwrap_or(u32::MAX);
                let end_u16 =
                    u32::try_from(raw[..end_byte].encode_utf16().count()).unwrap_or(u32::MAX);
                matches.push((slot, start_u16, end_u16));
                offset = end_byte.max(offset + 1);
            }
        }
        let mut children = Vec::new();
        if let Ok(mut child) = document.first_child(slot) {
            while let Some(node) = child {
                children.push(node);
                child = document.next_sibling(node).ok().flatten();
            }
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    matches
}

fn spawn_new_window() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("window").spawn();
    }
}

/// Returns the first HTML `<title>` element text in document tree order,
/// skipping foreign `<svg>` subtrees (WHATWG HTML §3.2.5).
fn document_title(document: &ae_dom::Document) -> Option<String> {
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot).ok()? == 1 {
            let name = document.element_local_name(slot).ok()?;
            if name.eq_ignore_ascii_case("title") {
                return document.text_content(slot).ok();
            }
            if name.eq_ignore_ascii_case("svg") {
                continue;
            }
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot).ok()?;
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node).ok()?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    None
}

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
    browser
        .resize_root_frame(width, page_height)
        .map_err(|error| error.to_string())?;
    Ok(browser)
}

fn open_initial_tabs(
    targets: &[LaunchTarget],
    launcher: &ProcessLauncher,
    width: u32,
    page_height: u32,
    theme: ThemeMode,
) -> Result<Vec<Tab>, String> {
    let effective = if targets.is_empty() {
        vec![LaunchTarget::NewTab]
    } else {
        targets.to_vec()
    };
    let mut tabs = Vec::with_capacity(effective.len());
    for target in &effective {
        match target {
            LaunchTarget::File(path) => {
                let html = std::fs::read_to_string(path)
                    .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
                let url = format!("file://{}", path.display());
                let base_dir = path.parent().map(Path::to_path_buf);
                let browser =
                    new_browser(launcher, &url, &html, base_dir.clone(), width, page_height)?;
                tabs.push(Tab {
                    browser,
                    url,
                    pending_reload_url: None,
                    base_dir,
                    loading: false,
                    crashed: false,
                    zoom_percent: 100,
                    cached_page: None,
                    subresource_cache: SharedSubresourceCache::new(),
                });
            }
            LaunchTarget::Url(url) => {
                let (final_url, html, pending_reload) =
                    match ae_shell_headless::net_loader::fetch_document(url) {
                        Ok(fetched) => (fetched.final_url, fetched.html, None),
                        Err(err) => (
                            url.clone(),
                            error_page_html(url, &err.to_string(), theme),
                            Some(url.clone()),
                        ),
                    };
                let browser = new_browser(launcher, &final_url, &html, None, width, page_height)?;
                tabs.push(Tab {
                    browser,
                    url: final_url,
                    pending_reload_url: pending_reload,
                    base_dir: None,
                    loading: false,
                    crashed: false,
                    zoom_percent: 100,
                    cached_page: None,
                    subresource_cache: SharedSubresourceCache::new(),
                });
            }
            LaunchTarget::NewTab => {
                let html = new_tab_html(theme, BUILD_COMMIT);
                let browser =
                    new_browser(launcher, "about:newtab", &html, None, width, page_height)?;
                tabs.push(Tab {
                    browser,
                    url: "about:newtab".to_owned(),
                    pending_reload_url: None,
                    base_dir: None,
                    loading: false,
                    crashed: false,
                    zoom_percent: 100,
                    cached_page: None,
                    subresource_cache: SharedSubresourceCache::new(),
                });
            }
        }
    }
    Ok(tabs)
}

type PendingScroll = Rc<Cell<Option<(f32, f32, f32, f32)>>>;

const fn next_zoom_percent(current: u32, delta: i32, reset: bool) -> u32 {
    if reset {
        return 100;
    }
    let next = current.saturating_add_signed(delta);
    if next < 50 {
        50
    } else if next > 250 {
        250
    } else {
        next
    }
}

fn parse_theme_str(raw: &str) -> Option<ThemeMode> {
    if raw.eq_ignore_ascii_case("light") {
        Some(ThemeMode::Light)
    } else if raw.eq_ignore_ascii_case("dark") {
        Some(ThemeMode::Dark)
    } else {
        None
    }
}

fn resolve_initial_theme(
    cli_theme: Option<ThemeMode>,
    env_theme: Option<&str>,
    system_appearance: Appearance,
) -> (ThemeMode, bool) {
    if let Some(forced) = cli_theme {
        return (forced, true);
    }
    if let Some(parsed) = env_theme.and_then(parse_theme_str) {
        return (parsed, true);
    }
    let theme = match system_appearance {
        Appearance::Light => ThemeMode::Light,
        Appearance::Dark => ThemeMode::Dark,
    };
    (theme, false)
}

fn build_session(
    tabs: Vec<Tab>,
    launcher: ProcessLauncher,
    width: u32,
    height: u32,
    dpr: f64,
    theme: ThemeMode,
    theme_locked: bool,
) -> Session {
    Session {
        tabs,
        closed_tabs: Vec::new(),
        active: 0,
        tab_scroll: 0,
        hovered: None,
        dragging_tab: None,
        launcher,
        width,
        height,
        dpr,
        theme,
        theme_locked,
        focus: InputFocus::Page,
        omnibox: OmniboxEditState::default(),
        find_open: false,
        find_query: String::new(),
        find_matches: FindMatches::default(),
        status: String::new(),
        loading_progress: None,
        spinner_phase: 0.0,
        counters: Counters::default(),
        cached_chrome: None,
        content_height: Cell::new(0.0),
        animated: Cell::new(false),
        last_anim_present: Instant::now(),
        last_window_title: String::new(),
        should_close: false,
    }
}

/// Runs the native macOS browser window until closed or `timeout_ms` elapses.
///
/// # Errors
/// Missing renderer binary, unreadable local target, or `AppKit` failure.
pub(crate) fn run(config: &WindowLaunchConfig) -> Result<String, String> {
    let launcher = ProcessLauncher::SandboxedRenderer(
        locate_renderer_binary().map_err(|error| error.to_string())?,
    );
    let width = config.width.unwrap_or(DEFAULT_WIDTH).clamp(360, 4096);
    let height = config.height.unwrap_or(DEFAULT_HEIGHT).clamp(240, 2400);
    let mut window =
        Window::open(width, height, "Aux Engine Preview").map_err(|error| error.to_string())?;
    let backing_scale = window
        .backing_scale_factor()
        .map_err(|error| error.to_string())?
        .clamp(1.0, 4.0);
    let env_theme = std::env::var("AUX_PREVIEW_THEME").ok();
    let (theme, theme_locked) = resolve_initial_theme(
        config.theme,
        env_theme.as_deref(),
        window.appearance().unwrap_or(Appearance::Light),
    );
    let page_height = height
        .saturating_sub(ae_shell::window_chrome::CHROME_HEIGHT_PX)
        .max(1);
    let tabs = open_initial_tabs(&config.targets, &launcher, width, page_height, theme)?;

    let session = Rc::new(RefCell::new(build_session(
        tabs,
        launcher,
        width,
        height,
        backing_scale,
        theme,
        theme_locked,
    )));
    session.borrow_mut().present(&mut window)?;

    let pending_scroll: PendingScroll = Rc::new(Cell::new(None));
    let error: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let started = Instant::now();

    let mut handle = window.clone();
    let handler_session = Rc::clone(&session);
    let handler_scroll = Rc::clone(&pending_scroll);
    let handler_error = Rc::clone(&error);
    let mut handler = move |event: RichEvent| -> EventDisposition {
        let Ok(mut session) = handler_session.try_borrow_mut() else {
            return EventDisposition::Handled;
        };
        match handle_rich_event(&mut session, event, &mut handle, &handler_scroll) {
            Ok(disp) => disp,
            Err(problem) => {
                if let Ok(mut slot) = handler_error.try_borrow_mut()
                    && slot.is_none()
                {
                    *slot = Some(problem);
                }
                EventDisposition::Handled
            }
        }
    };

    let mut idle_handle = window.clone();
    let idle_session = Rc::clone(&session);
    let idle_scroll = Rc::clone(&pending_scroll);
    let idle_error = Rc::clone(&error);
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
        .run_rich_with_idle(
            config.timeout_ms.map(Duration::from_millis),
            &mut handler,
            &mut idle,
        )
        .map_err(|error| error.to_string())?;
    let pending = error.try_borrow().ok().and_then(|slot| slot.clone());
    if let Some(problem) = pending {
        return Err(format!("window input failed: {problem}"));
    }
    let session = session.borrow();
    Ok(format_receipt(&session, backing_scale, &pump_receipt))
}

fn handle_rich_event(
    session: &mut Session,
    event: RichEvent,
    handle: &mut Window,
    pending_scroll: &PendingScroll,
) -> Result<EventDisposition, String> {
    let total_h = f64::from(session.height);
    let chrome_h = session.chrome_height_pts();
    match event {
        RichEvent::MouseDown {
            point,
            button: MouseButton::Left,
            click_count,
            ..
        } => {
            let (x, y) = ae_appkit::content_point_to_css(point, total_h);
            if y < chrome_h {
                return session.handle_chrome_click(x, y, click_count, handle);
            }
            session.handle_page_click(x, y - chrome_h, handle)?;
            Ok(EventDisposition::Handled)
        }
        RichEvent::MouseDown { .. }
        | RichEvent::MouseUp {
            button: MouseButton::Right,
            ..
        } => Ok(EventDisposition::Handled),
        RichEvent::MouseUp { .. } => {
            session.dragging_tab = None;
            Ok(EventDisposition::Handled)
        }
        RichEvent::MouseDragged { point, .. } => {
            let (x, y) = ae_appkit::content_point_to_css(point, total_h);
            if y < ae_shell::window_chrome::TAB_ROW_HEIGHT {
                session.handle_drag(x, handle)?;
            }
            Ok(EventDisposition::Handled)
        }
        RichEvent::MouseMoved { point } => {
            let (x, y) = ae_appkit::content_point_to_css(point, total_h);
            let next_hover = if y < chrome_h {
                let state = session.chrome_state();
                match hit_test_state(&state, x, y) {
                    Some(ChromeHit::TrafficLights | ChromeHit::TitlebarDrag) => None,
                    other => other,
                }
            } else {
                None
            };
            if next_hover != session.hovered {
                session.hovered = next_hover;
                session.present(handle)?;
            }
            Ok(EventDisposition::ForwardToAppKit)
        }
        RichEvent::ScrollWheel { point, dx, dy, .. } => {
            let (x, y) = ae_appkit::content_point_to_css(point, total_h);
            if y < ae_shell::window_chrome::TAB_ROW_HEIGHT {
                session.scroll_tab_strip(dx, dy, handle)?;
                return Ok(EventDisposition::Handled);
            }
            if y < chrome_h {
                return Ok(EventDisposition::Handled);
            }
            let zoom = f64::from(session.active().zoom_percent) / 100.0;
            #[allow(clippy::cast_possible_truncation)]
            let (lx, ly) = ((x / zoom) as f32, ((y - chrome_h) / zoom) as f32);
            #[allow(clippy::cast_possible_truncation)]
            let (delta_x, delta_y) = ((-dx / zoom) as f32, (-dy / zoom) as f32);
            let (_, _, acc_x, acc_y) = pending_scroll.get().unwrap_or((lx, ly, 0.0, 0.0));
            pending_scroll.set(Some((lx, ly, acc_x + delta_x, acc_y + delta_y)));
            Ok(EventDisposition::Handled)
        }
        RichEvent::KeyDown {
            text,
            unmodified,
            key_code,
            modifiers,
        } => {
            session.handle_key_down(&text, &unmodified, key_code, modifiers, handle)?;
            Ok(EventDisposition::Handled)
        }
        RichEvent::Resized { content_pts } => {
            let (w, h) = (pts_to_u32(content_pts.0), pts_to_u32(content_pts.1));
            session.resize(w, h, handle)?;
            Ok(EventDisposition::Handled)
        }
        RichEvent::AppearanceChanged { appearance } => {
            if !session.theme_locked {
                let new_theme = match appearance {
                    Appearance::Light => ThemeMode::Light,
                    Appearance::Dark => ThemeMode::Dark,
                };
                if new_theme != session.theme {
                    session.theme = new_theme;
                    if matches!(session.active().url.as_str(), "about:newtab" | "about:aux") {
                        let url = session.active().url.clone();
                        let _ = session.load_internal_page(&url);
                    }
                    session.present(handle)?;
                }
            }
            Ok(EventDisposition::Handled)
        }
    }
}

fn idle_tick(
    session: &mut Session,
    handle: &mut Window,
    started: Instant,
    pending_scroll: &PendingScroll,
) -> Result<(), String> {
    if session.should_close {
        return Ok(());
    }
    let now_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    let ticked = session.active_mut().browser.tick(now_ms).unwrap_or(false);
    let mut scrolled = false;
    if let Some((x, y, dx, dy)) = pending_scroll.take()
        && (dx != 0.0 || dy != 0.0)
    {
        scrolled = session.active_mut().browser.scroll_at(x, y, dx, dy).is_ok();
    }
    let is_network =
        session.active().url.starts_with("http://") || session.active().url.starts_with("https://");
    let anim_due = session.animated.get()
        && (!is_network || session.last_anim_present.elapsed() >= Duration::from_millis(500));
    if ticked || scrolled || anim_due {
        session.active_mut().invalidate_cache();
        session.last_anim_present = Instant::now();
        session.present(handle)?;
    }
    Ok(())
}

fn format_receipt(
    session: &Session,
    backing_scale: f64,
    pump_receipt: &ae_appkit::Receipt,
) -> String {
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
    let title = session.active().title();
    [
        format!(
            "window=created {}x{} title={title} chrome={CHROME_HEIGHT}",
            session.width, session.height
        ),
        format!("tabs={}", session.tabs.len()),
        format!("frames_presented={}", pump_receipt.frames_presented),
        format!("close_reason={}", pump_receipt.close_reason),
        format!("events_handled={}", pump_receipt.events_handled),
        format!("clicks={}", pump_receipt.clicks),
        format!("keys={}", pump_receipt.keys),
        format!("resizes={}", pump_receipt.resizes),
        format!("typed_refused={}", session.counters.refused_chars),
        format!("navigations={}", session.counters.navigations),
        format!("navigation_failure={failures}"),
        format!("scripts_executed={scripts}"),
        format!("script_errors={script_errors}"),
        format!("backing_scale={backing_scale}"),
    ]
    .join("\n")
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn scale_u32(value: u32, dpr: f64) -> u32 {
    ((f64::from(value) * dpr).round() as u32).max(1)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn pts_to_u32(value: f64) -> u32 {
    if !value.is_finite() {
        return 1;
    }
    (value.round().clamp(1.0, 16_384.0) as u32).max(1)
}

#[cfg(test)]
mod tests {
    use super::{CHROME_HEIGHT, composite_retina, document_title};
    use ae_raster::Image;
    use ae_shell::window_chrome::{
        CHROME_HEIGHT_PX, ChromeState, ThemeMode, chrome_html_scaled, paint_overlay_scrollbar,
    };

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn solid_image(
        width: u32,
        height: u32,
        color: [u8; 4],
    ) -> Result<Image, Box<dyn std::error::Error>> {
        let mut pixels = Vec::with_capacity(usize::try_from(width * height * 4)?);
        for _ in 0..width * height {
            pixels.extend_from_slice(&color);
        }
        Ok(Image::new(width, height, pixels)?)
    }

    #[test]
    fn composite_retina_upscales_page_below_retina_chrome() -> TestResult {
        let page = solid_image(4, 6, [10, 20, 30, 255])?;
        let chrome = solid_image(8, CHROME_HEIGHT_PX * 2, [200, 0, 0, 255])?;
        let frame = composite_retina(&page, &chrome, 8, 12)?;
        assert_eq!((frame.width, frame.height), (8, CHROME_HEIGHT_PX * 2 + 12));
        assert_eq!(frame.pixel(0, 0), Some([200, 0, 0, 255]));
        assert_eq!(
            frame.pixel(0, CHROME_HEIGHT_PX * 2),
            Some([10, 20, 30, 255])
        );
        assert!((CHROME_HEIGHT - f64::from(CHROME_HEIGHT_PX)).abs() < f64::EPSILON);
        let _ = chrome_html_scaled(&ChromeState::default(), 2.0);
        Ok(())
    }

    #[test]
    fn overlay_scrollbar_paints_only_when_overflowing() -> TestResult {
        let page = solid_image(80, 200, [255, 255, 255, 255])?;
        let chrome = solid_image(80, CHROME_HEIGHT_PX * 2, [220, 220, 220, 255])?;
        let mut frame = composite_retina(&page, &chrome, 80, 200)?;
        paint_overlay_scrollbar(
            &mut frame,
            CHROME_HEIGHT_PX * 2,
            100.0,
            400.0,
            50.0,
            2.0,
            ThemeMode::Light,
        );
        let right = frame
            .pixel(72, CHROME_HEIGHT_PX * 2 + 30)
            .unwrap_or([255, 255, 255, 255]);
        assert!(right[0] < 250);
        Ok(())
    }

    #[test]
    fn document_title_reads_the_title_element() -> TestResult {
        let mut document = ae_dom::Document::new()?;
        document.set_document_html(
            "<!doctype html><html><head><title> Hello </title></head>\
             <body><svg><title>Logo</title></svg></body></html>",
        )?;
        assert_eq!(document_title(&document).as_deref(), Some(" Hello "));
        Ok(())
    }

    #[test]
    fn zoom_clamps_and_theme_precedence_is_deterministic() {
        assert_eq!(super::next_zoom_percent(100, 15, false), 115);
        assert_eq!(super::next_zoom_percent(250, 15, false), 250);
        assert_eq!(super::next_zoom_percent(50, -15, false), 50);
        assert_eq!(super::next_zoom_percent(145, 0, true), 100);

        assert_eq!(
            super::resolve_initial_theme(
                Some(ThemeMode::Light),
                Some("dark"),
                ae_appkit::Appearance::Dark
            ),
            (ThemeMode::Light, true)
        );
        assert_eq!(
            super::resolve_initial_theme(None, Some("light"), ae_appkit::Appearance::Dark),
            (ThemeMode::Light, true)
        );
        assert_eq!(
            super::resolve_initial_theme(None, None, ae_appkit::Appearance::Dark),
            (ThemeMode::Dark, false)
        );
    }

    #[test]
    fn shared_subresource_cache_clones_and_clears_across_repaints() {
        let cache = ae_shell_headless::render::SharedSubresourceCache::new();
        let cloned = cache.clone();
        assert!(cache.is_empty());
        assert_eq!(cache, cloned);
        cloned.clear();
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn page_render_dimensions_combines_dpr_and_zoom_for_retina() {
        let (lw, lh, ds) = super::page_render_dimensions(1120, 682, 2.0, 100);
        assert!((lw * ds - 2240.0).abs() < 0.01);
        assert!((lh * ds - 1364.0).abs() < 0.01);
        assert!((ds - 2.0).abs() < f64::EPSILON);

        let (zlw, zlh, zds) = super::page_render_dimensions(1120, 682, 2.0, 125);
        assert!((zlw * zds - 2240.0).abs() < 0.01);
        assert!((zlh * zds - 1364.0).abs() < 0.01);
        assert!((zds - 2.5).abs() < f64::EPSILON);
    }
}
