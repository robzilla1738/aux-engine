//! The one engine entry point: `ae_embed`'s asynchronous SDK. Pages run in
//! sandboxed `ae-renderer` processes; this process never parses web content.
//!
//! A frame arrives on its view's own thread and goes straight into that view's
//! Rune surface. Everything else the engine says is queued for the UI thread,
//! which is woken to read it.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ae_embed::async_sdk::{
    AsyncEngine, AsyncStoragePartition, AsyncViewDelegate, AsyncWebView, CrashInfo, DeliveredFrame,
    FramePayload, FrameSink, HostSurface, InputReply, JsValue, LoadEvent, NavigationId,
    NavigationRequest, NewWindowRequest, PageState, PartitionSpec, PendingResult, ScriptWorld,
    SemanticTree, TreeOptions, ViewInput,
};
use ae_embed::{BrowserRuntimeConfig, EmbedError};
use rune::native_surface::{ByteFrame, DirtyByteFrame, Format};
use rune::{ColorInfo, NativeSurface, Waker};

use crate::shell::{Extent, Notice, ViewKey, Views};

/// Something for the UI thread to act on.
#[derive(Debug)]
pub enum Message {
    /// The engine reported something about a view.
    Engine(Notice),
    /// The semantic tree of a view's document, for accessibility.
    Tree(ViewKey, SemanticTree),
}

/// Messages waiting for the UI thread, and the windows to wake for them.
#[derive(Default)]
pub struct Mailbox {
    queue: Mutex<VecDeque<Message>>,
    wakers: Mutex<Vec<Waker>>,
}

impl std::fmt::Debug for Mailbox {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Mailbox").finish_non_exhaustive()
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Mailbox {
    /// Queues `message` and wakes the UI.
    pub fn post(&self, message: Message) {
        locked(&self.queue).push_back(message);
        self.wake();
    }

    /// Wakes every window.
    pub fn wake(&self) {
        for waker in locked(&self.wakers).iter() {
            waker();
        }
    }

    /// Registers a window to wake.
    pub fn add_waker(&self, waker: Waker) {
        locked(&self.wakers).push(waker);
    }

    /// Everything queued so far.
    pub fn take(&self) -> VecDeque<Message> {
        std::mem::take(&mut locked(&self.queue))
    }
}

/// A frame as the engine delivered it, kept for comparisons and captures.
#[derive(Debug, Clone)]
pub struct LastFrame {
    /// Frames delivered to this view so far.
    pub count: u64,
    /// Width in device pixels.
    pub width: u32,
    /// Height in device pixels.
    pub height: u32,
    /// Row stride in bytes.
    pub stride: usize,
    /// RGBA8 pixels.
    pub bytes: Arc<[u8]>,
    /// The engine's sequence number.
    sequence: u64,
}

/// Where one view's pixels go.
#[derive(Debug, Default)]
pub struct PageOutput {
    /// The Rune surface the page is drawn from.
    pub surface: NativeSurface,
    last: Mutex<Option<LastFrame>>,
    problem: Mutex<Option<String>>,
}

impl PageOutput {
    /// The newest frame, if one arrived.
    #[must_use]
    pub fn last(&self) -> Option<LastFrame> {
        locked(&self.last).clone()
    }

    /// Why the newest frame could not be shown, if it could not.
    #[must_use]
    pub fn problem(&self) -> Option<String> {
        locked(&self.problem).clone()
    }

