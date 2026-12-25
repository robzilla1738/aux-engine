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
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use ae_base::NodeSlot;
use ae_dom::{Document, DomError, SubmitEncoding, SubmitMethod};
use ae_embed::DocumentView;
use ae_embed::Embed;
use ae_ipc_schema::{
    A11yNode, ActivationResult, ActivationTarget, DamageRect, DocumentState, DomOp, DomResult,
    EditableOp, ErrorCode, FocusAction, FocusStop, FrameSeq, GeometryQuery, GeometryReport,
    ImeKind, KeyKind, MAX_A11Y_NODES, MAX_A11Y_TEXT_BYTES, MAX_FIND_MATCHES, MAX_FOCUS_STOPS,
    MAX_STRING_BYTES, MAX_URL_BYTES, NavId, PendingNavigation, PixelFormat, PointerKind,
    SelectionOp, SelectionReport, TextSource, ViewId,
};
use ae_js_vm::DomHostError;
use ae_page::render::{
    LiveRenderCache, RenderOptions, layout_live_document_with_cssom,
    render_live_document_view_cached, resolve_live_document_styles_with_cssom,
};
use ae_raster::LinearColor;
use ae_render_tree::StyleMap;
use ae_runtime::dom::paint_scene::{HitTestScene, hit_test_scene};
use ae_runtime::dom::{AdoptedSheetMap, element_from_hit_scene, node_handle, node_slot};
use ae_runtime::input::{
    InputDispatcher, InputEventSink, InputModifiers, NativeCompositionAction,
    NativeCompositionEvent, NativeKeyAction, NativeKeyEvent, NativePointerAction,
    NativePointerEvent, NativePointerType, NativeWheelDeltaMode, NativeWheelEvent, PointerSample,
    buttons_for, closest_link_slot, collect_focusables, document_fallback_target,
    event_path_elements,
};

