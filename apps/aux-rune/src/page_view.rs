//! The Aux-owned page `NSView`: one per visible pane, added to Rune's container.
//!
//! The view is a runtime-registered `NSView` subclass. Rune owns the container; Aux owns this
//! view and its layer. The view paints what the shell's event-derived [`Content`] says — committed
//! origin, phase, document and generation — so the pixels on screen and the state the controls
//! show come from the same source.
//!
//! What it does *not* paint is engine display lists: `ae-embed` has no frame producer yet, so the
//! host submits its own bytes to the contract and paints text here. That distinction is recorded
//! in `engine.rs` and the report rather than papered over.
//!
//! Content lives in a thread-local map keyed by the view pointer because every callback AppKit
//! makes runs on the main thread and the view needs no ivars.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};

use crate::objc::{self, CGPoint, CGRect, Id, Imp, NO, Sel, YES};
use ae_embed::host::{DamageRect, PixelExtent};

use crate::shell::Content;

/// Live page views (leak evidence: must return to zero after every detach).
static LIVE_VIEWS: AtomicI32 = AtomicI32::new(0);
/// Monotonic per-view identity, so a reused address never inherits another view's state.
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static MOUSE_DOWNS: Cell<u32> = const { Cell::new(0) };
    static KEY_DOWNS: Cell<u32> = const { Cell::new(0) };
    static DRAWS: Cell<u32> = const { Cell::new(0) };
    static SCREENS: RefCell<BTreeMap<usize, Screen>> = const { RefCell::new(BTreeMap::new()) };
    /// Arrival timestamp of the last page input the view received.
    static INPUT: Cell<Option<(InputClass, u64)>> = const { Cell::new(None) };
}

/// Which kind of page input arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputClass {
    /// A pointer gesture.
    Pointer,
    /// A key.
    Key,
}

/// Timestamps one page input at arrival, before anything else happens.
pub fn note_input(class: InputClass) {
    INPUT.with(|cell| cell.set(Some((class, crate::timing::now_us()))));
}

/// Takes the last arrival timestamp, if one has not been consumed.
pub fn take_input() -> Option<(InputClass, u64)> {
    INPUT.with(|cell| cell.take())
}

/// Per-view presentation state: the frame on screen and the accessibility children.
struct Screen {
    content: Content,
    image: Option<objc::Image>,
    extent: PixelExtent,
    damage: Option<DamageRect>,
    children: Vec<Id>,
    /// Last blitted pixels, so a probe can read back what was applied.
    last: Vec<u8>,
}

/// Number of live page views.
#[must_use]
pub fn live_views() -> i32 {
    LIVE_VIEWS.load(Ordering::Relaxed)
}

/// Resets every counter (called once at run start).
pub fn reset_counters() {
    MOUSE_DOWNS.with(|c| c.set(0));
    KEY_DOWNS.with(|c| c.set(0));
    DRAWS.with(|c| c.set(0));
    SCREENS.with(|map| map.borrow_mut().clear());
}

/// Mouse downs delivered to a page view.
#[must_use]
pub fn mouse_downs() -> u32 {
    MOUSE_DOWNS.with(Cell::get)
}

/// Key downs delivered to a page view.
#[must_use]
pub fn key_downs() -> u32 {
    KEY_DOWNS.with(Cell::get)
}

/// Draws performed by every page view.
#[must_use]
pub fn draws() -> u32 {
    DRAWS.with(Cell::get)
}

/// Installs the content a view should paint.
///
/// # Safety
/// `view` must be a live page view on the main thread.
pub unsafe fn set_content(view: Id, content: Content) {
    SCREENS.with(|map| {
        let key = token_of(view);
        if let Some(screen) = map.borrow_mut().get_mut(&key) {
            // Only the text changes; the frame and the accessibility subtree stay.
            screen.content = content;
            return;
        }
        map.borrow_mut().insert(
            key,
            Screen {
                content,
                image: None,
                extent: PixelExtent::new(0, 0),
                damage: None,
                children: Vec::new(),
                last: Vec::new(),
            },
        );
    });
}