    fn accept(&self, frame: DeliveredFrame) {
        let FramePayload::CpuRgba8 { bytes, stride } = frame.payload else {
            *locked(&self.problem) = Some("the engine sent a GPU frame".to_owned());
            return;
        };
        let mut last = locked(&self.last);
        let count = last.as_ref().map_or(0, |last| last.count) + 1;
        // Damage is relative to the frame before; after a gap the whole frame is new.
        let follows = last
            .as_ref()
            .is_some_and(|last| last.sequence + 1 == frame.sequence);
        let next = LastFrame {
            count,
            width: frame.width,
            height: frame.height,
            stride,
            bytes,
            sequence: frame.sequence,
        };
        let damage = follows.then(|| {
            let damage = frame.damage;
            [[damage.x, damage.y, damage.width, damage.height]]
        });
        let pushed = byte_frame(&next).map_or_else(
            || Err("the engine sent a short frame".to_owned()),
            |bytes| {
                let mut dirty = DirtyByteFrame::new(bytes, Default::default());
                if let Some(damage) = damage {
                    dirty = dirty
                        .with_dirty_rects(damage.to_vec())
                        .with_predecessor_frame_id(count - 1);
                }
                self.surface.push_dirty_bytes(dirty, count)
            },
        );
        *locked(&self.problem) = pushed.err();
        *last = Some(next);
    }
}

/// The frame's rows, tightly packed. The pages the engine paints are opaque.
fn byte_frame(frame: &LastFrame) -> Option<ByteFrame> {
    let row = frame.width as usize * 4;
    let rows = frame.height as usize;
    let mut pixels = Vec::with_capacity(row * rows);
    if frame.stride == row {
        pixels.extend_from_slice(frame.bytes.get(..row * rows)?);
    } else {
        for line in 0..rows {
            let at = line * frame.stride;
            pixels.extend_from_slice(frame.bytes.get(at..at + row)?);
        }
    }
    Some(ByteFrame::new(
        frame.width,
        frame.height,
        Format::Rgbx,
        ColorInfo::default(),
        [pixels, Vec::new()],
    ))
}

#[derive(Debug)]
struct Sink(Arc<PageOutput>);

impl FrameSink for Sink {
    fn on_frame(&self, frame: DeliveredFrame) {
        self.0.accept(frame);
    }
}

/// Queues what the engine says about one view.
#[derive(Debug)]
struct Delegate {
    key: ViewKey,
    mail: Arc<Mailbox>,
}

impl Delegate {
    fn tell(&self, notice: Notice) {
        self.mail.post(Message::Engine(notice));
    }
}

impl AsyncViewDelegate for Delegate {
    fn on_load(&self, _navigation: NavigationId, event: &LoadEvent) {
        self.tell(Notice::Load(self.key, event.clone()));
    }

    fn on_page_state(&self, state: &PageState) {
        self.tell(Notice::Page(self.key, state.clone()));
    }

    fn on_new_window(&self, request: &NewWindowRequest) {
        self.tell(Notice::NewWindow(self.key, request.url.clone()));
    }

    fn on_responsive(&self, responsive: bool) {
        self.tell(Notice::Responsive(self.key, responsive));
    }

    fn on_crash(&self, info: &CrashInfo) {
        self.tell(Notice::Crash(self.key, info.detail.clone()));
    }
}

struct Live {
    view: AsyncWebView,
    output: Arc<PageOutput>,
}

/// The browser runtime, one ephemeral profile and the views of its tabs.
pub struct Engine {
    engine: AsyncEngine,
    partition: AsyncStoragePartition,
    views: BTreeMap<ViewKey, Live>,
    mail: Arc<Mailbox>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Engine")
            .field("views", &self.views.len())
            .finish_non_exhaustive()
    }
}

/// The `ae-renderer` to run: `AUX_RENDERER`, or the one beside this program.
///
/// # Errors
/// Returns a message when neither exists.
pub fn renderer_binary() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("AUX_RENDERER") {
        return Ok(PathBuf::from(path));
    }
    let program = std::env::current_exe().map_err(|error| error.to_string())?;
    program
        .parent()
        .map(|dir| dir.join(format!("ae-renderer{}", std::env::consts::EXE_SUFFIX)))
        .filter(|path| path.is_file())
        .ok_or_else(|| {
            "ae-renderer is not beside aux-rune; build it or set AUX_RENDERER".to_owned()
        })
}

impl Engine {
    /// Starts the runtime.
    ///
    /// # Errors
    /// Returns the engine's reason when it cannot start.
    pub fn start(mail: Arc<Mailbox>) -> Result<Self, String> {
        let mut config = BrowserRuntimeConfig::new(renderer_binary()?);
        config.system_fonts = true;
        let engine = ae_embed::launch_browser(config).map_err(|error| error.to_string())?;
        let partition = engine
            .partition(PartitionSpec::ephemeral("aux-rune"))
            .map_err(|error| error.to_string())?;
        Ok(Self {
            engine,
            partition,
            views: BTreeMap::new(),
            mail,
        })
    }