/// A viewport and cascade for style/layout queries issued by page scripts.
///
/// `LiveRenderCache` needs `&mut`, and `DocumentView` hands out `&self`, so the
/// cache sits behind a `RefCell`. Queries are entered one at a time from the
/// page's own script, never re-entrantly.
struct LiveView {
    options: RenderOptions,
    cache: Rc<RefCell<LiveRenderCache>>,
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
        self.styles_with_cssom(document, &HashMap::new(), &AdoptedSheetMap::new())
    }

    fn styles_with_cssom(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<StyleMap, DomHostError> {
        let mut cache = self.cache.borrow_mut();
        resolve_live_document_styles_with_cssom(
            document,
            &self.options,
            sheet_overrides,
            adopted_sheets,
            &mut cache,
        )
        .map_err(host_error)
    }

    fn layout(&self, document: &Document) -> Result<(StyleMap, ae_layout::Fragment), DomHostError> {
        self.layout_with_cssom(document, &HashMap::new(), &AdoptedSheetMap::new())
    }

    fn layout_in_viewport(
        &self,
        document: &Document,
        viewport: (f64, f64),
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, ae_layout::Fragment), DomHostError> {
        self.cache
            .borrow_mut()
            .layout_nested_document(
                document,
                &self.options,
                viewport,
                sheet_overrides,
                adopted_sheets,
            )
            .map_err(host_error)
    }

    fn layout_with_cssom(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, ae_layout::Fragment), DomHostError> {
        let mut cache = self.cache.borrow_mut();
        layout_live_document_with_cssom(
            document,
            &self.options,
            sheet_overrides,
            adopted_sheets,
            &mut cache,
        )
        .map_err(host_error)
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
    /// An answer too large to send.
    pub(crate) fn too_large(detail: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::PayloadTooLarge,
            detail: detail.into(),
        }
    }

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

/// Key of the renderer's cached hit-test scene: everything a scene depends on
/// that can change without rebuilding the `Page`.
#[derive(Debug, Clone, PartialEq)]
struct HitSceneKey {
    epoch: u64,
    resource_revision: u64,
    tree_version: u64,
    state_version: u64,
    width: u32,
    height: u32,
    scale_milli: u32,
    scroll: (i32, i32),
    element_scrolls: HashMap<NodeSlot, (f32, f32)>,
    hovered: Option<NodeSlot>,
    focused: Option<NodeSlot>,
    focus_visible: bool,
    transition_time_bits: Option<u64>,
}

/// One cached paint-order hit-test scene and the state it was built from.
#[derive(Debug)]
struct CachedHitScene {
    key: HitSceneKey,
    scene: Arc<HitTestScene>,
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
    /// Single persistent render cache shared with [`LiveView`] across style/layout
    /// queries, ticks, scrolls, accessibility, geometry, and input repaints (`R03`).
    render_cache: Rc<RefCell<LiveRenderCache>>,
    /// Frame ring, carried across documents of the same view.
    ring: Option<ae_ipc::shm::Ring>,
    /// Previous raster, for damage diffing.
    previous: Option<Vec<u8>>,
    /// Per-view trusted native input dispatcher (zero JS `eval`).
    input: InputDispatcher,
    /// Target of the `click` the last pointer release fired, waiting for the
    /// host to run its activation.
    clicked: Option<NodeSlot>,
    /// Paint-order hit-test scene shared by pointer moves, clicks and
    /// `elementFromPoint`-style queries until the document changes.
    hit_scene: Option<CachedHitScene>,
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
        first_frame: u64,
    ) -> Result<Self, PageError> {
        Ok(Self {
            view,
            nav: NavId::new(0),
            width,
            height,
            scale_milli,
            embed: Embed::empty().map_err(|err| PageError::new(err.to_string()))?,
            frame_seq: FrameSeq::new(first_frame).unwrap_or(FrameSeq::FIRST),
            script_errors: Vec::new(),
            render_cache: Rc::new(RefCell::new(LiveRenderCache::new())),
            ring: None,
            previous: None,
            input: InputDispatcher::new(),
            clicked: None,
            hit_scene: None,
        })
    }

    /// Current `(width, height, scale_milli)`.
    #[must_use]
    pub(crate) const fn geometry(&self) -> (u32, u32, u32) {
        (self.width, self.height, self.scale_milli)
    }

    /// Thread-safe handle the renderer reader thread flips on `Cancel`.
    #[must_use]
    pub(crate) fn interrupt_handle(&self) -> Arc<AtomicBool> {
        self.embed.interrupt_handle()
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
        first_frame: u64,
        brokered_fonts: Option<Arc<ae_text::FontSet>>,
        storage: Option<ae_runtime::WebStorageRuntime>,
        on_interrupt_handle: impl FnOnce(Arc<AtomicBool>),
    ) -> Result<(Self, LoadReport), PageError> {
        let started = Instant::now();
        let mut options = render_options(width, height, scale_milli);
        options.scroll = Some(scroll);
        // A child reads its own `file:` subresources; there is no network
        // loader in a renderer, so only file documents get a resolver. The
        // document URL still drives DOM URL resolution through the realm's
        // base URL; renderer layout must never open a `NetLoader` because
        // synchronous layout would block on network I/O (and the sandboxed
        // child has no network permission to begin with).
        let document_dir = file_document_dir(url);
        options.document_dir.clone_from(&document_dir);

        let mut embed = Embed::empty().map_err(|err| PageError::new(err.to_string()))?;
        if let Some(storage) = storage {
            embed.set_storage_runtime(storage);
        }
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
        // Classic scripts the host did not inline resolve only from the same
        // `data:` map; an unknown one fails immediately instead of waiting.
        embed.set_script_loader(|src: &str| decode_data_module(src));
        // Module graphs resolve from the host-brokered `data:` map first; a
        // file document falls back to its own directory when it has one.
        let file_dir = document_dir.clone();
        embed.set_module_loader(move |spec| {
            if let Some(text) = decode_data_module(spec) {
                return Ok(text);
            }
            file_dir
                .as_deref()
                .and_then(|dir| read_relative(dir, spec))
                .ok_or_else(|| format!("cannot read module {spec}"))
        });
        let render_cache = Rc::new(RefCell::new(LiveRenderCache::new()));
        if brokered_fonts.is_some() {
            render_cache.borrow_mut().set_brokered_fonts(brokered_fonts);
        }
        embed.set_document_view(Rc::new(LiveView {
            options: options.clone(),
            cache: Rc::clone(&render_cache),
        }));

        let before_epoch = embed.dom_mutation_epoch();
        let mut resolve_external = |src: &str| {
            document_dir
                .as_deref()
                .and_then(|dir| read_relative(dir, src))
        };
        let interrupt = embed.interrupt_handle();
        on_interrupt_handle(Arc::clone(&interrupt));
        let report = embed
            .run_document_scripts(&mut resolve_external)
            .map_err(|err| PageError::new(err.to_string()))?;
        // The flag stays up until the caller settles the task. Nobody will see
        // this document, so Stop must not wait for its layout and paint.
        if interrupt.load(Ordering::Acquire) {
            return Err(PageError::new("load cancelled"));
        }
        let mutated = embed.dom_mutation_epoch() != before_epoch;

        let mut page = Self {
            view,
            nav,
            width,
            height,
            scale_milli,
            embed,
            frame_seq: FrameSeq::new(first_frame).unwrap_or(FrameSeq::FIRST),
            script_errors: report.errors,
            render_cache,
            ring: None,
            previous: None,
            input: InputDispatcher::new(),
            clicked: None,
            hit_scene: None,
        };
        let image = page.render()?;
        let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        Ok((
            page,
            LoadReport {
                dom_mutations: u32::from(mutated),
                elapsed_us,
                image,
            },
        ))
    }

    /// Drops the ring so the next attach re-sizes it.
    pub(crate) fn drop_ring(&mut self) {
        self.ring = None;
    }

    /// Takes the ring out, for a document swap on the same view.
    pub(crate) fn take_ring(&mut self) -> Option<ae_ipc::shm::Ring> {
        self.ring.take()
    }

    /// Puts a carried ring back on the new document when its slot matches the
    /// new geometry; a resized document drops it so the kernel re-attaches a
    /// correctly sized ring.
    pub(crate) fn put_ring(&mut self, ring: Option<ae_ipc::shm::Ring>) {
        let needed = stride(self.width) as usize * self.height as usize;
        self.ring = ring.filter(|candidate| candidate.slot_bytes() == needed);
        self.previous = None;
    }

    /// Whether this page has a ring.
    #[must_use]
    pub(crate) const fn has_ring(&self) -> bool {
        self.ring.is_some()
    }

    /// Adopts an inherited ring descriptor for this view.
    ///
    /// # Errors
    /// Returns [`PageError`] when the mapping fails or the header is foreign.
    pub(crate) fn adopt_ring(
        &mut self,
        fd: std::os::fd::OwnedFd,
        bytes: usize,
    ) -> Result<(), PageError> {
        let ring =
            ae_ipc::shm::Ring::from_fd(fd, bytes).map_err(|err| PageError::new(err.to_string()))?;
        ring.check_magic()
            .map_err(|err| PageError::new(err.to_string()))?;
        self.previous = None;
        self.ring = Some(ring);
        Ok(())
    }

    /// Publishes `image` into the ring with damage, returning the bytes copied.
    ///
    /// # Errors
    /// Returns [`PageError`] when there is no ring or the publish fails.
    pub(crate) fn publish(
        &mut self,
        image: &Image,
        frame: u64,
        nav: NavId,
    ) -> Result<u32, PageError> {
        let stride = stride(image.width);
        let previous = self.previous.take();
        let damage = match &previous {
            Some(prev) if prev.len() == image.pixels.len() => damage_between(
                prev,
                &image.pixels,
                image.width,
                image.height,
                usize::try_from(stride).unwrap_or(0),
            ),
            _ => vec![ae_ipc::shm::Rect {
                x: 0,
                y: 0,
                width: image.width,
                height: image.height,
            }],
        };
        let Some(ring) = self.ring.as_mut() else {
            return Err(PageError::new("no ring attached"));
        };
        let copied = ring
            .publish(
                &image.pixels,
                image.width,
                image.height,
                stride,
                frame,
                nav.raw(),
                &damage,
            )
            .map_err(|err| PageError::new(err.to_string()))?;
        self.previous = Some(image.pixels.clone());
        Ok(copied)
    }

    /// Damage a frame would report, without publishing it.
    #[must_use]
    pub(crate) fn damage_for(&self, image: &Image) -> Vec<ae_ipc::shm::Rect> {
        let stride = usize::try_from(stride(image.width)).unwrap_or(0);
        match &self.previous {
            Some(prev) if prev.len() == image.pixels.len() => {
                damage_between(prev, &image.pixels, image.width, image.height, stride)
            }
            _ => vec![ae_ipc::shm::Rect {
                x: 0,
                y: 0,
                width: image.width,
                height: image.height,
            }],
        }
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
        self.hit_scene = None;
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
    pub(crate) fn tick(&mut self, now_ms: u64) -> Result<TickReport, PageError> {
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        let report = self
            .embed
            .tick_detailed(now)
            .map_err(|err| PageError::new(err.to_string()))?;
        let callbacks_ran = report.ran_callbacks;
        let dom_mutations = u32::from(report.dom_or_style_mutated);
        let active_dom_animations = self.active_dom_animations();
        // A callback that touched no observable document/style/scroll/canvas
        // state and left no running transition or animation cannot change the
        // frame, so skip the raster and full present for it.
        let image = if dom_mutations > 0 || (callbacks_ran && active_dom_animations) {
            Some(self.render()?)
        } else {
            None
        };
        Ok(TickReport {
            dom_mutations,
            image,
            callbacks_ran,
            active_dom_animations,
        })
    }

    /// Advances only the animation timeline and reports whether DOM-tracked
    /// transitions or pending animation events remain.
    ///
    /// # Errors
    /// Returns [`PageError`] when the document cannot be updated.
    pub(crate) fn advance_animation_clock(&mut self, now_ms: u64) -> Result<bool, PageError> {
        #[allow(clippy::cast_precision_loss)]
        let now = now_ms as f64;
        self.embed
            .set_transition_time_ms(now)
            .map_err(|err| PageError::new(err.to_string()))?;
        Ok(self.active_dom_animations())
    }

    fn active_dom_animations(&self) -> bool {
        self.embed.document().is_some_and(|document| {
            document.has_active_transitions()
                || document.has_pending_transition_or_animation_events()
        })
    }

    /// Runs an expression and returns its string value.
    ///
    /// # Errors
    /// Returns [`PageError`] when the realm rejects the expression.
    pub(crate) fn evaluate(&mut self, expr: &str) -> Result<String, PageError> {
        self.embed
            .eval_js(expr)
            .map_err(|err| PageError::new(err.to_string()))
    }

    /// Evaluates `expr` and reports the DOM mutations it caused.
    ///
    /// # Errors
    /// Returns [`PageError`] when the expression fails.
    pub(crate) fn mutate(&mut self, expr: &str) -> Result<(String, u32), PageError> {
        let before_epoch = self.embed.dom_mutation_epoch();
        let value = self.evaluate(expr)?;
        // WHATWG HTML §4.12.1: a script element inserted by an event handler is
        // prepared after the handler returns, so the runtime must drain the
        // pending-script list here (input paths run in the child, not through
        // a document load).
        if let Ok(report) = self.embed.drain_dynamic_scripts() {
            self.script_errors.extend(report.errors);
        }
        let mutations = u32::from(self.embed.dom_mutation_epoch() != before_epoch);
        Ok((value, mutations))
    }

    /// Hit-tests a viewport point directly against the live fragment tree
    /// (zero JS `eval`).
    ///
    /// # Errors
    /// Returns [`PageError`] when layout or document inspection fails.
    pub(crate) fn hit_test(&mut self, x: f32, y: f32) -> Result<Option<HitDescriptor>, PageError> {
        let Some(hit) = self.hit_test_viewport(x, y)? else {
            return Ok(None);
        };
        let Some(document) = self.embed.document() else {
            return Err(PageError::new("page has no live document"));
        };
        let (_styles, fragment) = self.live_layout(&document)?;
        let link = closest_link_slot(&document, hit);
        let target = link.as_ref().map_or(hit, |(slot, _)| *slot);
        let href = match link {
            Some((_, raw)) => resolve_href(&document, &raw),
            None => String::new(),
        };
        let tag = document
            .element_local_name(target)
            .unwrap_or_default()
            .to_owned();
        let dom_id = document
            .attribute(target, "id")
            .ok()
            .flatten()
            .unwrap_or("")
            .to_owned();
        let bounds = slot_bounds(&fragment, &document, target)
            .map_err(|err| PageError::new(err.to_string()))?
            .unwrap_or((0.0, 0.0, 0.0, 0.0));
        Ok(Some(HitDescriptor {
            tag: truncate_wire(&tag.to_ascii_lowercase(), MAX_STRING_BYTES),
            dom_id: truncate_wire(&dom_id, MAX_STRING_BYTES),
            handle: node_handle(target),
            href,
            x: bounds.0,
            y: bounds.1,
            width: bounds.2,
            height: bounds.3,
        }))
    }

    /// Lists the document's sequential focus stops directly from the live DOM
    /// and fragment tree (zero JS `eval`).
    ///
    /// # Errors
    /// Returns [`PageError`] when layout or document inspection fails.
    pub(crate) fn focusables(&mut self) -> Result<Vec<FocusStop>, PageError> {
        let Some(document) = self.embed.document() else {
            return Err(PageError::new("page has no live document"));
        };
        let (_styles, fragment) = self.live_layout(&document)?;
        let candidates = collect_focusables(&fragment, &document, MAX_FOCUS_STOPS);
        let mut stops = Vec::with_capacity(candidates.len());
        for (idx, candidate) in candidates.into_iter().enumerate() {
            let local = u32::try_from(idx).map_err(|_| PageError::new("focus stop overflow"))?;
            stops.push(FocusStop {
                id: local.saturating_add(1),
                handle: node_handle(candidate.slot),
                label: truncate_wire(&candidate.label, MAX_STRING_BYTES),
            });
        }
        Ok(stops)
    }

    /// Rendered text of the document.
    ///
    /// # Errors
    /// Returns [`PageError`] when the expression fails.
    pub(crate) fn visible_text(&mut self) -> Result<String, PageError> {
        // `innerText` alone still reports `<script>`/`<style>` bodies and
        // `hidden` subtrees here, so the rendered text is taken from a clone
        // with the non-rendered subtrees removed.
        self.evaluate(
            "(function(){var b=document.body;if(!b)return '';var c=b.cloneNode(true);\
             var drop=c.querySelectorAll('script,style,noscript,template,title,[hidden]');\
             for(var i=0;i<drop.length;i++){drop[i].remove();}\
             return c.innerText||c.textContent||'';})()",
        )
    }

    /// Dispatches a trusted native pointer or wheel event directly through
    /// `ae-runtime::input` and `ae-js-vm` host-event dispatch (zero JS `eval`).
    ///
    /// # Errors
    /// Returns [`PageError`] when hit-testing or event dispatch fails.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn pointer(
        &mut self,
        pointer: PointerKind,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        button: u8,
        click_count: u8,
        modifiers: u8,
    ) -> Result<PointerReport, PageError> {
        let doc_ref = self
            .embed
            .document_ref()
            .ok_or_else(|| PageError::new("page has no live document"))?;
        let before_epoch = self.embed.dom_mutation_epoch();
        let hit_target = self.hit_test_viewport(x, y)?;
        let mods = InputModifiers::from_bits(modifiers);
        self.clicked = None;
        if pointer == PointerKind::Down {
            let _ = self.embed.take_accepted_submission();
        }
        let outcome = if pointer == PointerKind::Wheel {
            let Some(target) = hit_target else {
                return Ok(PointerReport {
                    changed: 0,
                    allowed: true,
                    hover_changed: false,
                });
            };
            let ev = NativeWheelEvent {
                x: f64::from(x),
                y: f64::from(y),
                dx: f64::from(dx),
                dy: f64::from(dy),
                dz: 0.0,
                delta_mode: NativeWheelDeltaMode::Pixel,
                modifiers: mods,
                timestamp_us: 0,
            };
            let mut sink = self.embed.input_sink();
            self.input
                .dispatch_wheel(&mut sink, target, &ev, f64::from(self.height))
                .map_err(PageError::new)?
        } else {
            let (action, buttons, pressure) = match pointer {
                PointerKind::Down => (
                    NativePointerAction::Down,
                    buttons_for(u16::from(button)),
                    0.5,
                ),
                PointerKind::Up => (NativePointerAction::Up, 0, 0.0),
                PointerKind::Move | PointerKind::Wheel => (NativePointerAction::Move, 0, 0.0),
            };
            let ev = NativePointerEvent {
                pointer_id: 1,
                pointer_type: NativePointerType::Mouse,
                action,
                button: i32::from(button),
                buttons,
                click_count,
                modifiers: mods,
                is_primary: true,
                sample: PointerSample {
                    x: f64::from(x),
                    y: f64::from(y),
                    pressure,
                    ..PointerSample::default()
                },
                coalesced: Vec::new(),
                predicted: Vec::new(),
            };
            let mut sink = self.embed.input_sink();
            self.input
                .dispatch_pointer(&mut sink, &doc_ref, hit_target, &ev)
                .map_err(PageError::new)?
        };
        self.clicked = outcome.activation_target;
        let mut changed = u32::from(self.embed.dom_mutation_epoch() != before_epoch)
            .saturating_add(u32::from(outcome.changes.focus))
            .saturating_add(u32::from(outcome.changes.edited));
        if let Some((sdx, sdy)) = outcome.scroll_delta {
            #[allow(clippy::cast_possible_truncation)]
            {
                changed = changed.saturating_add(self.scroll_by(sdx as f32, sdy as f32)?);
            }
        }
        Ok(PointerReport {
            changed,
            allowed: outcome.allowed,
            hover_changed: outcome.changes.hover,
        })
    }

    /// Scrolls by a delta, clamped by the runtime.
    fn scroll_by(&mut self, dx: f32, dy: f32) -> Result<u32, PageError> {
        let (ax, ay) = self
            .embed
            .document()
            .map_or((0, 0), |document| document.scroll_offset());
        let nx = ax.saturating_add(round_i32(dx));
        let ny = ay.saturating_add(round_i32(dy));
        let before = (ax, ay);
        self.scroll(nx, ny)?;
        Ok(u32::from((nx, ny) != before))
    }

    /// Dispatches a trusted native key transition directly through
    /// `ae-runtime::input` (zero JS `eval`).
    ///
    /// # Errors
    /// Returns [`PageError`] when dispatch fails.
    pub(crate) fn key(
        &mut self,
        kind: KeyKind,
        name: &str,
        code: &str,
        text: &str,
        modifiers: u8,
        repeat: bool,
    ) -> Result<KeyReport, PageError> {
        let doc_ref = self
            .embed
            .document_ref()
            .ok_or_else(|| PageError::new("page has no live document"))?;
        let target = {
            let document = doc_ref.borrow();
            document
                .focused_element()
                .or_else(|| document_fallback_target(&document))
        };
        let Some(target) = target else {
            return Ok(KeyReport {
                changed: 0,
                allowed: true,
            });
        };
        let before_epoch = self.embed.dom_mutation_epoch();
        let ev = NativeKeyEvent {
            action: if kind == KeyKind::Down {
                NativeKeyAction::Down
            } else {
                NativeKeyAction::Up
            },
            key: name.to_owned(),
            code: code.to_owned(),
            text: text.to_owned(),
            modifiers: InputModifiers::from_bits(modifiers),
            repeat,
            is_composing: self.input.is_composing(),
            timestamp_us: 0,
        };
        if kind == KeyKind::Down {
            let _ = self.embed.take_accepted_submission();
        }
        let mut sink = self.embed.input_sink();
        let outcome = self
            .input
            .dispatch_key(&mut sink, &doc_ref, target, &ev)
            .map_err(PageError::new)?;
        let changed = u32::from(self.embed.dom_mutation_epoch() != before_epoch)
            .saturating_add(u32::from(outcome.changes.edited));
        Ok(KeyReport {
            changed,
            allowed: outcome.allowed,
        })
    }

    /// Advances an IME composition via trusted `CompositionEvent` and
    /// `InputEvent` dispatch (zero JS `eval`).
    ///
    /// # Errors
    /// Returns [`PageError`] when dispatch fails.
    pub(crate) fn ime(&mut self, ime: ImeKind, text: &str) -> Result<u32, PageError> {
        let doc_ref = self
            .embed
            .document_ref()
            .ok_or_else(|| PageError::new("page has no live document"))?;
        let target = {
            let document = doc_ref.borrow();
            document
                .focused_element()
                .or_else(|| document_fallback_target(&document))
        };
        let Some(target) = target else {
            return Ok(0);
        };
        let before_epoch = self.embed.dom_mutation_epoch();
        let ev = NativeCompositionEvent {
            action: match ime {
                ImeKind::Preedit => NativeCompositionAction::Preedit,
                ImeKind::Commit => NativeCompositionAction::Commit,
                ImeKind::Cancel => NativeCompositionAction::Cancel,
            },
            text: text.to_owned(),
            timestamp_us: 0,
        };
        let mut sink = self.embed.input_sink();
        let outcome = self
            .input
            .dispatch_composition(&mut sink, &doc_ref, target, &ev)
            .map_err(PageError::new)?;
        Ok(u32::from(self.embed.dom_mutation_epoch() != before_epoch)
            .saturating_add(u32::from(outcome.changes.edited)))
    }

    /// Flattens the live document's accessibility tree with frame-local bounds.
    ///
    /// Spec: WAI-ARIA 1.2 §5.4 / HTML-AAM §3 roles through `ae-a11y`, with
    /// boxes from the child's own live layout. The host never reads its shadow
    /// document for accessibility; this answer is authoritative.
    ///
    /// # Errors
    /// Returns [`PageError`] when the snapshot, layout, or document query fails.
    pub(crate) fn accessibility(&self) -> Result<Vec<A11yNode>, PageError> {
        let (roots, slots) = self
            .embed
            .accessibility_tree_with_slots()
            .map_err(|err| PageError::new(err.to_string()))?;
        let options = render_options(self.width, self.height, self.scale_milli);
        let Some(document) = self.embed.document() else {
            return Err(PageError::new("page has no live document"));
        };
        let (overrides, adopted) = self.embed.cssom_state();
        let mut cache = self.render_cache.borrow_mut();
        cache.set_cssom_state(overrides.clone(), adopted.clone());
        let (_styles, fragment) =
            layout_live_document_with_cssom(&document, &options, &overrides, &adopted, &mut cache)
                .map_err(|err| PageError::new(err.to_string()))?;
        drop(cache);
        let boxes =
            BoxIndex::new(&fragment, &document).map_err(|err| PageError::new(err.to_string()))?;
        let focused_slot = document.focused_element();
        let mut out = Vec::new();
        let mut stack: Vec<_> = roots.iter().rev().collect();
        while let Some(node) = stack.pop() {
            if out.len() >= MAX_A11Y_NODES {
                break;
            }
            let slot = slots.get(&node.id).copied();
            let bounds = match slot {
                Some(target) => boxes
                    .bounds(&document, target)
                    .map_err(|err| PageError::new(err.to_string()))?
                    .unwrap_or((0.0, 0.0, 0.0, 0.0)),
                None => (0.0, 0.0, 0.0, 0.0),
            };
            let dom_id = slot
                .and_then(|target| document.attribute(target, "id").ok().flatten())
                .map(|id| truncate_wire(id, MAX_STRING_BYTES))
                .unwrap_or_default();
            out.push(A11yNode {
                id: node.id,
                role: node.role.name().to_owned(),
                level: node.role.level().unwrap_or(0),
                name: truncate_wire(&node.name, MAX_A11Y_TEXT_BYTES),
                description: truncate_wire(&node.description, MAX_A11Y_TEXT_BYTES),
                dom_id,
                handle: slot.map_or(0, node_handle),
                focused: slot.is_some() && slot == focused_slot,
                x: bounds.0,
                y: bounds.1,
                width: bounds.2,
                height: bounds.3,
            });
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }
        Ok(out)
    }

    /// Executes one typed child-authoritative document operation.
    ///
    /// All reads and writes run against the sandboxed child's live document and
    /// layout; the host shadow document is never consulted.
    ///
    /// # Errors
    /// Returns [`PageError`] when the document, layout, or operation fails.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn dom(&mut self, op: DomOp) -> Result<DomResult, PageError> {
        match op {
            DomOp::State { now_ms } => {
                let mut state = DocumentState {
                    scroll_x: 0,
                    scroll_y: 0,
                    focused_handle: None,
                    focused_id: String::new(),
                    focused_tag: String::new(),
                    focused_input_type: String::new(),
                    focused_has_link: false,
                    focused_is_password: false,
                    focused_is_text_entry: false,
                    focused_is_editable: false,
                    has_selected_text: false,
                    selected_fragments: 0,
                    hovered_handle: None,
                    active_transitions: false,
                    pending_animation_events: false,
                    next_wake_deadline_ms: None,
                    title: String::new(),
                };
                self.embed
                    .with_document_mut(|document| -> Result<(), DomError> {
                        let (sx, sy) = document.scroll_offset();
                        state.scroll_x = sx;
                        state.scroll_y = sy;
                        if let Some(slot) = document.focused_element() {
                            state.focused_handle = Some(node_handle(slot));
                            state.focused_id = document
                                .attribute(slot, "id")?
                                .map_or_else(String::new, |id| truncate_wire(id, MAX_STRING_BYTES));
                            let tag = document.element_local_name(slot)?.to_ascii_lowercase();
                            let input_type = if tag == "input" {
                                document
                                    .attribute(slot, "type")?
                                    .map_or_else(|| "text".to_owned(), str::to_ascii_lowercase)
                            } else {
                                String::new()
                            };
                            state.focused_tag.clone_from(&tag);
                            state.focused_input_type = truncate_wire(&input_type, MAX_STRING_BYTES);
                            state.focused_has_link = link_target_at(document, slot)?.is_some();
                            state.focused_is_password =
                                is_password_input(document, slot).unwrap_or(false);
                            state.focused_is_text_entry =
                                is_text_entry_control(document, slot).unwrap_or(false);
                            state.focused_is_editable = document.is_editable(slot).unwrap_or(false);
                        }
                        state.has_selected_text = document
                            .extract_selection()
                            .is_ok_and(|text| !text.is_empty());
                        state.hovered_handle = document.hovered_element().map(node_handle);
                        state.active_transitions = document.has_active_transitions();
                        state.pending_animation_events =
                            document.has_pending_transition_or_animation_events();
                        state.title = document_title(document).map_or_else(String::new, |title| {
                            truncate_wire(&title, MAX_STRING_BYTES)
                        });
                        Ok(())
                    })
                    .map_err(|err| PageError::new(err.to_string()))?;
                state.selected_fragments = self.selection_highlight_count()?;
                state.next_wake_deadline_ms = self.embed.next_wake_deadline_ms(now_ms);
                Ok(DomResult::State(state))
            }
            DomOp::Focus(action) => {
                match action {
                    FocusAction::SetVisible(visible) => {
                        self.embed
                            .with_document_mut(|document| {
                                document.set_focus_visible(visible);
                                Ok(())
                            })
                            .map_err(|err| PageError::new(err.to_string()))?;
                    }
                    FocusAction::None => {
                        if let Some(doc_ref) = self.embed.document_ref() {
                            let mut sink = self.embed.input_sink();
                            let _ = self.input.set_focus(&mut sink, &doc_ref, None, false);
                        }
                    }
                    FocusAction::Handle(handle) => {
                        if let Some(doc_ref) = self.embed.document_ref() {
                            let slot = node_slot(handle);
                            let mut sink = self.embed.input_sink();
                            let _ = self.input.set_focus(&mut sink, &doc_ref, Some(slot), false);
                        }
                    }
                    FocusAction::ElementId(id) => {
                        if let Some(doc_ref) = self.embed.document_ref() {
                            let target = find_element_by_id(&doc_ref.borrow(), &id).ok().flatten();
                            let mut sink = self.embed.input_sink();
                            let _ = self.input.set_focus(&mut sink, &doc_ref, target, false);
                        }
                    }
                }
                let (focused, focused_id) = match self.embed.document() {
                    Some(document) => {
                        let focused = document.focused_element();
                        let focused_id = focused
                            .and_then(|slot| document.attribute(slot, "id").ok().flatten())
                            .map_or_else(String::new, |id| truncate_wire(id, MAX_STRING_BYTES));
                        (focused.map(node_handle), focused_id)
                    }
                    None => (None, String::new()),
                };
                Ok(DomResult::Focus {
                    focused,
                    focused_id,
                })
            }
            DomOp::Geometry(query) => {
                let document = self
                    .embed
                    .document()
                    .ok_or_else(|| PageError::new("page has no live document"))?;
                let slot = match query {
                    GeometryQuery::Handle(handle) => {
                        let slot = node_slot(handle);
                        document.node_type(slot).ok().map(|_| slot)
                    }
                    GeometryQuery::ElementId(id) => find_element_by_id(&document, &id)
                        .map_err(|err| PageError::new(err.to_string()))?,
                    GeometryQuery::FragmentTarget(fragment) => {
                        find_fragment_target(&document, &fragment)
                            .map_err(|err| PageError::new(err.to_string()))?
                    }
                };
                let Some(slot) = slot else {
                    return Ok(DomResult::Geometry(GeometryReport {
                        found: false,
                        handle: 0,
                        x: 0.0,
                        y: 0.0,
                        width: 0.0,
                        height: 0.0,
                    }));
                };
                let options = render_options(self.width, self.height, self.scale_milli);
                let (overrides, adopted) = self.embed.cssom_state();
                let mut cache = self.render_cache.borrow_mut();
                let (_styles, fragment) = layout_live_document_with_cssom(
                    &document, &options, &overrides, &adopted, &mut cache,
                )
                .map_err(|err| PageError::new(err.to_string()))?;
                drop(cache);
                let bounds = BoxIndex::new(&fragment, &document)
                    .and_then(|boxes| boxes.bounds(&document, slot))
                    .map_err(|err| PageError::new(err.to_string()))?;
                Ok(DomResult::Geometry(match bounds {
                    Some((x, y, width, height)) => GeometryReport {
                        found: true,
                        handle: node_handle(slot),
                        x,
                        y,
                        width,
                        height,
                    },
                    None => GeometryReport {
                        found: false,
                        handle: 0,
                        x: 0.0,
                        y: 0.0,
                        width: 0.0,
                        height: 0.0,
                    },
                }))
            }
            DomOp::Selection(op) => {
                let extract = matches!(op, SelectionOp::Extract);
                // Dragging a selection runs this for every pointer move, so the
                // text is extracted only for the operations that hand it out.
                let reports_text = matches!(
                    op,
                    SelectionOp::SelectTextById { .. } | SelectionOp::Extract
                );
                let (changed, copied_text) = self
                    .embed
                    .with_document_mut(|document| -> Result<(bool, String), DomError> {
                        match op {
                            SelectionOp::Clear => {
                                let had = document.selection().range().is_some();
                                document.clear_selection();
                                Ok((had, String::new()))
                            }
                            SelectionOp::SelectAllText => {
                                let Some((first, last, last_len)) =
                                    visible_text_endpoints(document)?
                                else {
                                    return Ok((false, String::new()));
                                };
                                document.set_selection(first, 0, last, last_len)?;
                                Ok((true, String::new()))
                            }
                            SelectionOp::SelectTextById {
                                element_id,
                                start,
                                end,
                            } => {
                                let element = find_element_by_id(document, &element_id)?
                                    .ok_or(DomError::NotFound)?;
                                let text_node = first_text_child(document, element)?
                                    .ok_or(DomError::NotFound)?;
                                document.set_selection(text_node, start, text_node, end)?;
                                document.set_user_activation(true);
                                let copied = document.copy_selection()?;
                                Ok((true, copied))
                            }
                            SelectionOp::SetRange { handle, start, end } => {
                                let slot = node_slot(handle);
                                document.set_selection(slot, start, slot, end)?;
                                Ok((true, String::new()))
                            }
                            SelectionOp::DragRange {
                                start_handle,
                                end_handle,
                            } => {
                                let start_slot = node_slot(start_handle);
                                let end_slot = node_slot(end_handle);
                                let start_node = first_descendant_text_node(document, start_slot)?;
                                let end = last_filled_text_node(document, end_slot)?;
                                match (start_node, end) {
                                    (Some(first), Some((last, last_len))) => {
                                        document.set_selection(first, 0, last, last_len)?;
                                        Ok((true, String::new()))
                                    }
                                    _ => Ok((false, String::new())),
                                }
                            }
                            SelectionOp::SelectElementText { handle } => {
                                let slot = node_slot(handle);
                                let start_node = first_descendant_text_node(document, slot)?;
                                let end = last_filled_text_node(document, slot)?;
                                match (start_node, end) {
                                    (Some(first), Some((last, last_len))) => {
                                        document.set_selection(first, 0, last, last_len)?;
                                        Ok((true, String::new()))
                                    }
                                    _ => Ok((false, String::new())),
                                }
                            }
                            SelectionOp::Extract => {
                                let text = document.extract_selection()?;
                                Ok((!text.is_empty(), String::new()))
                            }
                        }
                    })
                    .map_err(|err| PageError::new(err.to_string()))?;
                // A focused text control keeps its own selection, outside the
                // document's (HTML §4.10.20); extraction reports that one.
                let control = if extract {
                    self.control_selected_text()?
                } else {
                    None
                };
                let selected_text = if reports_text {
                    match control {
                        Some(text) => text,
                        None => self.read_text(TextSource::Selection)?,
                    }
                } else {
                    String::new()
                };
                let highlighted_fragments = self.selection_highlight_count()?;
                Ok(DomResult::Selection(SelectionReport {
                    changed,
                    selected_text,
                    copied_text,
                    highlighted_fragments,
                }))
            }
            DomOp::FindText { query } => {
                let document = self
                    .embed
                    .document()
                    .ok_or_else(|| PageError::new("page has no live document"))?;
                let query_lower = query.to_ascii_lowercase();
                let matches = find_text_matches(&document, &query_lower)
                    .map_err(|err| PageError::new(err.to_string()))?;
                Ok(DomResult::Find(matches))
            }
            DomOp::Activate(target) => {
                let to_activation =
                    |submission: ae_dom::FormSubmission| -> Result<ActivationResult, DomError> {
                        if submission.action.len() > MAX_URL_BYTES {
                            return Err(DomError::InvalidState);
                        }
                        let method = match submission.method {
                            SubmitMethod::Get => 0,
                            SubmitMethod::Post => 1,
                        };
                        let encoding = match submission.encoding {
                            SubmitEncoding::UrlEncoded => 0,
                            SubmitEncoding::TextPlain => 1,
                            SubmitEncoding::MultipartUnsupported => 2,
                        };
                        Ok(ActivationResult::Form {
                            action: submission.action,
                            method,
                            encoding,
                            body: submission.body,
                        })
                    };
                let clicked = self.clicked.take();
                let implicit = if target == ActivationTarget::FocusedForm {
                    self.submit_implicitly()?
                } else {
                    None
                };
                let accepted = self.embed.take_accepted_submission();
                let result = self
                    .embed
                    .with_document_mut(|document| -> Result<ActivationResult, DomError> {
                        match target {
                            ActivationTarget::Handle(_) | ActivationTarget::Clicked => {
                                let slot = match target {
                                    ActivationTarget::Handle(handle) => Some(node_slot(handle)),
                                    _ => clicked
                                        .map(|hit| activation_element(document, hit))
                                        .transpose()?,
                                };
                                let Some(slot) = slot else {
                                    return Ok(ActivationResult::None);
                                };
                                if !document.is_connected(slot).unwrap_or(false)
                                    || document.is_disabled_control(slot)?
                                {
                                    return Ok(ActivationResult::None);
                                }
                                let tag = document.element_local_name(slot)?.to_ascii_lowercase();
                                let input_type = if tag == "input" {
                                    document
                                        .attribute(slot, "type")?
                                        .map_or_else(|| "text".to_owned(), str::to_ascii_lowercase)
                                } else {
                                    String::new()
                                };
                                let checkable = tag == "input"
                                    && matches!(input_type.as_str(), "checkbox" | "radio");
                                // The preceding trusted-dispatch click already ran the
                                // DOM single-activation-target behavior (checkbox/radio
                                // checkedness, form submit event, summary toggle).
                                if document.is_submitter(slot)? {
                                    // A form-less button has no submission action; keep
                                    // looking for an enclosing link. A button with a form
                                    // owner wins over that link, and a canceled `submit`
                                    // event stops it.
                                    if let Some(owner) = document.form_owner(slot)? {
                                        if accepted != Some(owner) {
                                            return Ok(ActivationResult::None);
                                        }
                                        return match document.form_submission(slot)? {
                                            Some(submission) => to_activation(submission),
                                            None => Ok(ActivationResult::None),
                                        };
                                    }
                                }
                                if let Some((href, target)) = link_target_at(document, slot)? {
                                    let href = against_base_element(document, href);
                                    if href.len() > MAX_URL_BYTES
                                        || target
                                            .as_ref()
                                            .is_some_and(|value| value.len() > MAX_STRING_BYTES)
                                    {
                                        return Err(DomError::InvalidState);
                                    }
                                    return Ok(ActivationResult::Link { href, target });
                                }
                                if checkable {
                                    Ok(ActivationResult::Toggled)
                                } else {
                                    Ok(ActivationResult::None)
                                }
                            }
                            ActivationTarget::FocusedForm => {
                                let Some((form, submitter)) = implicit else {
                                    return Ok(ActivationResult::None);
                                };
                                match document.form_submission_for(form, submitter)? {
                                    Some(submission) => to_activation(submission),
                                    None => Ok(ActivationResult::None),
                                }
                            }
                        }
                    })
                    .map_err(|err| PageError::new(err.to_string()))?;
                if matches!(
                    &result,
                    ActivationResult::Link { .. } | ActivationResult::Form { .. }
                ) {
                    // The click dispatch also queued the realm's default
                    // location navigation; the host already receives the typed
                    // link/form answer, so drain it instead of leaking a stale
                    // pending navigation into a later click.
                    let _ = self.embed.take_pending_navigation();
                }
                Ok(DomResult::Activation(result))
            }
            DomOp::ControlWrite {
                handle,
                value,
                reflect_attribute,
            } => {
                let changed = self
                    .embed
                    .with_document_mut(|document| -> Result<bool, DomError> {
                        let slot = match handle {
                            Some(handle) => Some(node_slot(handle)),
                            None => document.focused_element(),
                        };
                        let Some(slot) = slot else {
                            return Ok(false);
                        };
                        document.set_control_value_from_user(slot, &value)?;
                        if reflect_attribute {
                            document.set_attribute(slot, "value", &value)?;
                        }
                        Ok(true)
                    })
                    .map_err(|err| PageError::new(err.to_string()))?;
                Ok(DomResult::Ack { changed })
            }
            DomOp::Editable(edit) => {
                let text = self
                    .embed
                    .with_document_mut(|document| -> Result<String, DomError> {
                        let Some(slot) = document.focused_element() else {
                            return Err(DomError::InvalidState);
                        };
                        if !document.is_editable(slot)? {
                            return Err(DomError::InvalidState);
                        }
                        match edit {
                            EditableOp::InsertText(text) => {
                                let end = document.node_length(slot)?;
                                document.set_selection(slot, end, slot, end)?;
                                document.set_user_activation(true);
                                document.insert_text(&text)?;
                            }
                            EditableOp::Backspace => {
                                if let Some((node, length)) = last_filled_text_node(document, slot)?
                                    && length > 0
                                {
                                    document.delete_data(node, length.saturating_sub(1), 1)?;
                                }
                            }
                        }
                        collect_element_text(document, slot)
                    })
                    .map_err(|err| PageError::new(err.to_string()))?;
                Ok(DomResult::Text { text })
            }
            DomOp::ReadText(source) => Ok(DomResult::Text {
                text: self.read_text(source)?,
            }),
            DomOp::TakeNavigation => {
                // A URL past the limit cannot be fetched, and a shortened one
                // would name a different resource.
                let pending = self
                    .embed
                    .take_pending_navigation()
                    .filter(|pending| pending.url.len() <= MAX_URL_BYTES)
                    .map(|pending| PendingNavigation {
                        url: pending.url,
                        replace: pending.replace,
                        reload: pending.reload,
                    });
                Ok(DomResult::Navigation { pending })
            }
        }
    }

    /// Implicit submission from the focused field: a click at the form's
    /// default button, or a submission request for a form without one. Returns
    /// the form and submitter the page let through.
    ///
    /// Spec: WHATWG HTML §4.10.21.2.
    fn submit_implicitly(&mut self) -> Result<Option<(NodeSlot, Option<NodeSlot>)>, PageError> {
        let found = self
            .embed
            .with_document_mut(|document| -> Result<_, DomError> {
                let Some(focused) = document.focused_element() else {
                    return Err(DomError::InvalidState);
                };
                let Some(form) = document.form_owner(focused)? else {
                    return Ok(None);
                };
                let submitter = document.implicit_submission(form)?;
                Ok(match submitter {
                    Some(button) if document.is_disabled_control(button)? => None,
                    // Without a button, only a form with one such field.
                    None if fields_blocking_submission(document, form)? > 1 => None,
                    _ => Some((form, submitter)),
                })
            })
            .map_err(|err| PageError::new(err.to_string()))?;
        let Some((form, submitter)) = found else {
            return Ok(None);
        };
        // Nothing an earlier event left counts for this one.
        let _ = self.embed.take_accepted_submission();
        match submitter {
            Some(button) => {
                let mut sink = self.embed.input_sink();
                sink.mouse_event(
                    button,
                    "click",
                    0.0,
                    0.0,
                    0,
                    0,
                    0,
                    InputModifiers::default(),
                    None,
                    true,
                    true,
                )
                .map_err(PageError::new)?;
            }
            None => self
                .embed
                .request_form_submit(form)
                .map_err(|err| PageError::new(err.to_string()))?,
        }
        let accepted = self.embed.take_accepted_submission();
        Ok((accepted == Some(form)).then_some((form, submitter)))
    }

    /// The selected part of the focused text control's value, or `None` when
    /// no text control is focused.
    fn control_selected_text(&mut self) -> Result<Option<String>, PageError> {
        let focused = self
            .embed
            .with_document_mut(|document| -> Result<_, DomError> {
                let Some(slot) = document.focused_element() else {
                    return Ok(None);
                };
                if !is_text_entry_control(document, slot)? {
                    return Ok(None);
                }
                Ok(Some((slot, document.control_value(slot)?)))
            })
            .map_err(|err| PageError::new(err.to_string()))?;
        let Some((slot, value)) = focused else {
            return Ok(None);
        };
        let selection = self
            .embed
            .input_sink()
            .text_selection(slot)
            .map_err(PageError::new)?;
        Ok(Some(selection.map_or_else(String::new, |selection| {
            let units: Vec<u16> = value.encode_utf16().collect();
            let clamp =
                |offset: u32| usize::try_from(offset).map_or(units.len(), |o| o.min(units.len()));
            String::from_utf16_lossy(
                units
                    .get(clamp(selection.start)..clamp(selection.end))
                    .unwrap_or_default(),
            )
        })))
    }

    /// Reads one text of unbounded size out of the live document.
    fn read_text(&mut self, source: TextSource) -> Result<String, PageError> {
        self.embed
            .with_document_mut(|document| match source {
                TextSource::FocusedValue => match document.focused_element() {
                    Some(slot) => document
                        .control_value(slot)
                        .or_else(|_| document.text_content(slot)),
                    None => Ok(String::new()),
                },
                // No selection reads as no text.
                TextSource::Selection => Ok(document.extract_selection().unwrap_or_default()),
                TextSource::Document => document.session_html(),
            })
            .map_err(|err| PageError::new(err.to_string()))
    }

    fn selection_highlight_count(&self) -> Result<u16, PageError> {
        let Some(document) = self.embed.document() else {
            return Ok(0);
        };
        let Some(range) = document.selection().range() else {
            return Ok(0);
        };
        if range.is_collapsed() {
            return Ok(0);
        }
        let options = render_options(self.width, self.height, self.scale_milli);
        let (overrides, adopted) = self.embed.cssom_state();
        let mut cache = self.render_cache.borrow_mut();
        let (_styles, fragment) =
            layout_live_document_with_cssom(&document, &options, &overrides, &adopted, &mut cache)
                .map_err(|err| PageError::new(err.to_string()))?;
        drop(cache);
        let mut count = 0_u16;
        count_selection_fragments(&fragment, &document, &mut count)
            .map_err(|err| PageError::new(err.to_string()))?;
        Ok(count)
    }

    /// Lays out `document` through the page's shared render cache, with the
    /// live CSSOM state, so geometry queries see what is painted.
    /// The layout viewport in CSS pixels, where pointer coordinates are.
    fn css_viewport(&self) -> (f64, f64) {
        let options = render_options(self.width, self.height, self.scale_milli);
        (options.viewport_width, options.viewport_height)
    }

    /// The element at viewport point `(x, y)`, reusing the cached paint-order
    /// hit-test scene while the document, resources, and scroll state hold.
    fn hit_test_viewport(&mut self, x: f32, y: f32) -> Result<Option<NodeSlot>, PageError> {
        let viewport = self.css_viewport();
        let key = self.hit_scene_key()?;
        if let Some(cached) = self.hit_scene.as_ref()
            && cached.key == key
        {
            let scene = Arc::clone(&cached.scene);
            let document = self
                .embed
                .document()
                .ok_or_else(|| PageError::new("page has no live document"))?;
            return element_from_hit_scene(&scene, viewport, &document, f64::from(x), f64::from(y))
                .map_err(|err| PageError::new(err.to_string()));
        }
        let scene = {
            let document = self
                .embed
                .document()
                .ok_or_else(|| PageError::new("page has no live document"))?;
            let (styles, fragment) = self.live_layout(&document)?;
            Arc::new(
                hit_test_scene(&document, &styles, &fragment)
                    .map_err(|err| PageError::new(err.to_string()))?,
            )
        };
        let key = self.hit_scene_key()?;
        let hit = {
            let document = self
                .embed
                .document()
                .ok_or_else(|| PageError::new("page has no live document"))?;
            element_from_hit_scene(&scene, viewport, &document, f64::from(x), f64::from(y))
                .map_err(|err| PageError::new(err.to_string()))?
        };
        self.hit_scene = Some(CachedHitScene { key, scene });
        Ok(hit)
    }

    fn hit_scene_key(&self) -> Result<HitSceneKey, PageError> {
        // Drain host deltas before borrowing the document for the remaining
        // fields: a held document borrow blocks the delta sync and would make
        // the stored key stale on the very next query.
        let epoch = self.embed.dom_mutation_epoch();
        let resource_revision = self.render_cache.borrow().resource_revision();
        let document = self
            .embed
            .document()
            .ok_or_else(|| PageError::new("page has no live document"))?;
        // The wall-clock fallback of `transition_time_ms` moves on every call,
        // so it only belongs in the key while geometry-affecting motion is
        // actually running.
        let transition_time_bits = (document.has_geometry_affecting_transitions()
            || document.has_active_css_animations())
        .then(|| document.transition_time_ms().to_bits());
        Ok(HitSceneKey {
            epoch,
            resource_revision,
            tree_version: document.tree_version(),
            state_version: document.state_version(),
            width: self.width,
            height: self.height,
            scale_milli: self.scale_milli,
            scroll: document.scroll_offset(),
            element_scrolls: document.element_scroll_offsets().clone(),
            hovered: document.hovered_element(),
            focused: document.focused_element(),
            focus_visible: document.focus_visible(),
            transition_time_bits,
        })
    }

    fn live_layout(
        &self,
        document: &Document,
    ) -> Result<(StyleMap, ae_layout::Fragment), PageError> {
        let options = render_options(self.width, self.height, self.scale_milli);
        let (overrides, adopted) = self.embed.cssom_state();
        let mut cache = self.render_cache.borrow_mut();
        layout_live_document_with_cssom(document, &options, &overrides, &adopted, &mut cache)
            .map_err(|err| PageError::new(err.to_string()))
    }

    /// Installs or clears host-brokered read-only fonts on the shared cache.
    pub(crate) fn set_brokered_fonts(&self, fonts: Option<Arc<ae_text::FontSet>>) {
        self.render_cache.borrow_mut().set_brokered_fonts(fonts);
    }

    /// Re-renders and returns the frame (used by input and eval paths).
    ///
    /// # Errors
    /// Returns [`PageError`] when rasterization fails.
    pub(crate) fn render_now(&mut self) -> Result<Image, PageError> {
        self.render()
    }

    /// Lays out and rasterizes the viewport using the page's single shared
    /// render cache (also backing [`LiveView`]) so parsed sheets, fonts,
    /// frames, container measurements, and glyph masks stay coherent.
    fn render(&mut self) -> Result<Image, PageError> {
        let mut options = render_options(self.width, self.height, self.scale_milli);
        let (overrides, adopted) = self.embed.cssom_state();
        let document = self
            .embed
            .document()
            .ok_or_else(|| PageError::new("page has no live document"))?;
        options.scroll = Some(document.scroll_offset());
        let mut cache = self.render_cache.borrow_mut();
        cache.set_cssom_state(overrides, adopted);
        let live = render_live_document_view_cached(&document, &options, &mut cache)
            .map_err(|err| PageError::new(err.to_string()))?;
        drop(cache);
        Ok(Image {
            width: live.image.width,
            height: live.image.height,
            pixels: live.image.pixels,
            damage: DamageRect::full(live.image.width, live.image.height),
        })
    }
}

