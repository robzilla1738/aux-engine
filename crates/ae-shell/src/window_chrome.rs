//! Browser chrome, layout, hit-testing, omnibox editing, and built-in pages
//! (`about:newtab`, `about:aux`, error/offline, and crash recovery) for the
//! native macOS reference browser ("Aux Engine Preview").
//!
//! Chrome HTML renders through Aux Engine itself (scaled cleanly by `dpr` for
//! crisp 2x Retina text and surfaces), and [`paint_chrome_overlays`] composites
//! anti-aliased vector icons and progress/spinner strokes via
//! [`crate::chrome_icons`] (`ae_raster::CpuRasterizer`).
//!
//! Spec: WHATWG HTML §7.3 (`Window` browsing context) and Aux Engine SPEC §21.

use std::fmt::Write as _;

use ae_raster::Image;

use crate::chrome_icons::{IconKind, SpinnerArc, draw_icon, draw_rounded_pill, draw_spinner_arc};

/// Axis-aligned rectangle `(left, top, width, height)` in CSS points.
pub type RectF = (f64, f64, f64, f64);

/// Geometry of the find-in-page bar controls in CSS points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FindBarRects {
    /// Query input field rectangle.
    pub input: RectF,
    /// Previous match button rectangle.
    pub prev: RectF,
    /// Next match button rectangle.
    pub next: RectF,
    /// Close button rectangle.
    pub close: RectF,
}

#[allow(clippy::cast_possible_truncation)]
const fn f64_to_f32(val: f64) -> f32 {
    val as f32
}

#[allow(clippy::cast_precision_loss)]
const fn u32_to_f32(val: u32) -> f32 {
    val as f32
}

#[allow(clippy::cast_precision_loss)]
const fn usize_to_f64(val: usize) -> f64 {
    val as f64
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn f64_to_usize_clamped(val: f64, min: usize, max: usize) -> usize {
    if !val.is_finite() || val <= 0.0 {
        return min;
    }
    (val as usize).clamp(min, max)
}

/// Height of the tab strip row (integrated with macOS traffic lights) in CSS points.
pub const TAB_ROW_HEIGHT: f64 = 38.0;

/// Height of the navigation toolbar row in CSS points.
pub const TOOLBAR_HEIGHT: f64 = 40.0;

/// Height of the main chrome band (tab strip + toolbar) in CSS points.
pub const CHROME_HEIGHT: f64 = TAB_ROW_HEIGHT + TOOLBAR_HEIGHT;

/// [`CHROME_HEIGHT`] as a whole point count.
pub const CHROME_HEIGHT_PX: u32 = 78;

/// Height of the find-in-page bar when open, in CSS points.
pub const FIND_BAR_HEIGHT: f64 = 38.0;

/// [`FIND_BAR_HEIGHT`] as a whole point count.
pub const FIND_BAR_HEIGHT_PX: u32 = 38;

/// Left inset reserved for macOS traffic lights in the integrated titlebar.
pub const TRAFFIC_LIGHT_INSET: f64 = 78.0;

/// Maximum / minimum tab width in CSS points.
pub const TAB_MAX_WIDTH: f64 = 196.0;
pub const TAB_MIN_WIDTH: f64 = 108.0;
const TAB_GAP: f64 = 4.0;
const NEW_TAB_BTN_SIZE: f64 = 26.0;
const OVERFLOW_BTN_SIZE: f64 = 22.0;

/// Width of the overlay scrollbar column in CSS points.
pub const SCROLLBAR_WIDTH: f64 = 10.0;

/// [`SCROLLBAR_WIDTH`] as a whole point count.
pub const SCROLLBAR_WIDTH_PX: u32 = 10;

/// Smallest scrollbar thumb height in CSS points.
pub const MIN_SCROLLBAR_THUMB: f64 = 28.0;

const TOOLBAR_TOP: f64 = TAB_ROW_HEIGHT;
const NAV_BTN_SIZE: f64 = 28.0;
const NAV_BTN_TOP: f64 = TOOLBAR_TOP + 6.0;
const BACK_LEFT: f64 = 12.0;
const FORWARD_LEFT: f64 = 44.0;
const RELOAD_LEFT: f64 = 76.0;
const ADDRESS_LEFT: f64 = 114.0;
const ABOUT_BTN_WIDTH: f64 = 28.0;
const ADDRESS_RIGHT_RESERVE: f64 = 52.0;
const ADDRESS_TOP: f64 = TOOLBAR_TOP + 5.0;
const ADDRESS_HEIGHT: f64 = 30.0;
const CLOSE_SIZE: f64 = 16.0;

/// Visual theme matching macOS system appearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    /// Light Aqua palette.
    #[default]
    Light,
    /// Dark Aqua palette.
    Dark,
}

/// User motion preference (`prefers-reduced-motion`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MotionPreference {
    /// Standard animated chrome indicators.
    #[default]
    Full,
    /// Calm static indicators respecting macOS Reduce Motion.
    Reduced,
}

#[derive(Debug, Clone, Copy)]
struct Palette {
    strip_bg: &'static str,
    toolbar_bg: &'static str,
    tab_active_bg: &'static str,
    tab_hover_bg: &'static str,
    btn_hover_bg: &'static str,
    omnibox_bg: &'static str,
    omnibox_editing_bg: &'static str,
    find_bg: &'static str,
    text: &'static str,
    text_secondary: &'static str,
    text_muted: &'static str,
    hairline: &'static str,
    strong_hairline: &'static str,
    brand: &'static str,
    selection_bg: &'static str,
    badge_bg: &'static str,
    danger: &'static str,
    icon_text: [u8; 4],
    icon_secondary: [u8; 4],
    icon_disabled: [u8; 4],
    icon_brand: [u8; 4],
    icon_danger: [u8; 4],
    icon_warning: [u8; 4],
}

const LIGHT_PALETTE: Palette = Palette {
    strip_bg: "#ebebf0",
    toolbar_bg: "#f7f7f9",
    tab_active_bg: "#ffffff",
    tab_hover_bg: "#e1e1e7",
    btn_hover_bg: "#e6e6eb",
    omnibox_bg: "#ffffff",
    omnibox_editing_bg: "#ffffff",
    find_bg: "#f4f4f6",
    text: "#18181b",
    text_secondary: "#6e6e73",
    text_muted: "#8e8e93",
    hairline: "rgba(0, 0, 0, 0.09)",
    strong_hairline: "rgba(0, 0, 0, 0.14)",
    brand: "#2563eb",
    selection_bg: "rgba(37, 99, 235, 0.22)",
    badge_bg: "rgba(0, 0, 0, 0.05)",
    danger: "#dc2626",
    icon_text: [24, 24, 27, 255],
    icon_secondary: [110, 110, 115, 255],
    icon_disabled: [180, 180, 186, 255],
    icon_brand: [37, 99, 235, 255],
    icon_danger: [220, 38, 38, 255],
    icon_warning: [180, 83, 9, 255],
};

const DARK_PALETTE: Palette = Palette {
    strip_bg: "#1c1c1f",
    toolbar_bg: "#26262a",
    tab_active_bg: "#34343a",
    tab_hover_bg: "#28282d",
    btn_hover_bg: "#36363c",
    omnibox_bg: "#1b1b1e",
    omnibox_editing_bg: "#161618",
    find_bg: "#232327",
    text: "#f4f4f5",
    text_secondary: "#a1a1aa",
    text_muted: "#71717a",
    hairline: "rgba(255, 255, 255, 0.09)",
    strong_hairline: "rgba(255, 255, 255, 0.16)",
    brand: "#60a5fa",
    selection_bg: "rgba(96, 165, 250, 0.30)",
    badge_bg: "rgba(255, 255, 255, 0.08)",
    danger: "#f87171",
    icon_text: [244, 244, 245, 255],
    icon_secondary: [161, 161, 170, 255],
    icon_disabled: [82, 82, 91, 255],
    icon_brand: [96, 165, 250, 255],
    icon_danger: [248, 113, 113, 255],
    icon_warning: [251, 191, 36, 255],
};

const fn palette(theme: ThemeMode) -> Palette {
    match theme {
        ThemeMode::Light => LIGHT_PALETTE,
        ThemeMode::Dark => DARK_PALETTE,
    }
}

/// Security / protocol state shown honestly in the omnibox indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SecurityKind {
    /// Internal `about:` / New Tab / About page.
    #[default]
    Internal,
    /// `https://` transport via `rustls` (still marked experimental preview).
    Https,
    /// Plaintext `http://` transport.
    HttpInsecure,
    /// Local `file://` document.
    LocalFile,
}

impl SecurityKind {
    /// Derives protocol indicator from a URL.
    #[must_use]
    pub fn from_url(url: &str) -> Self {
        let lower = url.trim().to_ascii_lowercase();
        if lower.starts_with("https://") {
            Self::Https
        } else if lower.starts_with("http://") {
            Self::HttpInsecure
        } else if lower.starts_with("file://") {
            Self::LocalFile
        } else {
            Self::Internal
        }
    }

    /// Honest, non-overstated status description when clicked.
    #[must_use]
    pub const fn summary_note(self) -> &'static str {
        match self {
            Self::Internal => "Aux Engine Preview internal surface",
            Self::Https => "HTTPS via rustls · Aux Engine Research Preview (experimental)",
            Self::HttpInsecure => "Not secure (unencrypted HTTP) · Aux Engine Research Preview",
            Self::LocalFile => "Local file on disk · Aux Engine Research Preview",
        }
    }
}

/// One tab as the chrome draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ChromeTab {
    /// Visible title.
    pub title: String,
    /// Whether the tab's document reported a script error (kept subtle, never alarmist).
    pub has_error: bool,
    /// Whether the tab is currently loading.
    pub loading: bool,
    /// Whether the tab's renderer crashed / requires recovery.
    pub crashed: bool,
    /// Whether the tab's page stopped answering within the hang threshold.
    pub unresponsive: bool,
    /// Single-character or short favicon monogram derived from host/title.
    pub badge_char: Option<char>,
}

impl ChromeTab {
    /// Convenience constructor with default flags.
    #[must_use]
    pub fn simple(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            has_error: false,
            loading: false,
            crashed: false,
            unresponsive: false,
            badge_char: None,
        }
    }
}

/// Find-in-page bar state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FindBarState {
    /// Whether the find bar is visible.
    pub open: bool,
    /// Whether the find input currently holds keyboard focus.
    pub focused: bool,
    /// Current query text.
    pub query: String,
    /// 1-based active match index (`0` if none).
    pub active_match: usize,
    /// Total matches in the active page.
    pub total_matches: usize,
}

/// Omnibox editing state with caret and optional selection anchor.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OmniboxEditState {
    /// Current text buffer.
    pub text: String,
    /// Caret position in Unicode scalar (`char`) indices `[0..=len]`.
    pub caret: usize,
    /// Optional selection anchor in char indices.
    pub anchor: Option<usize>,
    /// Active marked-text (IME composition) range in char indices `(start, end)`.
    pub marked: Option<(usize, usize)>,
}

