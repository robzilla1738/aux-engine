//! Native macOS window for the headed reference shell (display and input v2).
//!
//! Spec: Aux Engine SPEC §21 (`ae-shell`: minimal headed reference browser)
//! and SPEC §1 (a headed browser requires a real native window surface).
//! The window presents CPU RGBA frames uploaded as a `CGImage` into the
//! content view's `CALayer`. A `CAMetalLayer`/Metal texture path, `IOSurface`
//! zero-copy, and `CVDisplayLink` pacing are explicitly out of scope: the
//! CPU raster source is the same one `ae-shell-headless` renders, and a
//!
//! `AppKit` calls are confined to the Tier 1 FFI in this crate (see
//! `security/unsafe-ledger.toml`). All public operations validate before any
//! FFI call and return typed [`AppKitError`] values; nothing panics on bad
//! dimensions, bad pixel lengths, or unavailable Objective-C classes.
//!
//! `AppKit` requires the main thread: [`Window::open`],
//! [`Window::run_until_closed`], and [`Window::run_until_closed_with`] check
//! `NSThread.isMainThread` and return [`AppKitError::NotMainThread`] otherwise.
//!
//! Input v2: the event pump classifies each dequeued event BEFORE
//! `sendEvent:`. Mouse-down/up, key-down, and scroll-wheel events inside the
//! content area are delivered to the caller's handler as [`WindowEvent`]s
//! and are NOT forwarded; every other event (including mouse events in the
//! title bar, so window dragging still works) is forwarded untouched.
//! Resize is polled from the content view size and delivered as
//! [`WindowEvent::Resized`]; the handler normally re-renders and re-presents,
//! and when it does not, the pump re-presents the current image (the layer
//! stretches it) exactly as v1 did. Input limits are the caller's to state
//! honestly (see `ae-shell window`): this crate only classifies and counts.
//!
//! [`Window`] is a cloneable handle to one native window: clones share the
//! same `NSWindow`, and the native objects are released exactly once when
//! the last handle drops. Cloning exists so a pump handler can present a
//! re-rendered frame while the pump loop is running (the pump never holds
//! the platform borrow across a handler call).

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod ffi;
mod platform;

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use platform::PlatformWindow;

use ae_embed::host::{ColourSpace, SurfaceDescriptor, SurfaceGeneration};

/// Opaque identity of a view that owns surface layers.
///
/// A [`SurfaceGeneration`] is only unique *inside* one view: every host numbers
/// its own view's surfaces from 1, so two tabs in one window both bind
/// generation 1. The window therefore scopes every surface call by the view, and
/// this type carries that identity as a plain `u64` the caller chooses (its
/// stable per-tab slot id) rather than a native pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SurfaceView(u64);

impl SurfaceView {
    /// Builds a view identity from the caller's opaque value.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// The caller's opaque value.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Effective native window visibility state queried from `NSWindow`.
///
/// Spec: `AppKit` `NSWindow` (`isVisible`, `isMiniaturized`, `occlusionState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Visibility {
    /// Window is visible on screen and eligible to paint.
    Visible,
    /// Window is open but completely occluded by other windows.
    Occluded,
    /// Window is miniaturized into the Dock.
    Minimized,
}

impl Visibility {
    /// Whether visual frames should be presented in this visibility state.
    #[must_use]
    pub const fn should_paint(self) -> bool {
        matches!(self, Self::Visible)
    }
}

/// `NSWindowOcclusionStateVisible` bit (`1 << 1`) from `AppKit/NSWindow.h`.
pub const NS_WINDOW_OCCLUSION_STATE_VISIBLE: usize = 1 << 1;

/// Classifies `NSWindow` visibility bits into `None` (closed) or a live [`Visibility`].
///
/// On macOS, a miniaturized window reports `isVisible == false` while
/// `isMiniaturized == true`, so checking both avoids treating minimization as close.
#[must_use]
pub const fn classify_window_visibility(
    is_visible: bool,
    is_miniaturized: bool,
    occlusion_state: usize,
) -> Option<Visibility> {
    if is_miniaturized {
        Some(Visibility::Minimized)
    } else if !is_visible {
        None
    } else if (occlusion_state & NS_WINDOW_OCCLUSION_STATE_VISIBLE) == 0 {
        Some(Visibility::Occluded)
    } else {
        Some(Visibility::Visible)
    }
}

/// Computes the exact event-loop sleep duration from an optional next-work
/// delay and an optional overall run-loop timeout remaining.
///
/// Returns `None` only when neither a scheduled wakeup nor a timeout exists,
/// allowing the pump to block on `[NSDate distantFuture]` with zero wakeups.
#[must_use]
pub fn compute_wait_duration(
    next_wake: Option<Duration>,
    remaining_timeout: Option<Duration>,
) -> Option<Duration> {
    match (next_wake, remaining_timeout) {
        (Some(wake), Some(rem)) => Some(wake.min(rem)),
        (Some(wake), None) => Some(wake),
        (None, Some(rem)) => Some(rem),
        (None, None) => None,
    }
}

/// Context passed into the demand-driven schedule callback after each wake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PumpWake {
    /// Current native window visibility (`Visible`, `Occluded`, or `Minimized`).
    pub visibility: Visibility,
    /// Number of `AppKit` events drained in the burst immediately preceding this callback.
    pub events_drained: usize,
}

/// Why the run loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseReason {
    /// The caller-supplied timeout elapsed before the user closed the window.
    Timeout,
    /// The user closed the window (close button), ending the loop cleanly.
    UserClosed,
}

impl fmt::Display for CloseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("timeout"),
            Self::UserClosed => f.write_str("user-closed"),
        }
    }
}

/// Outcome of [`Window::run_until_closed`] / [`Window::run_until_closed_with`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    /// Frames presented, including the initial present and any resize
    /// re-presents of the same texture.
    pub frames_presented: u64,
    /// Why the loop ended.
    pub close_reason: CloseReason,
    /// [`WindowEvent`]s delivered to the handler during this run (mouse
    /// down/up, key-down, scroll-wheel, and resized events combined).
    pub events_handled: u64,
    /// Mouse-down events delivered during this run.
    pub clicks: u64,
    /// Key-down events delivered during this run (before any caller-side
    /// filtering of control characters).
    pub keys: u64,
    /// Resize events delivered during this run.
    pub resizes: u64,
}

/// Internal per-run event counters filled by the platform pump and folded
/// into [`Receipt`] when the run ends.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EventCounts {
    pub(crate) events_handled: u64,
    pub(crate) clicks: u64,
    pub(crate) keys: u64,
    pub(crate) resizes: u64,
}

#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), test))]
impl EventCounts {
    pub(crate) fn record(&mut self, event: &WindowEvent) {
        self.events_handled = self.events_handled.saturating_add(1);
        match event {
            WindowEvent::MouseDown { .. } => {
                self.clicks = self.clicks.saturating_add(1);
            }
            WindowEvent::KeyDown { .. } => {
                self.keys = self.keys.saturating_add(1);
            }
            WindowEvent::Resized { .. } => {
                self.resizes = self.resizes.saturating_add(1);
            }
            WindowEvent::MouseUp { .. } | WindowEvent::ScrollWheel { .. } => {}
        }
    }
}

/// A point in window content coordinates: points, origin at the bottom-left
/// of the content rect, y increasing upward (the `AppKit` convention for
/// `NSEvent locationInWindow`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContentPoint {
    /// X in points from the content rect's left edge.
    pub x: f64,
    /// Y in points from the content rect's bottom edge.
    pub y: f64,
}

/// Input/resize events classified by the pump and delivered to the
/// [`Window::run_until_closed_with`] handler. Events not represented here
/// are forwarded to `AppKit` untouched.
#[derive(Debug, Clone, PartialEq)]
pub enum WindowEvent {
    /// A mouse button went down inside the content area (left or right).
    MouseDown {
        /// Location in content points (`locationInWindow`).
        point: ContentPoint,
        /// `NSEvent.timestamp` (process uptime seconds), when OS-sourced.
        at: Option<f64>,
    },
    /// A mouse button went up inside the content area (left or right).
    MouseUp {
        /// Location in content points (`locationInWindow`).
        point: ContentPoint,
        /// `NSEvent.timestamp` (process uptime seconds), when OS-sourced.
        at: Option<f64>,
    },
    /// A key went down; `text` is the event's `characters` string (possibly
    /// empty for keys with no characters, and possibly containing control
    /// characters such as backspace — filtering them is the caller's job).
    KeyDown {
        /// The event's characters, UTF-16 decoded lossily.
        text: String,
        /// `NSEvent.timestamp` (process uptime seconds), when OS-sourced.
        at: Option<f64>,
    },
    /// The scroll wheel moved over the content area.
    ScrollWheel {
        /// Location in content points (`locationInWindow`).
        point: ContentPoint,
        /// Horizontal scrolling delta (points).
        dx: f64,
        /// Vertical scrolling delta (points).
        dy: f64,
        /// `NSEvent.timestamp` (process uptime seconds), when OS-sourced.
        at: Option<f64>,
    },
    /// The content area changed size (points).
    Resized {
        /// New `(width, height)` of the content rect in points.
        content_pts: (f64, f64),
    },
}

