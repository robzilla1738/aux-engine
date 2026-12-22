#![forbid(unsafe_code)]
//! Multi-process browser runtime implementing [`ae_embed::async_sdk::BrowserDriver`].
//!
//! `ae-browser` is the trusted browser-level broker: it owns one shared
//! [`ae_kernel::BrowserKernel`], one shared [`ae_net::NetworkService`], and a
//! dedicated worker thread (`ae-browser-worker`). It fetches live `https://`
//! documents without parsing untrusted HTML, dispatches document bytes into
//! OS-sandboxed `ae-renderer` children (one process per `(partition, site)`),
//! and streams child-rasterized CPU frames through [`FrameSink`].
//!
//! Spec: Aux Engine SPEC §4.4 and §21 (`HOST-11b`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use ae_base::StoragePartitionId;
use ae_embed::EmbedError;
use ae_embed::async_sdk::{
    ActionResult, AgentAction, AsyncViewDelegate, BrowserDriver, DataKinds, DeliveredFrame,
    DevToolsEndpoint, EngineStats, ExtractedPage, FrameAtomicSnapshot, FramePayload, FrameSink,
    JsValue, NavigationId, NavigationRequest, PageSnapshotBlob, ResultSender, ScriptWorld,
    SemanticTree, SemanticTreeNode, SnapshotOptions, Timestamp, TreeOptions,
};
use ae_embed::sdk::{
    AppearanceConfig, HostSurface, NavigationDecision, PartitionSpec, ReadOptions, ReputationCheck,
    ReputationDecision,
};
use ae_ipc_schema::{KeyKind, NavId, PointerKind, ViewId};
use ae_kernel::{
    BrowserKernel, Extent, IsolatedSession, IsolationMode, NavigationOutcome, SparePolicy, Trace,
};
use ae_net::headers::Headers;
use ae_net::partition::NetworkPartitionKey;
use ae_net::service::{LoadEvent, NetworkService, RequestDescriptor};
use ae_net::ua::UserAgent;
use ae_url::Url;

const DEFAULT_VIEWPORT: (u32, u32) = (1024, 768);
const DEFAULT_SCALE_MILLI: u32 = 1000;
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const NETWORK_TIMEOUT: Duration = Duration::from_secs(30);

/// Configuration for [`BrowserRuntime`].
#[derive(Clone)]
pub struct BrowserRuntimeConfig {
    /// Path to the sandboxed `ae-renderer` executable.
    pub renderer_binary: PathBuf,
    /// Pre-warmed spare renderer policy on the shared [`BrowserKernel`].
    pub spare_policy: SparePolicy,
    /// Optional explicit `rustls` client configuration (defaults to platform trust store).
    pub tls_config: Option<Arc<rustls::ClientConfig>>,
    /// `DevTools` endpoint descriptor reported by `AsyncWebView::devtools_endpoint`.
    pub devtools_endpoint: DevToolsEndpoint,
}

impl std::fmt::Debug for BrowserRuntimeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserRuntimeConfig")
            .field("renderer_binary", &self.renderer_binary)
            .field("spare_policy", &self.spare_policy)
            .field("custom_tls", &self.tls_config.is_some())
            .field("devtools_endpoint", &self.devtools_endpoint)
            .finish()
    }
}

impl BrowserRuntimeConfig {
    /// Uses platform-verified TLS and default spare pooling.
    #[must_use]
    pub fn new(renderer_binary: PathBuf) -> Self {
        Self {
            renderer_binary,
            spare_policy: SparePolicy::default(),
            tls_config: None,
            devtools_endpoint: DevToolsEndpoint::default(),
        }
    }
}

struct PartitionEntry {
    storage_id: StoragePartitionId,
    appearance: AppearanceConfig,
    network_keys: Vec<NetworkPartitionKey>,
}

struct ViewEntry {
    partition_id: u64,
    surface: HostSurface,
    delegate: Arc<dyn AsyncViewDelegate>,
    sink: Arc<dyn FrameSink>,
    extent: Extent,
    session: Option<IsolatedSession>,
    current_site: Option<String>,
    current_url: String,
    current_view: Option<ViewId>,
    current_nav: Option<NavId>,
    os_pid: Option<u32>,
    last_frame: Option<DeliveredFrame>,
    sequence: u64,
}