impl OmniboxEditState {
    /// Creates an edit buffer with caret at end.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let caret = text.chars().count();
        Self {
            text,
            caret,
            anchor: None,
            marked: None,
        }
    }

    /// Whether an active marked-text (IME) composition range is present.
    #[must_use]
    pub const fn has_marked_text(&self) -> bool {
        self.marked.is_some()
    }

    /// Updates or starts marked-text (IME) composition, replacing any active
    /// marked range or selection.
    pub fn set_marked_text(&mut self, text: &str) {
        let start = if let Some((m0, m1)) = self.marked.take() {
            let b0 = char_to_byte(&self.text, m0);
            let b1 = char_to_byte(&self.text, m1);
            self.text.replace_range(b0..b1, "");
            m0
        } else {
            let _ = self.delete_selection();
            self.caret
        };
        if text.is_empty() {
            self.caret = start;
            self.anchor = None;
            return;
        }
        let byte_idx = char_to_byte(&self.text, start);
        self.text.insert_str(byte_idx, text);
        let end = start.saturating_add(text.chars().count());
        self.marked = Some((start, end));
        self.caret = end;
        self.anchor = None;
    }

    /// Commits marked-text composition with `text` (or keeps the current marked
    /// text when `text` is `None`).
    pub fn commit_marked_text(&mut self, text: Option<&str>) {
        if let Some(committed) = text {
            let start = if let Some((m0, m1)) = self.marked.take() {
                let b0 = char_to_byte(&self.text, m0);
                let b1 = char_to_byte(&self.text, m1);
                self.text.replace_range(b0..b1, "");
                m0
            } else {
                let _ = self.delete_selection();
                self.caret
            };
            let byte_idx = char_to_byte(&self.text, start);
            self.text.insert_str(byte_idx, committed);
            self.caret = start.saturating_add(committed.chars().count());
            self.anchor = None;
        } else if let Some((_, end)) = self.marked.take() {
            self.caret = end;
            self.anchor = None;
        }
    }

    /// Cancels any active marked-text composition, removing the uncommitted slice.
    pub fn cancel_marked_text(&mut self) -> bool {
        let Some((m0, m1)) = self.marked.take() else {
            return false;
        };
        let b0 = char_to_byte(&self.text, m0);
        let b1 = char_to_byte(&self.text, m1);
        self.text.replace_range(b0..b1, "");
        self.caret = m0;
        self.anchor = None;
        true
    }

    /// Selects the entire buffer (`Cmd+A`).
    pub fn select_all(&mut self) {
        self.marked = None;
        let len = self.text.chars().count();
        self.anchor = Some(0);
        self.caret = len;
    }

    /// Replaces the buffer and selects all (for `Cmd+L` or clicking the omnibox).
    pub fn focus_and_select_all(&mut self, text: &str) {
        self.marked = None;
        text.clone_into(&mut self.text);
        self.select_all();
    }

    /// Returns ordered `(start_char, end_char)` when a non-empty selection exists.
    #[must_use]
    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        if anchor == self.caret {
            None
        } else {
            Some((anchor.min(self.caret), anchor.max(self.caret)))
        }
    }

    /// Returns the currently selected substring, if any.
    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection_range()?;
        Some(self.text.chars().skip(start).take(end - start).collect())
    }

    /// Deletes the active selection if non-empty, placing the caret at `start`.
    pub fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection_range() else {
            return false;
        };
        let byte_start = char_to_byte(&self.text, start);
        let byte_end = char_to_byte(&self.text, end);
        self.text.replace_range(byte_start..byte_end, "");
        self.caret = start;
        self.anchor = None;
        true
    }

    /// Inserts `s` at caret (replacing any active selection).
    pub fn insert_str(&mut self, s: &str) {
        let _ = self.delete_selection();
        let byte_idx = char_to_byte(&self.text, self.caret);
        self.text.insert_str(byte_idx, s);
        self.caret = self.caret.saturating_add(s.chars().count());
        self.anchor = None;
    }

    /// Deletes one char before caret (or deletes active selection).
    pub fn backspace(&mut self) {
        if self.delete_selection() || self.caret == 0 {
            self.anchor = None;
            return;
        }
        let prev = self.caret - 1;
        let b0 = char_to_byte(&self.text, prev);
        let b1 = char_to_byte(&self.text, self.caret);
        self.text.replace_range(b0..b1, "");
        self.caret = prev;
        self.anchor = None;
    }

    /// Deletes one char after caret (or deletes active selection).
    pub fn delete_forward(&mut self) {
        if self.delete_selection() {
            return;
        }
        let len = self.text.chars().count();
        if self.caret >= len {
            return;
        }
        let b0 = char_to_byte(&self.text, self.caret);
        let b1 = char_to_byte(&self.text, self.caret + 1);
        self.text.replace_range(b0..b1, "");
        self.anchor = None;
    }

    /// Moves caret left, extending selection when `extend` is true.
    pub fn move_left(&mut self, extend: bool) {
        if !extend && let Some((start, _)) = self.selection_range() {
            self.caret = start;
            self.anchor = None;
            return;
        }
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
        self.caret = self.caret.saturating_sub(1);
        if !extend {
            self.anchor = None;
        }
    }

    /// Moves caret right, extending selection when `extend` is true.
    pub fn move_right(&mut self, extend: bool) {
        if !extend && let Some((_, end)) = self.selection_range() {
            self.caret = end;
            self.anchor = None;
            return;
        }
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
        let len = self.text.chars().count();
        self.caret = (self.caret + 1).min(len);
        if !extend {
            self.anchor = None;
        }
    }

    /// Moves caret to start (`Home`), optionally extending selection.
    pub fn move_home(&mut self, extend: bool) {
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
        self.caret = 0;
        if !extend {
            self.anchor = None;
        }
    }

    /// Moves caret to end (`End`), optionally extending selection.
    pub fn move_end(&mut self, extend: bool) {
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
        self.caret = self.text.chars().count();
        if !extend {
            self.anchor = None;
        }
    }

    /// Moves caret one word left (`Option+Left`), optionally extending selection.
    pub fn move_word_left(&mut self, extend: bool) {
        if !extend && let Some((start, _)) = self.selection_range() {
            self.caret = start;
            self.anchor = None;
            return;
        }
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
        self.caret = prev_word_boundary(&self.text, self.caret);
        if !extend {
            self.anchor = None;
        }
    }

    /// Moves caret one word right (`Option+Right`), optionally extending selection.
    pub fn move_word_right(&mut self, extend: bool) {
        if !extend && let Some((_, end)) = self.selection_range() {
            self.caret = end;
            self.anchor = None;
            return;
        }
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
        self.caret = next_word_boundary(&self.text, self.caret);
        if !extend {
            self.anchor = None;
        }
    }

    /// Deletes from the previous word boundary to the caret (`Option+Backspace`).
    pub fn delete_word_backward(&mut self) {
        if self.delete_selection() || self.caret == 0 {
            self.anchor = None;
            return;
        }
        let target = prev_word_boundary(&self.text, self.caret);
        let b0 = char_to_byte(&self.text, target);
        let b1 = char_to_byte(&self.text, self.caret);
        self.text.replace_range(b0..b1, "");
        self.caret = target;
        self.anchor = None;
    }

    /// Deletes from the caret to the next word boundary (`Option+ForwardDelete`).
    pub fn delete_word_forward(&mut self) {
        if self.delete_selection() {
            return;
        }
        let target = next_word_boundary(&self.text, self.caret);
        if target <= self.caret {
            return;
        }
        let b0 = char_to_byte(&self.text, self.caret);
        let b1 = char_to_byte(&self.text, target);
        self.text.replace_range(b0..b1, "");
        self.anchor = None;
    }

    /// Deletes from the start of the buffer to the caret (`Cmd+Backspace`).
    pub fn delete_to_start(&mut self) {
        if self.delete_selection() || self.caret == 0 {
            self.anchor = None;
            return;
        }
        let b1 = char_to_byte(&self.text, self.caret);
        self.text.replace_range(0..b1, "");
        self.caret = 0;
        self.anchor = None;
    }

    /// Deletes from the caret to the end of the buffer (`Ctrl+K`).
    pub fn delete_to_end(&mut self) {
        if self.delete_selection() {
            return;
        }
        let b0 = char_to_byte(&self.text, self.caret);
        self.text.truncate(b0);
        self.anchor = None;
    }
}

fn prev_word_boundary(text: &str, caret: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let mut i = caret.min(chars.len());
    while i > 0 && !chars[i - 1].is_alphanumeric() {
        i -= 1;
    }
    while i > 0 && chars[i - 1].is_alphanumeric() {
        i -= 1;
    }
    i
}

fn next_word_boundary(text: &str, caret: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut i = caret.min(len);
    while i < len && !chars[i].is_alphanumeric() {
        i += 1;
    }
    while i < len && chars[i].is_alphanumeric() {
        i += 1;
    }
    i
}

fn char_to_byte(text: &str, char_idx: usize) -> usize {
    text.char_indices()
        .nth(char_idx)
        .map_or(text.len(), |(byte_idx, _)| byte_idx)
}

/// Everything the chrome drawing needs from the session.
#[derive(Debug, Clone, PartialEq)]
pub struct ChromeState {
    /// Chrome width in CSS points.
    pub width: f64,
    /// Open tabs in strip order.
    pub tabs: Vec<ChromeTab>,
    /// Index of the active tab.
    pub active: usize,
    /// Horizontal tab scroll offset (index of first visible tab).
    pub tab_scroll: usize,
    /// Currently hovered control (for subtle macOS hover pills & tab close visibility).
    pub hovered: Option<ChromeHit>,
    /// Address bar display text (when not editing) or live buffer (when editing).
    pub address: String,
    /// Whether the address bar has keyboard focus.
    pub editing: bool,
    /// Caret char index inside `address` when `editing` is true.
    pub caret: usize,
    /// Optional selection range `(start_char, end_char)` inside `address`.
    pub selection: Option<(usize, usize)>,
    /// Protocol / security indicator for the active tab.
    pub security: SecurityKind,
    /// Transient status line (shown cleanly without hiding URL).
    pub status: String,
    /// Whether a back entry exists.
    pub can_go_back: bool,
    /// Whether a forward entry exists.
    pub can_go_forward: bool,
    /// Loading progress `[0.0, 1.0]` when loading, or `None`.
    pub loading_progress: Option<f64>,
    /// Spinner animation phase in radians.
    pub spinner_phase: f32,
    /// Current zoom percentage (100 = 100%).
    pub zoom_percent: u32,
    /// Active system theme.
    pub theme: ThemeMode,
    /// User motion preference (`prefers-reduced-motion`).
    pub motion: MotionPreference,
    /// Find-in-page bar state.
    pub find: FindBarState,
}

impl Default for ChromeState {
    fn default() -> Self {
        Self {
            width: 1024.0,
            tabs: vec![ChromeTab::simple("New Tab")],
            active: 0,
            tab_scroll: 0,
            hovered: None,
            address: String::new(),
            editing: false,
            caret: 0,
            selection: None,
            security: SecurityKind::Internal,
            status: String::new(),
            can_go_back: false,
            can_go_forward: false,
            loading_progress: None,
            spinner_phase: 0.0,
            zoom_percent: 100,
            theme: ThemeMode::Light,
            motion: MotionPreference::Full,
            find: FindBarState::default(),
        }
    }
}

/// One action offered by the native page context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextMenuAction {
    /// Navigate back in session history.
    Back,
    /// Navigate forward in session history.
    Forward,
    /// Reload the active page, or stop if currently loading.
    ReloadOrStop,
    /// Open the right-clicked link in a new tab.
    OpenLinkInNewTab(String),
    /// Copy the right-clicked link URL to the OS clipboard.
    CopyLinkAddress(String),
    /// Copy selected page text (or focused control value) to the OS clipboard.
    CopySelection,
}

/// One row in a [`ContextMenuState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenuItem {
    /// Visible macOS-style menu label.
    pub label: String,
    /// Action executed when clicked while enabled.
    pub action: ContextMenuAction,
    /// Accurate enabled state (disabled rows render muted and ignore clicks).
    pub enabled: bool,
}

/// Native page context menu overlay state.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextMenuState {
    /// Requested anchor X in window CSS points.
    pub x: f64,
    /// Requested anchor Y in window CSS points.
    pub y: f64,
    /// Ordered menu items (zero decorative or non-functional entries).
    pub items: Vec<ContextMenuItem>,
    /// Currently hovered item index, if any.
    pub hovered: Option<usize>,
}

const CONTEXT_MENU_WIDTH: f64 = 196.0;
const CONTEXT_MENU_ROW_H: f64 = 28.0;
const CONTEXT_MENU_PAD_Y: f64 = 6.0;

impl ContextMenuState {
    /// Menu rectangle clamped within `(viewport_w, viewport_h)` in window CSS points.
    #[must_use]
    pub fn clamped_rect(&self, viewport_w: f64, viewport_h: f64) -> RectF {
        let h = CONTEXT_MENU_PAD_Y * 2.0 + usize_to_f64(self.items.len()) * CONTEXT_MENU_ROW_H;
        let max_x = (viewport_w - CONTEXT_MENU_WIDTH - 8.0).max(8.0);
        let max_y = (viewport_h - h - 8.0).max(CHROME_HEIGHT + 4.0);
        let left = self.x.clamp(8.0, max_x);
        let top = self.y.clamp(CHROME_HEIGHT + 4.0, max_y);
        (left, top, CONTEXT_MENU_WIDTH, h)
    }

    /// Returns the item index at window CSS point `(x, y)`, or `None` if outside.
    #[must_use]
    pub fn hit_test(&self, x: f64, y: f64, viewport_w: f64, viewport_h: f64) -> Option<usize> {
        let (left, top, w, h) = self.clamped_rect(viewport_w, viewport_h);
        if !point_in_rect(x, y, (left, top, w, h)) {
            return None;
        }
        let rel_y = y - top - CONTEXT_MENU_PAD_Y;
        if rel_y < 0.0 {
            return None;
        }
        let idx = f64_to_usize_clamped((rel_y / CONTEXT_MENU_ROW_H).floor(), 0, self.items.len());
        (idx < self.items.len()).then_some(idx)
    }
}

/// Builds HTML for a [`ContextMenuState`] scaled by `dpr`, returning its clamped
/// logical rectangle and HTML document.
#[must_use]
pub fn context_menu_html_scaled(
    menu: &ContextMenuState,
    viewport_w: f64,
    viewport_h: f64,
    dpr: f64,
    theme: ThemeMode,
) -> (RectF, String) {
    let dpr = if dpr.is_finite() && dpr >= 1.0 {
        dpr
    } else {
        1.0
    };
    let pal = palette(theme);
    let rect = menu.clamped_rect(viewport_w, viewport_h);
    let w_px = px(rect.2, dpr);
    let h_px = px(rect.3, dpr);
    let pad_y = px(CONTEXT_MENU_PAD_Y, dpr);
    let row_h = px(CONTEXT_MENU_ROW_H, dpr);
    let radius = px(10.0, dpr);
    let item_radius = px(6.0, dpr);
    let fs = px(12.5, dpr);
    let mut rows = String::new();
    for (idx, item) in menu.items.iter().enumerate() {
        let is_hovered = item.enabled && menu.hovered == Some(idx);
        let row_bg = if is_hovered { pal.brand } else { "transparent" };
        let fg = if is_hovered {
            "#ffffff"
        } else if item.enabled {
            pal.text
        } else {
            pal.text_muted
        };
        let top = pad_y + usize_to_f64(idx) * row_h;
        let _ = write!(
            rows,
            "<div style=\"position:absolute;left:{ml}px;top:{top}px;width:{iw}px;height:{row_h}px;\
             padding-left:{pl}px;line-height:{row_h}px;border-radius:{item_radius}px;\
             background:{row_bg};color:{fg};font-size:{fs}px;font-weight:400;white-space:nowrap\">{}</div>",
            escape_html(&item.label),
            ml = px(6.0, dpr),
            iw = px(rect.2 - 12.0, dpr),
            pl = px(10.0, dpr),
        );
    }
    let html = format!(
        "<!doctype html><html><head><style>\
         *{{box-sizing:border-box}}\
         html,body{{margin:0;width:{w_px}px;height:{h_px}px;background:transparent;\
         font-family:-apple-system,'SF Pro Text',system-ui,sans-serif;overflow:hidden}}\
         </style></head><body>\
         <div style=\"position:absolute;left:0;top:0;width:{w_px}px;height:{h_px}px;\
         background:{bg};border:{bw:.1}px solid {hl};border-radius:{radius}px\">{rows}</div>\
         </body></html>",
        bg = pal.toolbar_bg,
        bw = (1.0 * dpr).max(1.0),
        hl = pal.strong_hairline,
    );
    (rect, html)
}

