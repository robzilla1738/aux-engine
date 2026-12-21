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
use ae_dom::{Document, DomError};
use ae_embed::DocumentView;
use ae_embed::Embed;
use ae_ipc_schema::{
    A11yNode, DamageRect, ErrorCode, FrameSeq, ImeKind, KeyKind, MAX_A11Y_NODES,
    MAX_A11Y_TEXT_BYTES, NavId, PixelFormat, PointerKind, ViewId,
};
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
    /// Frame ring, carried across documents of the same view.
    ring: Option<ae_ipc::shm::Ring>,
    /// Previous raster, for damage diffing.
    previous: Option<Vec<u8>>,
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
            ring: None,
            previous: None,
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
        first_frame: u64,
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
        embed.set_document_view(std::rc::Rc::new(LiveView {
            options: options.clone(),
            cache: RefCell::new(LiveRenderCache::default()),
        }));

        let before = fingerprint(&embed)?;
        let mut resolve_external = |src: &str| {
            document_dir
                .as_deref()
                .and_then(|dir| read_relative(dir, src))
        };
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
            frame_seq: FrameSeq::new(first_frame).unwrap_or(FrameSeq::FIRST),
            script_errors: report.errors,
            ring: None,
            previous: None,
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
        let before = fingerprint(&self.embed)?;
        let value = self.evaluate(expr)?;
        // WHATWG HTML §4.12.1: a script element inserted by an event handler is
        // prepared after the handler returns, so the runtime must drain the
        // pending-script list here (input paths run in the child, not through
        // a document load).
        if let Ok(report) = self.embed.drain_dynamic_scripts() {
            self.script_errors.extend(report.errors);
        }
        let after = fingerprint(&self.embed)?;
        Ok((value, before.delta(after)))
    }

    /// Hit-tests a viewport point, returning the element under it.
    ///
    /// Adds the document scroll to a viewport point.
    ///
    /// The runtime's hit testing is content-space today (no scroll offset), so
    /// a caller's client coordinates are translated before it runs.
    fn content_point(&self, x: f32, y: f32) -> ((f32, f32), (f32, f32)) {
        let (sx, sy) = self
            .embed
            .document()
            .map_or((0, 0), |document| document.scroll_offset());
        #[allow(clippy::cast_precision_loss)]
        ((x + sx as f32, y + sy as f32), (x, y))
    }

    /// Uses the runtime's own `document.elementFromPoint`, so flat-tree order,
    /// clipping and transforms are the engine's, not a reimplementation.
    ///
    /// # Errors
    /// Returns [`PageError`] when the expression fails.
    pub(crate) fn hit_test(&mut self, x: f32, y: f32) -> Result<Option<HitDescriptor>, PageError> {
        let ((_, _), (vx, vy)) = self.content_point(x, y);
        let json = self.evaluate(&format!(
            "(function(){{function p(a,b){{var e=document.elementFromPoint(a,b);\
             if(!e||e===document.documentElement||e===document.body){{var v=document.elementFromPoint({vx},{vy});if(v)e=v;}}\
             return e;}}\n             var e=p({vx},{vy});if(!e)return '';\
             var a=e.closest('a');\
             if(!a&&document.querySelectorAll){{var ls=document.querySelectorAll('a[href],area[href]');\
             for(var i=0;i<ls.length;i++){{var q=ls[i].getBoundingClientRect();\
             if({vx}>=q.left&&{vx}<=q.right&&{vy}>=q.top&&{vy}<=q.bottom){{a=ls[i];break;}}}}}}\
             var t=a||e;var r=t.getBoundingClientRect();\
             return JSON.stringify({{tag:t.tagName.toLowerCase(),id:t.id||'',href:(a&&a.href)||'',\
             x:r.left,y:r.top,w:r.width,h:r.height}});}})()"
        ))?;
        if json.is_empty() {
            return Ok(None);
        }
        Ok(Some(HitDescriptor {
            tag: json_field(&json, "tag"),
            dom_id: json_field(&json, "id"),
            href: json_field(&json, "href"),
            x: json_number(&json, "x"),
            y: json_number(&json, "y"),
            width: json_number(&json, "w"),
            height: json_number(&json, "h"),
        }))
    }

    /// Lists the document's sequential focus stops in tree order.
    ///
    /// Positive `tabindex` ordering and shadow boundaries are not re-ordered
    /// here; the list is document order, which is what the parent's tree needs.
    ///
    /// # Errors
    /// Returns [`PageError`] when the expression fails.
    pub(crate) fn focusables(&mut self) -> Result<Vec<(u32, String)>, PageError> {
        let listed = self.evaluate(
            "(function(){var out=[];var pos=[];var nodes=document.querySelectorAll(\
             'a[href],button,input,select,textarea,[tabindex]');\
             for(var i=0;i<nodes.length;i++){var n=nodes[i];\
             if(n.disabled||n.hidden)continue;var ti=parseInt(n.getAttribute('tabindex'),10);\
             if(ti<0)continue;var r=n.getBoundingClientRect();\
             if(r.width<=0&&r.height<=0)continue;\
             var d=n.tagName.toLowerCase()+'#'+(n.id||'');\
             if(ti>0){pos.push([ti,i,d]);}else{out.push(d);}}\
             pos.sort(function(a,b){return a[0]-b[0]||a[1]-b[1];});\
             return pos.map(function(x){return x[2];}).concat(out).join('\\n');})()",
        )?;
        let mut stops = Vec::new();
        for description in listed.lines().filter(|line| !line.is_empty()) {
            let local =
                u32::try_from(stops.len()).map_err(|_| PageError::new("focus stop overflow"))?;
            stops.push((local.saturating_add(1), description.to_owned()));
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

    /// Dispatches a pointer event and reports whether the DOM changed.
    ///
    /// `Down` focuses the hit element (and places the caret at the end of a text
    /// control), `Up` with `click_count == 1` also fires `click`. Events are
    /// script-dispatched, so `isTrusted` is false until trusted dispatch is
    /// bridged; focus, caret and activation behaviour are restored explicitly.
    ///
    /// # Errors
    /// Returns [`PageError`] when the expression fails.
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
    ) -> Result<u32, PageError> {
        let action = match pointer {
            PointerKind::Down => "if(e.focus)e.focus();var v=e.value;\
                 if(e.setSelectionRange&&typeof v==='string'){{e.setSelectionRange(v.length,v.length);}}\
                 f('pointerdown');f('mousedown');"
                .to_owned(),
            PointerKind::Up => {
                if click_count >= 1 {
                    "f('pointerup');f('mouseup');f('click');".to_owned()
                } else {
                    "f('pointerup');f('mouseup');".to_owned()
                }
            }
            PointerKind::Move => "f('pointermove');f('mousemove');".to_owned(),
            PointerKind::Wheel => "f('wheel');".to_owned(),
        };
        let ((cx, cy), _client) = self.content_point(x, y);
        let script = format!(
            "(function(){{var before=document.activeElement;\
             function p(a,b){{var e=document.elementFromPoint(a,b);\
             if(!e||e===document.documentElement||e===document.body){{var v=document.elementFromPoint({x},{y});if(v)e=v;}}\
             return e;}}\n             var e=p({cx},{cy});if(!e)return 0;\
             function f(t){{e.dispatchEvent(new MouseEvent(t,{{clientX:{x},clientY:{y},\
             button:{button},bubbles:true,cancelable:true}}));}}\
             {action}return document.activeElement!==before?2:1;}})()"
        );
        let (value, mutations) = self.mutate(&script)?;
        // `value` is 2 when focus moved, which is a visible state change even
        // when no node or attribute changed.
        let mut changed = mutations.saturating_add(u32::from(value == "2"));
        if pointer == PointerKind::Wheel && (dx != 0.0 || dy != 0.0) {
            changed = changed.saturating_add(self.scroll_by(dx, dy)?);
        }
        let _ = value;
        Ok(changed)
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

    /// Dispatches a key transition to the focused element.
    ///
    /// Printable text on a text control is inserted, with `input` fired after.
    ///
    /// # Errors
    /// Returns [`PageError`] when the expression fails.
    pub(crate) fn key(
        &mut self,
        kind: KeyKind,
        name: &str,
        code: &str,
        text: &str,
        modifiers: u8,
        repeat: bool,
    ) -> Result<u32, PageError> {
        let event = if kind == KeyKind::Down {
            "keydown"
        } else {
            "keyup"
        };
        let insert = if kind == KeyKind::Down && !text.is_empty() {
            format!(
                "if(e&&typeof e.value==='string'){{e.value=e.value+{text:?};\
                 e.dispatchEvent(new Event('input',{{bubbles:true}}));}}"
            )
        } else {
            String::new()
        };
        let down = kind == KeyKind::Down;
        let space = name == " ";
        let enter = name == "Enter";
        let script = format!(
            "(function(){{var e=document.activeElement;\
             var ev=new KeyboardEvent({event:?},{{key:{name:?},code:{code:?},\
             modifiers:{modifiers},repeat:{repeat},bubbles:true,cancelable:true}});\
             (e||document).dispatchEvent(ev);{insert}\
             if({down}&&e&&e.click&&({space}||{enter})){{e.click();}}return 1;}})()"
        );
        let (_, mutations) = self.mutate(&script)?;
        Ok(mutations)
    }

    /// Advances an IME composition on the focused text control.
    ///
    /// # Errors
    /// Returns [`PageError`] when the expression fails.
    pub(crate) fn ime(&mut self, ime: ImeKind, text: &str) -> Result<u32, PageError> {
        let script = match ime {
            ImeKind::Preedit => format!(
                "(function(){{var e=document.activeElement;if(!e)return 0;\
                 e.setAttribute('data-ime-preedit',{text:?});\
                 e.dispatchEvent(new CompositionEvent('compositionupdate',\
                 {{data:{text:?},bubbles:true}}));return 1;}})()"
            ),
            ImeKind::Commit => format!(
                "(function(){{var e=document.activeElement;if(!e)return 0;\
                 e.removeAttribute('data-ime-preedit');\
                 if(typeof e.value==='string'){{e.value=e.value+{text:?};\
                 e.dispatchEvent(new Event('input',{{bubbles:true}}));}}\
                 e.dispatchEvent(new CompositionEvent('compositionend',\
                 {{data:{text:?},bubbles:true}}));return 1;}})()"
            ),
            ImeKind::Cancel => "(function(){var e=document.activeElement;                 if(e)e.removeAttribute('data-ime-preedit');return 1;})()"
                .to_owned(),
        };
        let (_, mutations) = self.mutate(&script)?;
        Ok(mutations)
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
        let mut cache = LiveRenderCache::new();
        let (_styles, fragment) = layout_live_document(&document, &options, &mut cache)
            .map_err(|err| PageError::new(err.to_string()))?;
        let focused_slot = document.focused_element();
        let mut out = Vec::new();
        let mut stack: Vec<_> = roots.iter().rev().collect();
        while let Some(node) = stack.pop() {
            if out.len() >= MAX_A11Y_NODES {
                break;
            }
            let slot = slots.get(&node.id).copied();
            let bounds = match slot {
                Some(target) => slot_bounds(&fragment, &document, target)
                    .map_err(|err| PageError::new(err.to_string()))?
                    .unwrap_or((0.0, 0.0, 0.0, 0.0)),
                None => (0.0, 0.0, 0.0, 0.0),
            };
            let dom_id = slot
                .and_then(|target| document.attribute(target, "id").ok().flatten())
                .map(|id| truncate_wire(id, MAX_A11Y_TEXT_BYTES))
                .unwrap_or_default();
            out.push(A11yNode {
                id: node.id,
                role: node.role.name().to_owned(),
                level: node.role.level().unwrap_or(0),
                name: truncate_wire(&node.name, MAX_A11Y_TEXT_BYTES),
                description: truncate_wire(&node.description, MAX_A11Y_TEXT_BYTES),
                dom_id,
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

    /// Re-renders and returns the frame (used by input and eval paths).
    ///
    /// # Errors
    /// Returns [`PageError`] when rasterization fails.
    pub(crate) fn render_now(&mut self) -> Result<Image, PageError> {
        self.render()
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

fn hit_target_node(fragment: &ae_layout::Fragment) -> Option<NodeSlot> {
    if fragment.box_pseudo.is_some() {
        return None;
    }
    if matches!(fragment.kind, ae_layout::FragmentKind::Text) {
        return fragment.node;
    }
    element_border_box(fragment)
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
        let loaded = Page::load(view, NavId::new(1), &url, html, 640, 480, 1000, (0, 0), 1);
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
            stops.first().map(|(_, name)| name.as_str()),
            Some("input#search")
        );
        Ok(())
    }
}

/// One hit-test result.
#[derive(Debug)]
pub(crate) struct HitDescriptor {
    pub(crate) tag: String,
    pub(crate) dom_id: String,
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

/// Reads a string member out of a flat JSON object produced by the page.
///
/// The hit-test script is ours, so a strict parser is overkill; scanning for the
/// key and honouring backslash escapes is enough and stays total.
fn json_field(json: &str, key: &str) -> String {
    let needle = format!("\"{key}\"");
    let Some(start) = json.find(&needle) else {
        return String::new();
    };
    let rest = json.get(start + needle.len()..).unwrap_or("");
    let rest = rest.trim_start().strip_prefix(':').unwrap_or(rest);
    let rest = rest.trim_start().strip_prefix('"').unwrap_or(rest);
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => break,
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Reads a numeric member, defaulting to `0.0`.
fn json_number(json: &str, key: &str) -> f32 {
    let needle = format!("\"{key}\"");
    let Some(start) = json.find(&needle) else {
        return 0.0;
    };
    let rest = json.get(start + needle.len()..).unwrap_or("");
    let rest = rest
        .trim_start()
        .strip_prefix(':')
        .unwrap_or(rest)
        .trim_start();
    let literal: String = rest
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || matches!(ch, '.' | '-' | '+' | 'e' | 'E'))
        .collect();
    literal.parse::<f32>().unwrap_or(0.0)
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
    let mut run: Option<(u32, u32, u32, u32)> = None; // x0, x1, y0, y1
    for y in 0..height {
        let at = usize::try_from(y).unwrap_or(0) * stride;
        let row = width.saturating_mul(4) as usize;
        let (Some(before), Some(after)) = (previous.get(at..at + row), current.get(at..at + row))
        else {
            break;
        };
        let first = before.iter().zip(after).position(|(a, b)| a != b);
        let last = before.iter().zip(after).rposition(|(a, b)| a != b);
        match (first, last) {
            (Some(first), Some(last)) => {
                #[allow(clippy::cast_possible_truncation)]
                let (x0, x1) = ((first / 4) as u32, (last / 4 + 1) as u32);
                run = match run {
                    Some((rx0, rx1, ry0, ry1)) if rx0 == x0 && rx1 == x1 && ry1 + 1 == y => {
                        Some((rx0, rx1, ry0, y))
                    }
                    Some((rx0, rx1, ry0, ry1)) => {
                        rects.push(ae_ipc::shm::Rect {
                            x: rx0,
                            y: ry0,
                            width: rx1 - rx0,
                            height: ry1 - ry0 + 1,
                        });
                        Some((x0, x1, y, y))
                    }
                    None => Some((x0, x1, y, y)),
                };
            }
            _ => {
                if let Some((rx0, rx1, ry0, ry1)) = run.take() {
                    rects.push(ae_ipc::shm::Rect {
                        x: rx0,
                        y: ry0,
                        width: rx1 - rx0,
                        height: ry1 - ry0 + 1,
                    });
                }
            }
        }
        if rects.len() >= ae_ipc::shm::MAX_DAMAGE {
            return union_of(&rects);
        }
    }
    if let Some((rx0, rx1, ry0, ry1)) = run {
        rects.push(ae_ipc::shm::Rect {
            x: rx0,
            y: ry0,
            width: rx1 - rx0,
            height: ry1 - ry0 + 1,
        });
    }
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
