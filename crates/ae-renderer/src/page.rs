#![forbid(unsafe_code)]

//! One untrusted document, owned by the renderer child.
//!
//! The child parses, scripts, styles, lays out and rasterizes; the kernel only
//! receives damage-bounded pixels. Nothing here touches the filesystem or the
//! network: documents arrive inline over IPC and render options are pinned to
//! inert resource lookups with deterministic builtin fonts, because the
//! Seatbelt profile allows `sysctl-read` and nothing else.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Instant;

use ae_base::NodeSlot;
use ae_dom::Document;
use ae_embed::DocumentView;
use ae_embed::Embed;
use ae_ipc_schema::{DamageRect, ErrorCode, FrameSeq, NavId, PixelFormat, ViewId};
use ae_js_vm::DomHostError;
use ae_raster::LinearColor;
use ae_render_tree::StyleMap;
use ae_runtime::dom::AdoptedSheetMap;
use ae_shell_headless::render::{
    LiveRenderCache, RenderOptions, layout_live_document, render_live_document_view,
    resolve_live_document_styles,
};

/// A viewport and cascade for style/layout queries issued by page scripts.
///
/// `LiveRenderCache` needs `&mut`, and `DocumentView` hands out `&self`, so the
/// cache sits behind a `RefCell`. Queries are entered one at a time from the
/// page's own script, never re-entrantly.
struct LiveView {
    options: RenderOptions,
    cache: RefCell<LiveRenderCache>,
}

impl std::fmt::Debug for LiveView {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LiveView")
            .field("viewport", &self.options.viewport_width)
            .finish_non_exhaustive()
    }
}

fn host_error(err: impl std::fmt::Display) -> DomHostError {
    DomHostError::Host(err.to_string())
}

impl DocumentView for LiveView {
    fn viewport(&self) -> (f64, f64) {
        (self.options.viewport_width, self.options.viewport_height)
    }

    fn styles(&self, document: &Document) -> Result<StyleMap, DomHostError> {
        let mut cache = self.cache.borrow_mut();
        resolve_live_document_styles(document, &self.options, &mut cache).map_err(host_error)
    }

    fn layout(&self, document: &Document) -> Result<(StyleMap, ae_layout::Fragment), DomHostError> {
        let mut cache = self.cache.borrow_mut();
        layout_live_document(document, &self.options, &mut cache).map_err(host_error)
    }

    fn layout_with_cssom(
        &self,
        document: &Document,
        _sheet_overrides: &HashMap<NodeSlot, String>,
        _adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, ae_layout::Fragment), DomHostError> {
        self.layout(document)
    }
}

/// Renderer-side failure with a stable code.
#[derive(Debug)]
pub(crate) struct PageError {
    /// Stable code reported to the kernel.
    pub(crate) code: ErrorCode,
    /// Short, redaction-safe description.
    pub(crate) detail: String,
}

impl PageError {
    fn new(detail: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::RenderFailed,
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for PageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

/// Structural fingerprint used to count DOM mutations without trusting the
/// page.
///
/// The count is `|Δ elements| + |Δ text bytes| + (1 if the serialization changed
/// at all)`, so it is non-zero exactly when the document changed and grows with
/// the size of the change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Fingerprint {
    elements: u32,
    text_bytes: u32,
    serialized: u64,
}

impl Fingerprint {
    /// Mutations between `self` (before) and `after`.
    #[must_use]
    pub(crate) const fn delta(self, after: Self) -> u32 {
        let elements = self.elements.abs_diff(after.elements);
        let text = self.text_bytes.abs_diff(after.text_bytes);
        let changed = if self.serialized == after.serialized && elements == 0 && text == 0 {
            0
        } else {
            1
        };
        elements.saturating_add(text).saturating_add(changed)
    }
}

/// One live document bound to one view generation.
#[derive(Debug)]
pub(crate) struct Page {
    view: ViewId,
    nav: NavId,
    width: u32,
    height: u32,
    scale_milli: u32,
    embed: Embed,
    frame_seq: FrameSeq,
    script_errors: Vec<String>,
}

impl Page {
    /// A view with geometry but no document yet.
    ///
    /// `CreateView` runs before the document exists; `LoadDocument` replaces the
    /// page and keeps the geometry it was created with.
    ///
    /// # Errors
    /// Returns [`PageError`] when the script realm cannot be created.
    pub(crate) fn blank(
        view: ViewId,
        width: u32,
        height: u32,
        scale_milli: u32,
    ) -> Result<Self, PageError> {
        Ok(Self {
            view,
            nav: NavId::new(0),
            width,
            height,
            scale_milli,
            embed: Embed::empty().map_err(|err| PageError::new(err.to_string()))?,
            frame_seq: FrameSeq::FIRST,
            script_errors: Vec::new(),
        })
    }