/// Result of one child pointer dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PointerReport {
    pub(crate) changed: u32,
    pub(crate) allowed: bool,
    pub(crate) hover_changed: bool,
}

/// Result of one child key dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KeyReport {
    pub(crate) changed: u32,
    pub(crate) allowed: bool,
}

/// Result of one child tick.
#[derive(Debug)]
pub(crate) struct TickReport {
    pub(crate) dom_mutations: u32,
    pub(crate) image: Option<Image>,
    pub(crate) callbacks_ran: bool,
    pub(crate) active_dom_animations: bool,
}

fn resolve_href(document: &Document, raw: &str) -> String {
    let href = against_base_element(document, raw.to_owned());
    if let Some(base) = document.document_url()
        && let Ok(joined) = base.join(&href)
    {
        return joined.to_string();
    }
    href
}

fn find_element_by_id(document: &Document, target_id: &str) -> Result<Option<NodeSlot>, DomError> {
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 1 && document.attribute(slot, "id")? == Some(target_id) {
            return Ok(Some(slot));
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot)?;
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    Ok(None)
}

fn find_fragment_target(
    document: &Document,
    decoded_fragment: &str,
) -> Result<Option<NodeSlot>, DomError> {
    if let Some(by_id) = find_element_by_id(document, decoded_fragment)? {
        return Ok(Some(by_id));
    }
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 1
            && document.element_local_name(slot)? == "a"
            && document.attribute(slot, "name")? == Some(decoded_fragment)
        {
            return Ok(Some(slot));
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot)?;
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    Ok(None)
}