/// Alpha-composites `overlay` onto `frame` at pixel coordinates `(dst_x, dst_y)`.
pub fn composite_overlay(frame: &mut Image, overlay: &Image, dst_x: u32, dst_y: u32) {
    let fw = usize::try_from(frame.width).unwrap_or(0);
    let fh = usize::try_from(frame.height).unwrap_or(0);
    let ow = usize::try_from(overlay.width).unwrap_or(0);
    let oh = usize::try_from(overlay.height).unwrap_or(0);
    let dx0 = usize::try_from(dst_x).unwrap_or(0);
    let dy0 = usize::try_from(dst_y).unwrap_or(0);
    for oy in 0..oh {
        let fy = dy0.saturating_add(oy);
        if fy >= fh {
            break;
        }
        for ox in 0..ow {
            let fx = dx0.saturating_add(ox);
            if fx >= fw {
                break;
            }
            let src_off = (oy * ow + ox) * 4;
            let dst_off = (fy * fw + fx) * 4;
            if src_off + 4 > overlay.pixels.len() || dst_off + 4 > frame.pixels.len() {
                continue;
            }
            let sa = u32::from(overlay.pixels[src_off + 3]);
            if sa == 0 {
                continue;
            }
            if sa == 255 {
                frame.pixels[dst_off..dst_off + 4]
                    .copy_from_slice(&overlay.pixels[src_off..src_off + 4]);
                continue;
            }
            let inv = 255 - sa;
            for ch in 0..3 {
                let s = u32::from(overlay.pixels[src_off + ch]);
                let d = u32::from(frame.pixels[dst_off + ch]);
                let out = (s * sa + d * inv + 127) / 255;
                frame.pixels[dst_off + ch] = u8::try_from(out).unwrap_or(255);
            }
            frame.pixels[dst_off + 3] = 255;
        }
    }
}

impl ChromeState {
    /// Whether the active tab is currently loading.
    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.tabs.get(self.active).is_some_and(|t| t.loading)
    }

    /// Whether the active tab is currently flagged unresponsive.
    #[must_use]
    pub fn is_active_unresponsive(&self) -> bool {
        self.tabs.get(self.active).is_some_and(|t| t.unresponsive)
    }

    /// Total height of the chrome band in CSS points (includes find bar if open).
    #[must_use]
    pub const fn total_height(&self) -> f64 {
        if self.find.open {
            CHROME_HEIGHT + FIND_BAR_HEIGHT
        } else {
            CHROME_HEIGHT
        }
    }

    /// Total height of the chrome band as a whole point count.
    #[must_use]
    pub const fn total_height_px(&self) -> u32 {
        if self.find.open {
            CHROME_HEIGHT_PX + FIND_BAR_HEIGHT_PX
        } else {
            CHROME_HEIGHT_PX
        }
    }
}

/// Computed layout metrics for the tab strip at a given width and tab count.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TabStripLayout {
    /// Width of each individual tab capsule in points.
    pub tab_width: f64,
    /// First visible tab index.
    pub first_visible: usize,
    /// Number of tabs that fit in the strip.
    pub visible_count: usize,
    /// Total tab count.
    pub total_tabs: usize,
    /// Whether left/right overflow scroll chevrons are active.
    pub has_overflow: bool,
    /// Left X of the tab strip content (after traffic lights and optional left chevron).
    pub strip_left: f64,
    /// Total width available for tabs.
    pub strip_width: f64,
}

/// Computes responsive tab widths and overflow window.
#[must_use]
pub fn compute_tab_strip_layout(width: f64, tab_count: usize, tab_scroll: usize) -> TabStripLayout {
    let total = tab_count.max(1);
    let base_left = TRAFFIC_LIGHT_INSET;
    let right_margin = 12.0 + NEW_TAB_BTN_SIZE + 8.0;
    let raw_avail = (width - base_left - right_margin).max(TAB_MIN_WIDTH);
    let max_fit_at_min = f64_to_usize_clamped(
        ((raw_avail + TAB_GAP) / (TAB_MIN_WIDTH + TAB_GAP)).floor(),
        1,
        256,
    );
    let has_overflow = total > max_fit_at_min;
    let (strip_left, strip_width) = if has_overflow {
        (
            base_left + OVERFLOW_BTN_SIZE + 4.0,
            (raw_avail - (OVERFLOW_BTN_SIZE * 2.0 + 10.0)).max(TAB_MIN_WIDTH),
        )
    } else {
        (base_left, raw_avail)
    };
    let visible_count = if has_overflow {
        f64_to_usize_clamped(
            ((strip_width + TAB_GAP) / (TAB_MIN_WIDTH + TAB_GAP)).floor(),
            1,
            256,
        )
    } else {
        total
    };
    let max_scroll = total.saturating_sub(visible_count);
    let first_visible = tab_scroll.min(max_scroll);
    let slots = visible_count.min(total);
    let tab_width = (((strip_width + TAB_GAP) / usize_to_f64(slots)) - TAB_GAP)
        .clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH);
    TabStripLayout {
        tab_width,
        first_visible,
        visible_count: slots,
        total_tabs: total,
        has_overflow,
        strip_left,
        strip_width,
    }
}

/// One interactive region of the chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChromeHit {
    /// Inside the macOS traffic-light controls (must forward to `AppKit`).
    TrafficLights,
    /// Empty titlebar strip background (drag window / double-click zoom).
    TitlebarDrag,
    /// Activate tab `usize`.
    Tab(usize),
    /// Close tab `usize`.
    CloseTab(usize),
    /// Open a new tab.
    NewTab,
    /// Scroll tab strip left.
    TabScrollLeft,
    /// Scroll tab strip right.
    TabScrollRight,
    /// Traverse back.
    Back,
    /// Traverse forward.
    Forward,
    /// Reload / stop the active document.
    Reload,
    /// Protocol / security indicator badge.
    SecurityBadge,
    /// Reset zoom pill inside omnibox.
    ZoomReset,
    /// Focus the address bar.
    Address,
    /// Open About Aux Engine Preview.
    About,
    /// Focus find bar input.
    FindInput,
    /// Jump to previous find match.
    FindPrev,
    /// Jump to next find match.
    FindNext,
    /// Close find bar.
    FindClose,
}

/// The rectangle of one visible tab in chrome points (`None` if scrolled out of view).
#[must_use]
pub fn tab_rect_in(layout: &TabStripLayout, index: usize) -> Option<RectF> {
    if index < layout.first_visible || index >= layout.first_visible + layout.visible_count {
        return None;
    }
    let rel = index - layout.first_visible;
    let left = layout.strip_left + usize_to_f64(rel) * (layout.tab_width + TAB_GAP);
    Some((left, 5.0, layout.tab_width, TAB_ROW_HEIGHT - 10.0))
}

/// Legacy single-tab rect helper for unit-test compatibility.
#[must_use]
pub fn tab_rect(index: usize) -> RectF {
    let layout = compute_tab_strip_layout(1024.0, index + 1, 0);
    tab_rect_in(&layout, index).unwrap_or((TRAFFIC_LIGHT_INSET, 5.0, TAB_MAX_WIDTH, 28.0))
}

/// The close box of one visible tab in chrome points.
#[must_use]
pub fn tab_close_rect_in(layout: &TabStripLayout, index: usize) -> Option<RectF> {
    let (left, top, width, height) = tab_rect_in(layout, index)?;
    Some((
        left + width - CLOSE_SIZE - 6.0,
        top + (height - CLOSE_SIZE) / 2.0,
        CLOSE_SIZE,
        CLOSE_SIZE,
    ))
}

/// Legacy close box helper for unit-test compatibility.
#[must_use]
pub fn tab_close_rect(index: usize) -> RectF {
    let layout = compute_tab_strip_layout(1024.0, index + 1, 0);
    tab_close_rect_in(&layout, index).unwrap_or((0.0, 0.0, CLOSE_SIZE, CLOSE_SIZE))
}

/// The "new tab" button rect in chrome points.
#[must_use]
pub fn new_tab_rect_in(layout: &TabStripLayout, width: f64) -> RectF {
    let left = if layout.has_overflow {
        (width - NEW_TAB_BTN_SIZE - 10.0).max(layout.strip_left + layout.strip_width + 4.0)
    } else {
        let end_tabs =
            layout.strip_left + usize_to_f64(layout.visible_count) * (layout.tab_width + TAB_GAP);
        end_tabs.min(width - NEW_TAB_BTN_SIZE - 10.0)
    };
    (left, 6.0, NEW_TAB_BTN_SIZE, NEW_TAB_BTN_SIZE)
}

/// Tab strip overflow chevron rects `(left_chevron, right_chevron)`.
#[must_use]
pub fn tab_overflow_rects(layout: &TabStripLayout, width: f64) -> (RectF, RectF) {
    let left_btn = (
        TRAFFIC_LIGHT_INSET,
        8.0,
        OVERFLOW_BTN_SIZE,
        OVERFLOW_BTN_SIZE,
    );
    let right_x = (width - NEW_TAB_BTN_SIZE - OVERFLOW_BTN_SIZE - 14.0)
        .max(layout.strip_left + layout.strip_width + 2.0);
    let right_btn = (right_x, 8.0, OVERFLOW_BTN_SIZE, OVERFLOW_BTN_SIZE);
    (left_btn, right_btn)
}

/// The address bar rectangle in chrome points.
#[must_use]
pub fn address_rect(width: f64) -> RectF {
    let w = (width - ADDRESS_LEFT - ADDRESS_RIGHT_RESERVE).max(80.0);
    (ADDRESS_LEFT, ADDRESS_TOP, w, ADDRESS_HEIGHT)
}

/// Protocol/security badge rect inside the left of the omnibox.
#[must_use]
pub fn security_badge_rect(width: f64) -> RectF {
    let (ax, ay, _, ah) = address_rect(width);
    (ax + 6.0, ay + 4.0, 22.0, ah - 8.0)
}

/// Zoom indicator pill rect inside the right of the omnibox.
#[must_use]
pub fn zoom_badge_rect(width: f64) -> RectF {
    let (ax, ay, aw, ah) = address_rect(width);
    (ax + aw - 54.0, ay + 4.0, 46.0, ah - 8.0)
}

/// About / info button rect on the right of the toolbar.
#[must_use]
pub fn about_button_rect(width: f64) -> RectF {
    (
        (width - ABOUT_BTN_WIDTH - 12.0).max(ADDRESS_LEFT + 90.0),
        NAV_BTN_TOP,
        ABOUT_BTN_WIDTH,
        NAV_BTN_SIZE,
    )
}

/// Find-in-page bar control rects.
#[must_use]
pub fn find_bar_rects(width: f64) -> FindBarRects {
    let top = CHROME_HEIGHT + 5.0;
    let bar_w = 340.0_f64.min((width - 24.0).max(200.0));
    let bar_left = (width - bar_w - 14.0).max(12.0);
    let close = (bar_left + bar_w - 28.0, top + 2.0, 24.0, 24.0);
    let next = (close.0 - 28.0, top + 2.0, 24.0, 24.0);
    let prev = (next.0 - 26.0, top + 2.0, 24.0, 24.0);
    let input_w = (prev.0 - bar_left - 8.0).max(80.0);
    let input = (bar_left, top, input_w, 28.0);
    FindBarRects {
        input,
        prev,
        next,
        close,
    }
}

/// Vertical scrollbar thumb `(top_px, height_px)` in page-viewport points,
/// or `None` when the document fits.
#[must_use]
pub fn scrollbar_thumb(
    viewport_height: f64,
    content_height: f64,
    scroll_y: f64,
) -> Option<(f64, f64)> {
    if !(viewport_height.is_finite() && content_height.is_finite() && scroll_y.is_finite()) {
        return None;
    }
    if content_height <= viewport_height + 0.5 || viewport_height <= 0.0 {
        return None;
    }
    let track = viewport_height;
    let thumb = (track * viewport_height / content_height).max(MIN_SCROLLBAR_THUMB.min(track));
    let travel = (track - thumb).max(0.0);
    let maximum = content_height - viewport_height;
    let fraction = if maximum > 0.0 {
        (scroll_y / maximum).clamp(0.0, 1.0)
    } else {
        0.0
    };
    Some((fraction * travel, thumb))
}

/// Scroll offset requested by clicking at `y` inside the scrollbar track.
#[must_use]
pub fn scrollbar_offset_for_click(
    viewport_height: f64,
    content_height: f64,
    y: f64,
) -> Option<f64> {
    let maximum = content_height - viewport_height;
    if !(maximum.is_finite() && maximum > 0.0 && viewport_height > 0.0) {
        return None;
    }
    let fraction = (y / viewport_height).clamp(0.0, 1.0);
    Some((fraction * maximum).clamp(0.0, maximum))
}

