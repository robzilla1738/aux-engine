//! Browser chrome for the headed reference window: a tab strip, back/forward,
//! reload, and an address bar.
//!
//! The chrome is engine-rendered HTML, not native `AppKit` controls: the shell
//! builds one small document, rasterizes it with the same pipeline as the
//! page, and composites it above the page frame. That keeps every pixel on one
//! renderer (no second UI toolkit on the web path) and makes the chrome
//! layout, hit regions, and address parsing pure functions that unit tests can
//! check without a window server.
//!
//! Spec: WHATWG HTML §7.3 (the `Window` browsing context this chrome drives)
//! and SPEC §21 (`ae-shell`: minimal headed reference browser).

/// Height of the whole chrome band in CSS pixels.
pub const CHROME_HEIGHT: f64 = 74.0;

/// [`CHROME_HEIGHT`] as a whole pixel count for frame geometry.
pub const CHROME_HEIGHT_PX: u32 = 74;

/// Height of the tab strip row.
pub const TAB_ROW_HEIGHT: f64 = 34.0;

/// Width of one tab, including its trailing gap.
pub const TAB_WIDTH: f64 = 180.0;

/// Left inset of the first tab.
pub const TAB_INSET: f64 = 8.0;

/* Aux's design language (docs/spec/ui/tokens.md): Geist-like neutral text on a
#f4f4f5 page tint, white raised surfaces at 85%, 10% black hairlines, an
18px capsule address field, and the brand blue for focus. The native shell
renders the same tokens through the engine so it reads as the same product. */
const GROUND: &str = "#f4f4f5";
const SURFACE: &str = "#ffffff";
const BUTTON_FILL: &str = "#e9e9ea";
const TEXT: &str = "#1d1d1f";
const TEXT_SECONDARY: &str = "#6e6e73";
const HAIRLINE: &str = "rgba(0, 0, 0, 0.10)";
const STRONG_HAIRLINE: &str = "rgba(0, 0, 0, 0.15)";
const BRAND: &str = "#3b82f6";
const DESTRUCTIVE: &str = "#dc2626";

/// Largest tab count the strip can show before it clips.
pub const MAX_VISIBLE_TABS: usize = 12;

/// Width of the page scrollbar in CSS pixels.
pub const SCROLLBAR_WIDTH: f64 = 11.0;

/// [`SCROLLBAR_WIDTH`] as a whole pixel count.
pub const SCROLLBAR_WIDTH_PX: u32 = 11;

/// Smallest scrollbar thumb height in CSS pixels.
pub const MIN_SCROLLBAR_THUMB: f64 = 24.0;

const TOOLBAR_TOP: f64 = TAB_ROW_HEIGHT;
const BUTTON: f64 = 28.0;
const BACK_LEFT: f64 = 10.0;
const FORWARD_LEFT: f64 = 44.0;
const RELOAD_LEFT: f64 = 78.0;
const ADDRESS_LEFT: f64 = 114.0;
const ADDRESS_RIGHT_INSET: f64 = 10.0;
const CLOSE_WIDTH: f64 = 18.0;
const ADDRESS_TOP: f64 = TOOLBAR_TOP + 7.0;
const ADDRESS_HEIGHT: f64 = 28.0;

/// One tab as the chrome draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromeTab {
    /// Visible title (already truncated by the caller).
    pub title: String,
    /// Whether the tab's document reported a script error.
    pub has_error: bool,
}

/// Everything the chrome drawing needs from the session.
#[derive(Debug, Clone, PartialEq)]
pub struct ChromeState {
    /// Chrome width in CSS pixels.
    pub width: f64,
    /// Open tabs in strip order.
    pub tabs: Vec<ChromeTab>,
    /// Index of the active tab.
    pub active: usize,
    /// Address bar text.
    pub address: String,
    /// Whether the address bar has keyboard focus.
    pub editing: bool,
    /// Status line (a navigation failure, or empty).
    pub status: String,
    /// Whether a back entry exists.
    pub can_go_back: bool,
    /// Whether a forward entry exists.
    pub can_go_forward: bool,
}