    /// Current `(width, height, scale_milli)`.
    #[must_use]
    pub(crate) const fn geometry(&self) -> (u32, u32, u32) {
        (self.width, self.height, self.scale_milli)
    }

    /// Parses `url`/`html` into a fresh realm, runs the page's scripts, and
    /// renders one frame.
    ///
    /// # Errors
    /// Returns [`PageError`] when the document, a script pass, layout, paint, or
    /// rasterization fails.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load(
        view: ViewId,
        nav: NavId,
        url: &str,
        html: &str,
        width: u32,
        height: u32,
        scale_milli: u32,
        scroll: (i32, i32),
    ) -> Result<(Self, LoadReport), PageError> {
        let started = Instant::now();
        let mut options = render_options(width, height, scale_milli);
        options.scroll = Some(scroll);

        let mut embed = Embed::empty().map_err(|err| PageError::new(err.to_string()))?;
        embed
            .load_html(html)
            .map_err(|err| PageError::new(err.to_string()))?;
        if ae_url::Url::parse(url).is_ok() {
            embed
                .with_document_mut(|document| {
                    if let Ok(parsed) = ae_url::Url::parse(url) {
                        document.set_document_url(parsed);
                        document.set_scroll_offset(scroll.0, scroll.1);
                    }
                    Ok(())
                })
                .map_err(|err| PageError::new(err.to_string()))?;
            let _ = embed.set_url_base(url);
        }
        embed.set_document_view(std::rc::Rc::new(LiveView {
            options: options.clone(),
            cache: RefCell::new(LiveRenderCache::default()),
        }));

        let before = fingerprint(&embed)?;
        let mut resolve_external = |_src: &str| None;
        let report = embed
            .run_document_scripts(&mut resolve_external)
            .map_err(|err| PageError::new(err.to_string()))?;
        let after = fingerprint(&embed)?;

        let mut page = Self {
            view,
            nav,
            width,
            height,
            scale_milli,
            embed,
            frame_seq: FrameSeq::FIRST,
            script_errors: report.errors,
        };
        let image = page.render()?;
        let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        Ok((
            page,
            LoadReport {
                dom_mutations: before.delta(after),
                elapsed_us,
                image,
            },
        ))
    }

    /// View generation this page belongs to.
    #[must_use]
    pub(crate) const fn view(&self) -> ViewId {
        self.view
    }

    /// Navigation this page answers.
    #[must_use]
    pub(crate) const fn nav(&self) -> NavId {
        self.nav
    }

    /// Script failures recorded at load time.
    #[must_use]
    pub(crate) fn script_error_count(&self) -> u16 {
        u16::try_from(self.script_errors.len()).unwrap_or(u16::MAX)
    }

    /// Next frame sequence, consuming the current value.
    pub(crate) fn take_frame_seq(&mut self) -> FrameSeq {
        let seq = self.frame_seq;
        self.frame_seq = self.frame_seq.next();
        seq
    }

    /// Resizes the view and re-renders.
    ///
    /// # Errors
    /// Returns [`PageError`] when rasterization fails.
    pub(crate) fn resize(
        &mut self,
        width: u32,
        height: u32,
        scale_milli: u32,
    ) -> Result<Image, PageError> {
        self.width = width;
        self.height = height;
        self.scale_milli = scale_milli;
        self.render()
    }

    /// Sets the absolute scroll offset and re-renders.
    ///
    /// # Errors
    /// Returns [`PageError`] when the document cannot be mutated or painted.
    pub(crate) fn scroll(&mut self, x: i32, y: i32) -> Result<Image, PageError> {
        let embed = &mut self.embed;
        embed
            .with_document_mut(|document| {
                document.set_scroll_offset(x, y);
                Ok(())
            })
            .map_err(|err| PageError::new(err.to_string()))?;
        self.render()
    }

    /// Runs timers up to `now_ms` and reports DOM mutations plus an optional
    /// frame.
    ///
    /// # Errors
    /// Returns [`PageError`] when the tick or the subsequent paint fails.
    pub(crate) fn tick(&mut self, now_ms: u64) -> Result<(u32, Option<Image>), PageError> {
        let before = fingerprint(&self.embed)?;
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        let callbacks = self
            .embed
            .tick(now)
            .map_err(|err| PageError::new(err.to_string()))?;
        let after = fingerprint(&self.embed)?;
        let mutations = before.delta(after);
        let frame = if mutations > 0 || callbacks {
            Some(self.render()?)
        } else {
            None
        };
        Ok((mutations, frame))
    }