fn point_in_rect(x: f64, y: f64, rect: (f64, f64, f64, f64)) -> bool {
    let (left, top, w, h) = rect;
    x >= left && x < left + w && y >= top && y < top + h
}

/// Full hit-testing against [`ChromeState`] in CSS points.
#[must_use]
pub fn hit_test_state(state: &ChromeState, x: f64, y: f64) -> Option<ChromeHit> {
    let total_h = state.total_height();
    if !(0.0..total_h).contains(&y) {
        return None;
    }
    if y < TAB_ROW_HEIGHT {
        if x < TRAFFIC_LIGHT_INSET {
            return Some(ChromeHit::TrafficLights);
        }
        let layout = compute_tab_strip_layout(state.width, state.tabs.len(), state.tab_scroll);
        if layout.has_overflow {
            let (left_btn, right_btn) = tab_overflow_rects(&layout, state.width);
            if point_in_rect(x, y, left_btn) {
                return Some(ChromeHit::TabScrollLeft);
            }
            if point_in_rect(x, y, right_btn) {
                return Some(ChromeHit::TabScrollRight);
            }
        }
        for idx in layout.first_visible
            ..(layout.first_visible + layout.visible_count).min(state.tabs.len())
        {
            let show_close = state.tabs.len() > 1
                && (idx == state.active
                    || matches!(state.hovered, Some(ChromeHit::Tab(h) | ChromeHit::CloseTab(h)) if h == idx));
            if show_close
                && let Some(close_r) = tab_close_rect_in(&layout, idx)
                && point_in_rect(x, y, close_r)
            {
                return Some(ChromeHit::CloseTab(idx));
            }
            if let Some(tab_r) = tab_rect_in(&layout, idx)
                && point_in_rect(x, y, tab_r)
            {
                return Some(ChromeHit::Tab(idx));
            }
        }
        if point_in_rect(x, y, new_tab_rect_in(&layout, state.width)) {
            return Some(ChromeHit::NewTab);
        }
        return Some(ChromeHit::TitlebarDrag);
    }
    if y < CHROME_HEIGHT {
        if point_in_rect(x, y, (BACK_LEFT, NAV_BTN_TOP, NAV_BTN_SIZE, NAV_BTN_SIZE)) {
            return Some(ChromeHit::Back);
        }
        if point_in_rect(
            x,
            y,
            (FORWARD_LEFT, NAV_BTN_TOP, NAV_BTN_SIZE, NAV_BTN_SIZE),
        ) {
            return Some(ChromeHit::Forward);
        }
        if point_in_rect(x, y, (RELOAD_LEFT, NAV_BTN_TOP, NAV_BTN_SIZE, NAV_BTN_SIZE)) {
            return Some(ChromeHit::Reload);
        }
        if point_in_rect(x, y, about_button_rect(state.width)) {
            return Some(ChromeHit::About);
        }
        if !state.editing && point_in_rect(x, y, security_badge_rect(state.width)) {
            return Some(ChromeHit::SecurityBadge);
        }
        if !state.editing
            && state.zoom_percent != 100
            && point_in_rect(x, y, zoom_badge_rect(state.width))
        {
            return Some(ChromeHit::ZoomReset);
        }
        if point_in_rect(x, y, address_rect(state.width)) {
            return Some(ChromeHit::Address);
        }
        return None;
    }
    if state.find.open {
        let rects = find_bar_rects(state.width);
        if point_in_rect(x, y, rects.close) {
            return Some(ChromeHit::FindClose);
        }
        if point_in_rect(x, y, rects.next) {
            return Some(ChromeHit::FindNext);
        }
        if point_in_rect(x, y, rects.prev) {
            return Some(ChromeHit::FindPrev);
        }
        if point_in_rect(x, y, rects.input) {
            return Some(ChromeHit::FindInput);
        }
    }
    None
}

/// Simplified hit-test helper for tests.
#[must_use]
pub fn hit_test(width: f64, x: f64, y: f64, tab_count: usize, active: usize) -> Option<ChromeHit> {
    let mut state = ChromeState {
        width,
        tabs: (0..tab_count)
            .map(|i| ChromeTab::simple(format!("Tab {i}")))
            .collect(),
        active,
        ..ChromeState::default()
    };
    if tab_count == 0 {
        state.tabs.clear();
    }
    hit_test_state(&state, x, y)
}

/// Escapes text for HTML text/attributes (WHATWG HTML §13.1.2.6).
#[must_use]
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            ch => out.push(ch),
        }
    }
    out
}

/// Truncates `text` to `max` chars, appending `"..."`.
#[must_use]
pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let keep = max.saturating_sub(3);
    let mut out: String = text.chars().take(keep).collect();
    out.push_str("...");
    out
}

/// Legacy address-bar resolution (strict URL/host only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressAction {
    /// Navigate to absolute URL.
    Navigate(String),
    /// Refuse with reason.
    Refuse(String),
}

/// Omnibox resolution including internal pages and search queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OmniboxAction {
    /// Load a built-in internal page (`about:newtab`, `about:aux`).
    Internal(String),
    /// Navigate to an HTTP(S) or `file:` URL.
    Navigate(String),
    /// Refuse unsafe/unsupported input.
    Refuse(String),
}

/// Resolves address-bar input strictly (hosts and URLs only; refuses free-text search).
#[must_use]
pub fn address_action(input: &str) -> AddressAction {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return AddressAction::Refuse("empty address".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("file://")
    {
        return match ae_url::Url::parse(trimmed) {
            Ok(url) => AddressAction::Navigate(url.href()),
            Err(error) => AddressAction::Refuse(format!("cannot parse {trimmed}: {error}")),
        };
    }
    if let Some((scheme, _)) = lower.split_once(':')
        && matches!(
            scheme,
            "javascript" | "mailto" | "tel" | "data" | "about" | "blob" | "ws" | "wss" | "ftp"
        )
    {
        return AddressAction::Refuse(format!("unsupported scheme {scheme}:"));
    }
    if lower.contains("://") {
        return AddressAction::Refuse(format!("unsupported scheme in {trimmed}"));
    }
    let looks_like_host = !trimmed.contains(char::is_whitespace)
        && (trimmed.contains('.') || lower.starts_with("localhost"));
    if !looks_like_host {
        return AddressAction::Refuse("not a URL (no search provider)".to_owned());
    }
    let candidate = format!("https://{trimmed}");
    match ae_url::Url::parse(&candidate) {
        Ok(url) => AddressAction::Navigate(url.href()),
        Err(error) => AddressAction::Refuse(format!("cannot parse {candidate}: {error}")),
    }
}

/// Resolves omnibox input for the interactive browser: supports `about:newtab`,
/// `about:aux`, local HTML paths, `http`/`https`/`file` URLs, bare hostnames,
/// and natural-language search queries (via `DuckDuckGo`).
#[must_use]
pub fn resolve_omnibox_input(input: &str) -> OmniboxAction {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return OmniboxAction::Refuse("Enter a URL or search query".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "about:newtab" | "about:home" | "about:blank"
    ) {
        return OmniboxAction::Internal("about:newtab".to_owned());
    }
    if matches!(
        lower.as_str(),
        "about:aux" | "about:version" | "about:about"
    ) {
        return OmniboxAction::Internal("about:aux".to_owned());
    }
    if trimmed.starts_with('/') && std::path::Path::new(trimmed).is_file() {
        return OmniboxAction::Navigate(format!("file://{trimmed}"));
    }
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("file://")
    {
        return match ae_url::Url::parse(trimmed) {
            Ok(url) => OmniboxAction::Navigate(url.href()),
            Err(error) => OmniboxAction::Refuse(format!("Invalid URL: {error}")),
        };
    }
    if let Some((scheme, _)) = lower.split_once(':')
        && matches!(
            scheme,
            "javascript" | "mailto" | "tel" | "data" | "about" | "blob" | "ws" | "wss" | "ftp"
        )
    {
        return OmniboxAction::Refuse(format!("Unsupported scheme {scheme}:"));
    }
    if lower.contains("://") {
        return OmniboxAction::Refuse("Unsupported URL scheme".to_owned());
    }
    if let Some(scheme) = bare_host_default_scheme(trimmed) {
        let candidate = format!("{scheme}://{trimmed}");
        return match ae_url::Url::parse(&candidate) {
            Ok(url) => OmniboxAction::Navigate(url.href()),
            Err(error) => OmniboxAction::Refuse(format!("Invalid URL: {error}")),
        };
    }
    OmniboxAction::Navigate(format!(
        "https://duckduckgo.com/?q={}",
        percent_encode_query(trimmed)
    ))
}

fn bare_host_default_scheme(trimmed: &str) -> Option<&'static str> {
    if trimmed.contains(char::is_whitespace) {
        return None;
    }
    let authority = trimmed.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    if authority.starts_with('[') {
        return Some("http");
    }
    let host = match authority.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        Some(_) => return None,
        None => authority,
    };
    let host_lower = host.to_ascii_lowercase();
    if host_lower == "localhost" {
        return Some("http");
    }
    if is_ipv4_host(&host_lower) {
        return Some("http");
    }
    if !host_lower.contains('.')
        || host_lower.starts_with('.')
        || host_lower.ends_with('.')
        || host_lower.contains("..")
    {
        return None;
    }
    let tld = host_lower.rsplit('.').next().unwrap_or("");
    let valid_tld = (tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()))
        || (tld.starts_with("xn--") && tld.len() > 4);
    if !valid_tld {
        return None;
    }
    let valid_labels = host_lower.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_alphanumeric() || c == '-')
    });
    valid_labels.then_some("https")
}

fn is_ipv4_host(host: &str) -> bool {
    let mut parts = host.split('.');
    let mut count = 0_usize;
    for part in &mut parts {
        if part.is_empty() || part.parse::<u8>().is_err() {
            return false;
        }
        count += 1;
    }
    count == 4
}

fn percent_encode_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len() * 2);
    for byte in query.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(*byte));
            }
            b' ' => out.push('+'),
            b => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// Derives a calm single-character badge monogram from a URL or title.
#[must_use]
pub fn badge_char_for_url(url: &str) -> Option<char> {
    if url.starts_with("about:") {
        return None;
    }
    let parsed = ae_url::Url::parse(url).ok()?;
    let host = parsed.hostname();
    let clean = host.strip_prefix("www.").unwrap_or(host.as_str());
    clean
        .chars()
        .find(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_uppercase())
}

fn badge_tint(ch: char, theme: ThemeMode) -> (&'static str, &'static str) {
    const LIGHT_TINTS: [(&str, &str); 6] = [
        ("#e8f0fe", "#1d4ed8"),
        ("#ecfdf5", "#047857"),
        ("#fef3c7", "#b45309"),
        ("#f3e8ff", "#6d28d9"),
        ("#fce7f3", "#be185d"),
        ("#e0f2fe", "#0369a1"),
    ];
    const DARK_TINTS: [(&str, &str); 6] = [
        ("rgba(96, 165, 250, 0.18)", "#93c5fd"),
        ("rgba(52, 211, 153, 0.18)", "#6ee7b7"),
        ("rgba(251, 191, 36, 0.18)", "#fcd34d"),
        ("rgba(192, 132, 252, 0.18)", "#d8b4fe"),
        ("rgba(244, 114, 182, 0.18)", "#f9a8d4"),
        ("rgba(56, 189, 248, 0.18)", "#7dd3fc"),
    ];
    let idx = (ch as usize) % 6;
    match theme {
        ThemeMode::Light => LIGHT_TINTS[idx],
        ThemeMode::Dark => DARK_TINTS[idx],
    }
}

fn px(v: f64, dpr: f64) -> f64 {
    (v * dpr).round()
}

fn tab_html(
    state: &ChromeState,
    layout: &TabStripLayout,
    index: usize,
    tab: &ChromeTab,
    dpr: f64,
    pal: &Palette,
) -> String {
    let Some((left, top, width, height)) = tab_rect_in(layout, index) else {
        return String::new();
    };
    let active = index == state.active;
    let hovered = matches!(
        state.hovered,
        Some(ChromeHit::Tab(h) | ChromeHit::CloseTab(h)) if h == index
    );
    let background = if active {
        pal.tab_active_bg
    } else if hovered {
        pal.tab_hover_bg
    } else {
        "transparent"
    };
    let border = if active {
        format!(
            "{:.1}px solid {}",
            (1.0 * dpr).max(1.0),
            pal.strong_hairline
        )
    } else {
        "1px solid transparent".to_owned()
    };
    let title_color = if tab.crashed || tab.unresponsive {
        pal.danger
    } else if active {
        pal.text
    } else {
        pal.text_secondary
    };
    let show_close = state.tabs.len() > 1 && (active || hovered);
    let text_reserve = if show_close { 54.0 } else { 38.0 };
    let max_chars = f64_to_usize_clamped(((width - text_reserve) / 7.2).floor(), 5, 80);
    let title = escape_html(&truncate(&tab.title, max_chars));
    let mut html = String::new();
    let _ = write!(
        html,
        "<div style=\"position:absolute;left:{l}px;top:{t}px;width:{w}px;\
         height:{h}px;background:{background};border:{border};border-radius:{r}px;\
         white-space:nowrap\">",
        l = px(left, dpr),
        t = px(top, dpr),
        w = px(width, dpr),
        h = px(height, dpr),
        r = px(8.0, dpr),
    );
    if !tab.loading
        && !tab.crashed
        && !tab.unresponsive
        && let Some(ch) = tab.badge_char
    {
        let (fill, ink) = badge_tint(ch, state.theme);
        let _ = write!(
            html,
            "<div style=\"position:absolute;left:{bl}px;top:{bt}px;width:{bs}px;height:{bs}px;\
             border-radius:{br}px;background:{bg};color:{fg};text-align:center;\
             line-height:{bs}px;font-size:{fs}px;font-weight:600\">{ch}</div>",
            bl = px(8.0, dpr),
            bt = px(6.0, dpr),
            bs = px(16.0, dpr),
            br = px(4.0, dpr),
            bg = fill,
            fg = ink,
            fs = px(10.0, dpr),
        );
    }
    let title_left = px(29.0, dpr);
    let title_top = px(6.0, dpr);
    let title_fs = px(12.0, dpr);
    let _ = write!(
        html,
        "<span style=\"position:absolute;left:{title_left}px;top:{title_top}px;\
         font-size:{title_fs}px;font-weight:{fw};color:{title_color}\">{title}</span>",
        fw = if active { "500" } else { "400" },
    );
    if hovered
        && matches!(state.hovered, Some(ChromeHit::CloseTab(h)) if h == index)
        && state.tabs.len() > 1
    {
        let close_w = px(16.0, dpr);
        let close_l = px(width - 22.0, dpr);
        let close_t = px(6.0, dpr);
        let _ = write!(
            html,
            "<div style=\"position:absolute;left:{close_l}px;top:{close_t}px;\
             width:{close_w}px;height:{close_w}px;border-radius:{cr}px;background:{bg}\"></div>",
            cr = px(8.0, dpr),
            bg = pal.btn_hover_bg,
        );
    }
    html.push_str("</div>");
    html
}