/// `NSEventTypeLeftMouseDown` (`AppKit` `NSEvent.h`); values are the stable
/// `NSUInteger` enum cases the pump matches on.
pub const EVENT_TYPE_LEFT_MOUSE_DOWN: usize = 1;
/// `NSEventTypeLeftMouseUp`.
pub const EVENT_TYPE_LEFT_MOUSE_UP: usize = 2;
/// `NSEventTypeRightMouseDown`.
pub const EVENT_TYPE_RIGHT_MOUSE_DOWN: usize = 3;
/// `NSEventTypeRightMouseUp`.
pub const EVENT_TYPE_RIGHT_MOUSE_UP: usize = 4;
/// `NSEventTypeMouseMoved`.
pub const EVENT_TYPE_MOUSE_MOVED: usize = 5;
/// `NSEventTypeLeftMouseDragged`.
pub const EVENT_TYPE_LEFT_MOUSE_DRAGGED: usize = 6;
/// `NSEventTypeKeyDown`.
pub const EVENT_TYPE_KEY_DOWN: usize = 10;
/// `NSEventTypeScrollWheel`.
pub const EVENT_TYPE_SCROLL_WHEEL: usize = 22;

/// `NSEventModifierFlagShift`.
pub const MODIFIER_FLAG_SHIFT: usize = 1 << 17;
/// `NSEventModifierFlagControl`.
pub const MODIFIER_FLAG_CONTROL: usize = 1 << 18;
/// `NSEventModifierFlagOption`.
pub const MODIFIER_FLAG_OPTION: usize = 1 << 19;
/// `NSEventModifierFlagCommand`.
pub const MODIFIER_FLAG_COMMAND: usize = 1 << 20;

/// Effective macOS system appearance of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Appearance {
    /// Light Aqua appearance.
    Light,
    /// Dark Aqua appearance.
    Dark,
}

impl Appearance {
    /// Classifies an `NSAppearanceName` string (`NSAppearanceNameDarkAqua`, etc.).
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        if name.contains("Dark") {
            Self::Dark
        } else {
            Self::Light
        }
    }
}

/// Keyboard modifier flags extracted from `NSEvent modifierFlags`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Modifiers(u8);

impl Modifiers {
    const SHIFT_BIT: u8 = 1 << 0;
    const CONTROL_BIT: u8 = 1 << 1;
    const OPTION_BIT: u8 = 1 << 2;
    const COMMAND_BIT: u8 = 1 << 3;

    /// Empty modifiers.
    pub const NONE: Self = Self(0);

    /// Decodes `NSEventModifierFlags` bitmask.
    #[must_use]
    pub const fn from_flags(flags: usize) -> Self {
        let mut bits = 0_u8;
        if (flags & MODIFIER_FLAG_SHIFT) != 0 {
            bits |= Self::SHIFT_BIT;
        }
        if (flags & MODIFIER_FLAG_CONTROL) != 0 {
            bits |= Self::CONTROL_BIT;
        }
        if (flags & MODIFIER_FLAG_OPTION) != 0 {
            bits |= Self::OPTION_BIT;
        }
        if (flags & MODIFIER_FLAG_COMMAND) != 0 {
            bits |= Self::COMMAND_BIT;
        }
        Self(bits)
    }

    /// Whether Shift is held.
    #[must_use]
    pub const fn shift(self) -> bool {
        (self.0 & Self::SHIFT_BIT) != 0
    }

    /// Whether Control is held.
    #[must_use]
    pub const fn control(self) -> bool {
        (self.0 & Self::CONTROL_BIT) != 0
    }

    /// Whether Option / Alt is held.
    #[must_use]
    pub const fn option(self) -> bool {
        (self.0 & Self::OPTION_BIT) != 0
    }

    /// Whether Command is held.
    #[must_use]
    pub const fn command(self) -> bool {
        (self.0 & Self::COMMAND_BIT) != 0
    }
}

/// Mouse button identity for rich pointer events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    /// Primary (left) button.
    Left,
    /// Secondary (right) button.
    Right,
}

/// Normalized key identity decoded from `NSEvent` `charactersIgnoringModifiers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    /// Printable character (lowercased ASCII when command/control modified, or exact char).
    Character(char),
    /// Return / Enter.
    Enter,
    /// Escape.
    Escape,
    /// Backspace / Delete backward.
    Backspace,
    /// Forward Delete (`\u{F728}`).
    ForwardDelete,
    /// Tab (or Shift+Tab backtab `\u{19}`).
    Tab,
    /// Space bar.
    Space,
    /// Left arrow (`\u{F702}`).
    Left,
    /// Right arrow (`\u{F703}`).
    Right,
    /// Up arrow (`\u{F700}`).
    Up,
    /// Down arrow (`\u{F701}`).
    Down,
    /// Home (`\u{F729}`).
    Home,
    /// End (`\u{F72B}`).
    End,
    /// Page Up (`\u{F72C}`).
    PageUp,
    /// Page Down (`\u{F72D}`).
    PageDown,
    /// Key without a mapped character or function code.
    Unknown,
}

/// Maps `charactersIgnoringModifiers` (and fallback `characters`) to a [`KeyCode`].
#[must_use]
pub fn classify_key_code(unmodified: &str, text: &str) -> KeyCode {
    let first = unmodified.chars().next().or_else(|| text.chars().next());
    match first {
        Some('\r' | '\n') => KeyCode::Enter,
        Some('\u{1b}') => KeyCode::Escape,
        Some('\u{7f}' | '\u{8}') => KeyCode::Backspace,
        Some('\u{F728}') => KeyCode::ForwardDelete,
        Some('\t' | '\u{19}') => KeyCode::Tab,
        Some(' ') => KeyCode::Space,
        Some('\u{F702}') => KeyCode::Left,
        Some('\u{F703}') => KeyCode::Right,
        Some('\u{F700}') => KeyCode::Up,
        Some('\u{F701}') => KeyCode::Down,
        Some('\u{F729}') => KeyCode::Home,
        Some('\u{F72B}') => KeyCode::End,
        Some('\u{F72C}') => KeyCode::PageUp,
        Some('\u{F72D}') => KeyCode::PageDown,
        Some(ch) if !ch.is_control() => KeyCode::Character(ch),
        _ => KeyCode::Unknown,
    }
}

/// Rich event delivered to [`Window::run_rich_with_idle`].
#[derive(Debug, Clone, PartialEq)]
pub enum RichEvent {
    /// Mouse button went down in content bounds.
    MouseDown {
        /// Content point (bottom-left origin, points).
        point: ContentPoint,
        /// Button pressed.
        button: MouseButton,
        /// Click count (1 single, 2 double, ...).
        click_count: usize,
        /// Active modifier keys.
        modifiers: Modifiers,
        /// `NSEvent.timestamp` of the source event (process uptime seconds),
        /// when the event came from the OS. Synthetic events carry `None`.
        at: Option<f64>,
    },
    /// Mouse button went up in content bounds.
    MouseUp {
        /// Content point (bottom-left origin, points).
        point: ContentPoint,
        /// Button released.
        button: MouseButton,
        /// Active modifier keys.
        modifiers: Modifiers,
        /// `NSEvent.timestamp` (process uptime seconds), when OS-sourced.
        at: Option<f64>,
    },
    /// Pointer moved inside content bounds.
    MouseMoved {
        /// Content point (bottom-left origin, points).
        point: ContentPoint,
    },
    /// Pointer dragged with primary button inside content bounds.
    MouseDragged {
        /// Content point (bottom-left origin, points).
        point: ContentPoint,
        /// Active modifier keys.
        modifiers: Modifiers,
    },
    /// Key pressed.
    KeyDown {
        /// Event `characters` string (may include control or PUA codes).
        text: String,
        /// Event `charactersIgnoringModifiers` string.
        unmodified: String,
        /// Normalized key code.
        key_code: KeyCode,
        /// Active modifier keys.
        modifiers: Modifiers,
        /// `NSEvent.timestamp` (process uptime seconds), when OS-sourced.
        at: Option<f64>,
    },
    /// Marked text (IME / dead-key) composition update.
    ImePreedit {
        /// Current uncommitted marked string.
        text: String,
        /// Selected UTF-16 code-unit range inside `text`.
        selection_utf16: (u32, u32),
    },
    /// Marked text (IME / dead-key) composition committed.
    ImeCommit {
        /// Final committed string replacing any active marked text.
        text: String,
    },
    /// Active marked text (IME / dead-key) composition cancelled.
    ImeCancel,
    /// Scroll wheel / trackpad gesture over content bounds.
    ScrollWheel {
        /// Content point (bottom-left origin, points).
        point: ContentPoint,
        /// Horizontal delta in points.
        dx: f64,
        /// Vertical delta in points.
        dy: f64,
        /// Active modifier keys.
        modifiers: Modifiers,
        /// `NSEvent.timestamp` (process uptime seconds), when OS-sourced.
        at: Option<f64>,
    },
    /// Content view resized (points).
    Resized {
        /// New `(width, height)` in points.
        content_pts: (f64, f64),
    },
    /// System appearance changed (`Light` <-> `Dark`).
    AppearanceChanged {
        /// New effective appearance.
        appearance: Appearance,
    },
    /// Window visibility changed (`Visible`, `Occluded`, or `Minimized`).
    VisibilityChanged {
        /// New native window visibility.
        visibility: Visibility,
    },
}

impl RichEvent {
    /// `NSEvent.timestamp` of the source event, in process-uptime seconds.
    ///
    /// Latency measured from here starts at OS arrival rather than at pump
    /// drain. Synthetic and non-input events return `None`.
    #[must_use]
    pub const fn timestamp(&self) -> Option<f64> {
        match self {
            Self::MouseDown { at, .. }
            | Self::MouseUp { at, .. }
            | Self::KeyDown { at, .. }
            | Self::ScrollWheel { at, .. } => *at,
            Self::MouseMoved { .. }
            | Self::MouseDragged { .. }
            | Self::ImePreedit { .. }
            | Self::ImeCommit { .. }
            | Self::ImeCancel
            | Self::Resized { .. }
            | Self::AppearanceChanged { .. }
            | Self::VisibilityChanged { .. } => None,
        }
    }
}