/// Content currently installed for a view, for the driver's assertions.
#[must_use]
pub fn content_of(view: Id) -> Option<Content> {
    SCREENS.with(|map| {
        map.borrow()
            .get(&token_of(view))
            .map(|screen| screen.content.clone())
    })
}

/// Damage of the frame currently on screen, for the driver's assertions.
#[must_use]
pub fn damage_of(view: Id) -> Option<DamageRect> {
    SCREENS.with(|map| {
        map.borrow()
            .get(&token_of(view))
            .and_then(|screen| screen.damage)
    })
}

/// Presents `bytes` on `view`, clipped to `damage`.
///
/// The pixels are device pixels at the pane's backing scale; the damage rectangle is converted to
/// points so AppKit only repaints what changed.
///
/// # Safety
/// `view` must be a live page view on the main thread.
pub unsafe fn blit(view: Id, bytes: &[u8], extent: PixelExtent, damage: Option<DamageRect>) {
    let Some(image) = objc::Image::new(bytes, extent.width as usize, extent.height as usize) else {
        return;
    };
    // SAFETY: `view` is live; `bounds` is a borrowed `CGRect` valid for the call.
    let bounds: CGRect = unsafe { objc::send0(view, objc::bounds()) };
    let scale = if bounds.size.width > 0.0 {
        f64::from(extent.width) / bounds.size.width
    } else {
        1.0
    };
    SCREENS.with(|map| {
        if let Some(screen) = map.borrow_mut().get_mut(&token_of(view)) {
            screen.image = Some(image);
            screen.extent = extent;
            screen.damage = damage;
            screen.last.clear();
            screen.last.extend_from_slice(bytes);
        }
    });
    // Damage in device pixels -> points, with a pixel of slack for rounding.
    let Some(damage) = damage else {
        // SAFETY: `view` is live and `setNeedsDisplay:` takes a `BOOL`.
        unsafe { objc::send1::<(), i8>(view, objc::set_needs_display(), YES) };
        return;
    };
    let rect = CGRect::new([
        f64::from(damage.x()) / scale,
        f64::from(damage.y()) / scale,
        f64::from(damage.width()) / scale + 1.0,
        f64::from(damage.height()) / scale + 1.0,
    ]);
    // SAFETY: `view` is live and `setNeedsDisplayInRect:` takes a `CGRect`.
    unsafe {
        let _: () = objc::send_rect(view, objc::set_needs_display_in_rect(), rect);
    }
}

/// Installs the accessibility children for `view` (one element per engine handle).
///
/// # Safety
/// `view` must be a live page view on the main thread.
pub unsafe fn set_a11y(view: Id, handles: &[ae_embed::host::AccessibleHandle]) {
    // SAFETY: `view` is live; `bounds` is a borrowed `CGRect` valid for the call.
    let bounds: CGRect = unsafe { objc::send0(view, objc::bounds()) };
    let Some(element_class) = objc::class("NSAccessibilityElement") else {
        return;
    };
    let trace = std::env::var_os("AUX_RUNE_TRACE").is_some();
    if trace {
        eprintln!("  a11y: {} handles token={}", handles.len(), token_of(view));
    }
    let mut children = Vec::with_capacity(handles.len());
    for handle in handles {
        let Some(role) = objc::ns_string(&handle.role) else {
            continue;
        };
        let Some(label) = objc::ns_string(&handle.name) else {
            continue;
        };
        let frame = CGRect::new([
            f64::from(handle.depth) * 8.0,
            children.len() as f64 * 18.0,
            (bounds.size.width - 16.0).max(0.0),
            16.0,
        ]);
        // SAFETY: `element_class` is live, role/label are autoreleased strings, and the factory
        // returns an autoreleased element that the array below retains.
        let element: Id = unsafe {
            let msg: unsafe extern "C" fn(Id, objc::Sel, Id, CGRect, Id, Id) -> Id =
                std::mem::transmute::<
                    *const (),
                    unsafe extern "C" fn(Id, objc::Sel, Id, CGRect, Id, Id) -> Id,
                >(objc_msg_send());
            msg(
                element_class,
                objc::a11y_element(),
                role,
                frame,
                label,
                std::ptr::null_mut(),
            )
        };
        if !element.is_null() {
            children.push(element);
        } else if trace {
            eprintln!("  a11y: null element for {:?}", handle.role);
        }
    }
    let installed = children.len();
    if trace {
        let counts = SCREENS.with(|map| {
            map.borrow()
                .iter()
                .map(|(key, screen)| format!("{key}:{}", screen.children.len()))
                .collect::<Vec<_>>()
                .join(",")
        });
        eprintln!("  a11y map before read: {counts}");
    }
    let key = token_of(view);
    let hit = SCREENS.with(|map| match map.borrow_mut().get_mut(&key) {
        Some(screen) => {
            screen.children = children;
            true
        }
        None => false,
    });
    if trace && !hit {
        eprintln!("  a11y: no screen entry for token {key}");
    }
    if trace {
        eprintln!(
            "  a11y: {installed} children installed token={}",
            token_of(view)
        );
    }
    // The bridge is installed once per commit, so announce the change once to AppKit.
    if let Some(notification) = objc::children_changed_notification() {
        // SAFETY: `view` is live and the notification name is a process-lifetime string.
        unsafe { objc::post_a11y(view, notification) };
    }
}