enum RuntimeCmd {
    CreatePartition {
        id: u64,
    },
    SetAppearance {
        partition_id: u64,
        config: AppearanceConfig,
    },
    ClearData {
        partition_id: u64,
        what: DataKinds,
        reply: mpsc::Sender<Result<(), EmbedError>>,
    },
    CreateView {
        view_id: u64,
        partition_id: u64,
        surface: HostSurface,
        delegate: Arc<dyn AsyncViewDelegate>,
        sink: Arc<dyn FrameSink>,
        reply: mpsc::Sender<Result<(), EmbedError>>,
    },
    Navigate {
        view_id: u64,
        nav_id: NavigationId,
        req: NavigationRequest,
        tx: ResultSender<NavigationId>,
    },
    Evaluate {
        view_id: u64,
        world: ScriptWorld,
        source: String,
        tx: ResultSender<JsValue>,
    },
    Fork {
        source_view_id: u64,
        new_partition_id: u64,
        new_view_id: u64,
        delegate: Arc<dyn AsyncViewDelegate>,
        sink: Arc<dyn FrameSink>,
        tx: ResultSender<(u64, u64)>,
    },
    SerializeState {
        view_id: u64,
        tx: ResultSender<PageSnapshotBlob>,
    },
    RestoreState {
        view_id: u64,
        blob: PageSnapshotBlob,
        tx: ResultSender<()>,
    },
    SemanticTree {
        view_id: u64,
        opts: TreeOptions,
        tx: ResultSender<SemanticTree>,
    },
    ReadPage {
        view_id: u64,
        tx: ResultSender<ExtractedPage>,
    },
    Perform {
        view_id: u64,
        action: AgentAction,
        tx: ResultSender<ActionResult>,
    },
    AtomicSnapshot {
        view_id: u64,
        opts: SnapshotOptions,
        tx: ResultSender<FrameAtomicSnapshot>,
    },
    Resize {
        view_id: u64,
        width: u32,
        height: u32,
        scale: f64,
        reply: mpsc::Sender<Result<(), EmbedError>>,
    },
    CloseView {
        view_id: u64,
        reply: mpsc::Sender<Result<(), EmbedError>>,
    },
    Shutdown(mpsc::Sender<Result<(), EmbedError>>),
}

struct WorkerState {
    kernel: Arc<Mutex<BrowserKernel>>,
    network: NetworkService,
    partitions: BTreeMap<u64, PartitionEntry>,
    views: BTreeMap<u64, ViewEntry>,
    stats: Arc<Mutex<EngineStats>>,
    os_pids: Arc<Mutex<BTreeMap<u64, u32>>>,
    trace: Trace,
}

impl WorkerState {
    fn sync_telemetry(&self) {
        if let Ok(kernel) = self.kernel.lock() {
            let kstats = kernel.stats();
            if let Ok(mut guard) = self.stats.lock() {
                *guard = EngineStats {
                    tabs: kstats.tabs,
                    live_renderers: kstats.live_renderers,
                    idle_spares: kstats.idle_spares,
                    spare_hits: kstats.spare_hits,
                    sync_spawns: kstats.sync_spawns,
                    site_reuses: kstats.site_reuses,
                };
            }
        }
        if let Ok(mut pids) = self.os_pids.lock() {
            pids.clear();
            for (&view_id, view) in &self.views {
                if let Some(pid) = view.os_pid {
                    pids.insert(view_id, pid);
                }
            }
        }
    }