fn first_text_child(document: &Document, element: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
    let mut child = document.first_child(element)?;
    while let Some(node) = child {
        if document.node_type(node)? == 3 {
            return Ok(Some(node));
        }
        child = document.next_sibling(node)?;
    }
    Ok(None)
}

fn first_descendant_text_node(
    document: &Document,
    root: NodeSlot,
) -> Result<Option<NodeSlot>, DomError> {
    let mut stack = vec![root];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 3 && document.node_length(slot)? > 0 {
            return Ok(Some(slot));
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot)?;
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    Ok(None)
}

fn last_filled_text_node(
    document: &Document,
    root: NodeSlot,
) -> Result<Option<(NodeSlot, u32)>, DomError> {
    let mut stack = vec![root];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 3 {
            let length = document.node_length(slot)?;
            if length > 0 {
                return Ok(Some((slot, length)));
            }
            continue;
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot)?;
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        stack.extend(children);
    }
    Ok(None)
}

fn visible_text_endpoints(
    document: &Document,
) -> Result<Option<(NodeSlot, NodeSlot, u32)>, DomError> {
    let mut first: Option<NodeSlot> = None;
    let mut last: Option<(NodeSlot, u32)> = None;
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 1 {
            if document.attribute(slot, "hidden")?.is_some() {
                continue;
            }
            if matches!(
                document
                    .element_local_name(slot)?
                    .to_ascii_lowercase()
                    .as_str(),
                "head" | "title" | "script" | "style" | "noscript" | "template"
            ) {
                continue;
            }
        }
        if document.node_type(slot)? == 3 {
            let len = document.node_length(slot)?;
            if len > 0 && !document.character_data(slot)?.trim().is_empty() {
                if first.is_none() {
                    first = Some(slot);
                }
                last = Some((slot, len));
            }
            continue;
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot)?;
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    Ok(first.zip(last).map(|(f, (l, len))| (f, l, len)))
}