/// One pixel of the last applied frame, as RGBA.
#[must_use]
pub fn pixel_at(view: Id, x: u32, y: u32) -> Option<[u8; 4]> {
    SCREENS.with(|map| {
        let map = map.borrow();
        let screen = map.get(&token_of(view))?;
        let extent = screen.extent;
        if x >= extent.width || y >= extent.height {
            return None;
        }
        let offset = (y as usize * extent.width as usize + x as usize) * 4;
        screen
            .last
            .get(offset..offset + 4)
            .map(|px| [px[0], px[1], px[2], px[3]])
    })
}

/// How many accessibility children `view` exposes.
#[must_use]
pub fn a11y_count(view: Id) -> usize {
    SCREENS.with(|map| {
        map.borrow()
            .get(&token_of(view))
            .map_or(0, |screen| screen.children.len())
    })
}

/// The raw `objc_msgSend` entry point for the long accessibility factory signature.
fn objc_msg_send() -> *const () {
    // SAFETY: only the address of the runtime's dispatch entry point is taken.
    unsafe extern "C" {
        fn objc_msgSend();
    }
    objc_msgSend as *const ()
}

const CLASS_NAME: &str = "AuxPageView";
/// Instance variable holding this view's identity.
const TOKEN_IVAR: &str = "auxToken";

/// Identity of `view`: the instance variable, never the address (which is reused).
#[must_use]
pub fn token_of(view: Id) -> usize {
    let Some(class) = objc::class(CLASS_NAME) else {
        return view as usize;
    };
    // SAFETY: `view` is a live `AuxPageView`; the variable is declared on its class.
    unsafe {
        let Some(ivar) = objc::ivar(class, TOKEN_IVAR) else {
            return view as usize;
        };
        objc::get_ivar(view, ivar)
    }
}

extern "C-unwind" fn page_is_flipped(_this: Id, _sel: Sel) -> i8 {
    YES
}

extern "C-unwind" fn page_accepts_first_responder(_this: Id, _sel: Sel) -> i8 {
    YES
}

/// Accept the very first click into an inactive window instead of letting AppKit spend it on
/// activation, so a page click is never swallowed by window keying.
extern "C-unwind" fn page_accepts_first_mouse(_this: Id, _sel: Sel, _event: Id) -> i8 {
    YES
}

extern "C-unwind" fn page_dealloc(this: Id, _sel: Sel) {
    LIVE_VIEWS.fetch_sub(1, Ordering::Relaxed);
    SCREENS.with(|map| {
        let key = token_of(this);
        if std::env::var_os("AUX_RUNE_TRACE").is_some() {
            eprintln!("  dealloc token={key} ptr={this:p}");
        }
        map.borrow_mut().remove(&key);
    });
    let Some(nsview) = objc::class("NSView") else {
        return;
    };
    // SAFETY: `this` is a live `AuxPageView` whose superclass chain reaches `NSView`, which
    // implements `dealloc`; the instance is not used after this call.
    unsafe { objc::send_super_void(this, nsview, objc::dealloc()) };
}