    /// Where `key`'s pixels go.
    #[must_use]
    pub fn output(&self, key: ViewKey) -> Option<Arc<PageOutput>> {
        self.views.get(&key).map(|live| Arc::clone(&live.output))
    }

    /// The process rendering `key`'s page.
    #[must_use]
    pub fn renderer_pid(&self, key: ViewKey) -> Option<u32> {
        self.views.get(&key)?.view.renderer_os_pid()
    }

    /// Delivers one input event to `key`'s page.
    pub fn send_input(&self, key: ViewKey, input: ViewInput) -> Option<PendingResult<InputReply>> {
        Some(self.views.get(&key)?.view.send_input(input))
    }

    /// Evaluates `source` in `key`'s page, for the journey runner.
    pub fn evaluate(&self, key: ViewKey, source: &str) -> Option<PendingResult<JsValue>> {
        Some(
            self.views
                .get(&key)?
                .view
                .evaluate(ScriptWorld::Main, source),
        )
    }

    fn tree(&self, key: ViewKey) {
        let Some(live) = self.views.get(&key) else {
            return;
        };
        let options = TreeOptions {
            max_nodes: 512,
            outline_only: true,
            since_revision: None,
        };
        let pending = live.view.semantic_tree(options);
        let mail = Arc::clone(&self.mail);
        // The answer takes a turn of the page; the UI thread must not wait for it.
        let _ = std::thread::Builder::new()
            .name("aux-rune-tree".to_owned())
            .spawn(move || {
                if let Ok(tree) = pending.wait() {
                    mail.post(Message::Tree(key, tree));
                }
            });
    }

    /// Ends the runtime and its renderer processes.
    pub fn shutdown(&mut self) {
        self.views.clear();
        let _ = self.engine.shutdown();
    }

    fn with(&self, key: ViewKey, command: impl FnOnce(&AsyncWebView)) {
        if let Some(live) = self.views.get(&key) {
            command(&live.view);
        }
    }
}

/// How an engine error reads to a person.
fn said(error: &EmbedError) -> String {
    error.to_string()
}

impl Views for Engine {
    // The tree arrives as [`Message::Tree`].
    fn read_tree(&mut self, key: ViewKey) {
        self.tree(key);
    }

    fn open(&mut self, key: ViewKey, extent: Extent) -> Result<(), String> {
        let output = Arc::new(PageOutput::default());
        let mail = Arc::clone(&self.mail);
        output.surface.set_waker(Arc::new(move || mail.wake()));
        let delegate = Arc::new(Delegate {
            key,
            mail: Arc::clone(&self.mail),
        });
        let view = self
            .partition
            .create_view(
                HostSurface::Headless {
                    width: extent.width,
                    height: extent.height,
                },
                delegate,
                Arc::new(Sink(Arc::clone(&output))),
            )
            .map_err(|error| said(&error))?;
        self.views.insert(key, Live { view, output });
        self.resize(key, extent);
        Ok(())
    }

    fn close(&mut self, key: ViewKey) {
        if let Some(live) = self.views.remove(&key) {
            let _ = live.view.close();
        }
    }

    // The delegate reports how a navigation goes, so its result is not awaited.
    fn navigate(&mut self, key: ViewKey, url: &str) {
        self.with(key, |view| {
            drop(view.navigate(NavigationRequest::get(url)));
        });
    }

    fn reload(&mut self, key: ViewKey) {
        self.with(key, |view| drop(view.reload()));
    }

    fn back(&mut self, key: ViewKey) {
        self.with(key, |view| drop(view.go_back()));
    }

    fn forward(&mut self, key: ViewKey) {
        self.with(key, |view| drop(view.go_forward()));
    }

    fn stop(&mut self, key: ViewKey) {
        self.with(key, AsyncWebView::stop);
    }

    fn set_visible(&mut self, key: ViewKey, visible: bool) {
        self.with(key, |view| view.set_visible(visible));
    }

    fn resize(&mut self, key: ViewKey, extent: Extent) {
        let (width, height) = extent.pixels();
        self.with(key, |view| {
            let _ = view.resize(width, height, extent.scale);
        });
    }
}