fn collect_element_text(document: &Document, root: NodeSlot) -> Result<String, DomError> {
    let mut text = String::new();
    let mut stack = vec![root];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 3 {
            text.push_str(document.character_data(slot)?);
            continue;
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot)?;
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    Ok(text)
}

fn is_password_input(document: &Document, element: NodeSlot) -> Result<bool, DomError> {
    if document.element_local_name(element)? != "input" {
        return Ok(false);
    }
    Ok(document
        .attribute(element, "type")?
        .is_some_and(|kind| kind.eq_ignore_ascii_case("password")))
}

/// How many of `form`'s fields block implicit submission: the one-line text
/// fields of HTML §4.10.21.2 step 3.
fn fields_blocking_submission(document: &mut Document, form: NodeSlot) -> Result<usize, DomError> {
    let mut count = 0;
    let mut stack = vec![document.root()];
    while let Some(node) = stack.pop() {
        if document.node_type(node)? == 1
            && document.element_local_name(node)? == "input"
            && matches!(
                document
                    .attribute(node, "type")?
                    .unwrap_or("text")
                    .to_ascii_lowercase()
                    .as_str(),
                "text"
                    | "search"
                    | "url"
                    | "tel"
                    | "email"
                    | "password"
                    | "date"
                    | "month"
                    | "week"
                    | "time"
                    | "datetime-local"
                    | "number"
                    | ""
            )
            && document.form_owner(node)? == Some(form)
        {
            count += 1;
        }
        let mut child = document.first_child(node)?;
        while let Some(next) = child {
            stack.push(next);
            child = document.next_sibling(next)?;
        }
    }
    Ok(count)
}