/// A click focuses the page and records that the page received it; the shell learns about focus
/// through Rune's own responder routing, not through this counter.
extern "C-unwind" fn page_mouse_down(this: Id, _sel: Sel, _event: Id) {
    note_input(InputClass::Pointer);
    MOUSE_DOWNS.with(|c| c.set(c.get().saturating_add(1)));
    // SAFETY: `this` is a live `NSView`; `setNeedsDisplay:` takes a `BOOL`.
    unsafe { objc::send1::<(), i8>(this, objc::set_needs_display(), YES) };
}

extern "C-unwind" fn page_key_down(this: Id, _sel: Sel, _event: Id) {
    note_input(InputClass::Key);
    KEY_DOWNS.with(|c| c.set(c.get().saturating_add(1)));
    // SAFETY: as above.
    unsafe { objc::send1::<(), i8>(this, objc::set_needs_display(), YES) };
}

/// The page view is never ignored: it is the one bridge to the page's semantic subtree.
extern "C-unwind" fn page_accessibility_ignored(_this: Id, _sel: Sel) -> i8 {
    NO
}

extern "C-unwind" fn page_accessibility_role(_this: Id, _sel: Sel) -> Id {
    objc::ns_string("AXGroup").unwrap_or(std::ptr::null_mut())
}

extern "C-unwind" fn page_accessibility_label(this: Id, _sel: Sel) -> Id {
    let origin = content_of(this).map_or_else(String::new, |content| content.origin);
    objc::ns_string(&origin).unwrap_or(std::ptr::null_mut())
}

/// The subtree the engine reported, installed once per commit.
extern "C-unwind" fn page_accessibility_children(this: Id, _sel: Sel) -> Id {
    let children = SCREENS.with(|map| {
        map.borrow()
            .get(&token_of(this))
            .map(|screen| screen.children.clone())
            .unwrap_or_default()
    });
    if children.is_empty() {
        return std::ptr::null_mut();
    }
    let Some(array_class) = objc::class("NSArray") else {
        return std::ptr::null_mut();
    };
    // SAFETY: `arrayWithObjects:count:` copies the pointers into an autoreleased array.
    unsafe {
        let msg: unsafe extern "C" fn(Id, Sel, *const Id, usize) -> Id = std::mem::transmute::<
            *const (),
            unsafe extern "C" fn(Id, Sel, *const Id, usize) -> Id,
        >(objc_msg_send());
        msg(
            array_class,
            objc::sel("arrayWithObjects:count:"),
            children.as_ptr(),
            children.len(),
        )
    }
}