    fn fetch_document(
        &mut self,
        partition_id: u64,
        storage_id: StoragePartitionId,
        req: &NavigationRequest,
    ) -> Result<(String, String), EmbedError> {
        if let Some(html) = &req.html_override {
            return Ok((req.url.clone(), html.clone()));
        }
        let parsed = Url::parse(&req.url)
            .map_err(|err| EmbedError::Response(format!("invalid URL '{}': {err}", req.url)))?;
        match parsed.scheme() {
            "about" => Ok((
                req.url.clone(),
                "<!doctype html><html><body></body></html>".to_owned(),
            )),
            "data" => decode_data_html(&req.url),
            "http" | "https" => {
                let partition = NetworkPartitionKey::from_urls(storage_id, &parsed, &parsed)
                    .ok_or_else(|| EmbedError::Response("URL lacks tuple origin".into()))?;
                if let Some(entry) = self.partitions.get_mut(&partition_id)
                    && !entry.network_keys.contains(&partition)
                {
                    entry.network_keys.push(partition.clone());
                }
                let mut headers = Headers::new();
                for (name, value) in &req.headers {
                    headers
                        .append_str(name, value)
                        .map_err(|err| EmbedError::Response(format!("invalid header: {err}")))?;
                }
                if let Some(referer) = &req.referrer {
                    headers
                        .append_str("referer", referer)
                        .map_err(|err| EmbedError::Response(format!("invalid referer: {err}")))?;
                }
                let mut desc = RequestDescriptor::get(&req.url, partition);
                desc.method.clone_from(&req.method);
                desc.headers = headers;
                if let Some(body) = &req.body {
                    desc.body.clone_from(body);
                }
                desc.is_top_level_navigation = true;
                let (_load_id, rx) = self
                    .network
                    .start(desc)
                    .map_err(|err| EmbedError::Response(format!("network start: {err}")))?;
                let mut final_url = req.url.clone();
                let mut body = Vec::new();
                loop {
                    let event = rx
                        .recv_timeout(NETWORK_TIMEOUT)
                        .map_err(|err| EmbedError::Response(format!("network timeout: {err}")))?;
                    match event {
                        LoadEvent::Redirect { next_url, .. } => final_url = next_url,
                        LoadEvent::Head { head, .. } => final_url = head.url,
                        LoadEvent::Data { chunk, .. } => {
                            if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                                return Err(EmbedError::Response("document exceeds 16 MiB".into()));
                            }
                            body.extend_from_slice(&chunk);
                        }
                        LoadEvent::End { .. } => break,
                        LoadEvent::Failed { error, .. } => {
                            return Err(EmbedError::Response(format!(
                                "network load failed: {error}"
                            )));
                        }
                    }
                }
                let html = String::from_utf8_lossy(&body).into_owned();
                Ok((final_url, html))
            }
            other => Err(EmbedError::Response(format!(
                "unsupported URL scheme '{other}'"
            ))),
        }
    }

    fn navigate_view(
        &mut self,
        view_id: u64,
        nav_id: NavigationId,
        req: &NavigationRequest,
    ) -> Result<NavigationId, EmbedError> {
        let (partition_id, storage_id, delegate) = {
            let view = self
                .views
                .get(&view_id)
                .ok_or_else(|| EmbedError::Response(format!("unknown view {view_id}")))?;
            let part = self
                .partitions
                .get(&view.partition_id)
                .ok_or_else(|| EmbedError::Response("unknown partition".into()))?;
            (
                view.partition_id,
                part.storage_id,
                Arc::clone(&view.delegate),
            )
        };
        if delegate.on_url_reputation(&ReputationCheck {
            url: req.url.clone(),
        }) == ReputationDecision::Block
        {
            return Err(EmbedError::Response(
                "navigation blocked by reputation hook".into(),
            ));
        }
        if delegate.on_navigation(&req.url) == NavigationDecision::Cancel {
            return Err(EmbedError::Response(
                "navigation cancelled by delegate".into(),
            ));
        }

        let (final_url, html) = self.fetch_document(partition_id, storage_id, req)?;
        let site_token = site_key_string(&final_url);

        let needs_new_session = self.views.get(&view_id).is_some_and(|view| {
            view.session.is_none() || view.current_site.as_deref() != Some(site_token.as_str())
        });
        if needs_new_session {
            let old = self
                .views
                .get_mut(&view_id)
                .and_then(|view| view.session.take());
            if let Some(old_session) = old {
                let _ = old_session.shutdown();
            }
            let session = IsolatedSession::with_browser_kernel(
                Arc::clone(&self.kernel),
                storage_id,
                &final_url,
                IsolationMode::Site,
            )
            .map_err(|err| EmbedError::Response(format!("spawn/assign renderer: {err}")))?;
            if let Some(view) = self.views.get_mut(&view_id) {
                view.session = Some(session);
                view.current_site = Some(site_token);
            }
        }

        let delivered = {
            let view = self
                .views
                .get_mut(&view_id)
                .ok_or_else(|| EmbedError::Response(format!("unknown view {view_id}")))?;
            let session = view
                .session
                .as_mut()
                .ok_or_else(|| EmbedError::Response("view missing renderer session".into()))?;
            session.set_extent(view.extent);
            let root = session.root_frame();
            let outcome = session
                .load_in_frame(root, &final_url, &html, &mut self.trace)
                .map_err(|err| EmbedError::Response(format!("renderer load failed: {err}")))?;
            let _ = session.note_presented(&outcome, &mut self.trace);
            view.current_url.clone_from(&final_url);
            view.current_view = Some(outcome.view);
            view.current_nav = Some(outcome.nav);
            view.os_pid = outcome.os_process_id;
            emit_cpu_frame(view_id, view, &outcome)
        };
        if let Some(frame) = delivered
            && let Some(view) = self.views.get(&view_id)
        {
            view.sink.on_frame(frame);
        }
        self.sync_telemetry();
        Ok(nav_id)
    }

    fn eval_in_view(
        &mut self,
        view_id: u64,
        world: &ScriptWorld,
        source: &str,
    ) -> Result<JsValue, EmbedError> {
        let script = match world {
            ScriptWorld::Main => source,
            ScriptWorld::Isolated(_) => {
                return Err(EmbedError::Response(
                    "isolated script worlds require renderer world table support".into(),
                ));
            }
        };
        let view = self
            .views
            .get_mut(&view_id)
            .ok_or_else(|| EmbedError::Response(format!("unknown view {view_id}")))?;
        let (child_view, child_nav) = view
            .current_view
            .zip(view.current_nav)
            .ok_or_else(|| EmbedError::Response("view has no committed document".into()))?;
        let session = view
            .session
            .as_mut()
            .ok_or_else(|| EmbedError::Response("view has no active renderer".into()))?;
        let root = session.root_frame();
        let outcome = session
            .eval_in_frame(root, child_view, child_nav, script, &mut self.trace)
            .map_err(|err| EmbedError::Response(format!("eval failed: {err}")))?;
        Ok(JsValue::from_renderer_string(outcome.value))
    }

    fn capture_snapshot(&mut self, view_id: u64) -> Result<PageSnapshotBlob, EmbedError> {
        let url = self
            .views
            .get(&view_id)
            .ok_or_else(|| EmbedError::Response(format!("unknown view {view_id}")))?
            .current_url
            .clone();
        let html = self
            .eval_in_view(
                view_id,
                &ScriptWorld::Main,
                "document.documentElement ? document.documentElement.outerHTML : ''",
            )?
            .as_display_string();
        PageSnapshotBlob::encode(&url, &html)
    }

    fn capture_semantic_tree(
        &mut self,
        view_id: u64,
        opts: TreeOptions,
    ) -> Result<SemanticTree, EmbedError> {
        let view = self
            .views
            .get_mut(&view_id)
            .ok_or_else(|| EmbedError::Response(format!("unknown view {view_id}")))?;
        let (child_view, child_nav) = view
            .current_view
            .zip(view.current_nav)
            .ok_or_else(|| EmbedError::Response("view has no committed document".into()))?;
        let session = view
            .session
            .as_mut()
            .ok_or_else(|| EmbedError::Response("view has no active renderer".into()))?;
        let raw = session
            .accessibility_in_frame(session.root_frame(), child_view, child_nav, &mut self.trace)
            .map_err(|err| EmbedError::Response(format!("accessibility failed: {err}")))?;
        let nodes = raw
            .into_iter()
            .filter(|node| !opts.outline_only || is_outline_role(&node.role))
            .take(opts.max_nodes)
            .map(|node| SemanticTreeNode {
                value: node.description,
                focusable: node.focused || is_focusable_role(&node.role),
                role: node.role,
                name: node.name,
                x: node.x,
                y: node.y,
                width: node.width,
                height: node.height,
            })
            .collect();
        Ok(SemanticTree {
            revision: view.sequence,
            nodes,
        })
    }

    fn extract_page(&mut self, view_id: u64) -> Result<ExtractedPage, EmbedError> {
        let title = self
            .eval_in_view(view_id, &ScriptWorld::Main, "document.title || ''")?
            .as_display_string();
        let view = self
            .views
            .get_mut(&view_id)
            .ok_or_else(|| EmbedError::Response(format!("unknown view {view_id}")))?;
        let (child_view, child_nav) = view
            .current_view
            .zip(view.current_nav)
            .ok_or_else(|| EmbedError::Response("view has no committed document".into()))?;
        let url = view.current_url.clone();
        let session = view
            .session
            .as_mut()
            .ok_or_else(|| EmbedError::Response("view has no active renderer".into()))?;
        let text = session
            .visible_text_in_frame(session.root_frame(), child_view, child_nav, &mut self.trace)
            .map_err(|err| EmbedError::Response(format!("visible_text failed: {err}")))?;
        Ok(ExtractedPage { url, title, text })
    }

    fn perform_action(
        &mut self,
        view_id: u64,
        action: AgentAction,
    ) -> Result<ActionResult, EmbedError> {
        let view = self
            .views
            .get_mut(&view_id)
            .ok_or_else(|| EmbedError::Response(format!("unknown view {view_id}")))?;
        let (child_view, child_nav) = view
            .current_view
            .zip(view.current_nav)
            .ok_or_else(|| EmbedError::Response("view has no committed document".into()))?;
        let url = view.current_url.clone();
        let session = view
            .session
            .as_mut()
            .ok_or_else(|| EmbedError::Response("view has no active renderer".into()))?;
        let root = session.root_frame();
        let (dom_changed, summary) = match action {
            AgentAction::Click { x, y } => {
                let down = session
                    .pointer_in_frame(
                        root,
                        child_view,
                        child_nav,
                        PointerKind::Down,
                        x,
                        y,
                        0.0,
                        0.0,
                        0,
                        1,
                        0,
                        &mut self.trace,
                    )
                    .map_err(|err| EmbedError::Response(format!("pointer down: {err}")))?;
                let up = session
                    .pointer_in_frame(
                        root,
                        child_view,
                        child_nav,
                        PointerKind::Up,
                        x,
                        y,
                        0.0,
                        0.0,
                        0,
                        1,
                        0,
                        &mut self.trace,
                    )
                    .map_err(|err| EmbedError::Response(format!("pointer up: {err}")))?;
                (
                    down.changed || up.changed,
                    format!("click ({x:.1}, {y:.1})"),
                )
            }
            AgentAction::TypeText { text } => {
                let res = session
                    .key_in_frame(
                        root,
                        child_view,
                        child_nav,
                        KeyKind::Down,
                        &text,
                        "",
                        &text,
                        0,
                        false,
                        &mut self.trace,
                    )
                    .map_err(|err| EmbedError::Response(format!("key input: {err}")))?;
                (res.changed, format!("typed {} chars", text.chars().count()))
            }
            AgentAction::Scroll { dx, dy } => {
                let outcome = session
                    .scroll_frame(root, dx, dy, &mut self.trace)
                    .map_err(|err| EmbedError::Response(format!("scroll: {err}")))?;
                if let Some(frame) = emit_cpu_frame(view_id, view, &outcome) {
                    view.sink.on_frame(frame);
                }
                (false, format!("scrolled ({dx}, {dy})"))
            }
            AgentAction::WaitIdle => (false, "idle".to_owned()),
        };
        Ok(ActionResult {
            ok: true,
            url,
            dom_changed,
            summary,
        })
    }

    fn close_view(&mut self, view_id: u64) {
        if let Some(mut view) = self.views.remove(&view_id)
            && let Some(session) = view.session.take()
        {
            let _ = session.shutdown();
        }
        self.sync_telemetry();
    }

    fn fork_view(
        &mut self,
        source_view_id: u64,
        new_partition_id: u64,
        new_view_id: u64,
        delegate: Arc<dyn AsyncViewDelegate>,
        sink: Arc<dyn FrameSink>,
    ) -> Result<(u64, u64), EmbedError> {
        let blob = self.capture_snapshot(source_view_id)?;
        let (url, html) = blob.decode()?;
        let surface = self
            .views
            .get(&source_view_id)
            .ok_or_else(|| EmbedError::Response("source view missing".into()))?
            .surface
            .clone();
        let extent = self.views.get(&source_view_id).map_or(
            Extent::new(DEFAULT_VIEWPORT.0, DEFAULT_VIEWPORT.1, DEFAULT_SCALE_MILLI),
            |v| v.extent,
        );
        self.partitions.insert(
            new_partition_id,
            PartitionEntry {
                storage_id: StoragePartitionId::new(new_partition_id),
                appearance: AppearanceConfig::default(),
                network_keys: Vec::new(),
            },
        );
        self.views.insert(
            new_view_id,
            ViewEntry {
                partition_id: new_partition_id,
                surface,
                delegate,
                sink,
                extent,
                session: None,
                current_site: None,
                current_url: String::new(),
                current_view: None,
                current_nav: None,
                os_pid: None,
                last_frame: None,
                sequence: 0,
            },
        );
        let _ = self.navigate_view(
            new_view_id,
            NavigationId(1),
            &NavigationRequest::html(url, html),
        )?;
        Ok((new_partition_id, new_view_id))
    }

    fn resize_view(
        &mut self,
        view_id: u64,
        width: u32,
        height: u32,
        scale: f64,
    ) -> Result<(), EmbedError> {
        let Some(view) = self.views.get_mut(&view_id) else {
            return Err(EmbedError::Response("unknown view".into()));
        };
        let s = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let milli = (s * 1000.0).round().clamp(1.0, f64::from(u32::MAX)) as u32;
        view.extent = Extent::new(width.max(1), height.max(1), milli);
        if let Some(session) = view.session.as_mut() {
            session.set_extent(view.extent);
        }
        Ok(())
    }

    fn create_view_entry(
        &mut self,
        view_id: u64,
        partition_id: u64,
        surface: HostSurface,
        delegate: Arc<dyn AsyncViewDelegate>,
        sink: Arc<dyn FrameSink>,
    ) -> Result<(), EmbedError> {
        if !self.partitions.contains_key(&partition_id) {
            return Err(EmbedError::Response("unknown partition".into()));
        }
        let (w, h) = surface_extent(&surface);
        self.views.insert(
            view_id,
            ViewEntry {
                partition_id,
                surface,
                delegate,
                sink,
                extent: Extent::new(w, h, DEFAULT_SCALE_MILLI),
                session: None,
                current_site: None,
                current_url: String::new(),
                current_view: None,
                current_nav: None,
                os_pid: None,
                last_frame: None,
                sequence: 0,
            },
        );
        self.sync_telemetry();
        Ok(())
    }

    fn capture_atomic_snapshot(
        &mut self,
        view_id: u64,
        opts: SnapshotOptions,
    ) -> Result<FrameAtomicSnapshot, EmbedError> {
        let tree = self.capture_semantic_tree(view_id, TreeOptions::default())?;
        let view = self
            .views
            .get(&view_id)
            .ok_or_else(|| EmbedError::Response("unknown view".into()))?;
        Ok(FrameAtomicSnapshot {
            revision: tree.revision,
            url: view.current_url.clone(),
            tree,
            frame: if opts.include_pixels {
                view.last_frame.clone()
            } else {
                None
            },
        })
    }

    fn clear_partition_data(
        &mut self,
        partition_id: u64,
        what: DataKinds,
    ) -> Result<(), EmbedError> {
        let Some(entry) = self.partitions.get_mut(&partition_id) else {
            return Err(EmbedError::Response("unknown partition".into()));
        };
        if what.contains(DataKinds::COOKIES) || what.contains(DataKinds::CACHE) {
            let keys = std::mem::take(&mut entry.network_keys);
            for key in &keys {
                self.network.clear_partition(key).map_err(|err| {
                    EmbedError::Response(format!("clear network partition: {err}"))
                })?;
            }
        }
        Ok(())
    }

    fn restore_view_state(
        &mut self,
        view_id: u64,
        blob: &PageSnapshotBlob,
    ) -> Result<(), EmbedError> {
        let (url, html) = blob.decode()?;
        self.navigate_view(
            view_id,
            NavigationId(0),
            &NavigationRequest::html(url, html),
        )
        .map(|_| ())
    }

    fn shutdown_all(&mut self) {
        let view_ids: Vec<u64> = self.views.keys().copied().collect();
        for id in view_ids {
            self.close_view(id);
        }
        if let Ok(mut kernel) = self.kernel.lock() {
            let _ = kernel.set_memory_pressure(ae_kernel::MemoryPressure::Critical);
        }
    }

    fn create_partition_entry(&mut self, id: u64) {
        self.partitions.insert(
            id,
            PartitionEntry {
                storage_id: StoragePartitionId::new(id),
                appearance: AppearanceConfig::default(),
                network_keys: Vec::new(),
            },
        );
    }

    fn handle(&mut self, cmd: RuntimeCmd) -> bool {
        match cmd {
            RuntimeCmd::CreatePartition { id } => self.create_partition_entry(id),
            RuntimeCmd::SetAppearance {
                partition_id,
                config,
            } => {
                if let Some(part) = self.partitions.get_mut(&partition_id) {
                    part.appearance = config;
                }
            }
            RuntimeCmd::ClearData {
                partition_id,
                what,
                reply,
            } => {
                let _ = reply.send(self.clear_partition_data(partition_id, what));
            }
            RuntimeCmd::CreateView {
                view_id,
                partition_id,
                surface,
                delegate,
                sink,
                reply,
            } => {
                let _ = reply.send(self.create_view_entry(
                    view_id,
                    partition_id,
                    surface,
                    delegate,
                    sink,
                ));
            }
            RuntimeCmd::Navigate {
                view_id,
                nav_id,
                req,
                tx,
            } => tx.send(self.navigate_view(view_id, nav_id, &req)),
            RuntimeCmd::Evaluate {
                view_id,
                world,
                source,
                tx,
            } => tx.send(self.eval_in_view(view_id, &world, &source)),
            RuntimeCmd::Fork {
                source_view_id,
                new_partition_id,
                new_view_id,
                delegate,
                sink,
                tx,
            } => tx.send(self.fork_view(
                source_view_id,
                new_partition_id,
                new_view_id,
                delegate,
                sink,
            )),
            RuntimeCmd::SerializeState { view_id, tx } => tx.send(self.capture_snapshot(view_id)),
            RuntimeCmd::RestoreState { view_id, blob, tx } => {
                tx.send(self.restore_view_state(view_id, &blob));
            }
            RuntimeCmd::SemanticTree { view_id, opts, tx } => {
                tx.send(self.capture_semantic_tree(view_id, opts));
            }
            RuntimeCmd::ReadPage { view_id, tx } => tx.send(self.extract_page(view_id)),
            RuntimeCmd::Perform {
                view_id,
                action,
                tx,
            } => tx.send(self.perform_action(view_id, action)),
            RuntimeCmd::AtomicSnapshot { view_id, opts, tx } => {
                tx.send(self.capture_atomic_snapshot(view_id, opts));
            }
            RuntimeCmd::Resize {
                view_id,
                width,
                height,
                scale,
                reply,
            } => {
                let _ = reply.send(self.resize_view(view_id, width, height, scale));
            }
            RuntimeCmd::CloseView { view_id, reply } => {
                self.close_view(view_id);
                let _ = reply.send(Ok(()));
            }
            RuntimeCmd::Shutdown(reply) => {
                self.shutdown_all();
                let _ = reply.send(Ok(()));
                return false;
            }
        }
        true
    }
}