/// How the pump should treat the current rich event after the handler returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventDisposition {
    /// Consumed by the shell; do not forward to `AppKit`.
    Handled,
    /// Forward to `[NSApp sendEvent:]` (e.g. traffic light clicks/hovers, resize cursors).
    ForwardToAppKit,
    /// Initiate a native `NSWindow` drag (`performWindowDragWithEvent:`).
    StartWindowDrag,
    /// Perform native `NSWindow` zoom (`performZoom:`).
    PerformZoom,
}

/// Rich raw event fields extracted on the platform side before classification.
#[derive(Debug, Clone, PartialEq)]
pub struct RichRawEvent {
    /// `NSEvent type`.
    pub event_type: usize,
    /// `locationInWindow`.
    pub point: ContentPoint,
    /// `characters`.
    pub text: String,
    /// `charactersIgnoringModifiers`.
    pub unmodified: String,
    /// `scrollingDeltaX`.
    pub delta_x: f64,
    /// `scrollingDeltaY`.
    pub delta_y: f64,
    /// `modifierFlags`.
    pub modifier_flags: usize,
    /// `clickCount` (for mouse down/up/drag).
    pub click_count: usize,
    /// `NSEvent.timestamp` in process-uptime seconds (`0.0` when unset).
    pub timestamp: f64,
}

impl RichRawEvent {
    /// Source timestamp, or `None` when the extractor did not set one.
    #[must_use]
    pub fn stamp(&self) -> Option<f64> {
        (self.timestamp > 0.0).then_some(self.timestamp)
    }

    /// Zeroed rich raw event for `event_type`.
    #[must_use]
    pub fn new(event_type: usize) -> Self {
        Self {
            event_type,
            point: ContentPoint { x: 0.0, y: 0.0 },
            text: String::new(),
            unmodified: String::new(),
            delta_x: 0.0,
            delta_y: 0.0,
            modifier_flags: 0,
            click_count: 1,
            timestamp: 0.0,
        }
    }
}

/// Pure macOS dead-key / marked-text composer turning `Option+e/u/n/i/grave`
/// `NSEvent` key sequences into [`RichEvent::ImePreedit`],
/// [`RichEvent::ImeCommit`], and [`RichEvent::ImeCancel`] events without
/// expanding `ae-appkit`'s FFI unsafe surface.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DeadKeyComposer {
    pending_accent: Option<char>,
}

impl DeadKeyComposer {
    /// Whether a dead-key accent is currently marked.
    #[must_use]
    pub const fn has_marked_text(self) -> bool {
        self.pending_accent.is_some()
    }

    /// Filters a classified [`RichEvent`], translating macOS Option dead-key
    /// sequences into marked-text preedit/commit/cancel events.
    pub fn process(&mut self, event: RichEvent) -> RichEvent {
        match event {
            RichEvent::KeyDown {
                text,
                unmodified,
                key_code,
                modifiers,
                at,
            } => self.process_key_down(text, unmodified, key_code, modifiers, at),
            other => other,
        }
    }

    fn process_key_down(
        &mut self,
        text: String,
        unmodified: String,
        key_code: KeyCode,
        modifiers: Modifiers,
        at: Option<f64>,
    ) -> RichEvent {
        if let Some(accent) = self.pending_accent {
            if modifiers.command() || modifiers.control() {
                self.pending_accent = None;
                return RichEvent::KeyDown {
                    text,
                    unmodified,
                    key_code,
                    modifiers,
                    at,
                };
            }
            match key_code {
                KeyCode::Escape | KeyCode::Backspace => {
                    self.pending_accent = None;
                    return RichEvent::ImeCancel;
                }
                KeyCode::Enter | KeyCode::Space => {
                    self.pending_accent = None;
                    return RichEvent::ImeCommit {
                        text: accent.to_string(),
                    };
                }
                _ => {
                    if let Some(base) = text.chars().next().filter(|ch| !ch.is_control()) {
                        self.pending_accent = None;
                        let composed = compose_dead_key(accent, base)
                            .map_or_else(|| format!("{accent}{base}"), |ch| ch.to_string());
                        return RichEvent::ImeCommit { text: composed };
                    }
                }
            }
            return RichEvent::KeyDown {
                text,
                unmodified,
                key_code,
                modifiers,
                at,
            };
        }
        if modifiers.option()
            && !modifiers.command()
            && !modifiers.control()
            && text.is_empty()
            && let Some(accent) = dead_key_accent(&unmodified)
        {
            self.pending_accent = Some(accent);
            let len_u16 = u32::try_from(accent.len_utf16()).unwrap_or(1);
            return RichEvent::ImePreedit {
                text: accent.to_string(),
                selection_utf16: (0, len_u16),
            };
        }
        RichEvent::KeyDown {
            text,
            unmodified,
            key_code,
            modifiers,
            at,
        }
    }
}

fn dead_key_accent(unmodified: &str) -> Option<char> {
    match unmodified.chars().next()?.to_ascii_lowercase() {
        'e' => Some('\u{00B4}'), // ´ acute
        '`' => Some('`'),        // ` grave
        'u' => Some('\u{00A8}'), // ¨ diaeresis
        'n' => Some('\u{02DC}'), // ˜ tilde
        'i' => Some('\u{02C6}'), // ˆ circumflex
        _ => None,
    }
}

const fn compose_dead_key(accent: char, base: char) -> Option<char> {
    match (accent, base) {
        ('\u{00B4}', 'a') => Some('á'),
        ('\u{00B4}', 'e') => Some('é'),
        ('\u{00B4}', 'i') => Some('í'),
        ('\u{00B4}', 'o') => Some('ó'),
        ('\u{00B4}', 'u') => Some('ú'),
        ('\u{00B4}', 'A') => Some('Á'),
        ('\u{00B4}', 'E') => Some('É'),
        ('\u{00B4}', 'I') => Some('Í'),
        ('\u{00B4}', 'O') => Some('Ó'),
        ('\u{00B4}', 'U') => Some('Ú'),
        ('`', 'a') => Some('à'),
        ('`', 'e') => Some('è'),
        ('`', 'i') => Some('ì'),
        ('`', 'o') => Some('ò'),
        ('`', 'u') => Some('ù'),
        ('`', 'A') => Some('À'),
        ('`', 'E') => Some('È'),
        ('`', 'I') => Some('Ì'),
        ('`', 'O') => Some('Ò'),
        ('`', 'U') => Some('Ù'),
        ('\u{00A8}', 'a') => Some('ä'),
        ('\u{00A8}', 'e') => Some('ë'),
        ('\u{00A8}', 'i') => Some('ï'),
        ('\u{00A8}', 'o') => Some('ö'),
        ('\u{00A8}', 'u') => Some('ü'),
        ('\u{00A8}', 'y') => Some('ÿ'),
        ('\u{00A8}', 'A') => Some('Ä'),
        ('\u{00A8}', 'E') => Some('Ë'),
        ('\u{00A8}', 'I') => Some('Ï'),
        ('\u{00A8}', 'O') => Some('Ö'),
        ('\u{00A8}', 'U') => Some('Ü'),
        ('\u{02DC}', 'a') => Some('ã'),
        ('\u{02DC}', 'n') => Some('ñ'),
        ('\u{02DC}', 'o') => Some('õ'),
        ('\u{02DC}', 'A') => Some('Ã'),
        ('\u{02DC}', 'N') => Some('Ñ'),
        ('\u{02DC}', 'O') => Some('Õ'),
        ('\u{02C6}', 'a') => Some('â'),
        ('\u{02C6}', 'e') => Some('ê'),
        ('\u{02C6}', 'i') => Some('î'),
        ('\u{02C6}', 'o') => Some('ô'),
        ('\u{02C6}', 'u') => Some('û'),
        ('\u{02C6}', 'A') => Some('Â'),
        ('\u{02C6}', 'E') => Some('Ê'),
        ('\u{02C6}', 'I') => Some('Î'),
        ('\u{02C6}', 'O') => Some('Ô'),
        ('\u{02C6}', 'U') => Some('Û'),
        _ => None,
    }
}

/// Classifies one rich raw event into [`RichEvent`], or `None` to forward untouched.
#[must_use]
pub fn classify_rich_raw_event(raw: &RichRawEvent) -> Option<RichEvent> {
    let modifiers = Modifiers::from_flags(raw.modifier_flags);
    match raw.event_type {
        EVENT_TYPE_LEFT_MOUSE_DOWN => Some(RichEvent::MouseDown {
            point: raw.point,
            button: MouseButton::Left,
            click_count: raw.click_count,
            modifiers,
            at: raw.stamp(),
        }),
        EVENT_TYPE_RIGHT_MOUSE_DOWN => Some(RichEvent::MouseDown {
            point: raw.point,
            button: MouseButton::Right,
            click_count: raw.click_count,
            modifiers,
            at: raw.stamp(),
        }),
        EVENT_TYPE_LEFT_MOUSE_UP => Some(RichEvent::MouseUp {
            point: raw.point,
            button: MouseButton::Left,
            modifiers,
            at: raw.stamp(),
        }),
        EVENT_TYPE_RIGHT_MOUSE_UP => Some(RichEvent::MouseUp {
            point: raw.point,
            button: MouseButton::Right,
            modifiers,
            at: raw.stamp(),
        }),
        EVENT_TYPE_MOUSE_MOVED => Some(RichEvent::MouseMoved { point: raw.point }),
        EVENT_TYPE_LEFT_MOUSE_DRAGGED => Some(RichEvent::MouseDragged {
            point: raw.point,
            modifiers,
        }),
        EVENT_TYPE_KEY_DOWN => Some(RichEvent::KeyDown {
            key_code: classify_key_code(&raw.unmodified, &raw.text),
            text: raw.text.clone(),
            unmodified: raw.unmodified.clone(),
            modifiers,
            at: raw.stamp(),
        }),
        EVENT_TYPE_SCROLL_WHEEL => Some(RichEvent::ScrollWheel {
            point: raw.point,
            dx: raw.delta_x,
            dy: raw.delta_y,
            modifiers,
            at: raw.stamp(),
        }),
        _ => None,
    }
}