/// Paints the pane: the page frame, then a status strip when the pane is not simply ready. The
/// frame is the engine's document; the strip carries origin, phase, document and generation.
extern "C-unwind" fn page_draw_rect(this: Id, _sel: Sel, _dirty: CGRect) {
    DRAWS.with(|c| c.set(c.get().saturating_add(1)));
    // SAFETY: `this` is a live `NSView`; `bounds` is a borrowed `CGRect` valid for the call.
    let bounds: CGRect = unsafe { objc::send0(this, objc::bounds()) };
    let (w, h) = (bounds.size.width, bounds.size.height);
    let content = content_of(this).unwrap_or_default();
    if w <= 0.0 || h <= 0.0 {
        return;
    }

    // A fixed strip owns the top of the pane; the page frame gets everything under it.
    let strip_h = if std::env::var_os("AUX_RUNE_NOSTRIP").is_some() {
        0.0
    } else {
        30.0_f64.min(h * 0.2)
    };
    let page = CGRect::new([0.0, strip_h, w, (h - strip_h).max(0.0)]);

    let trace = std::env::var_os("AUX_RUNE_TRACE").is_some();
    if trace {
        eprintln!("  draw: bounds {w}x{h} strip {strip_h}");
    }
    // Background for the page area, in the document's tint, so a missing frame is obvious.
    let (r, g, b) = tint_of(content.document);
    let (red, green, blue) = (
        f64::from(r) / 255.0,
        f64::from(g) / 255.0,
        f64::from(b) / 255.0,
    );
    if let Some(background) = objc::rgb_colour(red, green, blue) {
        // SAFETY: autoreleased `NSColor`, and a context is current inside `drawRect:`.
        unsafe { objc::set_fill_colour(background) };
    }
    objc::fill_rect(page);

    // The frame itself: engine document pixels, blitted at the surface's backing scale.
    let image = SCREENS.with(|map| {
        map.borrow_mut()
            .get_mut(&(this as usize))
            .and_then(|screen| screen.image.take())
    });
    if let Some(image) = &image {
        if trace {
            eprintln!("  draw: image");
        }
        objc::draw_image(image, page);
    } else if trace {
        eprintln!("  draw: no image");
    }
    SCREENS.with(|map| {
        if let Some(screen) = map.borrow_mut().get_mut(&token_of(this)) {
            screen.image = image;
        }
    });

    // The strip: origin, identity, damage and phase, over a dark bar.
    if let Some(bar) = objc::rgb_colour(0.06, 0.07, 0.09) {
        // SAFETY: autoreleased colour, current context.
        unsafe { objc::set_fill_colour(bar) };
    }
    objc::fill_rect(CGRect::new([0.0, 0.0, w, strip_h]));
    let accent = if content.detail.is_empty() {
        objc::colour("green")
    } else {
        objc::colour("red")
    };
    if let Some(accent) = accent {
        // SAFETY: shared AppKit colour, current context; the accent is 3 pt tall.
        unsafe { objc::set_fill_colour(accent) };
    }
    objc::fill_rect(CGRect::new([0.0, strip_h - 3.0, w, 3.0]));

    let status = if content.detail.is_empty() {
        content.phase.clone()
    } else {
        format!("{} — {}", content.phase, content.detail)
    };
    if trace {
        eprintln!("  draw: origin line");
    }
    draw_line(
        this,
        &content.origin,
        CGPoint { x: 8.0, y: 5.0 },
        11.0,
        false,
    );
    let identity = format!(
        "gen {}  doc {}  f{}  {}  {}",
        content.generation, content.document, content.frames, content.damage, status
    );
    if trace {
        eprintln!("  draw: identity line");
    }
    draw_line(this, &identity, CGPoint { x: 8.0, y: 17.0 }, 10.0, false);
}

/// Draws one line of text, monospaced at the identity sizes, red for a failure.
fn draw_line(_view: Id, text: &str, point: CGPoint, size: f64, bold: bool) {
    let trace = std::env::var_os("AUX_RUNE_TRACE").is_some();
    if text.is_empty() {
        return;
    }
    let Some(string) = objc::ns_string(text) else {
        if trace {
            eprintln!("  draw: nil string");
        }
        return;
    };
    let font = if bold {
        objc::font_of_size(size, true)
    } else {
        objc::monospaced_font(size)
    };
    let Some(font) = font else {
        if trace {
            eprintln!("  draw: nil font");
        }
        return;
    };
    let Some(colour) = objc::colour("white") else {
        return;
    };
    // SAFETY: all three are autoreleased AppKit objects alive for this call and a context is
    // current; `drawAtPoint:withAttributes:` only reads them.
    unsafe {
        let Some(attributes) = objc::text_attributes(font, colour) else {
            if trace {
                eprintln!("  draw: nil attributes");
            }
            return;
        };
        if trace {
            eprintln!("  draw: {text:?}");
        }
        objc::draw_text(string, point, attributes);
    }
}

/// Reinterprets a function's code address as a runtime `IMP`.
fn imp(code: *const ()) -> Imp {
    // SAFETY: `code` is the address of an `extern "C-unwind" fn` with AppKit's method signature,
    // and `IMP` is a pointer-sized `unsafe extern "C" fn()`.
    unsafe { std::mem::transmute::<*const (), Imp>(code) }
}