fn is_text_entry_control(document: &Document, element: NodeSlot) -> Result<bool, DomError> {
    let tag = document.element_local_name(element)?;
    if tag == "textarea" {
        return Ok(true);
    }
    if tag != "input" {
        return Ok(false);
    }
    let input_type = document
        .attribute(element, "type")?
        .map_or_else(|| "text".to_owned(), str::to_ascii_lowercase);
    Ok(matches!(
        input_type.as_str(),
        "" | "text" | "search" | "url" | "tel" | "email" | "password" | "number"
    ))
}

/// The element whose activation behaviour a `click` at `target` runs: the
/// nearest inclusive ancestor that has one, else `target` itself.
///
/// Spec: WHATWG DOM §2.9, the activation target of an event path.
fn activation_element(document: &Document, target: NodeSlot) -> Result<NodeSlot, DomError> {
    for node in event_path_elements(document, target) {
        let name = document.element_local_name(node)?;
        let activates = matches!(name, "button" | "input" | "label" | "summary")
            || (matches!(name, "a" | "area") && document.attribute(node, "href")?.is_some());
        if activates {
            return Ok(node);
        }
    }
    Ok(target)
}

/// `href` resolved against the document's `<base href>`, when it has one. Without
/// one the host resolves it against the frame's address.
///
/// Spec: WHATWG HTML §2.4.3, the document base URL.
fn against_base_element(document: &Document, href: String) -> String {
    let mut base = None;
    let _ = document.visit_shadow_including_elements(|slot, host| {
        if base.is_none()
            && host.is_none()
            && document.element_local_name(slot)? == "base"
            && let Some(value) = document.attribute(slot, "href")?
        {
            base = Some(value.to_owned());
        }
        Ok(())
    });
    let Some(base) = base else {
        return href;
    };
    let resolved = match document.document_url() {
        Some(page) => page.join(&base).and_then(|base| base.join(&href)),
        None => ae_url::Url::parse(&base).and_then(|base| base.join(&href)),
    };
    resolved.map_or(href, |url| url.to_string())
}

fn link_target_at(
    document: &Document,
    element: NodeSlot,
) -> Result<Option<(String, Option<String>)>, DomError> {
    let mut current = Some(element);
    let mut steps = 0_usize;
    while let Some(node) = current {
        steps = steps.saturating_add(1);
        if document.node_type(node)? == 1 {
            let name = document.element_local_name(node)?;
            if matches!(name, "a" | "area")
                && let Some(href) = document.attribute(node, "href")?
            {
                let target = document.attribute(node, "target")?.map(str::to_owned);
                return Ok(Some((href.to_owned(), target)));
            }
        }
        current = document.parent(node)?;
        if steps > 16_384 {
            return Err(DomError::InvalidState);
        }
    }
    Ok(None)
}

fn find_text_matches(
    document: &Document,
    query_lower: &str,
) -> Result<Vec<(u64, u32, u32)>, DomError> {
    if query_lower.is_empty() {
        return Ok(Vec::new());
    }
    let mut matches = Vec::new();
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if matches.len() >= MAX_FIND_MATCHES {
            break;
        }
        if document.node_type(slot)? == 1 {
            if document.attribute(slot, "hidden")?.is_some() {
                continue;
            }
            if matches!(
                document
                    .element_local_name(slot)?
                    .to_ascii_lowercase()
                    .as_str(),
                "head" | "title" | "script" | "style" | "noscript" | "template"
            ) {
                continue;
            }
        }
        if document.node_type(slot)? == 3 {
            let raw = document.character_data(slot)?;
            let lower = raw.to_ascii_lowercase();
            let mut offset = 0_usize;
            // UTF-16 units before `counted`, carried from match to match.
            let (mut counted, mut units) = (0_usize, 0_usize);
            while let Some(found) = lower[offset..].find(query_lower) {
                if matches.len() >= MAX_FIND_MATCHES {
                    break;
                }
                let start_byte = offset + found;
                let end_byte = start_byte + query_lower.len();
                units += raw[counted..start_byte].encode_utf16().count();
                counted = start_byte;
                let length = raw[start_byte..end_byte].encode_utf16().count();
                let start_u16 = u32::try_from(units).unwrap_or(u32::MAX);
                let end_u16 = u32::try_from(units + length).unwrap_or(u32::MAX);
                matches.push((node_handle(slot), start_u16, end_u16));
                offset = end_byte.max(offset + 1);
            }
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot)?;
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    Ok(matches)
}

fn document_title(document: &Document) -> Option<String> {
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

fn count_selection_fragments(
    fragment: &ae_layout::Fragment,
    document: &Document,
    count: &mut u16,
) -> Result<(), DomError> {
    if matches!(fragment.kind, ae_layout::FragmentKind::Text)
        && let Some(node) = fragment.node
        && text_owner_overlaps_selection(document, node)?
    {
        *count = count.saturating_add(1);
    }
    for child in &fragment.children {
        count_selection_fragments(child, document, count)?;
    }
    Ok(())
}

fn text_owner_overlaps_selection(document: &Document, owner: NodeSlot) -> Result<bool, DomError> {
    let Some(range) = document.selection().range() else {
        return Ok(false);
    };
    if range.is_collapsed() {
        return Ok(false);
    }
    match document.selection_contains_node(owner) {
        Ok(true) => return Ok(true),
        Ok(false) | Err(DomError::WrongDocument) => {}
        Err(other) => return Err(other),
    }
    let start_parent = document.parent(range.start().node)?;
    let end_parent = document.parent(range.end().node)?;
    Ok(start_parent == Some(owner) || end_parent == Some(owner))
}

/// Truncates a wire string to `max` bytes on a UTF-8 boundary.
fn truncate_wire(value: &str, max: usize) -> String {
    if value.len() <= max {
        return value.to_owned();
    }
    let mut end = max;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

/// Border-box fragment owner for an element box.
fn element_border_box(fragment: &ae_layout::Fragment) -> Option<NodeSlot> {
    if fragment.box_pseudo.is_none()
        && matches!(
            fragment.kind,
            ae_layout::FragmentKind::Block
                | ae_layout::FragmentKind::Float { .. }
                | ae_layout::FragmentKind::InlineBlock
                | ae_layout::FragmentKind::Flex
                | ae_layout::FragmentKind::Grid
                | ae_layout::FragmentKind::Table
                | ae_layout::FragmentKind::TableRowGroup
                | ae_layout::FragmentKind::TableRow
                | ae_layout::FragmentKind::TableCell
                | ae_layout::FragmentKind::Math
        )
    {
        fragment.node
    } else {
        None
    }
}

fn hit_target_node(fragment: &ae_layout::Fragment) -> Option<NodeSlot> {
    if fragment.box_pseudo.is_some() {
        return None;
    }
    if matches!(fragment.kind, ae_layout::FragmentKind::Text) {
        return fragment.node;
    }
    element_border_box(fragment)
}

fn collect_border_boxes(
    fragment: &ae_layout::Fragment,
    target: NodeSlot,
    out: &mut Vec<ae_layout::PhysicalRect>,
) {
    if element_border_box(fragment) == Some(target) {
        out.push(fragment.rect);
    }
    for child in &fragment.children {
        collect_border_boxes(child, target, out);
    }
}

fn collect_text_boxes(
    fragment: &ae_layout::Fragment,
    owner: NodeSlot,
    out: &mut Vec<ae_layout::PhysicalRect>,
) {
    if matches!(fragment.kind, ae_layout::FragmentKind::Text) && fragment.node == Some(owner) {
        out.push(fragment.rect);
    }
    for child in &fragment.children {
        collect_text_boxes(child, owner, out);
    }
}

fn collect_inline_descendant_boxes(
    fragment: &ae_layout::Fragment,
    document: &Document,
    target: NodeSlot,
    out: &mut Vec<ae_layout::PhysicalRect>,
) -> Result<(), DomError> {
    if let Some(node) = hit_target_node(fragment)
        && fragment.rect.width > 0.0
        && fragment.rect.height > 0.0
        && is_ancestor_or_self(document, target, node)?
    {
        out.push(fragment.rect);
    }
    for child in &fragment.children {
        collect_inline_descendant_boxes(child, document, target, out)?;
    }
    Ok(())
}

fn is_ancestor_or_self(
    document: &Document,
    ancestor: NodeSlot,
    mut candidate: NodeSlot,
) -> Result<bool, DomError> {
    for _ in 0..256 {
        if candidate == ancestor {
            return Ok(true);
        }
        if let Some(parent) = document.parent(candidate)? {
            candidate = parent;
        } else if let Some(host) = document.shadow_host(candidate)? {
            candidate = host;
        } else {
            return Ok(false);
        }
    }
    Ok(false)
}

#[allow(clippy::cast_possible_truncation)]
fn slot_bounds(
    root: &ae_layout::Fragment,
    document: &Document,
    slot: NodeSlot,
) -> Result<Option<(f32, f32, f32, f32)>, DomError> {
    if !document.is_connected(slot)? {
        return Ok(None);
    }
    let mut rects = Vec::new();
    if document.node_type(slot)? == 3 {
        if let Some(parent) = document.parent(slot)? {
            collect_text_boxes(root, parent, &mut rects);
            if rects.is_empty() {
                collect_border_boxes(root, parent, &mut rects);
            }
        }
    } else {
        collect_border_boxes(root, slot, &mut rects);
        if rects.is_empty() {
            collect_inline_descendant_boxes(root, document, slot, &mut rects)?;
        }
    }
    let Some(first) = rects.first() else {
        return Ok(None);
    };
    let mut x0 = first.x;
    let mut y0 = first.y;
    let mut x1 = first.x + first.width;
    let mut y1 = first.y + first.height;
    for rect in rects.iter().skip(1) {
        x0 = x0.min(rect.x);
        y0 = y0.min(rect.y);
        x1 = x1.max(rect.x + rect.width);
        y1 = y1.max(rect.y + rect.height);
    }
    Ok(Some((
        x0 as f32,
        y0 as f32,
        (x1 - x0) as f32,
        (y1 - y0).max(0.0) as f32,
    )))
}

/// The box around a set of fragments, as `(x0, y0, x1, y1)`.
type Extents = HashMap<NodeSlot, (f64, f64, f64, f64)>;

fn extend(extents: &mut Extents, slot: NodeSlot, rect: ae_layout::PhysicalRect) {
    let (x1, y1) = (rect.x + rect.width, rect.y + rect.height);
    extents
        .entry(slot)
        .and_modify(|all| {
            *all = (
                all.0.min(rect.x),
                all.1.min(rect.y),
                all.2.max(x1),
                all.3.max(y1),
            );
        })
        .or_insert((rect.x, rect.y, x1, y1));
}

/// Where every node of one layout is, gathered in one walk so that asking about
/// each node of a large page costs no walk of its own.
struct BoxIndex {
    /// The border boxes of each element.
    own: Extents,
    /// The text fragments each node owns.
    text: Extents,
    /// What each node and its descendants paint, for elements with no box.
    descendants: Extents,
}

impl BoxIndex {
    fn new(fragment: &ae_layout::Fragment, document: &Document) -> Result<Self, DomError> {
        let mut index = Self {
            own: Extents::new(),
            text: Extents::new(),
            descendants: Extents::new(),
        };
        index.add(fragment, document)?;
        Ok(index)
    }

    fn add(&mut self, fragment: &ae_layout::Fragment, document: &Document) -> Result<(), DomError> {
        if let Some(element) = element_border_box(fragment) {
            extend(&mut self.own, element, fragment.rect);
        }
        if matches!(fragment.kind, ae_layout::FragmentKind::Text)
            && let Some(owner) = fragment.node
        {
            extend(&mut self.text, owner, fragment.rect);
        }
        if fragment.rect.width > 0.0 && fragment.rect.height > 0.0 {
            let mut next = hit_target_node(fragment);
            // Bounded like every ancestor walk over an untrusted tree.
            for _ in 0..256 {
                let Some(node) = next else { break };
                extend(&mut self.descendants, node, fragment.rect);
                next = match document.parent(node)? {
                    Some(parent) => Some(parent),
                    None => document.shadow_host(node)?,
                };
            }
        }
        for child in &fragment.children {
            self.add(child, document)?;
        }
        Ok(())
    }

    #[allow(clippy::cast_possible_truncation)]
    fn bounds(
        &self,
        document: &Document,
        slot: NodeSlot,
    ) -> Result<Option<(f32, f32, f32, f32)>, DomError> {
        if !document.is_connected(slot)? {
            return Ok(None);
        }
        let found = if document.node_type(slot)? == 3 {
            document
                .parent(slot)?
                .and_then(|parent| self.text.get(&parent).or_else(|| self.own.get(&parent)))
        } else {
            self.own.get(&slot).or_else(|| self.descendants.get(&slot))
        };
        Ok(found.map(|&(x0, y0, x1, y1)| {
            (
                x0 as f32,
                y0 as f32,
                (x1 - x0) as f32,
                (y1 - y0).max(0.0) as f32,
            )
        }))
    }
}

/// Directory of a `file:` document, for its relative subresources.
fn file_document_dir(url: &str) -> Option<std::path::PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let path = std::path::PathBuf::from(rest.split(['?', '#']).next().unwrap_or(rest));
    path.parent().map(std::path::Path::to_path_buf)
}

/// Decodes a `data:text/javascript;base64,...` module reference.
fn decode_data_module(spec: &str) -> Option<String> {
    let rest = spec.strip_prefix("data:")?;
    let (meta, body) = rest.split_once(',')?;
    if !meta.contains("javascript") {
        return None;
    }
    let bytes = if meta.contains(";base64") {
        decode_base64(body)?
    } else {
        body.as_bytes().to_vec()
    };
    String::from_utf8(bytes).ok()
}

/// Base64 decode with padding.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut acc = 0_u32;
    let mut bits = 0_u32;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
        }
    }
    Some(out)
}