/// One interactive region of the chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromeHit {
    /// Activate tab `usize`.
    Tab(usize),
    /// Close tab `usize`.
    CloseTab(usize),
    /// Open a new tab.
    NewTab,
    /// Traverse back.
    Back,
    /// Traverse forward.
    Forward,
    /// Reload the active document.
    Reload,
    /// Focus the address bar.
    Address,
}

/// The rectangle of one tab (whole tab) and its close box, in chrome pixels.
#[must_use]
pub fn tab_rect(index: usize) -> (f64, f64, f64, f64) {
    let left = TAB_INSET + f64::from(u32::try_from(index).unwrap_or(u32::MAX)) * TAB_WIDTH;
    (left, 4.0, TAB_WIDTH - 6.0, TAB_ROW_HEIGHT - 8.0)
}

/// The close box of one tab.
#[must_use]
pub fn tab_close_rect(index: usize) -> (f64, f64, f64, f64) {
    let (left, top, width, height) = tab_rect(index);
    (
        left + width - CLOSE_WIDTH - 4.0,
        top + (height - 18.0) / 2.0,
        CLOSE_WIDTH,
        18.0,
    )
}

/// The "new tab" button after the last tab.
#[must_use]
pub fn new_tab_rect(tab_count: usize) -> (f64, f64, f64, f64) {
    let count = u32::try_from(tab_count).unwrap_or(u32::MAX);
    let left = TAB_INSET + f64::from(count) * TAB_WIDTH;
    (left, 4.0, 26.0, TAB_ROW_HEIGHT - 8.0)
}

/// The address bar rectangle.
#[must_use]
pub fn address_rect(width: f64) -> (f64, f64, f64, f64) {
    let width = (width - ADDRESS_LEFT - ADDRESS_RIGHT_INSET).max(40.0);
    (ADDRESS_LEFT, ADDRESS_TOP, width, ADDRESS_HEIGHT)
}

/// The vertical scrollbar thumb in page-viewport coordinates, or `None` when
/// the document fits and no scrollbar is drawn.
///
/// Spec: CSS Overflow 3 §3 (scrollable overflow region); the thumb length is
/// proportional to `viewport / content` and its position to
/// `scroll / (content - viewport)`.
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

/// The scroll offset a click at `y` inside the scrollbar track requests.
///
/// `y` is page-viewport relative. Clicking above or below the thumb jumps the
/// document so the same relative position sits under the pointer; the result is
/// clamped to the scrollable extent.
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

/// Hit-tests one chrome point. `None` means the point is in the chrome band
/// but names no control (background).
#[must_use]
pub fn hit_test(width: f64, x: f64, y: f64, tab_count: usize, active: usize) -> Option<ChromeHit> {
    if !(0.0..CHROME_HEIGHT).contains(&y) {
        return None;
    }
    let inside = |rect: (f64, f64, f64, f64)| -> bool {
        let (left, top, rect_width, rect_height) = rect;
        x >= left && x < left + rect_width && y >= top && y < top + rect_height
    };
    if y < TAB_ROW_HEIGHT {
        for index in 0..tab_count.min(MAX_VISIBLE_TABS) {
            // Only the active tab draws a close box (and never the last tab),
            // so only that region closes.
            if tab_count > 1 && index == active && inside(tab_close_rect(index)) {
                return Some(ChromeHit::CloseTab(index));
            }
            if inside(tab_rect(index)) {
                return Some(ChromeHit::Tab(index));
            }
        }
        if inside(new_tab_rect(tab_count)) {
            return Some(ChromeHit::NewTab);
        }
        return None;
    }
    if inside((BACK_LEFT, ADDRESS_TOP, BUTTON, BUTTON)) {
        return Some(ChromeHit::Back);
    }
    if inside((FORWARD_LEFT, ADDRESS_TOP, BUTTON, BUTTON)) {
        return Some(ChromeHit::Forward);
    }
    if inside((RELOAD_LEFT, ADDRESS_TOP, BUTTON, BUTTON)) {
        return Some(ChromeHit::Reload);
    }
    if inside(address_rect(width)) {
        return Some(ChromeHit::Address);
    }
    None
}