fn emit_cpu_frame(
    view_id: u64,
    view: &mut ViewEntry,
    outcome: &NavigationOutcome,
) -> Option<DeliveredFrame> {
    if outcome.pixels.is_empty() || outcome.width == 0 || outcome.height == 0 {
        return None;
    }
    view.sequence = view.sequence.saturating_add(1);
    let stride = usize::try_from(outcome.width)
        .unwrap_or(0)
        .saturating_mul(4);
    let frame = DeliveredFrame {
        view_id,
        sequence: view.sequence,
        width: outcome.width,
        height: outcome.height,
        document_url: view.current_url.clone(),
        payload: FramePayload::CpuRgba8 {
            bytes: Arc::from(outcome.pixels.clone()),
            stride,
        },
    };
    view.last_frame = Some(frame.clone());
    Some(frame)
}

fn surface_extent(surface: &HostSurface) -> (u32, u32) {
    match *surface {
        HostSurface::Headless { width, height } | HostSurface::OffscreenGpu { width, height } => {
            (width.max(1), height.max(1))
        }
        HostSurface::Wayland { .. }
        | HostSurface::MacOS { .. }
        | HostSurface::Windows { .. }
        | HostSurface::Android { .. } => DEFAULT_VIEWPORT,
    }
}

fn site_key_string(raw: &str) -> String {
    Url::parse(raw)
        .ok()
        .and_then(|url| url.as_site_key().map(|s| s.to_string()))
        .unwrap_or_else(|| raw.to_owned())
}