fn class() -> Option<Id> {
    objc::register_subclass(
        CLASS_NAME,
        &[TOKEN_IVAR],
        &[
            (objc::is_flipped(), imp(page_is_flipped as *const ()), "B@:"),
            (
                objc::accepts_first_responder(),
                imp(page_accepts_first_responder as *const ()),
                "B@:",
            ),
            (
                objc::accepts_first_mouse(),
                imp(page_accepts_first_mouse as *const ()),
                "B@:@",
            ),
            (objc::dealloc(), imp(page_dealloc as *const ()), "v@:"),
            (
                objc::accessibility_children(),
                imp(page_accessibility_children as *const ()),
                "@@:",
            ),
            (
                objc::accessibility_role(),
                imp(page_accessibility_role as *const ()),
                "@@:",
            ),
            (
                objc::accessibility_label(),
                imp(page_accessibility_label as *const ()),
                "@@:",
            ),
            (
                objc::accessibility_ignored(),
                imp(page_accessibility_ignored as *const ()),
                "B@:",
            ),
            (
                objc::mouse_down(),
                imp(page_mouse_down as *const ()),
                "v@:@",
            ),
            (objc::key_down(), imp(page_key_down as *const ()), "v@:@"),
            (
                objc::draw_rect(),
                imp(page_draw_rect as *const ()),
                "v@:{CGRect={CGPoint=dd}{CGSize=dd}}",
            ),
        ],
    )
}

/// Allocates a page view filling `frame`. The caller owns the returned reference.
///
/// # Safety
/// Must be called on the AppKit main thread.
#[must_use]
pub unsafe fn alloc(frame: CGRect) -> Option<Id> {
    let class = class()?;
    // SAFETY: `class` is the registered `AuxPageView` subclass and `alloc_init` returns `+1`.
    let view = objc::alloc_init(class, frame)?;
    // SAFETY: `class` is the registered `AuxPageView` class and declares the token variable.
    if let Some(ivar) = unsafe { objc::ivar(class, TOKEN_IVAR) } {
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed) as usize;
        // SAFETY: `view` is live and `ivar` belongs to its class.
        unsafe { objc::set_ivar(view, ivar, token) };
    }
    LIVE_VIEWS.fetch_add(1, Ordering::Relaxed);
    SCREENS.with(|map| {
        map.borrow_mut().insert(
            token_of(view),
            Screen {
                content: Content::default(),
                image: None,
                extent: PixelExtent::new(0, 0),
                damage: None,
                children: Vec::new(),
                last: Vec::new(),
            },
        );
    });
    // SAFETY: `view` is a live `NSView`; a layer-backed child keeps its own composited surface,
    // which is what a real page view needs.
    unsafe {
        let _: () = objc::send1(view, objc::set_wants_layer(), YES);
        let _: () = objc::send1(view, objc::set_needs_display(), YES);
    }
    Some(view)
}

/// Requests a repaint of `view`.
///
/// # Safety
/// `view` must be a live page view on the main thread.
pub unsafe fn invalidate(view: Id) {
    // SAFETY: caller guarantees liveness; `setNeedsDisplay:` takes a `BOOL`.
    unsafe { objc::send1::<(), i8>(view, objc::set_needs_display(), YES) };
}

/// Whether `view`'s class is the page class.
///
/// # Safety
/// `view` must be a live object.
#[must_use]
pub unsafe fn is_page(view: Id) -> bool {
    if view.is_null() {
        return false;
    }
    // SAFETY: `view` is a live object; `class` never throws.
    let cls: Id = unsafe { objc::send0(view, objc::sel("class")) };
    let Some(page) = objc::class(CLASS_NAME) else {
        return false;
    };
    cls == page
}

/// Point inside `view`'s bounds used as the click target.
#[must_use]
pub fn click_point(view_width: f64, view_height: f64) -> CGPoint {
    CGPoint {
        x: view_width / 2.0,
        y: (view_height / 2.0).max(1.0),
    }
}

fn tint_of(document: u64) -> (u8, u8, u8) {
    let mut hash = document.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    hash ^= hash >> 29;
    (
        24 + (hash & 0x3f) as u8,
        28 + ((hash >> 8) & 0x3f) as u8,
        44 + ((hash >> 16) & 0x7f) as u8,
    )
}