    /// Lays out and rasterizes the viewport.
    fn render(&mut self) -> Result<Image, PageError> {
        let mut options = render_options(self.width, self.height, self.scale_milli);
        let document = self
            .embed
            .document()
            .ok_or_else(|| PageError::new("page has no live document"))?;
        options.scroll = Some(document.scroll_offset());
        let live = render_live_document_view(&document, &options)
            .map_err(|err| PageError::new(err.to_string()))?;
        Ok(Image {
            width: live.image.width,
            height: live.image.height,
            pixels: live.image.pixels,
            damage: DamageRect::full(live.image.width, live.image.height),
        })
    }
}

/// Renderer options pinned for an isolated child.
///
/// `width`/`height` are device pixels; the CSS viewport is that divided by the
/// device scale, so the rasterized canvas comes back at the device extent.
fn render_options(width: u32, height: u32, scale_milli: u32) -> RenderOptions {
    let scale = f64::from(scale_milli.max(1)) / 1000.0;
    let css_width = f64::from(width) / scale;
    let css_height = f64::from(height) / scale;
    let mut options = RenderOptions::new(css_width);
    options.viewport_width = css_width;
    options.viewport_height = css_height;
    options.background = LinearColor::TRANSPARENT;
    options.document_dir = None;
    options.document_url = None;
    options.server_root = None;
    options.system_fonts = false;
    options.canvas_covers_viewport = false;
    options.device_scale = scale;
    options
}

/// Pixels leaving the child for one frame.
#[derive(Debug)]
pub(crate) struct Image {
    /// Device pixel width.
    pub(crate) width: u32,
    /// Device pixel height.
    pub(crate) height: u32,
    /// sRGB RGBA8888, `width * height * 4` bytes.
    pub(crate) pixels: Vec<u8>,
    /// Reported damage.
    pub(crate) damage: DamageRect,
}

/// Result of a document load.
#[derive(Debug)]
pub(crate) struct LoadReport {
    /// DOM mutations the page's own scripts performed.
    pub(crate) dom_mutations: u32,
    /// Load-through-first-frame elapsed microseconds.
    pub(crate) elapsed_us: u64,
    /// First frame.
    pub(crate) image: Image,
}

/// Pixel format every frame uses.
pub(crate) const FRAME_FORMAT: PixelFormat = PixelFormat::Rgba8;

/// Byte stride of a frame row.
#[must_use]
pub(crate) const fn stride(width: u32) -> u32 {
    width.saturating_mul(4)
}

fn fingerprint(embed: &Embed) -> Result<Fingerprint, PageError> {
    let Some(document) = embed.document() else {
        return Ok(Fingerprint::default());
    };
    let mut print = Fingerprint::default();
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut stack = vec![document.root()];
    let mut budget = 200_000_usize;
    while let Some(slot) = stack.pop() {
        if budget == 0 {
            break;
        }
        budget = budget.saturating_sub(1);
        let node_type = document
            .node_type(slot)
            .map_err(|err| PageError::new(err.to_string()))?;
        if node_type == 1 {
            print.elements = print.elements.saturating_add(1);
        } else if node_type == 3
            && let Ok(text) = document.text_content(slot)
        {
            let len = u32::try_from(text.len()).unwrap_or(u32::MAX);
            print.text_bytes = print.text_bytes.saturating_add(len);
            for byte in text.as_bytes() {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
        }
        if let Ok(Some(child)) = document.first_child(slot) {
            let mut cursor = Some(child);
            while let Some(node) = cursor {
                stack.push(node);
                cursor = document.next_sibling(node).ok().flatten();
            }
        }
    }
    print.serialized = hash;
    Ok(print)
}

#[cfg(test)]
mod tests {
    use super::Fingerprint;

    fn print(elements: u32, text_bytes: u32, serialized: u64) -> Fingerprint {
        Fingerprint {
            elements,
            text_bytes,
            serialized,
        }
    }

    #[test]
    fn fingerprint_is_zero_only_when_nothing_changed() {
        let before = print(3, 10, 0xAA);
        assert_eq!(before.delta(before), 0);
    }

    #[test]
    fn fingerprint_counts_structure_text_and_any_change() {
        let before = print(3, 10, 0xAA);
        assert_eq!(before.delta(print(4, 10, 0xAA)), 2);
        assert_eq!(before.delta(print(3, 12, 0xAA)), 3);
        // Same counters, different bytes: still reported as one change.
        assert_eq!(before.delta(print(3, 10, 0xBB)), 1);
        // Shrinking the tree counts the same as growing it.
        assert_eq!(before.delta(print(1, 10, 0xAA)), 3);
    }
}