/// The raw, platform-shaped fields of one dequeued event, before
/// classification. This pure struct is the seam that makes the mapping
/// unit-testable without a window server: `ae-appkit` extracts these fields
/// from an `NSEvent`, and [`classify_raw_event`] turns them into a
/// [`WindowEvent`].
#[derive(Debug, Clone, PartialEq)]
pub struct RawEvent {
    /// The `NSEvent type` value (`NSUInteger`).
    pub event_type: usize,
    /// `locationInWindow` in content points (zero for non-mouse events).
    pub point: ContentPoint,
    /// `characters` text (only extracted for key-down events; empty
    /// otherwise, and empty when the event carries no characters).
    pub text: String,
    /// `scrollingDeltaX` (only meaningful for scroll-wheel events).
    pub delta_x: f64,
    /// `scrollingDeltaY` (only meaningful for scroll-wheel events).
    pub delta_y: f64,
    /// `NSEvent.timestamp` in process-uptime seconds (`0.0` when unset).
    pub timestamp: f64,
}

impl RawEvent {
    /// A raw event with zeroed point/text/deltas, for callers filling only
    /// the fields their event type carries.
    #[must_use]
    pub fn new(event_type: usize) -> Self {
        Self {
            event_type,
            point: ContentPoint { x: 0.0, y: 0.0 },
            text: String::new(),
            delta_x: 0.0,
            delta_y: 0.0,
            timestamp: 0.0,
        }
    }
}

fn raw_stamp(timestamp: f64) -> Option<f64> {
    (timestamp > 0.0).then_some(timestamp)
}

/// Classifies one raw event. Returns `None` for every type the pump does
/// not handle (mouse-moved, key-up, flags-changed, gestures, system
/// events, ...), meaning the event must be forwarded to `AppKit`.
#[must_use]
pub fn classify_raw_event(raw: &RawEvent) -> Option<WindowEvent> {
    match raw.event_type {
        EVENT_TYPE_LEFT_MOUSE_DOWN | EVENT_TYPE_RIGHT_MOUSE_DOWN => Some(WindowEvent::MouseDown {
            point: raw.point,
            at: raw_stamp(raw.timestamp),
        }),
        EVENT_TYPE_LEFT_MOUSE_UP | EVENT_TYPE_RIGHT_MOUSE_UP => Some(WindowEvent::MouseUp {
            point: raw.point,
            at: raw_stamp(raw.timestamp),
        }),
        EVENT_TYPE_KEY_DOWN => Some(WindowEvent::KeyDown {
            text: raw.text.clone(),
            at: raw_stamp(raw.timestamp),
        }),
        EVENT_TYPE_SCROLL_WHEEL => Some(WindowEvent::ScrollWheel {
            point: raw.point,
            dx: raw.delta_x,
            dy: raw.delta_y,
            at: raw_stamp(raw.timestamp),
        }),
        _ => None,
    }
}

/// Whether `point` lies inside a content rect of `content_pts`
/// `(width, height)` points, edges inclusive. Non-finite coordinates are
/// outside. The pump forwards mouse/scroll events outside the content
/// area (e.g. in the title bar) so window dragging works.
#[must_use]
pub fn content_point_inside(point: ContentPoint, content_pts: (f64, f64)) -> bool {
    point.x >= 0.0 && point.y >= 0.0 && point.x <= content_pts.0 && point.y <= content_pts.1
}

/// Translates a content point (points, origin bottom-left, y up) to CSS
/// pixels (origin top-left, y down) for a content height of
/// `content_height_pts`: `css_x = p.x`, `css_y = content_height_pts - p.y`.
/// Pure and unclamped: a point at the very bottom edge maps to
/// `css_y == content_height_pts`, and a point above the content (title
/// bar) maps to a negative `css_y` — callers decide how to treat
/// out-of-range results (the pump never delivers those).
#[must_use]
pub fn content_point_to_css(point: ContentPoint, content_height_pts: f64) -> (f64, f64) {
    (point.x, content_height_pts - point.y)
}

/// Typed failures of the native window. No failure path panics or silently
/// falls back to a pretend window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppKitError {
    /// This platform has no native window implementation.
    UnsupportedPlatform,
    /// `AppKit` calls must come from the main thread.
    NotMainThread,
    /// Zero or overflowing window/pixel dimensions.
    InvalidDimensions {
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
    },
    /// Pixel slice length does not equal `width * height * 4`.
    InvalidPixelLength {
        /// Required byte length.
        expected: usize,
        /// Actual slice length.
        actual: usize,
    },
    /// An Objective-C class was not found in the linked frameworks.
    ClassNotFound(&'static str),
    /// An Objective-C selector could not be registered.
    SelectorNotFound(&'static str),
    /// A framework call returned null where an object was required.
    NullReturn(&'static str),
    /// The native window is already borrowed (a present was attempted
    /// re-entrantly while the platform borrow was held).
    WindowBusy,
    /// A synthesized-event helper got an `NSEvent` type it cannot build.
    InvalidEventType(usize),
    /// A surface lifecycle call was rejected (already installed, unknown
    /// generation, or a descriptor that disagrees with the live view).
    Surface(String),
}

impl fmt::Display for AppKitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => {
                f.write_str("native window unsupported here; use replay/headless")
            }
            Self::NotMainThread => f.write_str("AppKit window calls must run on the main thread"),
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid window dimensions {width}x{height}")
            }
            Self::InvalidPixelLength { expected, actual } => {
                write!(
                    f,
                    "RGBA pixel length {actual} does not equal expected {expected}"
                )
            }
            Self::ClassNotFound(name) => write!(f, "Objective-C class {name} not found"),
            Self::SelectorNotFound(name) => {
                write!(f, "Objective-C selector {name} unavailable")
            }
            Self::NullReturn(what) => write!(f, "{what} returned null"),
            Self::WindowBusy => f.write_str("native window is busy"),
            Self::InvalidEventType(event_type) => {
                write!(f, "NSEvent type {event_type} is not a mouse button event")
            }
            Self::Surface(reason) => write!(f, "surface: {reason}"),
        }
    }
}

impl std::error::Error for AppKitError {}

/// Validates non-zero, non-overflowing dimensions.
///
/// # Errors
/// Either dimension is zero, or `width * height * 4` overflows `usize`.
pub fn validate_dimensions(width: u32, height: u32) -> Result<(), AppKitError> {
    let width_usize =
        usize::try_from(width).map_err(|_| AppKitError::InvalidDimensions { width, height })?;
    let height_usize =
        usize::try_from(height).map_err(|_| AppKitError::InvalidDimensions { width, height })?;
    let pixels = width_usize
        .checked_mul(height_usize)
        .ok_or(AppKitError::InvalidDimensions { width, height })?;
    let _bytes = pixels
        .checked_mul(4)
        .ok_or(AppKitError::InvalidDimensions { width, height })?;
    if width == 0 || height == 0 {
        return Err(AppKitError::InvalidDimensions { width, height });
    }
    Ok(())
}

/// Validates that `pixels` is exactly `width * height * 4` bytes of RGBA8.
///
/// # Errors
/// The dimensions are invalid, or the slice length does not match.
pub fn validate_rgba(pixels: &[u8], width: u32, height: u32) -> Result<(), AppKitError> {
    validate_dimensions(width, height)?;
    let width_usize =
        usize::try_from(width).map_err(|_| AppKitError::InvalidDimensions { width, height })?;
    let height_usize =
        usize::try_from(height).map_err(|_| AppKitError::InvalidDimensions { width, height })?;
    // Dimensions were validated above, so these products cannot overflow.
    let Some(expected) = width_usize
        .checked_mul(height_usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return Err(AppKitError::InvalidDimensions { width, height });
    };
    if pixels.len() != expected {
        return Err(AppKitError::InvalidPixelLength {
            expected,
            actual: pixels.len(),
        });
    }
    Ok(())
}

/// Validates a dirty-rect sublayer patch `(x, y, width, height)` in device
/// pixels against the full backing surface `(full_width, full_height)` and
/// tightly packed BGRA8 pixel buffer length.
///
/// # Errors
/// [`AppKitError::InvalidDimensions`] when dimensions are zero, overflow, or
/// fall outside the full surface, or [`AppKitError::InvalidPixelLength`] when
/// `pixels.len() != width * height * 4`.
pub fn validate_patch_rect(
    pixels: &[u8],
    rect_px: (u32, u32, u32, u32),
    full_width: u32,
    full_height: u32,
) -> Result<(), AppKitError> {
    validate_dimensions(full_width, full_height)?;
    let (rx, ry, rw, rh) = rect_px;
    validate_dimensions(rw, rh)?;
    let end_x = rx.checked_add(rw).ok_or(AppKitError::InvalidDimensions {
        width: rw,
        height: rh,
    })?;
    let end_y = ry.checked_add(rh).ok_or(AppKitError::InvalidDimensions {
        width: rw,
        height: rh,
    })?;
    if end_x > full_width || end_y > full_height {
        return Err(AppKitError::InvalidDimensions {
            width: rw,
            height: rh,
        });
    }
    validate_rgba(pixels, rw, rh)
}