/// Reads a `file:` subresource resolved against the document directory.
fn read_relative(dir: &std::path::Path, src: &str) -> Option<String> {
    if let Some(rest) = src.strip_prefix("file://") {
        return std::fs::read_to_string(rest.split(['?', '#']).next().unwrap_or(rest)).ok();
    }
    let mut path = dir.to_path_buf();
    for part in src.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                path.pop();
            }
            other => path.push(other),
        }
    }
    std::fs::read_to_string(path).ok()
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

#[cfg(test)]
mod tests {
    fn loaded(html: &str) -> Result<(super::Page, Vec<u8>), Box<dyn std::error::Error>> {
        use super::{NavId, Page, ViewId};

        let (page, report) = Page::load(
            ViewId::new(1).ok_or("view id")?,
            NavId::new(1),
            "https://example.test/",
            html,
            800,
            600,
            1000,
            (0, 0),
            1,
            None,
            None,
            |_| {},
        )
        .map_err(|error| error.to_string())?;
        Ok((page, report.image.pixels))
    }

    /// The cached paint-order hit scene follows DOM mutations and scrolling.
    #[test]
    fn cached_hit_scene_tracks_scroll_and_style_mutation() -> Result<(), Box<dyn std::error::Error>>
    {
        let (mut page, _) = loaded(
            "<!DOCTYPE html><body style='margin:0'>             <div id=a style='width:100px;height:40px'></div>             <div id=b style='width:100px;height:40px'></div>             <div style='height:1200px'></div></body>",
        )?;
        let hit_id = |page: &mut super::Page| -> Result<String, Box<dyn std::error::Error>> {
            Ok(page
                .hit_test(50.0, 20.0)
                .map_err(|error| error.to_string())?
                .map(|hit| hit.dom_id)
                .unwrap_or_default())
        };
        assert_eq!(hit_id(&mut page)?, "a");
        assert_eq!(
            hit_id(&mut page)?,
            "a",
            "second query uses the cached scene"
        );
        let _ = page.scroll(0, 40).map_err(|error| error.to_string())?;
        assert_eq!(hit_id(&mut page)?, "b", "scroll rebuilds the scene");
        let _ = page.scroll(0, 0).map_err(|error| error.to_string())?;
        let _ = page
            .evaluate("document.getElementById('b').style.marginTop='-40px'; 1")
            .map_err(|error| error.to_string())?;
        assert_eq!(hit_id(&mut page)?, "b", "style mutation rebuilds the scene");
        Ok(())
    }

    fn hit_id(
        page: &mut super::Page,
        x: f32,
        y: f32,
    ) -> Result<String, Box<dyn std::error::Error>> {
        Ok(page
            .hit_test(x, y)
            .map_err(|error| error.to_string())?
            .map(|hit| hit.dom_id)
            .unwrap_or_default())
    }

    #[test]
    fn hit_scene_key_is_stable_while_nothing_changes() -> Result<(), Box<dyn std::error::Error>> {
        let (mut page, _) = loaded(
            "<!DOCTYPE html><body style='margin:0'><div id=a style='width:100px;height:40px'></div></body>",
        )?;
        let first = page.hit_scene_key().map_err(|error| error.to_string())?;
        std::thread::sleep(std::time::Duration::from_millis(5));
        let second = page.hit_scene_key().map_err(|error| error.to_string())?;
        assert_eq!(
            first, second,
            "a static page's hit scene key must not follow the wall clock"
        );
        assert_eq!(hit_id(&mut page, 50.0, 20.0)?, "a");
        let scene = page
            .hit_scene
            .as_ref()
            .map(|cached| std::sync::Arc::as_ptr(&cached.scene))
            .ok_or("missing cached hit scene")?;
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert_eq!(hit_id(&mut page, 50.0, 20.0)?, "a");
        let again = page
            .hit_scene
            .as_ref()
            .map(|cached| std::sync::Arc::as_ptr(&cached.scene))
            .ok_or("missing cached hit scene")?;
        assert_eq!(
            scene, again,
            "an unchanged page must reuse its cached hit scene"
        );
        Ok(())
    }