fn render_address_content(
    state: &ChromeState,
    max_chars: usize,
    dpr: f64,
    pal: &Palette,
) -> String {
    if state.editing {
        if state.address.is_empty() {
            let prompt = if max_chars < 30 {
                "Search or URL"
            } else {
                "Search or enter website name"
            };
            return format!(
                "<span style=\"display:inline-block;width:{cw}px;height:{ch}px;\
                 background:{brand};vertical-align:middle;margin-right:{gap}px\"></span>\
                 <span style=\"color:{}\">{prompt}</span>",
                pal.text_muted,
                cw = (1.5 * dpr).max(1.5),
                ch = px(15.0, dpr),
                gap = px(1.0, dpr),
                brand = pal.brand,
            );
        }
        let all_chars: Vec<char> = state.address.chars().collect();
        let total = all_chars.len();
        let raw_caret = state.caret.min(total);
        // Keep a sliding viewport around the caret when the address exceeds the box width.
        let win_start = if total > max_chars && raw_caret >= max_chars {
            (raw_caret + 1).saturating_sub(max_chars)
        } else {
            0
        };
        let win_end = (win_start + max_chars).min(total);
        let chars = &all_chars[win_start..win_end];
        let caret = raw_caret.saturating_sub(win_start);
        let caret_bar = format!(
            "<span style=\"display:inline-block;width:{cw}px;height:{ch}px;\
             background:{brand};vertical-align:text-bottom\"></span>",
            cw = (1.5 * dpr).max(1.5),
            ch = px(15.0, dpr),
            brand = pal.brand,
        );
        if let Some((s0, s1)) = state.selection {
            let a = s0.min(s1).max(win_start).min(win_end) - win_start;
            let b = s0.max(s1).max(win_start).min(win_end) - win_start;
            if a < b {
                let pre: String = chars[..a].iter().collect();
                let mid: String = chars[a..b].iter().collect();
                let post: String = chars[b..].iter().collect();
                let left_caret = if caret == a { &caret_bar } else { "" };
                let right_caret = if caret == b { &caret_bar } else { "" };
                return format!(
                    "{}{}<span style=\"background:{sel};border-radius:{sr}px\">{}</span>{}{}",
                    escape_html(&pre),
                    left_caret,
                    escape_html(&mid),
                    right_caret,
                    escape_html(&post),
                    sel = pal.selection_bg,
                    sr = px(3.0, dpr),
                );
            }
        }
        let left: String = chars[..caret].iter().collect();
        let right: String = chars[caret..].iter().collect();
        return format!("{}{caret_bar}{}", escape_html(&left), escape_html(&right));
    }

    if state.address.is_empty() || state.address == "about:newtab" {
        let prompt = if max_chars < 30 {
            "Search or URL"
        } else {
            "Search or enter website name"
        };
        return format!("<span style=\"color:{}\">{prompt}</span>", pal.text_muted);
    }
    let truncated = truncate(&state.address, max_chars);
    for scheme in ["https://", "http://"] {
        if let Some(rest) = truncated.strip_prefix(scheme) {
            let (host, tail) = rest.split_once('/').map_or((rest, ""), |(h, t)| (h, t));
            let tail_html = if tail.is_empty() {
                String::new()
            } else {
                format!(
                    "<span style=\"color:{}\">/{}</span>",
                    pal.text_secondary,
                    escape_html(tail)
                )
            };
            return format!(
                "<span style=\"color:{}\">{scheme}</span><span style=\"color:{};font-weight:500\">{}</span>{tail_html}",
                pal.text_muted,
                pal.text,
                escape_html(host),
            );
        }
    }
    escape_html(&truncated)
}

fn hover_pill_html(
    hovered: Option<ChromeHit>,
    target: ChromeHit,
    rect: RectF,
    radius: f64,
    dpr: f64,
    bg: &str,
) -> String {
    if hovered == Some(target) {
        format!(
            "<div style=\"position:absolute;left:{l}px;top:{t}px;width:{w}px;height:{h}px;\
             border-radius:{r}px;background:{bg}\"></div>",
            l = px(rect.0, dpr),
            t = px(rect.1, dpr),
            w = px(rect.2, dpr),
            h = px(rect.3, dpr),
            r = px(radius, dpr),
        )
    } else {
        String::new()
    }
}

fn render_nav_hovers_html(state: &ChromeState, dpr: f64, pal: &Palette) -> String {
    let security_hover = if state.editing {
        String::new()
    } else {
        hover_pill_html(
            state.hovered,
            ChromeHit::SecurityBadge,
            security_badge_rect(state.width),
            6.0,
            dpr,
            pal.btn_hover_bg,
        )
    };
    format!(
        "{}{}{}{}{}",
        if state.can_go_back {
            hover_pill_html(
                state.hovered,
                ChromeHit::Back,
                (BACK_LEFT, NAV_BTN_TOP, NAV_BTN_SIZE, NAV_BTN_SIZE),
                7.0,
                dpr,
                pal.btn_hover_bg,
            )
        } else {
            String::new()
        },
        if state.can_go_forward {
            hover_pill_html(
                state.hovered,
                ChromeHit::Forward,
                (FORWARD_LEFT, NAV_BTN_TOP, NAV_BTN_SIZE, NAV_BTN_SIZE),
                7.0,
                dpr,
                pal.btn_hover_bg,
            )
        } else {
            String::new()
        },
        hover_pill_html(
            state.hovered,
            ChromeHit::Reload,
            (RELOAD_LEFT, NAV_BTN_TOP, NAV_BTN_SIZE, NAV_BTN_SIZE),
            7.0,
            dpr,
            pal.btn_hover_bg,
        ),
        hover_pill_html(
            state.hovered,
            ChromeHit::About,
            about_button_rect(state.width),
            7.0,
            dpr,
            pal.btn_hover_bg,
        ),
        security_hover,
    )
}

fn render_find_bar_hovers(
    state: &ChromeState,
    rects: FindBarRects,
    dpr: f64,
    pal: &Palette,
) -> String {
    let has_matches = state.find.total_matches > 0;
    let prev = if has_matches {
        hover_pill_html(
            state.hovered,
            ChromeHit::FindPrev,
            rects.prev,
            6.0,
            dpr,
            pal.btn_hover_bg,
        )
    } else {
        String::new()
    };
    let next = if has_matches {
        hover_pill_html(
            state.hovered,
            ChromeHit::FindNext,
            rects.next,
            6.0,
            dpr,
            pal.btn_hover_bg,
        )
    } else {
        String::new()
    };
    let close = hover_pill_html(
        state.hovered,
        ChromeHit::FindClose,
        rects.close,
        6.0,
        dpr,
        pal.btn_hover_bg,
    );
    format!("{prev}{next}{close}")
}

fn render_find_bar_html(state: &ChromeState, dpr: f64, pal: &Palette) -> String {
    if !state.find.open {
        return String::new();
    }
    let rects = find_bar_rects(state.width);
    let fi = rects.input;
    let count_text = if state.find.query.is_empty() {
        String::new()
    } else if state.find.total_matches == 0 {
        "No matches".to_owned()
    } else {
        format!("{}/{}", state.find.active_match, state.find.total_matches)
    };
    let caret_html = if state.find.focused {
        format!(
            "<span style=\"display:inline-block;width:{cw}px;height:{ch}px;\
             background:{brand};vertical-align:text-bottom\"></span>",
            cw = (1.5 * dpr).max(1.5),
            ch = px(14.0, dpr),
            brand = pal.brand,
        )
    } else {
        String::new()
    };
    let query_html = if state.find.query.is_empty() {
        format!(
            "{caret_html}<span style=\"color:{}\">Find in page</span>",
            pal.text_muted
        )
    } else {
        format!(
            "{}{caret_html}",
            escape_html(&truncate(&state.find.query, 28)),
        )
    };
    let input_border = if state.find.focused {
        format!("{:.1}px solid {}", (1.6 * dpr).max(1.5), pal.brand)
    } else {
        format!("{:.1}px solid {}", (1.0 * dpr).max(1.0), pal.hairline)
    };
    let btn_hovers = render_find_bar_hovers(state, rects, dpr, pal);
    format!(
        "<div style=\"position:absolute;left:0;top:{ftop}px;width:{fw}px;height:{fh}px;\
         background:{fbg};border-top:1px solid {hl};border-bottom:1px solid {hl}\">\
         {btn_hovers}\
         <div style=\"position:absolute;left:{il}px;top:{it}px;width:{iw}px;height:{ih}px;\
         background:{obg};border:{input_border};border-radius:{ir}px;\
         padding-left:{ip}px;line-height:{ih_inner}px;font-size:{ifs}px;color:{fg};\
         white-space:nowrap\">{query_html}</div>\
         <div style=\"position:absolute;left:{cl}px;top:{it}px;width:{cw}px;height:{ih}px;\
         line-height:{ih}px;font-size:{cfs}px;color:{sec};text-align:right\">\
         {count_text}</div></div>",
        ftop = px(CHROME_HEIGHT, dpr),
        fw = px(state.width, dpr),
        fh = px(FIND_BAR_HEIGHT, dpr),
        fbg = pal.find_bg,
        hl = pal.hairline,
        il = px(fi.0, dpr),
        it = px(5.0, dpr),
        iw = px(fi.2, dpr),
        ih = px(fi.3, dpr),
        ih_inner = px(fi.3 - if state.find.focused { 3.0 } else { 2.0 }, dpr),
        obg = pal.omnibox_bg,
        ir = px(7.0, dpr),
        ip = px(26.0, dpr),
        ifs = px(12.5, dpr),
        fg = pal.text,
        cl = px(fi.0 + fi.2 - 78.0, dpr),
        cw = px(70.0, dpr),
        cfs = px(11.0, dpr),
        sec = pal.text_secondary,
    )
}

fn render_toolbar_html(state: &ChromeState, dpr: f64, pal: &Palette) -> String {
    let nav_hovers = render_nav_hovers_html(state, dpr, pal);
    let (ax, ay, aw, ah) = address_rect(state.width);
    let addr_border = if state.editing {
        format!("{:.1}px solid {}", (1.8 * dpr).max(1.5), pal.brand)
    } else {
        format!("{:.1}px solid {}", (1.0 * dpr).max(1.0), pal.hairline)
    };
    let addr_bg = if state.editing {
        pal.omnibox_editing_bg
    } else {
        pal.omnibox_bg
    };
    let reserve = if state.editing {
        26.0
    } else if state.zoom_percent != 100 {
        96.0
    } else {
        48.0
    };
    let max_addr_chars = f64_to_usize_clamped(((aw - reserve) / 7.1).floor(), 14, 140);
    let addr_content = render_address_content(state, max_addr_chars, dpr, pal);
    let addr_pad_left = if state.editing {
        px(12.0, dpr)
    } else {
        px(32.0, dpr)
    };
    let addr_pad_right = if !state.editing && state.zoom_percent != 100 {
        px(62.0, dpr)
    } else {
        px(14.0, dpr)
    };
    let zoom_badge = if !state.editing && state.zoom_percent != 100 {
        let (zl, zt, zw, zh) = zoom_badge_rect(state.width);
        format!(
            "<div style=\"position:absolute;left:{l}px;top:{t}px;width:{w}px;height:{h}px;\
             border-radius:{r}px;background:{bg};color:{fg};text-align:center;\
             line-height:{h}px;font-size:{fs}px;font-weight:500\">{}%</div>",
            state.zoom_percent,
            l = px(zl, dpr),
            t = px(zt, dpr),
            w = px(zw, dpr),
            h = px(zh, dpr),
            r = px(5.0, dpr),
            bg = pal.badge_bg,
            fg = pal.text_secondary,
            fs = px(11.0, dpr),
        )
    } else {
        String::new()
    };
    let status_pill = if state.status.is_empty() || state.width < 520.0 {
        String::new()
    } else {
        let max_status = f64_to_usize_clamped(((state.width - 360.0) / 7.2).floor(), 16, 60);
        format!(
            "<div style=\"position:absolute;right:{sr}px;top:{st}px;height:{sh}px;\
             padding-left:{sp}px;padding-right:{sp}px;border-radius:{srad}px;\
             background:{bg};border:1px solid {hl};color:{fg};font-size:{sfs}px;\
             line-height:{sh}px;white-space:nowrap\">{}</div>",
            escape_html(&truncate(&state.status, max_status)),
            sr = px(52.0, dpr),
            st = px(ADDRESS_TOP + 4.0, dpr),
            sh = px(22.0, dpr),
            sp = px(8.0, dpr),
            srad = px(6.0, dpr),
            bg = pal.toolbar_bg,
            hl = pal.strong_hairline,
            fg = pal.text_secondary,
            sfs = px(11.0, dpr),
        )
    };
    format!(
        "{nav_hovers}\
         <div style=\"position:absolute;left:{al}px;top:{at}px;width:{aw}px;height:{ah}px;\
         background:{addr_bg};border:{addr_border};border-radius:{ar}px;\
         padding-left:{addr_pad_left}px;padding-right:{addr_pad_right}px;\
         line-height:{ah_inner}px;font-size:{afs}px;white-space:nowrap;\
         color:{text}\">{addr_content}</div>\
         {zoom_badge}{status_pill}",
        text = pal.text,
        al = px(ax, dpr),
        at = px(ay, dpr),
        aw = px(aw, dpr),
        ah = px(ah, dpr),
        ar = px(9.0, dpr),
        ah_inner = px(ah - 2.0, dpr),
        afs = px(13.0, dpr),
    )
}