/// Resident and peak-resident bytes of this process, sampled from the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResidentMemory {
    /// `mach_task_basic_info.resident_size`: the process's current RSS.
    pub resident_bytes: u64,
    /// `mach_task_basic_info.resident_size_max`: the high-water RSS.
    pub peak_resident_bytes: u64,
}

/// The main display's backing scale factor (`NSScreen backingScaleFactor`).
///
/// For producers that rasterize before a window exists — a child renderer's
/// device extent, chrome caches — so those never wait for a window.
///
/// # Errors
/// [`AppKitError::NullReturn`] when there is no main screen, or a typed
/// framework failure.
pub fn main_display_scale() -> Result<f64, AppKitError> {
    platform::main_display_scale()
}

/// Samples this process's resident and peak-resident memory.
///
/// Reads `mach_task_basic_info` for the current task with `task_info`, which
/// the kernel fills synchronously; no allocation and no panic path. Returns
/// `None` when the kernel call fails or the platform has no `mach` port.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[must_use]
pub fn process_resident_memory() -> Option<ResidentMemory> {
    let info = ffi::task_resident_memory()?;
    Some(ResidentMemory {
        resident_bytes: info.resident_size,
        peak_resident_bytes: info.resident_size_max,
    })
}

/// A native window (macOS `NSWindow` with a layer-backed content view).
///
/// Construct only via [`Window::open`] on the main thread. Dropping the
/// last clone handle releases the native objects exactly once.
///
/// `Window` is a handle: it wraps the platform window in
/// `Rc<RefCell<…>>` so clones share one native window. That is what lets a
/// [`Window::run_until_closed_with`] handler present a re-rendered frame
/// (through its own clone) while the pump loop is running.
#[derive(Debug, Clone)]
pub struct Window {
    platform: Rc<RefCell<PlatformWindow>>,
    frames_presented: Rc<Cell<u64>>,
}

impl Window {
    /// Opens a `width`x`height` window titled `title` and brings it to front.
    ///
    /// Must be called from the main thread.
    ///
    /// # Errors
    /// [`AppKitError::NotMainThread`] off the main thread,
    /// [`AppKitError::InvalidDimensions`] for zero/overflowing sizes,
    /// [`AppKitError::UnsupportedPlatform`] off macOS arm64, or a typed
    /// framework failure if a class, selector, or allocation is unavailable.
    pub fn open(width: u32, height: u32, title: &str) -> Result<Self, AppKitError> {
        validate_dimensions(width, height)?;
        platform::ensure_main_thread()?;
        let platform = platform::open_platform(width, height, title)?;
        Ok(Self {
            platform: Rc::new(RefCell::new(platform)),
            frames_presented: Rc::new(Cell::new(0)),
        })
    }

    /// Presents one tightly packed RGBA8 frame of `width`x`height` pixels.
    ///
    /// The bytes are copied (`CFDataCreate`), so `pixels` need only live for
    /// the duration of this call. Presenting is also how a resize is
    /// acknowledged: the presented size becomes the pump's last-seen
    /// content size, so a handler that re-renders at the new size and
    /// presents it suppresses the pump's stretchy re-present fallback.
    ///
    /// # Errors
    /// [`AppKitError::InvalidDimensions`] or [`AppKitError::InvalidPixelLength`]
    /// for bad input (checked before any FFI call),
    /// [`AppKitError::WindowBusy`] if called re-entrantly while the platform
    /// borrow is held, or a typed framework failure from the image upload.
    pub fn present_rgba(
        &mut self,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), AppKitError> {
        validate_rgba(pixels, width, height)?;
        {
            let mut platform = self
                .platform
                .try_borrow_mut()
                .map_err(|_| AppKitError::WindowBusy)?;
            platform::present_platform(&mut platform, pixels, width, height)?;
        }
        self.frames_presented
            .set(self.frames_presented.get().saturating_add(1));
        Ok(())
    }

    /// Presents one opaque, tightly packed native macOS BGRA8 frame
    /// (`kCGBitmapByteOrder32Little | kCGImageAlphaNoneSkipFirst`) using the
    /// window's display color space to avoid per-frame `vImage` color-space
    /// and alpha-premultiplication conversions inside Core Animation.
    ///
    /// # Errors
    /// [`AppKitError::InvalidDimensions`] or [`AppKitError::InvalidPixelLength`]
    /// for bad input, [`AppKitError::WindowBusy`] if called re-entrantly, or a
    /// typed framework failure.
    pub fn present_bgra_opaque(
        &mut self,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), AppKitError> {
        validate_rgba(pixels, width, height)?;
        {
            let mut platform = self
                .platform
                .try_borrow_mut()
                .map_err(|_| AppKitError::WindowBusy)?;
            platform::present_platform_bgra_opaque(&mut platform, pixels, width, height)?;
        }
        self.frames_presented
            .set(self.frames_presented.get().saturating_add(1));
        Ok(())
    }

    /// Presents a tightly packed opaque BGRA8 dirty-rect patch onto a native
    /// `CALayer` sublayer covering `rect_px = (x, y, width, height)` inside the
    /// `(full_width, full_height)` window backing surface, avoiding full-window
    /// `CFDataCreate` + Core Animation texture uploads on localized updates.
    ///
    /// # Errors
    /// [`AppKitError::InvalidDimensions`] or [`AppKitError::InvalidPixelLength`]
    /// for out-of-bounds rects or wrong pixel buffer lengths,
    /// [`AppKitError::WindowBusy`] if called re-entrantly, or a typed framework
    /// failure.
    pub fn present_bgra_opaque_patch(
        &mut self,
        pixels: &[u8],
        rect_px: (u32, u32, u32, u32),
        full_width: u32,
        full_height: u32,
    ) -> Result<(), AppKitError> {
        validate_patch_rect(pixels, rect_px, full_width, full_height)?;
        {
            let mut platform = self
                .platform
                .try_borrow_mut()
                .map_err(|_| AppKitError::WindowBusy)?;
            platform::present_platform_bgra_opaque_patch(
                &mut platform,
                pixels,
                rect_px,
                full_width,
                full_height,
            )?;
        }
        self.frames_presented
            .set(self.frames_presented.get().saturating_add(1));
        Ok(())
    }