/// Escapes text for an HTML attribute or text node.
///
/// Spec: WHATWG HTML §13.1.2.6 (escaping `&`, `<`, `>`, `"`, `'` in output).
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

/// Truncates `text` to `max` characters, appending an ellipsis (ASCII `...`,
/// because the builtin face has no U+2026 glyph).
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

/// What pressing Enter in the address bar should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressAction {
    /// Navigate to this absolute URL.
    Navigate(String),
    /// Refuse with this reason (shown in the status line).
    Refuse(String),
}

/// Resolves address-bar input to a navigation.
///
/// An absolute `http`/`https`/`file` URL is used as typed. Input that names a
/// host (`example.com`, `localhost:8080/a`, `www.x.org`) gets `https://`.
/// Anything else is refused: this shell has no search provider, so it must not
/// silently invent one.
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

/// Builds the chrome document for one state.
///
/// Layout uses absolute positioning with fixed pixel boxes so it renders
/// through the same subset the reftests pin: no flex, no grid, no percent
/// heights.
/// One tab's capsule markup (active pill or tinted inactive label).
fn tab_html(state: &ChromeState, index: usize, tab: &ChromeTab) -> String {
    use std::fmt::Write as _;
    let (left, top, width, height) = tab_rect(index);
    let active = index == state.active;
    let background = if active { SURFACE } else { "transparent" };
    let border = if active {
        format!("1px solid {STRONG_HAIRLINE}")
    } else {
        "1px solid transparent".to_owned()
    };
    let title_color = if tab.has_error {
        DESTRUCTIVE
    } else if active {
        TEXT
    } else {
        TEXT_SECONDARY
    };
    let title = escape_html(&truncate(&tab.title, 22));
    let mut html = String::new();
    let _ = write!(
        html,
        "<div style=\"position:absolute;left:{left}px;top:{top}px;width:{width}px;\
         height:{height}px;background:{background};border:{border};border-radius:9px;\
         white-space:nowrap\"><span style=\"position:absolute;left:10px;top:4px;\
         color:{title_color}\">{title}</span>"
    );
    if active && state.tabs.len() > 1 {
        let close_x = left + width - CLOSE_WIDTH - 6.0;
        let close_y = top + (height - CLOSE_WIDTH) / 2.0;
        let _ = write!(
            html,
            "<div style=\"position:absolute;left:{close_x}px;top:{close_y}px;\
             width:{CLOSE_WIDTH}px;height:{CLOSE_WIDTH}px;text-align:center;\
             border-radius:9px;color:{TEXT_SECONDARY}\">x</div>"
        );
    }
    html.push_str("</div>");
    html
}