fn is_focusable_role(role: &str) -> bool {
    matches!(
        role,
        "link" | "button" | "textbox" | "checkbox" | "radio" | "combobox"
    )
}

fn decode_data_html(raw: &str) -> Result<(String, String), EmbedError> {
    let Some((_, rest)) = raw.split_once(',') else {
        return Err(EmbedError::Response("malformed data URL".into()));
    };
    Ok((raw.to_owned(), rest.to_owned()))
}

fn is_outline_role(role: &str) -> bool {
    matches!(
        role,
        "heading" | "link" | "button" | "textbox" | "main" | "navigation" | "dialog"
    )
}

/// Real multi-process [`BrowserDriver`] over `BrowserKernel` + `NetworkService`.
pub struct BrowserRuntime {
    tx: Mutex<Option<mpsc::Sender<RuntimeCmd>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    stats: Arc<Mutex<EngineStats>>,
    os_pids: Arc<Mutex<BTreeMap<u64, u32>>>,
    devtools: DevToolsEndpoint,
    next_partition: AtomicU64,
    next_view: AtomicU64,
    next_nav: AtomicU64,
}

impl std::fmt::Debug for BrowserRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserRuntime")
            .field("stats", &self.stats())
            .field("devtools", &self.devtools)
            .finish_non_exhaustive()
    }
}