    #[test]
    fn resize_invalidates_the_cached_hit_scene() -> Result<(), Box<dyn std::error::Error>> {
        let (mut page, _) = loaded(
            "<!DOCTYPE html><style>body{margin:0}#a{width:100vw;height:50px}</style><div id=a></div>",
        )?;
        let _ = page.advance_animation_clock(0);
        assert_eq!(
            hit_id(&mut page, 920.0, 20.0)?,
            "",
            "outside the 800px viewport"
        );
        let _ = page
            .resize(1000, 600, 1000)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            hit_id(&mut page, 920.0, 20.0)?,
            "a",
            "inside the resized viewport"
        );
        Ok(())
    }

    #[test]
    fn focus_visible_invalidates_the_cached_hit_scene() -> Result<(), Box<dyn std::error::Error>> {
        let (mut page, _) = loaded(
            "<!DOCTYPE html><style>body{margin:0}#b{position:fixed;left:0;top:0;width:60px;height:40px;border:0;padding:0}#b:focus-visible{left:300px}</style><button id=b></button>",
        )?;
        let _ = page.advance_animation_clock(0);
        assert_eq!(hit_id(&mut page, 20.0, 20.0)?, "b");
        let _ = page
            .dom(ae_ipc_schema::DomOp::Focus(
                ae_ipc_schema::FocusAction::ElementId("b".to_owned()),
            ))
            .map_err(|error| error.to_string())?;
        assert_eq!(
            hit_id(&mut page, 20.0, 20.0)?,
            "b",
            "script focus is not focus-visible"
        );
        let _ = page
            .dom(ae_ipc_schema::DomOp::Focus(
                ae_ipc_schema::FocusAction::SetVisible(true),
            ))
            .map_err(|error| error.to_string())?;
        assert_eq!(
            hit_id(&mut page, 20.0, 20.0)?,
            "",
            "old location after focus-visible moves it"
        );
        assert_eq!(
            hit_id(&mut page, 320.0, 20.0)?,
            "b",
            "new focus-visible location"
        );
        Ok(())
    }

    #[test]
    fn control_state_edit_invalidates_the_cached_hit_scene()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut page, _) = loaded(
            "<!DOCTYPE html><style>body{margin:0}#i{position:fixed;left:0;top:0;width:100px;height:40px;padding:0;border:0}#i:placeholder-shown{pointer-events:none}#under{position:fixed;left:0;top:0;width:100px;height:40px}</style><div id=under></div><input id=i placeholder=p>",
        )?;
        let _ = page
            .dom(ae_ipc_schema::DomOp::Focus(
                ae_ipc_schema::FocusAction::ElementId("i".to_owned()),
            ))
            .map_err(|error| error.to_string())?;
        let _ = page.advance_animation_clock(0);
        assert_eq!(hit_id(&mut page, 50.0, 20.0)?, "under");
        assert_eq!(hit_id(&mut page, 50.0, 20.0)?, "under");
        let _ = page
            .key(ae_ipc_schema::KeyKind::Down, "a", "KeyA", "a", 0, false)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            hit_id(&mut page, 50.0, 20.0)?,
            "i",
            "editing clears :placeholder-shown"
        );
        assert_eq!(
            page.evaluate("document.getElementById('i').value")
                .map_err(|error| error.to_string())?,
            "a"
        );
        Ok(())
    }

    /// The frame the window holds is the ring's, which a repaint changes only
    /// where it reports damage. Paragraphs a script adds to a painted page
    /// must reach it whole, as the same page written in markup paints.
    #[test]
    fn script_built_paragraphs_reach_the_window_like_parsed_ones()
    -> Result<(), Box<dyn std::error::Error>> {
        let style = "<style>p{line-height:1.5}</style>";
        let words = "w0123abc ".repeat(60);
        let (_, want) = loaded(&format!(
            "<!DOCTYPE html>{style}<body><article><div><p>{words}</p><p>{words}</p></div>\
             <h1>title</h1><p>END MARKER</p></article></body>"
        ))?;
        let (mut page, first) = loaded(&format!(
            "<!DOCTYPE html>{style}<body><article id=\"c\"><h1>title</h1><p>END MARKER</p>\
             </article><script>var c = document.getElementById('c'); \
             var d = document.createElement('div'); c.insertBefore(d, c.firstChild);</script></body>"
        ))?;
        page.ring = Some(ae_ipc::shm::Ring::create("ae-paint-test", first.len())?);
        let shown = super::Image {
            width: 800,
            height: 600,
            pixels: first,
            damage: ae_ipc_schema::DamageRect::full(800, 600),
        };
        page.publish(&shown, 1, super::NavId::new(1))
            .map_err(|error| error.to_string())?;
        page.mutate(&format!(
            "for (var i = 0; i < 2; i++) {{ var p = document.createElement('p'); \
             p.appendChild(document.createTextNode('{words}')); d.appendChild(p); }} 'done'"
        ))
        .map_err(|error| error.to_string())?;
        let grown = page.render().map_err(|error| error.to_string())?;
        page.publish(&grown, 2, super::NavId::new(1))
            .map_err(|error| error.to_string())?;
        let slot = &page.ring.as_ref().ok_or("ring")?.slot()[..want.len()];
        let rows = |pixels: &[u8]| {
            pixels
                .chunks(800 * 4)
                .enumerate()
                .filter(|(_, row)| row.iter().any(|&byte| byte != 255))
                .map(|(y, _)| y)
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(slot), rows(&want), "inked rows");
        assert!(slot == want, "same rows, different pixels");
        Ok(())
    }

    /// Spec: SPEC §6 frame transport: the damage a frame reports covers every
    /// pixel that changed, however many separate bands there are.
    #[test]
    fn damage_covers_every_changed_row() {
        let (width, height, stride) = (8_u32, 64_u32, 32_usize);
        let before = vec![0_u8; stride * 64];
        let mut after = before.clone();
        // Twenty separate one-row bands, more than a frame can list.
        for row in 0..20 {
            after[row * 3 * stride + (row % 5) * 4] = 1;
        }
        let damage = super::damage_between(&before, &after, width, height, stride);
        assert!(damage.len() <= ae_ipc::shm::MAX_DAMAGE);
        for (at, _) in before
            .iter()
            .zip(&after)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
        {
            let (x, y) = ((at % stride) / 4, at / stride);
            assert!(
                damage.iter().any(|rect| {
                    (rect.x..rect.x + rect.width).contains(&u32::try_from(x).unwrap_or(u32::MAX))
                        && (rect.y..rect.y + rect.height)
                            .contains(&u32::try_from(y).unwrap_or(u32::MAX))
                }),
                "pixel {x},{y} changed outside the damage {damage:?}"
            );
        }
    }

    #[test]
    fn tick_paints_only_when_callbacks_or_dom_state_change()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{NavId, Page, ViewId};

        let html = "<!doctype html><html><body><span id=\"out\">0</span>\
            <script>\
              var n = 0;\
              setInterval(function () { n += 1; }, 25);\
              setTimeout(function () { document.getElementById('out').textContent = '1'; }, 40);\
            </script></body></html>";
        let view = ViewId::new(1).ok_or("view id")?;
        let (mut page, _) = Page::load(
            view,
            NavId::new(1),
            "https://example.test/",
            html,
            320,
            200,
            1000,
            (0, 0),
            1,
            None,
            None,
            |_| {},
        )
        .map_err(|error| error.to_string())?;
        // First timer fires with no DOM mutation: the callback ran but no frame
        // is needed and the mutation epoch reports no document change.
        let quiet = page.tick(25).map_err(|error| error.to_string())?;
        assert!(quiet.callbacks_ran);
        assert_eq!(quiet.dom_mutations, 0);
        assert!(quiet.image.is_none());
        // The second timer mutates text: report the change and paint a frame.
        let mutating = page.tick(40).map_err(|error| error.to_string())?;
        assert!(mutating.callbacks_ran);
        assert_eq!(mutating.dom_mutations, 1);
        assert!(mutating.image.is_some());
        Ok(())
    }

    /// Spec: SPEC §6 partition — a sandboxed child has no network loader, so
    /// an HTTP document's layout queries must never open a network connection
    /// for a subresource. This guards the cross-platform contract that the
    /// macOS Seatbelt profile used to hide.
    #[test]
    fn http_document_layout_never_opens_network_connections()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::Duration;

        use super::{NavId, Page, ViewId};

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let accepts = Arc::new(AtomicUsize::new(0));
        let worker = {
            let stop = Arc::clone(&stop);
            let accepts = Arc::clone(&accepts);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            accepts.fetch_add(1, Ordering::Relaxed);
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                            let mut buf = [0_u8; 512];
                            let _ = stream.read(&mut buf);
                            let _ = stream.write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                            let _ = stream.flush();
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            })
        };

        let url = format!("http://{addr}/app.html");
        let html =
            r#"<!doctype html><html><body><img src="/slow.png"><input id="search"></body></html>"#;
        let view = ViewId::new(1).ok_or("view id")?;
        let loaded = Page::load(
            view,
            NavId::new(1),
            &url,
            html,
            640,
            480,
            1000,
            (0, 0),
            1,
            None,
            None,
            |_| {},
        );
        let stops = match loaded {
            Ok((mut page, _report)) => page.focusables().map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };

        stop.store(true, Ordering::Relaxed);
        let _ = worker.join();
        assert_eq!(
            accepts.load(Ordering::Relaxed),
            0,
            "child layout opened a network connection"
        );
        let stops = stops?;
        assert_eq!(stops.len(), 1);
        assert_eq!(
            stops.first().map(|stop| stop.label.as_str()),
            Some("input#search")
        );
        Ok(())
    }

    #[test]
    fn focus_stop_labels_fit_the_wire_for_long_ids() -> Result<(), Box<dyn std::error::Error>> {
        use super::{NavId, ViewId};
        use ae_ipc_schema::{FocusStop, RendererToKernel, encode_renderer_message};

        let id = "i".repeat(5000);
        let (mut page, _) = loaded(&format!("<!doctype html><body><button id={id}>b</button>"))?;
        let stops = page.focusables().map_err(|error| error.to_string())?;
        assert_eq!(stops.len(), 1);
        let label = &stops[0].label;
        assert_eq!(label.len(), super::MAX_STRING_BYTES);
        assert!(label.starts_with("button#"));
        let view = ViewId::new(1).ok_or("view id")?;
        encode_renderer_message(&RendererToKernel::FocusablesDone {
            view,
            nav: NavId::new(1),
            request: 1,
            stops: vec![FocusStop {
                id: 1,
                handle: stops[0].handle,
                label: label.clone(),
            }],
        })?;
        let nodes = page.accessibility().map_err(|error| error.to_string())?;
        let long = nodes
            .iter()
            .find(|node| !node.dom_id.is_empty())
            .ok_or("button missing from the accessibility tree")?;
        assert_eq!(long.dom_id.len(), super::MAX_STRING_BYTES);
        encode_renderer_message(&RendererToKernel::AccessibilityDone {
            view,
            nav: NavId::new(1),
            request: 1,
            nodes,
        })?;
        Ok(())
    }

    #[test]
    fn many_focus_stops_are_gathered_in_one_layout_pass() -> Result<(), Box<dyn std::error::Error>>
    {
        use std::fmt::Write as _;
        use std::time::{Duration, Instant};

        let mut html = String::from("<!doctype html><body>");
        for index in 0..2000 {
            write!(html, "<button id=b{index}>b</button>")?;
        }
        let (mut page, _) = loaded(&html)?;
        let started = Instant::now();
        let stops = page.focusables().map_err(|error| error.to_string())?;
        let elapsed = started.elapsed();
        assert_eq!(stops.len(), 2000);
        assert_eq!(stops[0].label, "button#b0");
        assert_eq!(stops[1999].label, "button#b1999");
        assert!(
            elapsed < Duration::from_secs(10),
            "focus scan took {elapsed:?}"
        );
        Ok(())
    }

    #[test]
    fn disabled_fieldset_optgroup_and_option_are_not_focus_stops()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><body>
            <fieldset id="fs-on" tabindex="0"><legend>on</legend></fieldset>
            <fieldset id="fs-off" disabled tabindex="0"><legend>off</legend></fieldset>
            <fieldset id="fs-wrap" disabled>
                <legend><button id="legend-ok">l</button></legend>
                <button id="barred-btn">b</button>
            </fieldset>
            <select id="sel" multiple>
                <optgroup id="og-on" tabindex="0" label="on">
                    <option id="opt-on" tabindex="0">one</option>
                </optgroup>
                <optgroup id="og-off" disabled tabindex="0" label="off">
                    <option id="opt-off-option" tabindex="0">two</option>
                </optgroup>
                <option id="opt-off" disabled tabindex="0">three</option>
            </select>
        </body>"#;
        let (mut page, _) = loaded(html)?;
        let stops = page.focusables().map_err(|error| error.to_string())?;
        let labels: Vec<&str> = stops.iter().map(|stop| stop.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "fieldset#fs-on",
                "button#legend-ok",
                "select#sel",
                "optgroup#og-on",
                "option#opt-on"
            ]
        );
        Ok(())
    }

    #[test]
    fn focus_stop_order_matches_tabindex_and_document_order()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><body>
            <input id="zero-first">
            <button id="disabled-btn" disabled>Disabled</button>
            <input id="neg" tabindex="-1">
            <div hidden><button id="hidden-btn">Hidden</button></div>
            <button id="pos-two" tabindex="2">Second</button>
            <input id="pos-one" tabindex="1">
            <input id="weird" tabindex=" 3x">
            <a id="kbd" href="https://example.test/">link</a>
            <span id="empty" tabindex="0"></span>
        "</body>"#;
        let (mut page, _) = loaded(html)?;
        let stops = page.focusables().map_err(|error| error.to_string())?;
        let labels: Vec<&str> = stops.iter().map(|stop| stop.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "input#pos-one",
                "button#pos-two",
                "input#weird",
                "input#zero-first",
                "a#kbd"
            ]
        );
        Ok(())
    }
}

/// One hit-test result.
#[derive(Debug)]
pub(crate) struct HitDescriptor {
    pub(crate) tag: String,
    pub(crate) dom_id: String,
    pub(crate) handle: u64,
    pub(crate) href: String,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

#[allow(clippy::cast_possible_truncation)]
fn round_i32(value: f32) -> i32 {
    let rounded = value.round();
    if rounded.is_finite() {
        rounded as i32
    } else {
        0
    }
}

/// Row-span damage between two frames, merged into at most
/// [`ae_ipc::shm::MAX_DAMAGE`] rectangles.
///
/// Each row contributes one span (first to last differing byte); a run of rows
/// with the same span becomes one rectangle. Overflow falls back to the union so
/// a caller never loses a change.
fn damage_between(
    previous: &[u8],
    current: &[u8],
    width: u32,
    height: u32,
    stride: usize,
) -> Vec<ae_ipc::shm::Rect> {
    let mut rects: Vec<ae_ipc::shm::Rect> = Vec::new();
    let row = width.saturating_mul(4) as usize;
    for y in 0..height {
        let at = usize::try_from(y).unwrap_or(0) * stride;
        let (Some(before), Some(after)) = (previous.get(at..at + row), current.get(at..at + row))
        else {
            break;
        };
        let first = before.iter().zip(after).position(|(a, b)| a != b);
        let last = before.iter().zip(after).rposition(|(a, b)| a != b);
        let (Some(first), Some(last)) = (first, last) else {
            continue;
        };
        #[allow(clippy::cast_possible_truncation)]
        let (x, width) = ((first / 4) as u32, (last / 4 - first / 4 + 1) as u32);
        match rects.last_mut() {
            Some(band) if band.x == x && band.width == width && band.y + band.height == y => {
                band.height += 1;
            }
            _ => rects.push(ae_ipc::shm::Rect {
                x,
                y,
                width,
                height: 1,
            }),
        }
    }
    // Only now, with every row read, may too many bands become their union.
    if rects.len() > ae_ipc::shm::MAX_DAMAGE {
        return union_of(&rects);
    }
    rects
}

fn union_of(rects: &[ae_ipc::shm::Rect]) -> Vec<ae_ipc::shm::Rect> {
    let mut left = u32::MAX;
    let mut top = u32::MAX;
    let mut right = 0_u32;
    let mut bottom = 0_u32;
    for rect in rects {
        left = left.min(rect.x);
        top = top.min(rect.y);
        right = right.max(rect.x.saturating_add(rect.width));
        bottom = bottom.max(rect.y.saturating_add(rect.height));
    }
    if left == u32::MAX {
        return Vec::new();
    }
    vec![ae_ipc::shm::Rect {
        x: left,
        y: top,
        width: right.saturating_sub(left),
        height: bottom.saturating_sub(top),
    }]
}
