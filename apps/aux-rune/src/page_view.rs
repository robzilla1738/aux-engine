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
use std::sync::Mutex;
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
    /// Node element pointer -> `(view, node index)`.
    static NODES: RefCell<BTreeMap<usize, (Id, u64)>> = const { RefCell::new(BTreeMap::new()) };
    /// Arrival timestamp of the last page input the view received.
    static INPUT: Cell<Option<(InputClass, u64)>> = const { Cell::new(None) };
    /// Marked (composing) text the input method has put in the view.
    static MARKED: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Pending input-method operation for the host to forward.
    static IME: RefCell<Vec<ImeOp>> = const { RefCell::new(Vec::new()) };
}

/// One input-method operation, in the order the input method produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImeOp {
    /// A composition started.
    Start,
    /// Marked text changed.
    Update(String),
    /// The composition committed.
    Commit,
    /// The composition was cancelled.
    Cancel,
}

/// Drains the pending input-method operations.
pub fn take_ime() -> Vec<ImeOp> {
    IME.with(|ops| std::mem::take(&mut *ops.borrow_mut()))
}

/// Marked text currently in the view, for the strip.
#[must_use]
pub fn marked_text() -> Option<String> {
    MARKED.with(|marked| marked.borrow().clone())
}

fn set_marked(text: Option<String>) {
    MARKED.with(|marked| *marked.borrow_mut() = text);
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
    /// Root nodes of the accessibility tree.
    roots: Vec<u64>,
    /// Live elements per node index.
    elements: BTreeMap<u64, Id>,
    /// Last blitted pixels, kept only when a probe asked for readback.
    last: Vec<u8>,
    /// Whether the next blits keep their pixels for a probe.
    readback: bool,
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
// SAFETY: Caller guarantees `view` is a live page view on the main thread.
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
                roots: Vec::new(),
                elements: BTreeMap::new(),
                last: Vec::new(),
                readback: false,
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
// SAFETY: Caller guarantees `view` is a live page view on the main thread.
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
            if screen.readback {
                screen.last.clear();
                screen.last.extend_from_slice(bytes);
            }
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

/// Accessibility state. Global, not thread-local: AppKit may ask getters from the accessibility
/// server's thread, while the tree is built on the main thread.
static A11Y: Mutex<A11y> = Mutex::new(A11y::new());

/// One node as accessibility clients see it.
#[derive(Debug, Clone)]
struct NodeEntry {
    view: usize,
    role: String,
    name: String,
    help: String,
    children: Vec<usize>,
    parent: Option<usize>,
}

#[derive(Debug)]
struct A11y {
    nodes: BTreeMap<usize, NodeEntry>,
    /// Root elements per view.
    roots: BTreeMap<usize, Vec<usize>>,
}

impl A11y {
    const fn new() -> Self {
        Self {
            nodes: BTreeMap::new(),
            roots: BTreeMap::new(),
        }
    }
}

fn a11y<R>(body: impl FnOnce(&mut A11y) -> R) -> R {
    let mut guard = match A11Y.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    body(&mut guard)
}

/// Installs the accessibility subtree for `view` from the engine's handles.
///
/// The handles arrive in tree order with a depth, so the tree is rebuilt by nesting each node
/// under the nearest earlier node with a smaller depth.
///
/// # Safety
/// `view` must be a live page view on the main thread.
// SAFETY: Caller guarantees `view` is a live page view on the main thread.
pub unsafe fn set_a11y(view: Id, handles: &[ae_embed::host::AccessibleHandle]) {
    let Some(class) = objc::class(NODE_CLASS) else {
        return;
    };
    let mut elements: Vec<usize> = Vec::with_capacity(handles.len());
    let mut stack: Vec<(u16, usize)> = Vec::new();
    let mut roots: Vec<usize> = Vec::new();
    a11y(|state| {
        // A commit replaces the subtree: the previous elements of this view go away.
        let old: Vec<usize> = state
            .roots
            .get(&(view as usize))
            .cloned()
            .unwrap_or_default();
        state.nodes.retain(|_, node| node.view != view as usize);
        let _ = old;
        state.roots.insert(view as usize, Vec::new());
        for handle in handles {
            // SAFETY: `class` is the registered node class; `alloc_init` returns `+1`.
            let Some(element) = objc::alloc_init(class, CGRect::new([0.0, 0.0, 1.0, 1.0])) else {
                continue;
            };
            while stack
                .last()
                .is_some_and(|(depth, _)| *depth >= handle.depth)
            {
                stack.pop();
            }
            let parent = stack.last().map(|(_, element)| *element);
            state.nodes.insert(
                element as usize,
                NodeEntry {
                    view: view as usize,
                    role: handle.role.clone(),
                    name: handle.name.clone(),
                    help: handle.description.clone(),
                    children: Vec::new(),
                    parent,
                },
            );
            match parent {
                Some(parent) => {
                    if let Some(entry) = state.nodes.get_mut(&parent) {
                        entry.children.push(element as usize);
                    }
                }
                None => roots.push(element as usize),
            }
            stack.push((handle.depth, element as usize));
            elements.push(element as usize);
        }
        state.roots.insert(view as usize, roots.clone());
    });
    // SAFETY: `view` is live; publishing only reads the stored tree.
    unsafe { publish_a11y(view) };
    if std::env::var_os("AUX_RUNE_TRACE").is_some() {
        eprintln!("  a11y: {} nodes installed view={view:p}", elements.len());
    }
}

/// Re-publishes the stored roots on the view, its ancestors and its accessibility parents.
///
/// # Safety
/// `view` must be a live page view on the main thread.
pub unsafe fn publish_a11y(view: Id) {
    let roots = a11y(|state| {
        state
            .roots
            .get(&(view as usize))
            .cloned()
            .unwrap_or_default()
    });
    if roots.is_empty() {
        return;
    }
    let pointers: Vec<Id> = roots.iter().map(|element| *element as Id).collect();
    let children = objc::id_array(&pointers);
    if children.is_null() {
        return;
    }
    // SAFETY: every object below is live while this runs on the main thread.
    unsafe {
        let Some(attribute) = objc::ns_string("AXChildren") else {
            return;
        };
        let mut ancestor: Id = objc::send0(view, objc::superview());
        let mut depth = 0;
        while !ancestor.is_null() && depth < 16 {
            objc::set_a11y_override(ancestor, children, attribute);
            ancestor = objc::send0(ancestor, objc::superview());
            depth += 1;
        }
        let mut element: Id = objc::send0(view, objc::accessibility_parent());
        let mut hops = 0;
        while !element.is_null() && hops < 6 {
            objc::set_a11y_override(element, children, attribute);
            element = objc::send0(element, objc::accessibility_parent());
            hops += 1;
        }
        if let Some(notification) = objc::children_changed_notification() {
            objc::post_a11y(view, notification);
        }
    }
}

/// Top-level accessibility children of `view`.
#[must_use]
pub fn a11y_count(view: Id) -> usize {
    a11y(|state| state.roots.get(&(view as usize)).map_or(0, Vec::len))
}

/// Total nodes of `view`'s subtree.
#[must_use]
pub fn a11y_total(view: Id) -> usize {
    a11y(|state| {
        state
            .nodes
            .values()
            .filter(|node| node.view == view as usize)
            .count()
    })
}

/// Root element pointers of `view`, in order.
#[must_use]
pub fn a11y_roots(view: Id) -> Vec<u64> {
    a11y(|state| {
        state
            .roots
            .get(&(view as usize))
            .map(|roots| roots.iter().map(|root| *root as u64).collect())
            .unwrap_or_default()
    })
}

/// Child element pointers of the node at `index`.
#[must_use]
pub fn a11y_children_of(_view: Id, index: u64) -> Vec<u64> {
    a11y(|state| {
        state
            .nodes
            .get(&(index as usize))
            .map(|node| node.children.iter().map(|child| *child as u64).collect())
            .unwrap_or_default()
    })
}

/// `(depth, role, name, help, child count)` of the node at `index`.
#[must_use]
pub fn a11y_node(_view: Id, index: u64) -> Option<(u16, String, String, String, usize)> {
    a11y(|state| {
        let node = state.nodes.get(&(index as usize))?;
        let depth = state
            .nodes
            .values()
            .filter(|other| other.view == node.view && other.children.contains(&(index as usize)))
            .count();
        Some((
            depth as u16,
            node.role.clone(),
            node.name.clone(),
            node.help.clone(),
            node.children.len(),
        ))
    })
}

/// Keeps the pixels of later blits so `pixel_at` can read them back.
///
/// # Safety
/// `view` must be a live page view on the main thread.
// SAFETY: Caller guarantees `view` is a live page view on the main thread.
pub unsafe fn arm_readback(view: Id) {
    SCREENS.with(|map| {
        if let Some(screen) = map.borrow_mut().get_mut(&token_of(view)) {
            screen.readback = true;
        }
    });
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

const CLASS_NAME: &str = "AuxPageView";
/// Accessibility node class and its variables.
const NODE_CLASS: &str = "AuxA11yNode";
const NODE_INDEX_IVAR: &str = "auxIndex";
const NODE_VIEW_IVAR: &str = "auxView";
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

/// The accessibility roots the engine reported, as elements.
extern "C-unwind" fn page_accessibility_children(this: Id, _sel: Sel) -> Id {
    let roots = SCREENS.with(|map| {
        map.borrow()
            .get(&token_of(this))
            .map(|screen| screen.roots.clone())
            .unwrap_or_default()
    });
    let elements: Vec<Id> = roots
        .iter()
        .filter_map(|index| node_element(this, *index))
        .collect();
    if std::env::var_os("AUX_RUNE_TRACE").is_some() {
        eprintln!("  ax: children asked on {this:p}, {} roots", elements.len());
    }
    objc::id_array(&elements)
}

/// Cached element for node `index` of `view`, created on first use.
fn node_element(view: Id, index: u64) -> Option<Id> {
    if let Some(cached) = SCREENS.with(|map| {
        map.borrow_mut()
            .get_mut(&token_of(view))
            .and_then(|screen| screen.elements.get(&index).copied())
    }) {
        return Some(cached);
    }
    let class = objc::class("AuxA11yNode")?;
    // SAFETY: `class` is the registered node subclass; `alloc_init` returns `+1`.
    let element = objc::alloc_init(class, CGRect::new([0.0, 0.0, 1.0, 1.0]))?;
    if std::env::var_os("AUX_RUNE_TRACE").is_some() {
        // SAFETY: `class` is the node class and declares the variable.
        let has_index = unsafe { objc::ivar(class, NODE_INDEX_IVAR).is_some() };
        eprintln!("  ax: element {element:p} ivars={has_index}");
    }
    // SAFETY: `element` is live and declares both variables.
    unsafe {
        if let Some(ivar) = objc::ivar(class, NODE_INDEX_IVAR) {
            objc::set_ivar(element, ivar, index as usize);
        }
        if let Some(ivar) = objc::ivar(class, NODE_VIEW_IVAR) {
            objc::set_ivar(element, ivar, view as usize);
        }
    }
    SCREENS.with(|map| {
        if let Some(screen) = map.borrow_mut().get_mut(&token_of(view)) {
            screen.elements.insert(index, element);
        }
    });
    NODES.with(|map| {
        map.borrow_mut().insert(element as usize, (view, index));
    });
    Some(element)
}

extern "C-unwind" fn node_ignored(_this: Id, _sel: Sel) -> i8 {
    NO
}

extern "C-unwind" fn node_role(this: Id, _sel: Sel) -> Id {
    node_field(this, |node| &node.role)
}

extern "C-unwind" fn node_label(this: Id, _sel: Sel) -> Id {
    let value = node_field(this, |node| &node.name);
    if std::env::var_os("AUX_RUNE_TRACE").is_some() {
        eprintln!(
            "  ax: label asked -> {}",
            if value.is_null() { "nil" } else { "some" }
        );
    }
    value
}

extern "C-unwind" fn node_title(this: Id, _sel: Sel) -> Id {
    node_field(this, |node| &node.name)
}

extern "C-unwind" fn node_help(this: Id, _sel: Sel) -> Id {
    node_field(this, |node| &node.help)
}

extern "C-unwind" fn node_children(this: Id, _sel: Sel) -> Id {
    let Some((_view, index)) = node_of(this) else {
        return std::ptr::null_mut();
    };
    let children = a11y(|state| {
        state
            .nodes
            .get(&(index as usize))
            .map(|node| node.children.clone())
            .unwrap_or_default()
    });
    let elements: Vec<Id> = children.iter().map(|child| *child as Id).collect();
    objc::id_array(&elements)
}

extern "C-unwind" fn node_parent(this: Id, _sel: Sel) -> Id {
    let Some((view, index)) = node_of(this) else {
        return std::ptr::null_mut();
    };
    let parent = a11y(|state| {
        state
            .nodes
            .get(&(index as usize))
            .and_then(|node| node.parent)
    });
    match parent {
        Some(parent) => parent as Id,
        None => view,
    }
}

extern "C-unwind" fn node_frame(this: Id, _sel: Sel) -> CGRect {
    let Some((_view, index)) = node_of(this) else {
        return CGRect::default();
    };
    // Element frames follow the painted block grid: depth indents, order stacks.
    CGRect::new([8.0, 30.0 + (index as f64 / 64.0) * 18.0, 400.0, 16.0])
}

// ---- NSTextInputClient -------------------------------------------------------------
//
// An input method drives these. Marked text is shown in the strip and forwarded to the host
// contract as Ime input events, which is where the document edits happen.

extern "C-unwind" fn view_has_marked_text(_this: Id, _sel: Sel) -> i8 {
    if marked_text().is_some() { YES } else { NO }
}

extern "C-unwind" fn view_marked_range(_this: Id, _sel: Sel) -> objc::NSRange {
    match marked_text() {
        Some(text) => objc::NSRange {
            location: 0,
            length: text.chars().count(),
        },
        None => objc::NSRange {
            location: objc::NOT_FOUND,
            length: 0,
        },
    }
}

extern "C-unwind" fn view_selected_range(_this: Id, _sel: Sel) -> objc::NSRange {
    match marked_text() {
        Some(text) => objc::NSRange {
            location: text.chars().count(),
            length: 0,
        },
        None => objc::NSRange {
            location: 0,
            length: 0,
        },
    }
}

extern "C-unwind" fn view_set_marked_text(
    this: Id,
    _sel: Sel,
    text: Id,
    _selected: objc::NSRange,
    _replacement: objc::NSRange,
) {
    note_input(InputClass::Key);
    // SAFETY: `text` is the NSString the input method passed.
    let value = unsafe { objc::string_value(text) }.unwrap_or_default();
    let first = marked_text().is_none();
    set_marked(if value.is_empty() {
        None
    } else {
        Some(value.clone())
    });
    IME.with(|ops| {
        let mut ops = ops.borrow_mut();
        if first {
            ops.push(ImeOp::Start);
        }
        ops.push(ImeOp::Update(value));
    });
    // SAFETY: `this` is a live view; the repaint takes a BOOL.
    unsafe { objc::send1::<(), i8>(this, objc::set_needs_display(), YES) };
}

extern "C-unwind" fn view_insert_text(this: Id, _sel: Sel, text: Id, _replacement: objc::NSRange) {
    note_input(InputClass::Key);
    // SAFETY: `text` is the NSString the input method passed.
    let value = unsafe { objc::string_value(text) }.unwrap_or_default();
    set_marked(None);
    IME.with(|ops| {
        let mut ops = ops.borrow_mut();
        if ops.last() != Some(&ImeOp::Start) && !ops.iter().any(|op| op == &ImeOp::Start) {
            ops.push(ImeOp::Start);
        }
        if !value.is_empty() {
            ops.push(ImeOp::Update(value));
        }
        ops.push(ImeOp::Commit);
    });
    // SAFETY: as above.
    unsafe { objc::send1::<(), i8>(this, objc::set_needs_display(), YES) };
}

extern "C-unwind" fn view_do_command(this: Id, _sel: Sel, command: objc::Sel) {
    // Cancel and newline both end a composition that the app still holds.
    let name = objc::class_name_of_selector(command);
    if (name == "cancelOperation:" || name == "insertNewline:") && marked_text().is_some() {
        {
            set_marked(None);
            IME.with(|ops| ops.borrow_mut().push(ImeOp::Cancel));
            // SAFETY: `this` is live.
            unsafe { objc::send1::<(), i8>(this, objc::set_needs_display(), YES) };
        }
    }
}

extern "C-unwind" fn view_first_rect(
    this: Id,
    _sel: Sel,
    _range: objc::NSRange,
    _actual: *mut objc::NSRange,
) -> CGRect {
    // Candidate window anchor: the strip, in screen coordinates.
    // SAFETY: `this` is live; `bounds` is borrowed and the conversion returns a value.
    unsafe {
        let bounds: CGRect = objc::send0(this, objc::bounds());
        let local = CGRect::new([8.0, 8.0, 240.0, 18.0]);
        let window_rect: CGRect = objc::convert_rect_to_window(this, local);
        let _ = bounds;
        match objc::view_window(this) {
            Some(window) => objc::convert_rect_to_screen(window, window_rect),
            None => window_rect,
        }
    }
}

extern "C-unwind" fn view_valid_attributes(_this: Id, _sel: Sel) -> Id {
    objc::id_array(&[])
}

/// The node class: one element per engine handle.
fn node_class() -> Option<Id> {
    objc::register_subclass(
        NODE_CLASS,
        &[NODE_INDEX_IVAR, NODE_VIEW_IVAR],
        &[
            (
                objc::accessibility_ignored(),
                imp(node_ignored as *const ()),
                "B@:",
            ),
            (
                objc::accessibility_role(),
                imp(node_role as *const ()),
                "@@:",
            ),
            (
                objc::accessibility_label(),
                imp(node_label as *const ()),
                "@@:",
            ),
            (
                objc::accessibility_title(),
                imp(node_title as *const ()),
                "@@:",
            ),
            (
                objc::accessibility_help(),
                imp(node_help as *const ()),
                "@@:",
            ),
            (
                objc::accessibility_children(),
                imp(node_children as *const ()),
                "@@:",
            ),
            (
                objc::accessibility_parent(),
                imp(node_parent as *const ()),
                "@@:",
            ),
            (
                objc::accessibility_frame(),
                imp(node_frame as *const ()),
                "{CGRect={CGPoint=dd}{CGSize=dd}}@:",
            ),
        ],
    )
}

/// The node an element stands for: `(view, index)`.
fn node_of(element: Id) -> Option<(Id, u64)> {
    a11y(|state| {
        state
            .nodes
            .get(&(element as usize))
            .map(|node| (node.view as Id, element as u64))
    })
}

/// Reads one field of the node an element stands for.
fn node_field(element: Id, field: fn(&NodeEntry) -> &str) -> Id {
    let Some((_view, index)) = node_of(element) else {
        return std::ptr::null_mut();
    };
    let value = a11y(|state| {
        state
            .nodes
            .get(&(index as usize))
            .map(|node| field(node).to_owned())
            .unwrap_or_default()
    });
    if value.is_empty() {
        return std::ptr::null_mut();
    }
    objc::ns_string(&value).unwrap_or(std::ptr::null_mut())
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
    // The node class exists before any element is asked for.
    let _ = node_class();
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
                objc::has_marked_text(),
                imp(view_has_marked_text as *const ()),
                "B@:",
            ),
            (
                objc::marked_range(),
                imp(view_marked_range as *const ()),
                "{_NSRange=QQ}@:",
            ),
            (
                objc::selected_range(),
                imp(view_selected_range as *const ()),
                "{_NSRange=QQ}@:",
            ),
            (
                objc::set_marked_text(),
                imp(view_set_marked_text as *const ()),
                "v@:@{_NSRange=QQ}{_NSRange=QQ}",
            ),
            (
                objc::insert_text(),
                imp(view_insert_text as *const ()),
                "v@:@{_NSRange=QQ}",
            ),
            (
                objc::do_command(),
                imp(view_do_command as *const ()),
                "v@::",
            ),
            (
                objc::first_rect_for_range(),
                imp(view_first_rect as *const ()),
                "{CGRect={CGPoint=dd}{CGSize=dd}}@:{_NSRange=QQ}^v",
            ),
            (
                objc::valid_attributes(),
                imp(view_valid_attributes as *const ()),
                "@@:",
            ),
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
// SAFETY: Caller invokes on the AppKit main thread and takes ownership of the returned `+1` view reference.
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
                roots: Vec::new(),
                elements: BTreeMap::new(),
                last: Vec::new(),
                readback: false,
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
// SAFETY: Caller guarantees `view` is a live page view on the main thread.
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