impl BrowserRuntime {
    /// Launches the shared `BrowserKernel`, `NetworkService`, and worker thread.
    ///
    /// # Errors
    /// Returns [`EmbedError::Response`] if TLS or the worker thread cannot start.
    pub fn start(config: BrowserRuntimeConfig) -> Result<Arc<Self>, EmbedError> {
        let mut raw_kernel = BrowserKernel::new(config.renderer_binary);
        let _ = raw_kernel.set_spare_policy(config.spare_policy);
        let kernel = Arc::new(Mutex::new(raw_kernel));
        let platform = if cfg!(target_os = "macos") {
            ae_net::ua::Platform::MacOs
        } else if cfg!(target_os = "windows") {
            ae_net::ua::Platform::Windows
        } else {
            ae_net::ua::Platform::Linux
        };
        let ua = UserAgent::chromium_compatible(platform, 140);
        let network = match config.tls_config {
            Some(tls) => NetworkService::new(ua, tls),
            None => NetworkService::with_platform_tls(ua),
        }
        .map_err(|err| EmbedError::Response(format!("start network service: {err}")))?;

        let stats = Arc::new(Mutex::new(EngineStats::default()));
        let os_pids = Arc::new(Mutex::new(BTreeMap::new()));
        let (tx, rx) = mpsc::channel::<RuntimeCmd>();
        let worker_stats = Arc::clone(&stats);
        let worker_pids = Arc::clone(&os_pids);
        let worker = std::thread::Builder::new()
            .name("ae-browser-worker".to_owned())
            .spawn(move || {
                let mut runtime = WorkerState {
                    kernel,
                    network,
                    partitions: BTreeMap::new(),
                    views: BTreeMap::new(),
                    stats: worker_stats,
                    os_pids: worker_pids,
                    trace: Trace::sink(),
                };
                while let Ok(cmd) = rx.recv() {
                    if !runtime.handle(cmd) {
                        break;
                    }
                }
                if let Ok(kernel) = Arc::try_unwrap(runtime.kernel)
                    && let Ok(inner) = kernel.into_inner()
                {
                    inner.shutdown();
                }
            })
            .map_err(|err| EmbedError::Response(format!("spawn browser worker: {err}")))?;

        Ok(Arc::new(Self {
            tx: Mutex::new(Some(tx)),
            worker: Mutex::new(Some(worker)),
            stats,
            os_pids,
            devtools: config.devtools_endpoint,
            next_partition: AtomicU64::new(1),
            next_view: AtomicU64::new(1),
            next_nav: AtomicU64::new(1),
        }))
    }