    /// The window's backing scale factor (device pixels per point), queried
    /// live from `NSWindow backingScaleFactor`.
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] if the platform borrow is held, or a
    /// typed framework failure.
    pub fn backing_scale_factor(&self) -> Result<f64, AppKitError> {
        platform::backing_scale_factor(&self.platform)
    }

    // ---- surface lifecycle ------------------------------------------------

    /// Builds the [`SurfaceDescriptor`] for the content view at its current
    /// size and backing scale.
    ///
    /// The descriptor is pure data: viewport in points, pixel extent
    /// `ceil(points × scale)`, colour space, and visibility. It deliberately
    /// carries no pointer, so `ae-embed` can validate frames without this
    /// crate ever handing over a native object. The shell passes descriptor
    /// straight to `Host::bind_surface` and mirrors the minted generation
    /// back with [`Self::install_surface`].
    ///
    /// # Errors
    /// [`AppKitError::Surface`] when the content view has no positive size or
    /// the live scale is unusable.
    pub fn surface_descriptor(
        &self,
        colour_space: ColourSpace,
        visible: bool,
    ) -> Result<SurfaceDescriptor, AppKitError> {
        platform::surface_descriptor(&self.platform, colour_space, visible)
    }

    /// Installs the layer that receives frames drawn for `generation` of
    /// `view`.
    ///
    /// # Errors
    /// [`AppKitError::Surface`] when the generation is already installed or
    /// the descriptor disagrees with the live view, or a typed framework
    /// failure.
    pub fn install_surface(
        &mut self,
        view: SurfaceView,
        generation: SurfaceGeneration,
        descriptor: SurfaceDescriptor,
    ) -> Result<(), AppKitError> {
        platform::install_surface(&self.platform, view, generation, descriptor)
    }

    /// Re-keys an installed layer of `view` for a resized binding.
    ///
    /// # Errors
    /// [`AppKitError::Surface`] for unknown or already installed generations.
    pub fn resize_surface(
        &mut self,
        view: SurfaceView,
        from: SurfaceGeneration,
        to: SurfaceGeneration,
        descriptor: SurfaceDescriptor,
    ) -> Result<(), AppKitError> {
        platform::rekey_surface(&self.platform, view, from, to, descriptor)
    }

    /// Marks `view`'s surface asleep: frames stop reaching the layer until
    /// [`Self::reattach_surface`].
    ///
    /// # Errors
    /// [`AppKitError::Surface`] for an unknown generation.
    pub fn suspend_surface(
        &mut self,
        view: SurfaceView,
        generation: SurfaceGeneration,
    ) -> Result<(), AppKitError> {
        platform::suspend_surface(&self.platform, view, generation)
    }

    /// Wakes `view`'s surface for a freshly minted generation.
    ///
    /// # Errors
    /// [`AppKitError::Surface`] for an unknown or already installed generation.
    pub fn reattach_surface(
        &mut self,
        view: SurfaceView,
        from: SurfaceGeneration,
        to: SurfaceGeneration,
        descriptor: SurfaceDescriptor,
    ) -> Result<(), AppKitError> {
        platform::rekey_surface(&self.platform, view, from, to, descriptor)
    }

    /// Removes every layer `view` holds, whatever generation. Closing a tab
    /// must not depend on remembering the last generation.
    ///
    /// Returns how many layers were removed.
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] while the platform borrow is held.
    pub fn detach_view(&mut self, view: SurfaceView) -> Result<usize, AppKitError> {
        platform::detach_view_surfaces(&self.platform, view)
    }

    /// Removes `view`'s layer for `generation`; frames for it are refused
    /// afterwards.
    ///
    /// # Errors
    /// [`AppKitError::Surface`] for an unknown generation.
    pub fn detach_surface(
        &mut self,
        view: SurfaceView,
        generation: SurfaceGeneration,
    ) -> Result<(), AppKitError> {
        platform::detach_surface(&self.platform, view, generation)
    }

    /// Presents a full frame to `view`'s live surface `generation`.
    ///
    /// A frame whose generation is not installed is counted as stale and
    /// presented against the content view instead, so a late frame stays
    /// harmless.
    ///
    /// # Errors
    /// [`AppKitError::InvalidDimensions`] or [`AppKitError::InvalidPixelLength`]
    /// for bad input, [`AppKitError::WindowBusy`] if called re-entrantly, or a
    /// typed framework failure.
    pub fn present_surface_frame(
        &mut self,
        view: SurfaceView,
        generation: SurfaceGeneration,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), AppKitError> {
        validate_rgba(pixels, width, height)?;
        {
            let mut platform = self
                .platform
                .try_borrow_mut()
                .map_err(|_| AppKitError::WindowBusy)?;
            platform::present_surface_frame(
                &mut platform,
                view,
                generation,
                pixels,
                width,
                height,
            )?;
        }
        self.frames_presented
            .set(self.frames_presented.get().saturating_add(1));
        Ok(())
    }

    /// Presents a dirty-rect patch to `view`'s live surface `generation`.
    ///
    /// # Errors
    /// Same as [`Self::present_surface_frame`].
    pub fn present_surface_patch(
        &mut self,
        view: SurfaceView,
        generation: SurfaceGeneration,
        pixels: &[u8],
        rect_px: (u32, u32, u32, u32),
        full_width: u32,
        full_height: u32,
    ) -> Result<(), AppKitError> {
        validate_patch_rect(pixels, rect_px, full_width, full_height)?;
        {
            let mut platform = self
                .platform
                .try_borrow_mut()
                .map_err(|_| AppKitError::WindowBusy)?;
            platform::present_surface_patch(
                &mut platform,
                view,
                generation,
                pixels,
                rect_px,
                full_width,
                full_height,
            )?;
        }
        self.frames_presented
            .set(self.frames_presented.get().saturating_add(1));
        Ok(())
    }

    /// Installed surface layer count and frames refused for a stale
    /// generation. Both are the leak and staleness counters the shell reports.
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] if the platform borrow is held.
    pub fn surface_counters(&self) -> Result<(usize, u64), AppKitError> {
        platform::surface_counters(&self.platform)
    }

    /// Builds a [`SurfaceDescriptor`] from explicit point geometry and scale,
    /// without reading the content view.
    ///
    /// A window opened while the display is unreachable reports a degenerate
    /// content view; a caller that already knows the size it will rasterize can
    /// describe the surface from that instead.
    ///
    /// # Errors
    /// [`AppKitError::Surface`] when the geometry is not positive and finite.
    pub fn surface_descriptor_for(
        width_pts: f64,
        height_pts: f64,
        scale: f64,
        colour_space: ColourSpace,
        visible: bool,
    ) -> Result<SurfaceDescriptor, AppKitError> {
        platform::surface_descriptor_for(width_pts, height_pts, scale, colour_space, visible)
    }

    /// Sizes the window content to `width` x `height` points.
    ///
    /// A window opened while the display is unreachable keeps a 1x1 content
    /// view, which makes every frame "outside the surface"; sizing it to the
    /// session viewport before binding a surface is what keeps frames valid.
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] or a typed framework failure.
    pub fn set_content_size(&mut self, width: f64, height: f64) -> Result<(), AppKitError> {
        platform::set_content_size(&self.platform, width, height)
    }

    /// The native `WindowServer` window number (`NSWindow windowNumber`),
    /// usable with macOS `screencapture -l <id>`.
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] if the platform borrow is held, or a
    /// typed framework failure.
    pub fn window_number(&self) -> Result<usize, AppKitError> {
        platform::window_number(&self.platform)
    }

    /// Queries the window's effective macOS appearance (`Light` or `Dark`).
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] or a typed framework failure.
    pub fn appearance(&self) -> Result<Appearance, AppKitError> {
        platform::window_appearance(&self.platform)
    }

    /// Updates the native window title.
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] or a typed framework failure.
    pub fn set_title(&mut self, title: &str) -> Result<(), AppKitError> {
        let mut platform = self
            .platform
            .try_borrow_mut()
            .map_err(|_| AppKitError::WindowBusy)?;
        platform::set_window_title(&mut platform, title)
    }

    /// Opens the standard macOS About panel (`orderFrontStandardAboutPanel:`).
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] or a typed framework failure.
    pub fn open_about_panel(&self) -> Result<(), AppKitError> {
        platform::open_about_panel(&self.platform)
    }

    /// Queries the window's live visibility (`Visible`, `Occluded`, or `Minimized`),
    /// returning `None` if the window is closed.
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] or a typed framework failure.
    pub fn visibility(&self) -> Result<Option<Visibility>, AppKitError> {
        platform::window_visibility(&self.platform)
    }

    /// Minimizes the window (`performMiniaturize:`).
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] or a typed framework failure.
    pub fn miniaturize(&self) -> Result<(), AppKitError> {
        platform::miniaturize_window(&self.platform)
    }

    /// Restores a miniaturized window (`deminiaturize:`).
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] or a typed framework failure.
    pub fn deminiaturize(&self) -> Result<(), AppKitError> {
        platform::deminiaturize_window(&self.platform)
    }

    /// Hides the application (`NSApp hide:`).
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] or a typed framework failure.
    pub fn hide_app(&self) -> Result<(), AppKitError> {
        platform::hide_app(&self.platform)
    }

    /// Requests that the window close cleanly (`performClose:` / `close`).
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] or a typed framework failure.
    pub fn request_close(&self) -> Result<(), AppKitError> {
        platform::close_window(&self.platform)
    }

    /// Posts one synthesized mouse button event at `point` (content points,
    /// origin bottom-left) into the application's event queue.
    ///
    /// The event is a real `NSEvent` built with
    /// `+[NSEvent mouseEventWithType:location:...]`, carrying this window's
    /// number and a process-uptime timestamp, posted with
    /// `[NSApplication postEvent:atStart:NO]`. The pump therefore classifies
    /// and dispatches it exactly like a hardware event, which is what lets a
    /// replayed journey exercise the native input path instead of a copy of it.
    ///
    /// `event_type` is one of the `EVENT_TYPE_*` mouse button constants and
    /// `click_count` is the `NSEvent` `clickCount` (1 for a single click).
    ///
    /// # Errors
    /// [`AppKitError::InvalidEventType`] for a type that is not a mouse button
    /// event, [`AppKitError::WindowBusy`] while the platform borrow is held, or
    /// a typed framework failure.
    pub fn post_mouse_event(
        &self,
        event_type: usize,
        point: ContentPoint,
        click_count: usize,
    ) -> Result<(), AppKitError> {
        if !matches!(
            event_type,
            EVENT_TYPE_LEFT_MOUSE_DOWN
                | EVENT_TYPE_LEFT_MOUSE_UP
                | EVENT_TYPE_RIGHT_MOUSE_DOWN
                | EVENT_TYPE_RIGHT_MOUSE_UP
        ) {
            return Err(AppKitError::InvalidEventType(event_type));
        }
        platform::post_mouse_event(&self.platform, event_type, point, click_count)
    }

    /// Posts one synthesized key-down event whose `characters` are `text` into
    /// the application's event queue.
    ///
    /// The event is a real `NSEvent` built with
    /// `+[NSEvent keyEventWithType:location:...]` and posted with
    /// `[NSApplication postEvent:atStart:NO]`, so the pump's key
    /// classification runs on it unchanged. `key_code` is the virtual key code
    /// to record (`NSEvent.keyCode`); it never changes the characters.
    ///
    /// # Errors
    /// [`AppKitError::WindowBusy`] while the platform borrow is held, or a
    /// typed framework failure.
    pub fn post_key_down(&self, text: &str, key_code: u16) -> Result<(), AppKitError> {
        platform::post_key_down(&self.platform, text, key_code)
    }

    /// The refresh rate of the display showing this window, in Hz.
    ///
    /// Read from `NSScreen maximumFramesPerSecond`; 60 when the display does
    /// not answer, which is the pre-`ProMotion` `AppKit` default. The value is
    /// the deadline base a presenter measures dropped frames against.
    #[must_use]
    pub fn display_refresh_hz(&self) -> u32 {
        platform::display_refresh_hz(&self.platform)
    }

    /// Pumps `AppKit` events until the user closes the window or `timeout`
    /// elapses, whichever comes first. `None` means no deadline.
    ///
    /// Implemented as a `nextEventMatchingMask:untilDate:inMode:dequeue:` loop with
    /// 50 ms slices (never `[NSApp run]`), so a timeout always bounds the
    /// call. Must be called from the main thread. This entry point ignores
    /// every classified event (they are still counted in the [`Receipt`]
    /// and still not forwarded; resize still re-presents the current image
    /// stretched, exactly as v1 did).
    ///
    /// # Errors
    /// [`AppKitError::NotMainThread`], or a typed framework failure from the
    /// event pump.
    pub fn run_until_closed(&mut self, timeout: Option<Duration>) -> Result<Receipt, AppKitError> {
        let mut ignore = |_event: WindowEvent| {};
        self.run_until_closed_with(timeout, &mut ignore)
    }

    /// Pumps events like [`Window::run_until_closed`], delivering each
    /// classified [`WindowEvent`] to `handler` synchronously on the main
    /// thread before the pump continues.
    ///
    /// Classified-and-handled events (mouse down/up, key-down, and
    /// scroll-wheel inside the content area, plus resizes) are NOT
    /// forwarded to `AppKit`; every other event is forwarded untouched.
    /// The platform borrow is never held across a handler call, so the
    /// handler may present a re-rendered frame through a cloned handle.
    /// The handler cannot fail this call: record any handling error in
    /// caller state and surface it after the run ends.
    ///
    /// # Errors
    /// [`AppKitError::NotMainThread`], or a typed framework failure from the
    /// event pump.
    pub fn run_until_closed_with(
        &mut self,
        timeout: Option<Duration>,
        handler: &mut dyn FnMut(WindowEvent),
    ) -> Result<Receipt, AppKitError> {
        let mut idle = || {};
        self.run_until_closed_with_idle(timeout, handler, &mut idle)
    }

    /// Pumps events like [`Window::run_until_closed_with`] and also calls
    /// `idle` after every pump slice (the event loop blocks for at most 16 ms
    /// per slice, so an input-free window still wakes at roughly display
    /// cadence).
    ///
    /// The shell uses this to run page timers and animation frames and to
    /// coalesce repaints: `idle` is called outside any platform borrow, so it
    /// may present a frame or call back into the window handle.
    ///
    /// # Errors
    /// [`AppKitError::NotMainThread`], or a typed framework failure from the
    /// event pump.
    pub fn run_until_closed_with_idle(
        &mut self,
        timeout: Option<Duration>,
        handler: &mut dyn FnMut(WindowEvent),
        idle: &mut dyn FnMut(),
    ) -> Result<Receipt, AppKitError> {
        platform::ensure_main_thread()?;
        let (close_reason, counts) = platform::run_platform_with(
            &self.platform,
            timeout,
            &self.frames_presented,
            handler,
            idle,
        )?;
        Ok(Receipt {
            frames_presented: self.frames_presented.get(),
            close_reason,
            events_handled: counts.events_handled,
            clicks: counts.clicks,
            keys: counts.keys,
            resizes: counts.resizes,
        })
    }

    /// Pumps rich events using a demand-driven schedule callback.
    ///
    /// After draining any burst of queued `AppKit` events, `schedule` is invoked
    /// with [`PumpWake`] and returns the optional delay until the next needed
    /// wakeup (`None` sleeps on `[NSDate distantFuture]` until the next OS
    /// event or `timeout`, consuming zero wakeups while idle or minimized).
    ///
    /// # Errors
    /// [`AppKitError::NotMainThread`], or a typed framework failure from the
    /// event pump.
    pub fn run_rich_with_schedule(
        &mut self,
        timeout: Option<Duration>,
        handler: &mut dyn FnMut(RichEvent) -> EventDisposition,
        schedule: &mut dyn FnMut(PumpWake) -> Option<Duration>,
    ) -> Result<Receipt, AppKitError> {
        platform::ensure_main_thread()?;
        let (close_reason, counts) = platform::run_rich_platform_with_schedule(
            &self.platform,
            timeout,
            &self.frames_presented,
            handler,
            schedule,
        )?;
        Ok(Receipt {
            frames_presented: self.frames_presented.get(),
            close_reason,
            events_handled: counts.events_handled,
            clicks: counts.clicks,
            keys: counts.keys,
            resizes: counts.resizes,
        })
    }

    /// Pumps rich events (modifiers, special keys, hover, drag, appearance changes)
    /// until the window closes or `timeout` elapses, returning [`EventDisposition`]
    /// per event so the caller can leave traffic lights and window dragging native.
    ///
    /// # Errors
    /// [`AppKitError::NotMainThread`], or a typed framework failure from the
    /// event pump.
    pub fn run_rich_with_idle(
        &mut self,
        timeout: Option<Duration>,
        handler: &mut dyn FnMut(RichEvent) -> EventDisposition,
        idle: &mut dyn FnMut(),
    ) -> Result<Receipt, AppKitError> {
        let mut schedule = |_wake: PumpWake| {
            idle();
            Some(Duration::from_millis(16))
        };
        self.run_rich_with_schedule(timeout, handler, &mut schedule)
    }

    /// Frames presented so far, including resize re-presents.
    #[must_use]
    pub fn frames_presented(&self) -> u64 {
        self.frames_presented.get()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AppKitError, CloseReason, ContentPoint, RawEvent, WindowEvent, classify_raw_event,
        content_point_inside, content_point_to_css, validate_dimensions, validate_rgba,
    };

    #[test]
    fn error_display_is_typed_and_honest() {
        assert_eq!(
            AppKitError::UnsupportedPlatform.to_string(),
            "native window unsupported here; use replay/headless"
        );
        assert_eq!(
            AppKitError::NotMainThread.to_string(),
            "AppKit window calls must run on the main thread"
        );
        assert_eq!(
            AppKitError::InvalidPixelLength {
                expected: 16,
                actual: 3
            }
            .to_string(),
            "RGBA pixel length 3 does not equal expected 16"
        );
        assert_eq!(CloseReason::Timeout.to_string(), "timeout");
        assert_eq!(CloseReason::UserClosed.to_string(), "user-closed");
    }

    #[test]
    fn validate_dimensions_rejects_zero_and_overflow() {
        assert_eq!(
            validate_dimensions(0, 10),
            Err(AppKitError::InvalidDimensions {
                width: 0,
                height: 10
            })
        );
        assert_eq!(
            validate_dimensions(10, 0),
            Err(AppKitError::InvalidDimensions {
                width: 10,
                height: 0
            })
        );
        assert_eq!(
            validate_dimensions(u32::MAX, u32::MAX),
            Err(AppKitError::InvalidDimensions {
                width: u32::MAX,
                height: u32::MAX
            })
        );
        assert_eq!(validate_dimensions(2, 2), Ok(()));
    }

    #[test]
    fn validate_rgba_refuses_wrong_lengths_without_panicking() {
        assert_eq!(validate_rgba(&[0_u8; 16], 2, 2), Ok(()));
        assert_eq!(
            validate_rgba(&[0_u8; 15], 2, 2),
            Err(AppKitError::InvalidPixelLength {
                expected: 16,
                actual: 15
            })
        );
        assert_eq!(
            validate_rgba(&[0_u8; 17], 2, 2),
            Err(AppKitError::InvalidPixelLength {
                expected: 16,
                actual: 17
            })
        );
        assert_eq!(
            validate_rgba(&[], 2, 2),
            Err(AppKitError::InvalidPixelLength {
                expected: 16,
                actual: 0
            })
        );
        assert!(matches!(
            validate_rgba(&[0_u8; 4], 0, 1),
            Err(AppKitError::InvalidDimensions { .. })
        ));
    }

    #[test]
    fn validate_patch_rect_rejects_out_of_bounds_and_bad_lengths() {
        use super::validate_patch_rect;
        assert_eq!(
            validate_patch_rect(&[0_u8; 16], (2, 2, 2, 2), 10, 10),
            Ok(())
        );
        assert!(matches!(
            validate_patch_rect(&[0_u8; 16], (9, 2, 2, 2), 10, 10),
            Err(AppKitError::InvalidDimensions { .. })
        ));
        assert!(matches!(
            validate_patch_rect(&[0_u8; 16], (u32::MAX, 0, 2, 2), 10, 10),
            Err(AppKitError::InvalidDimensions { .. })
        ));
        assert!(matches!(
            validate_patch_rect(&[0_u8; 12], (0, 0, 2, 2), 10, 10),
            Err(AppKitError::InvalidPixelLength {
                expected: 16,
                actual: 12
            })
        ));
    }

    #[test]
    fn classify_raw_event_maps_handled_types() {
        let point = ContentPoint { x: 12.0, y: 34.0 };
        for event_type in [
            super::EVENT_TYPE_LEFT_MOUSE_DOWN,
            super::EVENT_TYPE_RIGHT_MOUSE_DOWN,
        ] {
            let mut raw = RawEvent::new(event_type);
            raw.point = point;
            assert_eq!(
                classify_raw_event(&raw),
                Some(WindowEvent::MouseDown { point, at: None })
            );
        }
        for event_type in [
            super::EVENT_TYPE_LEFT_MOUSE_UP,
            super::EVENT_TYPE_RIGHT_MOUSE_UP,
        ] {
            let mut raw = RawEvent::new(event_type);
            raw.point = point;
            assert_eq!(
                classify_raw_event(&raw),
                Some(WindowEvent::MouseUp { point, at: None })
            );
        }
        let mut key = RawEvent::new(super::EVENT_TYPE_KEY_DOWN);
        key.text = "a".to_owned();
        assert_eq!(
            classify_raw_event(&key),
            Some(WindowEvent::KeyDown {
                text: "a".to_owned(),
                at: None
            })
        );
        // Zero/empty key text classifies cleanly (never a panic path).
        let empty = RawEvent::new(super::EVENT_TYPE_KEY_DOWN);
        assert_eq!(
            classify_raw_event(&empty),
            Some(WindowEvent::KeyDown {
                text: String::new(),
                at: None
            })
        );
        let mut scroll = RawEvent::new(super::EVENT_TYPE_SCROLL_WHEEL);
        scroll.point = point;
        scroll.delta_x = 1.5;
        scroll.delta_y = -2.5;
        assert_eq!(
            classify_raw_event(&scroll),
            Some(WindowEvent::ScrollWheel {
                point,
                dx: 1.5,
                dy: -2.5,
                at: None
            })
        );
    }

    #[test]
    fn classify_raw_event_forwards_everything_else() {
        // Mouse-moved (5), key-up (11), flags-changed (12), app-defined (15),
        // and unknown types are not handled events.
        for event_type in [5_usize, 11, 12, 15, 999] {
            assert_eq!(classify_raw_event(&RawEvent::new(event_type)), None);
        }
    }

    #[test]
    fn content_point_to_css_flips_y_at_the_edges() {
        let height = 100.0;
        assert_eq!(
            content_point_to_css(ContentPoint { x: 10.0, y: 0.0 }, height),
            (10.0, 100.0)
        );
        assert_eq!(
            content_point_to_css(ContentPoint { x: 10.0, y: 100.0 }, height),
            (10.0, 0.0)
        );
        assert_eq!(
            content_point_to_css(ContentPoint { x: 0.0, y: 50.0 }, height),
            (0.0, 50.0)
        );
        assert_eq!(
            content_point_to_css(ContentPoint { x: 10.0, y: 25.0 }, height),
            (10.0, 75.0)
        );
    }

    #[test]
    fn content_point_inside_accepts_edges_and_rejects_outside() {
        let size = (200.0, 100.0);
        assert!(content_point_inside(ContentPoint { x: 0.0, y: 0.0 }, size));
        assert!(content_point_inside(
            ContentPoint { x: 200.0, y: 100.0 },
            size
        ));
        assert!(!content_point_inside(
            ContentPoint { x: -1.0, y: 50.0 },
            size
        ));
        assert!(!content_point_inside(
            ContentPoint { x: 50.0, y: 101.0 },
            size
        ));
        assert!(!content_point_inside(
            ContentPoint {
                x: f64::NAN,
                y: 50.0
            },
            size
        ));
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn open_off_main_thread_is_a_typed_error() {
        // cargo test runs tests off the main thread, so on macOS the typed
        // NotMainThread rejection is directly observable here.
        let result =
            std::thread::spawn(|| super::Window::open(64, 64, "spawned").map(|_window| ()))
                .join()
                .unwrap_or(Err(AppKitError::NotMainThread));
        assert!(matches!(result, Err(AppKitError::NotMainThread)));
    }

    #[test]
    fn surface_keys_are_scoped_per_view_so_two_views_can_bind_generation_one() {
        use std::collections::BTreeMap;

        // Two tabs both number their first surface `1`; the table must keep
        // them apart because the key carries the view.
        let mut installed: BTreeMap<super::platform::SurfaceKey, &str> = BTreeMap::new();
        let first = super::SurfaceView::new(1);
        let second = super::SurfaceView::new(2);
        let generation = super::SurfaceGeneration::new(1);
        assert!(
            installed.insert((first, generation), "tab-one").is_none(),
            "first view binds generation 1"
        );
        assert!(
            installed.insert((second, generation), "tab-two").is_none(),
            "second view must be able to bind the same generation"
        );
        assert_eq!(installed.len(), 2);
        assert_eq!(installed.get(&(first, generation)), Some(&"tab-one"));
        assert_eq!(installed.get(&(second, generation)), Some(&"tab-two"));
        // Detaching one view's layer leaves the other installed.
        assert_eq!(installed.remove(&(first, generation)), Some("tab-one"));
        assert_eq!(installed.get(&(second, generation)), Some(&"tab-two"));
        // And the same view cannot install one generation twice.
        assert!(
            installed.insert((second, generation), "again").is_some(),
            "a duplicate inside one view must collide"
        );
        assert_eq!(super::SurfaceView::new(7).raw(), 7);
    }

    #[test]
    fn event_counts_record_tallies_handled_events() {
        let point = ContentPoint { x: 1.0, y: 2.0 };
        let mut counts = super::EventCounts::default();
        counts.record(&WindowEvent::MouseDown { point, at: None });
        counts.record(&WindowEvent::MouseUp { point, at: None });
        counts.record(&WindowEvent::KeyDown {
            text: "x".to_owned(),
            at: None,
        });
        counts.record(&WindowEvent::ScrollWheel {
            point,
            dx: 0.0,
            dy: 1.0,
            at: None,
        });
        counts.record(&WindowEvent::Resized {
            content_pts: (800.0, 600.0),
        });
        assert_eq!(counts.events_handled, 5);
        assert_eq!(counts.clicks, 1);
        assert_eq!(counts.keys, 1);
        assert_eq!(counts.resizes, 1);
    }

    #[test]
    fn appearance_and_modifiers_classify_cleanly() {
        assert_eq!(
            super::Appearance::from_name("NSAppearanceNameDarkAqua"),
            super::Appearance::Dark
        );
        assert_eq!(
            super::Appearance::from_name("NSAppearanceNameVibrantDark"),
            super::Appearance::Dark
        );
        assert_eq!(
            super::Appearance::from_name("NSAppearanceNameAqua"),
            super::Appearance::Light
        );
        let mods =
            super::Modifiers::from_flags(super::MODIFIER_FLAG_COMMAND | super::MODIFIER_FLAG_SHIFT);
        assert!(mods.command());
        assert!(mods.shift());
        assert!(!mods.control());
        assert!(!mods.option());
    }

    #[test]
    fn classify_key_code_and_rich_events_map_all_inputs() {
        assert_eq!(super::classify_key_code("\r", "\r"), super::KeyCode::Enter);
        assert_eq!(
            super::classify_key_code("\u{1b}", "\u{1b}"),
            super::KeyCode::Escape
        );
        assert_eq!(
            super::classify_key_code("\u{F700}", "\u{F700}"),
            super::KeyCode::Up
        );
        assert_eq!(
            super::classify_key_code("\u{F701}", "\u{F701}"),
            super::KeyCode::Down
        );
        assert_eq!(
            super::classify_key_code("\u{F702}", "\u{F702}"),
            super::KeyCode::Left
        );
        assert_eq!(
            super::classify_key_code("\u{F703}", "\u{F703}"),
            super::KeyCode::Right
        );
        assert_eq!(
            super::classify_key_code("l", "l"),
            super::KeyCode::Character('l')
        );
        let mut raw = super::RichRawEvent::new(super::EVENT_TYPE_KEY_DOWN);
        raw.text = "t".to_owned();
        raw.unmodified = "t".to_owned();
        raw.modifier_flags = super::MODIFIER_FLAG_COMMAND | super::MODIFIER_FLAG_SHIFT;
        let rich = super::classify_rich_raw_event(&raw);
        let expected_mods =
            super::Modifiers::from_flags(super::MODIFIER_FLAG_COMMAND | super::MODIFIER_FLAG_SHIFT);
        assert!(matches!(
            rich,
            Some(super::RichEvent::KeyDown {
                key_code: super::KeyCode::Character('t'),
                modifiers,
                ..
            }) if modifiers == expected_mods
        ));
    }

    #[test]
    fn visibility_and_wait_duration_schedule_cleanly() {
        use std::time::Duration;

        assert_eq!(
            super::classify_window_visibility(
                true,
                false,
                super::NS_WINDOW_OCCLUSION_STATE_VISIBLE
            ),
            Some(super::Visibility::Visible)
        );
        assert!(super::Visibility::Visible.should_paint());
        assert_eq!(
            super::classify_window_visibility(true, false, 0),
            Some(super::Visibility::Occluded)
        );
        assert!(!super::Visibility::Occluded.should_paint());
        // macOS reports isVisible == false when miniaturized; must NOT look closed.
        assert_eq!(
            super::classify_window_visibility(false, true, 0),
            Some(super::Visibility::Minimized)
        );
        assert!(!super::Visibility::Minimized.should_paint());
        assert_eq!(super::classify_window_visibility(false, false, 0), None);

        assert_eq!(super::compute_wait_duration(None, None), None);
        assert_eq!(
            super::compute_wait_duration(None, Some(Duration::from_secs(5))),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            super::compute_wait_duration(
                Some(Duration::from_millis(250)),
                Some(Duration::from_millis(100))
            ),
            Some(Duration::from_millis(100))
        );
        assert_eq!(
            super::compute_wait_duration(Some(Duration::ZERO), Some(Duration::from_secs(10))),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn dead_key_composer_emits_marked_preedit_commit_and_cancel() {
        let mut composer = super::DeadKeyComposer::default();
        let opt = super::Modifiers::from_flags(super::MODIFIER_FLAG_OPTION);
        let start = composer.process(super::RichEvent::KeyDown {
            text: String::new(),
            unmodified: "e".to_owned(),
            key_code: super::KeyCode::Character('e'),
            modifiers: opt,
            at: None,
        });
        assert_eq!(
            start,
            super::RichEvent::ImePreedit {
                text: "\u{00B4}".to_owned(),
                selection_utf16: (0, 1),
            }
        );
        assert!(composer.has_marked_text());

        let commit = composer.process(super::RichEvent::KeyDown {
            text: "e".to_owned(),
            unmodified: "e".to_owned(),
            key_code: super::KeyCode::Character('e'),
            modifiers: super::Modifiers::NONE,
            at: None,
        });
        assert_eq!(
            commit,
            super::RichEvent::ImeCommit {
                text: "é".to_owned()
            }
        );
        assert!(!composer.has_marked_text());

        // Escape cancels pending marked text cleanly.
        let _ = composer.process(super::RichEvent::KeyDown {
            text: String::new(),
            unmodified: "n".to_owned(),
            key_code: super::KeyCode::Character('n'),
            modifiers: opt,
            at: None,
        });
        let cancelled = composer.process(super::RichEvent::KeyDown {
            text: "\u{1b}".to_owned(),
            unmodified: "\u{1b}".to_owned(),
            key_code: super::KeyCode::Escape,
            modifiers: super::Modifiers::NONE,
            at: None,
        });
        assert_eq!(cancelled, super::RichEvent::ImeCancel);
        assert!(!composer.has_marked_text());
    }
}