/// Builds the chrome HTML document scaled by `dpr` (`1.0` for 1x, `2.0` for Retina).
#[must_use]
pub fn chrome_html_scaled(state: &ChromeState, dpr: f64) -> String {
    let dpr = if dpr.is_finite() && dpr >= 1.0 {
        dpr
    } else {
        1.0
    };
    let pal = palette(state.theme);
    let layout = compute_tab_strip_layout(state.width, state.tabs.len(), state.tab_scroll);

    let mut tabs_html = String::new();
    for idx in
        layout.first_visible..(layout.first_visible + layout.visible_count).min(state.tabs.len())
    {
        tabs_html.push_str(&tab_html(state, &layout, idx, &state.tabs[idx], dpr, &pal));
    }
    let (nl, nt, nw, nh) = new_tab_rect_in(&layout, state.width);
    tabs_html.push_str(&hover_pill_html(
        state.hovered,
        ChromeHit::NewTab,
        (nl, nt, nw, nh),
        7.0,
        dpr,
        pal.tab_hover_bg,
    ));
    if layout.has_overflow {
        let (lb, rb) = tab_overflow_rects(&layout, state.width);
        let can_left = layout.first_visible > 0;
        let can_right = layout.first_visible + layout.visible_count < state.tabs.len();
        if can_left {
            tabs_html.push_str(&hover_pill_html(
                state.hovered,
                ChromeHit::TabScrollLeft,
                lb,
                6.0,
                dpr,
                pal.tab_hover_bg,
            ));
        }
        if can_right {
            tabs_html.push_str(&hover_pill_html(
                state.hovered,
                ChromeHit::TabScrollRight,
                rb,
                6.0,
                dpr,
                pal.tab_hover_bg,
            ));
        }
    }

    let toolbar_html = render_toolbar_html(state, dpr, &pal);
    let find_html = render_find_bar_html(state, dpr, &pal);
    let total_w = px(state.width, dpr);
    let total_h = px(state.total_height(), dpr);
    let strip_h = px(TAB_ROW_HEIGHT, dpr);
    let toolbar_h = px(TOOLBAR_HEIGHT, dpr);
    let font_px = px(13.0, dpr);

    format!(
        "<!doctype html><html><head><style>\
         *{{box-sizing:border-box}}\
         html,body{{margin:0;width:{total_w}px;height:{total_h}px;background:{strip};\
         font-size:{font_px}px;font-family:-apple-system,'SF Pro Text',system-ui,sans-serif;\
         color:{text};overflow:hidden}}\
         </style></head><body>\
         <div style=\"position:absolute;left:0;top:0;width:{total_w}px;height:{strip_h}px;background:{strip}\"></div>\
         {tabs_html}\
         <div style=\"position:absolute;left:0;top:{strip_h}px;width:{total_w}px;height:{toolbar_h}px;\
         background:{toolbar};border-top:1px solid {hl};border-bottom:1px solid {hl}\"></div>\
         {toolbar_html}{find_html}\
         </body></html>",
        strip = pal.strip_bg,
        toolbar = pal.toolbar_bg,
        text = pal.text,
        hl = pal.hairline,
    )
}

/// Builds the chrome HTML document at `1.0` scale.
#[must_use]
pub fn chrome_html(state: &ChromeState) -> String {
    chrome_html_scaled(state, 1.0)
}

fn paint_tab_overlays(
    chrome: &mut Image,
    state: &ChromeState,
    layout: &TabStripLayout,
    dpr: f32,
    pal: &Palette,
) {
    for idx in
        layout.first_visible..(layout.first_visible + layout.visible_count).min(state.tabs.len())
    {
        let Some((tl, tt, _tw, th)) = tab_rect_in(layout, idx) else {
            continue;
        };
        let tab = &state.tabs[idx];
        if tab.loading {
            let reduced = state.motion == MotionPreference::Reduced;
            draw_spinner_arc(
                chrome,
                SpinnerArc {
                    cx: (f64_to_f32(tl) + 16.0) * dpr,
                    cy: (f64_to_f32(tt) + f64_to_f32(th) * 0.5) * dpr,
                    radius: 5.5 * dpr,
                    thickness: 1.6 * dpr,
                    start_rad: if reduced {
                        -std::f32::consts::FRAC_PI_2
                    } else {
                        state.spinner_phase
                    },
                    sweep_rad: if reduced { 5.4 } else { 4.2 },
                    color: pal.icon_brand,
                },
            );
        } else if tab.crashed || tab.unresponsive {
            draw_icon(
                chrome,
                IconKind::Info,
                (f64_to_f32(tl) + 9.0) * dpr,
                (f64_to_f32(tt) + 6.5) * dpr,
                15.0 * dpr,
                pal.icon_danger,
            );
        } else if tab.badge_char.is_none() {
            draw_icon(
                chrome,
                IconKind::AuxMark,
                (f64_to_f32(tl) + 9.0) * dpr,
                (f64_to_f32(tt) + 6.5) * dpr,
                15.0 * dpr,
                if idx == state.active {
                    pal.icon_brand
                } else {
                    pal.icon_secondary
                },
            );
        }

        let show_close = state.tabs.len() > 1
            && (idx == state.active
                || matches!(state.hovered, Some(ChromeHit::Tab(h) | ChromeHit::CloseTab(h)) if h == idx));
        if show_close && let Some((cl, ct, cw, _)) = tab_close_rect_in(layout, idx) {
            draw_icon(
                chrome,
                IconKind::Close,
                (f64_to_f32(cl) + 2.0) * dpr,
                (f64_to_f32(ct) + 2.0) * dpr,
                (f64_to_f32(cw) - 4.0) * dpr,
                if idx == state.active {
                    pal.icon_text
                } else {
                    pal.icon_secondary
                },
            );
        }
    }

    paint_tab_strip_controls(chrome, state, layout, dpr, pal);
}

fn paint_tab_strip_controls(
    chrome: &mut Image,
    state: &ChromeState,
    layout: &TabStripLayout,
    dpr: f32,
    pal: &Palette,
) {
    if layout.has_overflow {
        let (lb, rb) = tab_overflow_rects(layout, state.width);
        let can_left = layout.first_visible > 0;
        let can_right = layout.first_visible + layout.visible_count < state.tabs.len();
        draw_icon(
            chrome,
            IconKind::ChevronLeft,
            (f64_to_f32(lb.0) + 4.0) * dpr,
            (f64_to_f32(lb.1) + 4.0) * dpr,
            14.0 * dpr,
            if can_left {
                pal.icon_secondary
            } else {
                pal.icon_disabled
            },
        );
        draw_icon(
            chrome,
            IconKind::ChevronRight,
            (f64_to_f32(rb.0) + 4.0) * dpr,
            (f64_to_f32(rb.1) + 4.0) * dpr,
            14.0 * dpr,
            if can_right {
                pal.icon_secondary
            } else {
                pal.icon_disabled
            },
        );
    }

    let (nl, nt, _, _) = new_tab_rect_in(layout, state.width);
    draw_icon(
        chrome,
        IconKind::Plus,
        (f64_to_f32(nl) + 5.5) * dpr,
        (f64_to_f32(nt) + 5.5) * dpr,
        15.0 * dpr,
        pal.icon_secondary,
    );
}

fn paint_toolbar_overlays(chrome: &mut Image, state: &ChromeState, dpr: f32, pal: &Palette) {
    draw_icon(
        chrome,
        IconKind::Back,
        (f64_to_f32(BACK_LEFT) + 6.0) * dpr,
        (f64_to_f32(NAV_BTN_TOP) + 6.0) * dpr,
        16.0 * dpr,
        if state.can_go_back {
            pal.icon_text
        } else {
            pal.icon_disabled
        },
    );
    draw_icon(
        chrome,
        IconKind::Forward,
        (f64_to_f32(FORWARD_LEFT) + 6.0) * dpr,
        (f64_to_f32(NAV_BTN_TOP) + 6.0) * dpr,
        16.0 * dpr,
        if state.can_go_forward {
            pal.icon_text
        } else {
            pal.icon_disabled
        },
    );
    draw_icon(
        chrome,
        if state.is_loading() || state.is_active_unresponsive() {
            IconKind::Stop
        } else {
            IconKind::Reload
        },
        (f64_to_f32(RELOAD_LEFT) + 6.0) * dpr,
        (f64_to_f32(NAV_BTN_TOP) + 6.0) * dpr,
        16.0 * dpr,
        pal.icon_text,
    );
    let about_r = about_button_rect(state.width);
    draw_icon(
        chrome,
        IconKind::Info,
        (f64_to_f32(about_r.0) + 6.0) * dpr,
        (f64_to_f32(about_r.1) + 6.0) * dpr,
        16.0 * dpr,
        pal.icon_secondary,
    );

    if !state.editing {
        let (sl, st, _, _) = security_badge_rect(state.width);
        let (kind, col) = match state.security {
            SecurityKind::Https => (IconKind::Lock, pal.icon_secondary),
            SecurityKind::HttpInsecure => (IconKind::Info, pal.icon_warning),
            SecurityKind::Internal => (IconKind::AuxMark, pal.icon_brand),
            SecurityKind::LocalFile => (IconKind::Info, pal.icon_secondary),
        };
        draw_icon(
            chrome,
            kind,
            (f64_to_f32(sl) + 4.0) * dpr,
            (f64_to_f32(st) + 4.0) * dpr,
            14.0 * dpr,
            col,
        );
    }

    if let Some(progress) = state.loading_progress {
        let frac = f64_to_f32(progress.clamp(0.05, 1.0));
        let bar_w = (f64_to_f32(state.width) * dpr) * frac;
        let bar_y = (f64_to_f32(CHROME_HEIGHT) - 2.0) * dpr;
        draw_rounded_pill(
            chrome,
            0.0,
            bar_y,
            bar_w,
            2.0 * dpr,
            1.0 * dpr,
            pal.icon_brand,
        );
    }

    if state.find.open {
        paint_find_bar_overlays(chrome, state.width, state.find.total_matches > 0, dpr, pal);
    }
}

fn paint_find_bar_overlays(
    chrome: &mut Image,
    width: f64,
    has_matches: bool,
    dpr: f32,
    pal: &Palette,
) {
    let rects = find_bar_rects(width);
    let nav_color = if has_matches {
        pal.icon_text
    } else {
        pal.icon_disabled
    };
    draw_icon(
        chrome,
        IconKind::Search,
        (f64_to_f32(rects.input.0) + 7.0) * dpr,
        (f64_to_f32(rects.input.1) + 7.0) * dpr,
        14.0 * dpr,
        pal.icon_secondary,
    );
    draw_icon(
        chrome,
        IconKind::ChevronUp,
        (f64_to_f32(rects.prev.0) + 5.0) * dpr,
        (f64_to_f32(rects.prev.1) + 5.0) * dpr,
        14.0 * dpr,
        nav_color,
    );
    draw_icon(
        chrome,
        IconKind::ChevronDown,
        (f64_to_f32(rects.next.0) + 5.0) * dpr,
        (f64_to_f32(rects.next.1) + 5.0) * dpr,
        14.0 * dpr,
        nav_color,
    );
    draw_icon(
        chrome,
        IconKind::Close,
        (f64_to_f32(rects.close.0) + 5.0) * dpr,
        (f64_to_f32(rects.close.1) + 5.0) * dpr,
        14.0 * dpr,
        pal.icon_secondary,
    );
}

/// Overlays crisp anti-aliased vector icons, loading spinners, and progress bar
/// onto the rendered chrome [`Image`].
pub fn paint_chrome_overlays(chrome: &mut Image, state: &ChromeState, dpr: f64) {
    let dpr = f64_to_f32(if dpr.is_finite() && dpr >= 1.0 {
        dpr
    } else {
        1.0
    });
    let pal = palette(state.theme);
    let layout = compute_tab_strip_layout(state.width, state.tabs.len(), state.tab_scroll);
    paint_tab_overlays(chrome, state, &layout, dpr, &pal);
    paint_toolbar_overlays(chrome, state, dpr, &pal);
}