#[must_use]
pub fn chrome_html(state: &ChromeState) -> String {
    use std::fmt::Write as _;
    let mut tabs = String::new();
    for (index, tab) in state.tabs.iter().take(MAX_VISIBLE_TABS).enumerate() {
        tabs.push_str(&tab_html(state, index, tab));
    }
    let (new_left, new_top, new_width, new_height) = new_tab_rect(state.tabs.len());
    let _ = write!(
        tabs,
        "<div style=\"position:absolute;left:{new_left}px;top:{new_top}px;\
         width:{new_width}px;height:{new_height}px;text-align:center;\
         border-radius:9px;color:{TEXT_SECONDARY}\">+</div>"
    );

    let dim = |enabled: bool| if enabled { TEXT } else { "#b0b0b5" };
    let back_color = dim(state.can_go_back);
    let forward_color = dim(state.can_go_forward);
    let (addr_left, addr_top, addr_width, addr_height) = address_rect(state.width);
    let address_text = escape_html(&truncate(&state.address, 140));
    let address_border = if state.editing {
        format!("1.5px solid {BRAND}")
    } else {
        format!("1px solid {HAIRLINE}")
    };
    let status = if state.status.is_empty() {
        String::new()
    } else {
        format!(
            "<div style=\"position:absolute;left:{addr_left}px;top:{top}px;color:{DESTRUCTIVE}\">{status}</div>",
            top = CHROME_HEIGHT - 15.0,
            status = escape_html(&truncate(&state.status, 100)),
        )
    };
    let button = |left: f64, glyph: &str, color: &str| -> String {
        format!(
            "<div style=\"position:absolute;left:{left}px;top:{ADDRESS_TOP}px;width:{BUTTON}px;\
             height:{BUTTON}px;text-align:center;line-height:{BUTTON}px;border-radius:14px;\
             background:{BUTTON_FILL};color:{color}\">{glyph}</div>"
        )
    };
    format!(
        "<!doctype html><html><head><style>\
         html,body{{margin:0;width:{width}px;height:{height}px;background:{GROUND};\
         font-size:13px;font-family:-apple-system,'SF Pro Text',system-ui,sans-serif;\
         color:{TEXT};overflow:hidden}}\
         </style></head><body>\
         <div style=\"position:absolute;left:0;top:0;width:{width}px;height:{TAB_ROW_HEIGHT}px;\
         background:{GROUND}\"></div>\
         {tabs}\
         <div style=\"position:absolute;left:0;top:{TAB_ROW_HEIGHT}px;width:{width}px;\
         height:{toolbar_height}px;background:{GROUND};\
         border-top:1px solid {HAIRLINE}\"></div>\
         {back}{forward}{reload}\
         <div style=\"position:absolute;left:{addr_left}px;top:{addr_top}px;width:{addr_width}px;\
         height:{addr_height}px;background:{SURFACE};border:{address_border};\
         border-radius:14px;white-space:nowrap;padding-left:12px;line-height:26px;\
         color:{TEXT}\">{address_text}</div>\
         {status}\
         </body></html>",
        width = state.width,
        height = CHROME_HEIGHT,
        toolbar_height = CHROME_HEIGHT - TOOLBAR_TOP,
        back = button(BACK_LEFT, "&lt;", back_color),
        forward = button(FORWARD_LEFT, "&gt;", forward_color),
        reload = button(RELOAD_LEFT, "R", TEXT),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        AddressAction, CHROME_HEIGHT, ChromeHit, ChromeState, ChromeTab, address_action,
        chrome_html, escape_html, hit_test, tab_close_rect, tab_rect, truncate,
    };

    fn state(width: f64) -> ChromeState {
        ChromeState {
            width,
            tabs: vec![
                ChromeTab {
                    title: "one".to_owned(),
                    has_error: false,
                },
                ChromeTab {
                    title: "two".to_owned(),
                    has_error: false,
                },
            ],
            active: 1,
            address: "https://example.com/".to_owned(),
            editing: false,
            status: String::new(),
            can_go_back: true,
            can_go_forward: false,
        }
    }

    #[test]
    fn scrollbar_thumb_is_proportional_and_clamped() -> Result<(), Box<dyn std::error::Error>> {
        // A document twice the viewport height gets a half-height thumb.
        let (top, height) =
            super::scrollbar_thumb(100.0, 200.0, 0.0).ok_or("a scrolled document has a thumb")?;
        assert!((top - 0.0).abs() < f64::EPSILON);
        assert!((height - 50.0).abs() < f64::EPSILON);
        let (top, height) =
            super::scrollbar_thumb(100.0, 200.0, 100.0).ok_or("a scrolled document has a thumb")?;
        assert!((top - 50.0).abs() < f64::EPSILON);
        assert!((height - 50.0).abs() < f64::EPSILON);
        // A short thumb never goes below the minimum size.
        let (_, height) = super::scrollbar_thumb(100.0, 10_000.0, 0.0)
            .ok_or("a scrolled document has a thumb")?;
        assert!(height >= super::MIN_SCROLLBAR_THUMB);
        // Fitting documents and non-finite inputs draw nothing.
        assert_eq!(super::scrollbar_thumb(100.0, 100.0, 0.0), None);
        assert_eq!(super::scrollbar_thumb(100.0, 50.0, 0.0), None);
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
    fn hit_test_names_each_control() {
        let width = 800.0;
        assert_eq!(hit_test(width, 20.0, 10.0, 2, 1), Some(ChromeHit::Tab(0)));
        let (left, ..) = tab_rect(1);
        assert_eq!(
            hit_test(width, left + 10.0, 10.0, 2, 1),
            Some(ChromeHit::Tab(1))
        );
        let (close_left, close_top, close_w, close_h) = tab_close_rect(1);
        assert_eq!(
            hit_test(
                width,
                close_left + close_w / 2.0,
                close_top + close_h / 2.0,
                2,
                1
            ),
            Some(ChromeHit::CloseTab(1))
        );
        assert_eq!(hit_test(width, 380.0, 10.0, 2, 1), Some(ChromeHit::NewTab));
        assert_eq!(hit_test(width, 20.0, 45.0, 2, 1), Some(ChromeHit::Back));
        assert_eq!(hit_test(width, 55.0, 45.0, 2, 1), Some(ChromeHit::Forward));
        assert_eq!(hit_test(width, 90.0, 45.0, 2, 1), Some(ChromeHit::Reload));
        assert_eq!(hit_test(width, 400.0, 45.0, 2, 1), Some(ChromeHit::Address));
        assert_eq!(hit_test(width, 400.0, 10.0, 2, 1), None);
        assert_eq!(hit_test(width, 400.0, CHROME_HEIGHT + 1.0, 2, 1), None);
    }

    #[test]
    fn address_action_resolves_hosts_and_refuses_search() {
        assert_eq!(
            address_action("https://example.com/a?b=1"),
            AddressAction::Navigate("https://example.com/a?b=1".to_owned())
        );
        assert_eq!(
            address_action("example.com/x"),
            AddressAction::Navigate("https://example.com/x".to_owned())
        );
        assert_eq!(
            address_action("localhost:8080/"),
            AddressAction::Navigate("https://localhost:8080/".to_owned())
        );
        assert!(matches!(
            address_action("hello world"),
            AddressAction::Refuse(_)
        ));
        assert!(matches!(address_action(""), AddressAction::Refuse(_)));
        assert!(matches!(
            address_action("javascript:alert(1)"),
            AddressAction::Refuse(_)
        ));
        assert!(matches!(
            address_action("about:blank"),
            AddressAction::Refuse(_)
        ));
    }

    #[test]
    fn chrome_html_escapes_and_marks_the_active_tab() {
        let mut state = state(800.0);
        state.tabs[0].title = "<script>x</script>".to_owned();
        let html = chrome_html(&state);
        assert!(!html.contains("<script>x</script>"));
        assert!(html.contains("&lt;script&gt;x&lt;/script&gt;"));
        // The active tab (index 1) is a white raised pill; the inactive one is
        // transparent over the page tint.
        assert!(html.contains("background:#ffffff"));
        assert!(html.contains("background:transparent"));
        assert!(html.contains("https://example.com/"));
    }

    #[test]
    fn escape_and_truncate_are_text_safe() {
        assert_eq!(escape_html("a&b<c>\"d'"), "a&amp;b&lt;c&gt;&quot;d&#39;");
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("0123456789", 6), "012...");
        assert_eq!(truncate("café", 4), "café");
    }
}