    fn send(&self, cmd: RuntimeCmd) -> Result<(), EmbedError> {
        let guard = self
            .tx
            .lock()
            .map_err(|_| EmbedError::Response("browser runtime lock poisoned".into()))?;
        let Some(tx) = guard.as_ref() else {
            return Err(EmbedError::Response("browser runtime shut down".into()));
        };
        tx.send(cmd)
            .map_err(|_| EmbedError::Response("browser worker exited".into()))
    }
}

impl BrowserDriver for BrowserRuntime {
    fn create_partition(&self, _spec: &PartitionSpec) -> Result<u64, EmbedError> {
        let id = self.next_partition.fetch_add(1, Ordering::Relaxed);
        self.send(RuntimeCmd::CreatePartition { id })?;
        Ok(id)
    }

    fn set_appearance(&self, partition_id: u64, config: AppearanceConfig) {
        let _ = self.send(RuntimeCmd::SetAppearance {
            partition_id,
            config,
        });
    }

    fn clear_data(
        &self,
        partition_id: u64,
        what: DataKinds,
        _since: Timestamp,
    ) -> Result<(), EmbedError> {
        let (reply, rx) = mpsc::channel();
        self.send(RuntimeCmd::ClearData {
            partition_id,
            what,
            reply,
        })?;
        rx.recv()
            .map_err(|_| EmbedError::Response("browser worker dropped clear_data".into()))?
    }