/// Paints a refined translucent macOS-style overlay pill scrollbar over the page area.
pub fn paint_overlay_scrollbar(
    frame: &mut Image,
    chrome_rows_px: u32,
    viewport_height_pts: f64,
    content_height_pts: f64,
    scroll_y_pts: f64,
    dpr: f64,
    theme: ThemeMode,
) {
    let Some((thumb_top, thumb_height)) =
        scrollbar_thumb(viewport_height_pts, content_height_pts, scroll_y_pts)
    else {
        return;
    };
    let dpr_f = f64_to_f32(if dpr.is_finite() && dpr >= 1.0 {
        dpr
    } else {
        1.0
    });
    let bar_w = 6.0 * dpr_f;
    let right_pad = 3.0 * dpr_f;
    let x = (u32_to_f32(frame.width) - bar_w - right_pad).max(0.0);
    let y = u32_to_f32(chrome_rows_px) + f64_to_f32(thumb_top) * dpr_f;
    let h = (f64_to_f32(thumb_height) * dpr_f).max(16.0 * dpr_f);
    let color = match theme {
        ThemeMode::Light => [24, 24, 27, 92],
        ThemeMode::Dark => [244, 244, 245, 96],
    };
    draw_rounded_pill(frame, x, y, bar_w, h, bar_w * 0.5, color);
}

/// Builds the restrained, engine-rendered Aux Engine New Tab Page (`about:newtab`).
#[must_use]
pub fn new_tab_html(theme: ThemeMode, _commit: &str) -> String {
    let (bg, card_bg, card_hover_border, input_bg, text, muted, pill_bg, pill_text, accent) =
        match theme {
            ThemeMode::Light => (
                "#fafafb",
                "#ffffff",
                "rgba(0,0,0,0.12)",
                "#ffffff",
                "#18181b",
                "#6e6e73",
                "#eef2ff",
                "#1d4ed8",
                "#2563eb",
            ),
            ThemeMode::Dark => (
                "#161618",
                "#202024",
                "rgba(255,255,255,0.12)",
                "#1d1d21",
                "#f4f4f5",
                "#a1a1aa",
                "rgba(96,165,250,0.14)",
                "#93c5fd",
                "#60a5fa",
            ),
        };
    let destinations = [
        ("withaux.com", "Aux Browser", "https://withaux.com"),
        ("example.com", "Reference Baseline", "https://example.com"),
        ("Wikipedia", "Free Encyclopedia", "https://en.wikipedia.org"),
        (
            "Hacker News",
            "Tech Discussion",
            "https://news.ycombinator.com",
        ),
        (
            "MDN Web Docs",
            "Standards Reference",
            "https://developer.mozilla.org",
        ),
        ("About Aux", "Engine & Version", "about:aux"),
    ];
    let mut cards = String::new();
    for (title, sub, url) in &destinations {
        let initial = title.chars().next().unwrap_or('A');
        let _ = write!(
            cards,
            "<a href=\"{url}\" style=\"display:inline-block;position:relative;vertical-align:top;\
             width:180px;height:58px;margin:0 12px 12px 0;background:{card_bg};\
             border:1px solid {card_hover_border};border-radius:11px;text-decoration:none\">\
             <div style=\"position:absolute;left:12px;top:14px;width:30px;height:30px;\
             border-radius:8px;background:{pill_bg};color:{pill_text};text-align:center;\
             line-height:30px;font-weight:600;font-size:14px\">{initial}</div>\
             <div style=\"position:absolute;left:50px;top:12px;font-size:13px;font-weight:600;\
             color:{text};white-space:nowrap\">{title}</div>\
             <div style=\"position:absolute;left:50px;top:31px;font-size:11px;\
             color:{muted};white-space:nowrap\">{sub}</div></a>",
        );
    }
    format!(
        "<!doctype html><html><head><title>New Tab</title><style>\
         *{{box-sizing:border-box}}\
         html,body{{margin:0;padding:0;width:100%;height:100%;background:{bg};\
         font-family:-apple-system,'SF Pro Text',system-ui,sans-serif;color:{text}}}\
         </style></head><body>\
         <div style=\"max-width:628px;margin:52px auto 0 auto;padding:0 20px 32px 20px\">\
           <div style=\"margin-bottom:24px\">\
             <div style=\"display:inline-block;width:32px;height:32px;border-radius:9px;\
             background:{accent};color:#ffffff;text-align:center;line-height:32px;\
             font-weight:700;font-size:16px;vertical-align:middle\">A</div>\
             <div style=\"display:inline-block;margin-left:12px;font-size:21px;font-weight:600;\
             vertical-align:middle;letter-spacing:-0.3px\">Aux Engine</div>\
             <div style=\"display:inline-block;margin-left:10px;padding:4px 10px;border-radius:999px;\
             background:{pill_bg};color:{pill_text};font-size:11px;font-weight:600;\
             vertical-align:middle\">Research Preview</div>\
           </div>\
           <form action=\"https://duckduckgo.com/\" method=\"get\" style=\"margin:0 0 26px 0\">\
             <input name=\"q\" type=\"text\" placeholder=\"Search the web with DuckDuckGo\" \
             style=\"width:100%;height:42px;padding:0 14px;line-height:40px;border-radius:11px;\
             border:1px solid {card_hover_border};background:{input_bg};color:{text};\
             font-size:14px\">\
           </form>\
           <div style=\"font-size:11px;font-weight:600;color:{muted};letter-spacing:0.6px;\
           margin-bottom:12px\">STARTING DESTINATIONS</div>\
           <div style=\"margin-right:-12px\">{cards}</div>\
           <div style=\"margin-top:22px;padding-top:16px;border-top:1px solid {card_hover_border};\
           font-size:11.5px;color:{muted};line-height:1.6\">\
             Independent Rust web engine · Experimental research preview — not for sensitive browsing\
           </div>\
         </div></body></html>"
    )
}

/// Builds an honest error / offline page rendered inside the tab.
#[must_use]
pub fn error_page_html(url: &str, reason: &str, theme: ThemeMode) -> String {
    let (bg, card_bg, border, text, muted, btn_fill, btn_ink) = match theme {
        ThemeMode::Light => (
            "#fafafb",
            "#ffffff",
            "rgba(0,0,0,0.10)",
            "#18181b",
            "#6e6e73",
            "#18181b",
            "#ffffff",
        ),
        ThemeMode::Dark => (
            "#161618",
            "#202024",
            "rgba(255,255,255,0.12)",
            "#f4f4f5",
            "#a1a1aa",
            "#f4f4f5",
            "#18181b",
        ),
    };
    let u = escape_html(url);
    let r = escape_html(reason);
    format!(
        "<!doctype html><html><head><title>Page Load Error</title><style>\
         *{{box-sizing:border-box}}\
         html,body{{margin:0;background:{bg};color:{text};\
         font-family:-apple-system,'SF Pro Text',system-ui,sans-serif}}\
         </style></head><body>\
         <div style=\"max-width:560px;margin:72px auto 0 auto;padding:0 20px\">\
         <div style=\"padding:28px;background:{card_bg};\
         border:1px solid {border};border-radius:14px\">\
           <div style=\"font-size:18px;font-weight:600;margin-bottom:8px\">This page could not be loaded</div>\
           <div style=\"font-size:12.5px;color:{muted};margin-bottom:14px;word-break:break-all\">{u}</div>\
           <div style=\"font-size:13px;padding:12px 14px;border-radius:9px;border:1px solid {border};\
           margin-bottom:20px;line-height:1.5\">{r}</div>\
           <a href=\"about:reload\" style=\"display:inline-block;padding:8px 16px;border-radius:8px;\
           background:{btn_fill};color:{btn_ink};text-decoration:none;font-size:13px;font-weight:500\">Reload</a>\
           <a href=\"about:newtab\" style=\"display:inline-block;margin-left:10px;padding:8px 14px;\
           border-radius:8px;border:1px solid {border};color:{text};text-decoration:none;\
           font-size:13px\">New Tab</a>\
         </div></div></body></html>"
    )
}

/// Builds a calm tab crash recovery page.
#[must_use]
pub fn crash_page_html(url: &str, reason: &str, theme: ThemeMode) -> String {
    let (bg, card_bg, border, text, muted, btn_fill, btn_ink) = match theme {
        ThemeMode::Light => (
            "#fafafb",
            "#ffffff",
            "rgba(0,0,0,0.10)",
            "#18181b",
            "#6e6e73",
            "#dc2626",
            "#ffffff",
        ),
        ThemeMode::Dark => (
            "#161618",
            "#202024",
            "rgba(255,255,255,0.12)",
            "#f4f4f5",
            "#a1a1aa",
            "#ef4444",
            "#ffffff",
        ),
    };
    let u = escape_html(url);
    let r = escape_html(reason);
    format!(
        "<!doctype html><html><head><title>Tab Crashed</title><style>\
         *{{box-sizing:border-box}}\
         html,body{{margin:0;background:{bg};color:{text};\
         font-family:-apple-system,'SF Pro Text',system-ui,sans-serif}}\
         </style></head><body>\
         <div style=\"max-width:560px;margin:72px auto 0 auto;padding:0 20px\">\
         <div style=\"padding:28px;background:{card_bg};\
         border:1px solid {border};border-radius:14px\">\
           <div style=\"font-size:18px;font-weight:600;margin-bottom:8px\">This tab's renderer stopped unexpectedly</div>\
           <div style=\"font-size:12.5px;color:{muted};margin-bottom:14px;word-break:break-all\">{u}</div>\
           <div style=\"font-size:13px;padding:12px 14px;border-radius:9px;border:1px solid {border};\
           margin-bottom:20px;line-height:1.5\">{r}</div>\
           <a href=\"about:reload\" style=\"display:inline-block;padding:8px 16px;border-radius:8px;\
           background:{btn_fill};color:{btn_ink};text-decoration:none;font-size:13px;font-weight:500\">Reload Tab</a>\
           <a href=\"about:newtab\" style=\"display:inline-block;margin-left:10px;padding:8px 14px;\
           border-radius:8px;border:1px solid {border};color:{text};text-decoration:none;\
           font-size:13px\">New Tab</a>\
         </div></div></body></html>"
    )
}