    fn create_view(
        &self,
        partition_id: u64,
        surface: HostSurface,
        delegate: Arc<dyn AsyncViewDelegate>,
        sink: Arc<dyn FrameSink>,
    ) -> Result<u64, EmbedError> {
        let view_id = self.next_view.fetch_add(1, Ordering::Relaxed);
        let (reply, rx) = mpsc::channel();
        self.send(RuntimeCmd::CreateView {
            view_id,
            partition_id,
            surface,
            delegate,
            sink,
            reply,
        })?;
        rx.recv()
            .map_err(|_| EmbedError::Response("browser worker dropped create_view".into()))??;
        Ok(view_id)
    }

    fn navigate(&self, view_id: u64, req: NavigationRequest, tx: ResultSender<NavigationId>) {
        let nav_id = NavigationId(self.next_nav.fetch_add(1, Ordering::Relaxed));
        let _ = self.send(RuntimeCmd::Navigate {
            view_id,
            nav_id,
            req,
            tx,
        });
    }

    fn evaluate(
        &self,
        view_id: u64,
        world: ScriptWorld,
        source: String,
        tx: ResultSender<JsValue>,
    ) {
        let _ = self.send(RuntimeCmd::Evaluate {
            view_id,
            world,
            source,
            tx,
        });
    }

    fn fork_ephemeral(
        &self,
        view_id: u64,
        delegate: Arc<dyn AsyncViewDelegate>,
        sink: Arc<dyn FrameSink>,
        tx: ResultSender<(u64, u64)>,
    ) {
        let new_partition_id = self.next_partition.fetch_add(1, Ordering::Relaxed);
        let new_view_id = self.next_view.fetch_add(1, Ordering::Relaxed);
        let _ = self.send(RuntimeCmd::Fork {
            source_view_id: view_id,
            new_partition_id,
            new_view_id,
            delegate,
            sink,
            tx,
        });
    }

    fn serialize_state(&self, view_id: u64, tx: ResultSender<PageSnapshotBlob>) {
        let _ = self.send(RuntimeCmd::SerializeState { view_id, tx });
    }

    fn restore_state(&self, view_id: u64, blob: PageSnapshotBlob, tx: ResultSender<()>) {
        let _ = self.send(RuntimeCmd::RestoreState { view_id, blob, tx });
    }

    fn semantic_tree(&self, view_id: u64, opts: TreeOptions, tx: ResultSender<SemanticTree>) {
        let _ = self.send(RuntimeCmd::SemanticTree { view_id, opts, tx });
    }

    fn read_page(&self, view_id: u64, _opts: ReadOptions, tx: ResultSender<ExtractedPage>) {
        let _ = self.send(RuntimeCmd::ReadPage { view_id, tx });
    }

    fn perform(&self, view_id: u64, action: AgentAction, tx: ResultSender<ActionResult>) {
        let _ = self.send(RuntimeCmd::Perform {
            view_id,
            action,
            tx,
        });
    }

    fn atomic_snapshot(
        &self,
        view_id: u64,
        opts: SnapshotOptions,
        tx: ResultSender<FrameAtomicSnapshot>,
    ) {
        let _ = self.send(RuntimeCmd::AtomicSnapshot { view_id, opts, tx });
    }

    fn resize(&self, view_id: u64, width: u32, height: u32, scale: f64) -> Result<(), EmbedError> {
        let (reply, rx) = mpsc::channel();
        self.send(RuntimeCmd::Resize {
            view_id,
            width,
            height,
            scale,
            reply,
        })?;
        rx.recv()
            .map_err(|_| EmbedError::Response("browser worker dropped resize".into()))?
    }

    fn renderer_os_pid(&self, view_id: u64) -> Option<u32> {
        self.os_pids
            .lock()
            .ok()
            .and_then(|pids| pids.get(&view_id).copied())
    }

    fn devtools_endpoint(&self, _view_id: u64) -> DevToolsEndpoint {
        self.devtools.clone()
    }

    fn stats(&self) -> EngineStats {
        self.stats.lock().map(|s| *s).unwrap_or_default()
    }

    fn close_view(&self, view_id: u64) -> Result<(), EmbedError> {
        let (reply, rx) = mpsc::channel();
        self.send(RuntimeCmd::CloseView { view_id, reply })?;
        rx.recv()
            .map_err(|_| EmbedError::Response("browser worker dropped close_view".into()))?
    }

    fn shutdown(&self) -> Result<(), EmbedError> {
        let sender = self
            .tx
            .lock()
            .map_err(|_| EmbedError::Response("browser runtime lock poisoned".into()))?
            .take();
        if let Some(tx) = sender {
            let (reply, rx) = mpsc::channel();
            let _ = tx.send(RuntimeCmd::Shutdown(reply));
            let _ = rx.recv();
        }
        if let Some(handle) = self
            .worker
            .lock()
            .map_err(|_| EmbedError::Response("browser worker lock poisoned".into()))?
            .take()
        {
            let _ = handle.join();
        }
        Ok(())
    }
}

impl Drop for BrowserRuntime {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