/// Builds the About Aux Engine Preview internal page (`about:aux`).
#[must_use]
pub fn about_page_html(version: &str, commit: &str, theme: ThemeMode) -> String {
    let (bg, card_bg, border, text, muted, pill_bg, pill_text) = match theme {
        ThemeMode::Light => (
            "#fafafb",
            "#ffffff",
            "rgba(0,0,0,0.10)",
            "#18181b",
            "#6e6e73",
            "#eef2ff",
            "#1d4ed8",
        ),
        ThemeMode::Dark => (
            "#161618",
            "#202024",
            "rgba(255,255,255,0.12)",
            "#f4f4f5",
            "#a1a1aa",
            "rgba(96,165,250,0.14)",
            "#93c5fd",
        ),
    };
    let ver = escape_html(version);
    let rev = escape_html(commit);
    format!(
        "<!doctype html><html><head><title>About Aux Engine Preview</title><style>\
         *{{box-sizing:border-box}}\
         html,body{{margin:0;background:{bg};color:{text};\
         font-family:-apple-system,'SF Pro Text',system-ui,sans-serif}}\
         </style></head><body>\
         <div style=\"max-width:600px;margin:64px auto 0 auto;padding:0 20px\">\
         <div style=\"padding:28px;background:{card_bg};\
         border:1px solid {border};border-radius:14px\">\
           <div style=\"font-size:20px;font-weight:600;margin-bottom:6px\">Aux Engine Preview</div>\
           <span style=\"display:inline-block;padding:3px 10px;border-radius:999px;background:{pill_bg};\
           color:{pill_text};font-size:11px;font-weight:600;margin-bottom:18px\">Experimental Research Preview</span>\
           <div style=\"font-size:13px;line-height:1.65;color:{text};margin-bottom:14px\">\
             Version {ver} ({rev}) · Standalone clean-room Rust web engine (ae-*) with \
             site-isolated sandboxed renderer processes, rustls TLS, and native macOS AppKit shell.\
           </div>\
           <div style=\"font-size:12.5px;line-height:1.6;color:{muted};padding:12px 14px;\
           border-radius:9px;border:1px solid {border};margin-bottom:18px\">\
             Notice: Aux Engine Preview is an early research preview. Web compatibility, SVG/media coverage, \
             and security isolation continue to mature and should not be treated as a hardened daily-driver browser.\
           </div>\
           <a href=\"about:newtab\" style=\"display:inline-block;padding:8px 16px;border-radius:8px;\
           border:1px solid {border};color:{text};text-decoration:none;font-size:13px\">Back to New Tab</a>\
         </div></div></body></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::{
        AddressAction, CHROME_HEIGHT, ChromeHit, ChromeState, ChromeTab, OmniboxAction,
        OmniboxEditState, SecurityKind, ThemeMode, address_action, chrome_html, chrome_html_scaled,
        compute_tab_strip_layout, escape_html, hit_test, hit_test_state, new_tab_html,
        resolve_omnibox_input, tab_close_rect, tab_rect, truncate,
    };

    fn state(active: usize) -> ChromeState {
        ChromeState {
            width: 960.0,
            tabs: vec![ChromeTab::simple("one"), ChromeTab::simple("two")],
            active,
            address: "https://example.com/".to_owned(),
            can_go_back: true,
            ..ChromeState::default()
        }
    }

    #[test]
    fn scrollbar_thumb_is_proportional_and_clamped() -> Result<(), Box<dyn std::error::Error>> {
        let (top, height) =
            super::scrollbar_thumb(100.0, 200.0, 0.0).ok_or("a scrolled document has a thumb")?;
        assert!((top - 0.0).abs() < f64::EPSILON);
        assert!((height - 50.0).abs() < f64::EPSILON);
        let (top, height) =
            super::scrollbar_thumb(100.0, 200.0, 100.0).ok_or("a scrolled document has a thumb")?;
        assert!((top - 50.0).abs() < f64::EPSILON);
        assert!((height - 50.0).abs() < f64::EPSILON);
        let (_, height) = super::scrollbar_thumb(100.0, 10_000.0, 0.0)
            .ok_or("a scrolled document has a thumb")?;
        assert!(height >= super::MIN_SCROLLBAR_THUMB);
        assert_eq!(super::scrollbar_thumb(100.0, 100.0, 0.0), None);
        assert_eq!(super::scrollbar_thumb(f64::NAN, 200.0, 0.0), None);
        Ok(())
    }

    #[test]
    fn scrollbar_click_maps_to_an_offset() -> Result<(), Box<dyn std::error::Error>> {
        let offset = super::scrollbar_offset_for_click(100.0, 300.0, 50.0)
            .ok_or("a scrolled document has an offset")?;
        assert!((offset - 100.0).abs() < f64::EPSILON);
        assert_eq!(super::scrollbar_offset_for_click(100.0, 100.0, 50.0), None);
        assert_eq!(
            super::scrollbar_offset_for_click(100.0, 300.0, 1_000.0),
            Some(200.0)
        );
        Ok(())
    }

    #[test]
    fn chrome_height_matches_its_pixel_count() {
        assert!((CHROME_HEIGHT - f64::from(super::CHROME_HEIGHT_PX)).abs() < f64::EPSILON);
    }

    #[test]
    fn hit_test_names_traffic_lights_tabs_toolbar_and_find() {
        let width = 1024.0;
        assert_eq!(
            hit_test(width, 30.0, 14.0, 2, 1),
            Some(ChromeHit::TrafficLights)
        );
        let (tl, ..) = tab_rect(0);
        assert_eq!(
            hit_test(width, tl + 20.0, 14.0, 2, 1),
            Some(ChromeHit::Tab(0))
        );
        let (cl, ct, cw, ch) = tab_close_rect(1);
        assert_eq!(
            hit_test(width, cl + cw / 2.0, ct + ch / 2.0, 2, 1),
            Some(ChromeHit::CloseTab(1))
        );
        let layout = compute_tab_strip_layout(width, 2, 0);
        let (nl, nt, _, _) = super::new_tab_rect_in(&layout, width);
        assert_eq!(
            hit_test(width, nl + 10.0, nt + 10.0, 2, 1),
            Some(ChromeHit::NewTab)
        );
        assert_eq!(hit_test(width, 24.0, 56.0, 2, 1), Some(ChromeHit::Back));
        assert_eq!(hit_test(width, 56.0, 56.0, 2, 1), Some(ChromeHit::Forward));
        assert_eq!(hit_test(width, 88.0, 56.0, 2, 1), Some(ChromeHit::Reload));
        assert_eq!(hit_test(width, 400.0, 56.0, 2, 1), Some(ChromeHit::Address));
        assert_eq!(
            hit_test(width, 800.0, 14.0, 2, 1),
            Some(ChromeHit::TitlebarDrag)
        );
        assert_eq!(hit_test(width, 400.0, CHROME_HEIGHT + 1.0, 2, 1), None);

        let mut s = state(0);
        s.find.open = true;
        let rects = super::find_bar_rects(s.width);
        assert_eq!(
            hit_test_state(&s, rects.input.0 + 10.0, rects.input.1 + 10.0),
            Some(ChromeHit::FindInput)
        );
        assert_eq!(
            hit_test_state(&s, rects.prev.0 + 10.0, rects.prev.1 + 10.0),
            Some(ChromeHit::FindPrev)
        );
        assert_eq!(
            hit_test_state(&s, rects.next.0 + 10.0, rects.next.1 + 10.0),
            Some(ChromeHit::FindNext)
        );
        assert_eq!(
            hit_test_state(&s, rects.close.0 + 10.0, rects.close.1 + 10.0),
            Some(ChromeHit::FindClose)
        );
    }

    #[test]
    fn tab_overflow_handles_many_tabs_cleanly() {
        let layout = compute_tab_strip_layout(800.0, 16, 4);
        assert!(layout.has_overflow);
        assert!(layout.visible_count < 16);
        assert_eq!(layout.first_visible, 4);
    }

    #[test]
    fn address_action_and_omnibox_resolve_correctly() {
        assert_eq!(
            address_action("https://example.com/a?b=1"),
            AddressAction::Navigate("https://example.com/a?b=1".to_owned())
        );
        assert!(matches!(
            address_action("hello world"),
            AddressAction::Refuse(_)
        ));

        assert_eq!(
            resolve_omnibox_input("about:newtab"),
            OmniboxAction::Internal("about:newtab".to_owned())
        );
        assert_eq!(
            resolve_omnibox_input("withaux.com"),
            OmniboxAction::Navigate("https://withaux.com/".to_owned())
        );
        assert_eq!(
            resolve_omnibox_input("rust web engine"),
            OmniboxAction::Navigate("https://duckduckgo.com/?q=rust+web+engine".to_owned())
        );
        assert!(matches!(
            resolve_omnibox_input("javascript:alert(1)"),
            OmniboxAction::Refuse(_)
        ));
    }

    #[test]
    fn omnibox_editing_supports_selection_caret_and_cut() {
        let mut edit = OmniboxEditState::new("hello world");
        edit.select_all();
        assert_eq!(edit.selected_text().as_deref(), Some("hello world"));
        edit.insert_str("aux");
        assert_eq!(edit.text, "aux");
        assert_eq!(edit.caret, 3);
        edit.move_left(false);
        edit.insert_str("-");
        assert_eq!(edit.text, "au-x");
        edit.move_home(true);
        assert_eq!(edit.selected_text().as_deref(), Some("au-"));
        edit.backspace();
        assert_eq!(edit.text, "x");
    }

    #[test]
    fn chrome_and_ntp_render_both_themes_and_retina() {
        let mut s = state(1);
        s.tabs[0].title = "<script>x</script>".to_owned();
        let light = chrome_html(&s);
        assert!(!light.contains("<script>x</script>"));
        assert!(light.contains("&lt;script&gt;x&lt;/script&gt;"));
        assert!(light.contains("https://"));

        s.theme = ThemeMode::Dark;
        let dark = chrome_html_scaled(&s, 2.0);
        assert!(dark.contains("#1c1c1f"));
        assert!(dark.contains("width:1920px"));

        let ntp_light = new_tab_html(ThemeMode::Light, "abc1234");
        let ntp_dark = new_tab_html(ThemeMode::Dark, "abc1234");
        assert!(ntp_light.contains("Research Preview"));
        assert!(ntp_dark.contains("#161618"));
        assert_eq!(
            SecurityKind::from_url("https://withaux.com"),
            SecurityKind::Https
        );
        assert_eq!(
            SecurityKind::from_url("http://example.com"),
            SecurityKind::HttpInsecure
        );
    }

    #[test]
    fn escape_and_truncate_are_text_safe() {
        assert_eq!(escape_html("a&b<c>\"d'"), "a&amp;b&lt;c&gt;&quot;d&#39;");
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("0123456789", 6), "012...");
        assert_eq!(truncate("café", 4), "café");
    }

    #[test]
    fn omnibox_word_jump_and_line_delete_handle_urls_and_unicode() {
        let mut edit = OmniboxEditState::new("https://docs.rs/café-engine/latest");
        edit.move_word_left(false);
        assert_eq!(edit.caret, "https://docs.rs/café-engine/".chars().count());
        edit.move_word_left(true);
        assert_eq!(edit.selected_text().as_deref(), Some("engine/"));
        edit.delete_word_backward();
        assert_eq!(edit.text, "https://docs.rs/café-latest");
        edit.move_word_left(false);
        assert_eq!(edit.caret, "https://docs.rs/".chars().count());
        edit.delete_word_forward();
        assert_eq!(edit.text, "https://docs.rs/-latest");
        edit.move_word_right(false);
        assert_eq!(edit.caret, edit.text.chars().count());
        edit.delete_word_backward();
        assert_eq!(edit.text, "https://docs.rs/-");
        edit.delete_to_start();
        assert_eq!(edit.text, "");
        assert_eq!(edit.caret, 0);

        edit.insert_str("aux engine preview");
        edit.move_home(false);
        edit.move_word_right(false);
        edit.delete_to_end();
        assert_eq!(edit.text, "aux");
    }

    #[test]
    fn omnibox_url_vs_search_detection_is_accurate() {
        assert_eq!(
            resolve_omnibox_input("localhost:3000"),
            OmniboxAction::Navigate("http://localhost:3000/".to_owned())
        );
        assert_eq!(
            resolve_omnibox_input("127.0.0.1:8080/health"),
            OmniboxAction::Navigate("http://127.0.0.1:8080/health".to_owned())
        );
        assert_eq!(
            resolve_omnibox_input("docs.rs/ae-shell"),
            OmniboxAction::Navigate("https://docs.rs/ae-shell".to_owned())
        );
        assert_eq!(
            resolve_omnibox_input("3.14"),
            OmniboxAction::Navigate("https://duckduckgo.com/?q=3.14".to_owned())
        );
        assert_eq!(
            resolve_omnibox_input("foo..bar"),
            OmniboxAction::Navigate("https://duckduckgo.com/?q=foo..bar".to_owned())
        );
        assert_eq!(
            resolve_omnibox_input("about:aux"),
            OmniboxAction::Internal("about:aux".to_owned())
        );
        assert!(matches!(
            resolve_omnibox_input("about:crash"),
            OmniboxAction::Refuse(_)
        ));
    }

    #[test]
    fn disabled_states_and_narrow_responsive_chrome_render_cleanly() {
        let mut s = state(0);
        s.width = 440.0;
        s.can_go_back = false;
        s.can_go_forward = false;
        s.status = "Transient status".to_owned();
        s.find.open = true;
        s.find.query = "missing".to_owned();
        s.find.total_matches = 0;
        s.hovered = Some(ChromeHit::FindNext);
        let html = chrome_html_scaled(&s, 2.0);
        assert!(html.contains("No matches"));
        assert!(
            !html.contains("Transient status"),
            "status pill should stay hidden on narrow toolbars to avoid overlapping URLs"
        );

        let about = super::about_page_html("0.1.0", "abc1234", ThemeMode::Dark);
        assert!(!about.contains("`ae-*`"));
        assert!(about.contains("max-width:600px"));
        let err = super::error_page_html("https://bad.test", "timeout", ThemeMode::Light);
        assert!(err.contains("max-width:560px"));
        let crash = super::crash_page_html("https://bad.test", "signal", ThemeMode::Dark);
        assert!(crash.contains("max-width:560px"));
    }

    #[test]
    fn context_menu_clamps_hit_tests_and_renders_both_themes()
    -> Result<(), Box<dyn std::error::Error>> {
        let menu = super::ContextMenuState {
            x: 1100.0,
            y: 740.0,
            items: vec![
                super::ContextMenuItem {
                    label: "Back".to_owned(),
                    action: super::ContextMenuAction::Back,
                    enabled: false,
                },
                super::ContextMenuItem {
                    label: "Reload".to_owned(),
                    action: super::ContextMenuAction::ReloadOrStop,
                    enabled: true,
                },
                super::ContextMenuItem {
                    label: "Open Link in New Tab".to_owned(),
                    action: super::ContextMenuAction::OpenLinkInNewTab(
                        "https://withaux.com/".to_owned(),
                    ),
                    enabled: true,
                },
            ],
            hovered: Some(1),
        };
        let (left, top, w, h) = menu.clamped_rect(1120.0, 760.0);
        assert!(left + w <= 1120.0 - 7.9);
        assert!(top + h <= 760.0 - 7.9);
        assert!(top >= CHROME_HEIGHT + 3.9);
        assert_eq!(
            menu.hit_test(left + 20.0, top + 12.0, 1120.0, 760.0),
            Some(0)
        );
        assert_eq!(
            menu.hit_test(left + 20.0, top + 40.0, 1120.0, 760.0),
            Some(1)
        );
        assert_eq!(menu.hit_test(left - 2.0, top + 12.0, 1120.0, 760.0), None);

        let (_, light_html) =
            super::context_menu_html_scaled(&menu, 1120.0, 760.0, 2.0, ThemeMode::Light);
        let (_, dark_html) =
            super::context_menu_html_scaled(&menu, 1120.0, 760.0, 2.0, ThemeMode::Dark);
        assert!(light_html.contains("Open Link in New Tab"));
        assert!(dark_html.contains("#26262a"));

        let mut frame = ae_raster::Image::new(20, 20, vec![10; 20 * 20 * 4])?;
        let overlay = ae_raster::Image::new(4, 4, [200, 100, 50, 255].repeat(16))?;
        super::composite_overlay(&mut frame, &overlay, 3, 5);
        assert_eq!(frame.pixel(3, 5), Some([200, 100, 50, 255]));
        assert_eq!(frame.pixel(0, 0), Some([10, 10, 10, 10]));
        Ok(())
    }
}
