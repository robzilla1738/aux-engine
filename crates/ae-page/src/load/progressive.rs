//! Non-blocking progressive navigation and prioritized background subresource
//! loading keyed by [`ae_embed::navigation::NavigationToken`].
//!
//! Spec: WHATWG HTML §7.4.2 (navigating across documents), §13.2.5 (speculative
//! resource prefetch), §4.12.1 (parser-blocking/deferred/module script loading),
//! and CSS Fonts 4 §4.1 (`font-display: swap` progressive fallback).
//!
//! # Two-Phase Pipeline (Zero Window-Thread Network/Decode Blocking)
//! 1. **Critical path (off the window thread)**: fetches the main HTML
//!    document, discovers and fetches critical `<link rel="stylesheet">` (+ `@import`)
//!    into [`SharedSubresourceCache`], and preloads `<script src>` + static ES
//!    module dependencies into `preloaded_scripts`. Emits
//!    [`ProgressiveEvent::CriticalReady`] immediately once the critical path
//!    completes — **without waiting for slow `<img>`, delayed `@font-face`, or
//!    offscreen non-critical resources**.
//! 2. **Progressive subresources (continuing off the window thread)**: fetches
//!    prioritized visible `<img>`, `@font-face`, and CSS `url()` assets with
//!    URL deduplication, bounded queues, and off-thread image decoding. Each
//!    arrival emits [`ProgressiveEvent::ResourceReady`] with a targeted
//!    [`ResourceInvalidation`] and invokes the optional `wake` callback so the
//!    headed window repaints only affected content and never burns polling CPU.
//!
//! Cancelling or dropping the [`ProgressiveNavigation`] handle aborts pending
//! background work immediately; every event carries `token` so stale
//! generations are rejected cleanly.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use ae_base::NodeSlot;
use ae_css::{ComponentValue, Stylesheet, Token};
use ae_dom::Document;
use ae_embed::navigation::{
    NavigationFailure, NavigationMethod, NavigationStage, NavigationToken, redact_url_for_trace,
};
use ae_net::mime::MimeType;
use ae_net::partition::NetworkPartitionKey;
use ae_url::Url;

use super::net_loader::{
    BatchJob, FetchedDocument, NetworkPolicy, NetworkProfile, SharedSubresourceCache,
    decode_subresource, fetch_document_navigation_with_profile,
    fetch_document_post_navigation_with_profile, names_a_url, parse_http_url, partition_for,
    resolve_reference, script_mime,
};
use super::page_loader::ResourceFailure;

const MAX_CRITICAL_STYLESHEETS: usize = 32;
const MAX_IMPORT_DEPTH: usize = 4;
const MAX_CRITICAL_SCRIPTS: usize = 160;
const MAX_MODULE_DEPTH: usize = 16;
const MAX_PROGRESSIVE_SUBRESOURCES: usize = 256;
const HIGH_PRIORITY_IMAGE_COUNT: usize = 6;
/// Upper bound on Phase-1 critical stylesheet + script prefetching before
/// emitting `CriticalReady` so a slow third-party resource cannot hang first
/// paint across a full `page_deadline`.
const CRITICAL_PHASE_BUDGET: Duration = Duration::from_secs(8);
/// Per-resource ceiling during Phase-1 critical prefetching.
const CRITICAL_RESOURCE_BUDGET: Duration = Duration::from_secs(4);

/// Main-document request issued by [`ProgressiveNavigation::start_with_wake`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgressiveRequest {
    /// Safe, idempotent `GET` navigation.
    Get {
        /// Target HTTP(S) URL.
        url: String,
    },
    /// Non-idempotent `POST` form submission navigation.
    Post {
        /// Target HTTP(S) URL.
        url: String,
        /// Encoded request body bytes.
        body: Vec<u8>,
        /// Request `Content-Type` header value.
        content_type: String,
    },
}

impl ProgressiveRequest {
    /// Target URL of the request.
    #[must_use]
    pub fn url(&self) -> &str {
        match self {
            Self::Get { url } | Self::Post { url, .. } => url,
        }
    }

    /// HTTP method of the request.
    #[must_use]
    pub const fn method(&self) -> NavigationMethod {
        match self {
            Self::Get { .. } => NavigationMethod::Get,
            Self::Post { .. } => NavigationMethod::Post,
        }
    }
}

/// Resource category delivered by a progressive background arrival.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressiveResourceKind {
    /// Raster or vector image (`<img>`, `<picture>`, CSS `background-image`).
    Image,
    /// Webfont referenced by `@font-face`.
    Font,
    /// Late-discovered external stylesheet.
    Stylesheet,
    /// Any other subresource.
    Other,
}

/// Targeted cache invalidation hint for [`crate::render::LiveRenderCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceInvalidation {
    /// Only specific decoded image URLs changed (fonts, glyphs, sheets stay warm).
    ImagesOnly,
    /// A webfont arrived (invalidate assembled `FontSet` + glyph atlas; keep images).
    FontsAndLayout,
    /// A stylesheet arrived (invalidate styles, font set, and `@container` boxes).
    StylesAndLayout,
}

impl ProgressiveResourceKind {
    /// Maps a resource kind onto its minimal targeted invalidation scope.
    #[must_use]
    pub const fn invalidation(self) -> ResourceInvalidation {
        match self {
            Self::Image | Self::Other => ResourceInvalidation::ImagesOnly,
            Self::Font => ResourceInvalidation::FontsAndLayout,
            Self::Stylesheet => ResourceInvalidation::StylesAndLayout,
        }
    }
}

/// Critical-path payload ready for immediate document commit and first usable
/// viewport paint on the window thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CriticalDocumentReady {
    /// Winning navigation correlation token.
    pub token: NavigationToken,
    /// Final URL after any redirects.
    pub final_url: String,
    /// Decoded HTML document text.
    pub html: String,
    /// Final HTTP status code.
    pub status: u16,
    /// Final `Content-Type` header value.
    pub content_type: String,
    /// Ordered redirect hop target URLs followed before reaching `final_url`.
    pub redirect_chain: Vec<String>,
    /// Preloaded external classic scripts and ES module sources keyed by
    /// canonical resolved URL (JS MIME-validated off the window thread).
    pub preloaded_scripts: HashMap<String, String>,
    /// Number of non-critical subresources (`<img>`, `@font-face`, CSS images)
    /// continuing to load in the background after this event.
    pub pending_subresource_count: usize,
}

/// Incremental notification emitted when one or more background subresources
/// finish downloading (and decoding, for images) into [`SharedSubresourceCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceReadyUpdate {
    /// Correlation token of the owning navigation (stale tokens must be ignored).
    pub token: NavigationToken,
    /// Kind of resource that became ready.
    pub kind: ProgressiveResourceKind,
    /// Canonical resolved URLs now available in [`SharedSubresourceCache`].
    pub resolved_urls: Vec<String>,
    /// Minimal cache invalidation scope required before repainting.
    pub invalidation: ResourceInvalidation,
}

/// Non-blocking events streamed from a [`ProgressiveNavigation`] handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgressiveEvent {
    /// Intermediate navigation lifecycle stage (redirect, response, decode).
    Stage {
        /// Correlation token.
        token: NavigationToken,
        /// Lifecycle stage.
        stage: NavigationStage,
        /// Redacted URL safe for `aux-engine/trace@1`.
        url_redacted: String,
    },
    /// HTML + critical stylesheets + critical scripts are ready for immediate
    /// commit and first usable paint.
    CriticalReady(CriticalDocumentReady),
    /// One or more background subresources (`<img>`, `@font-face`, etc.) became
    /// ready in [`SharedSubresourceCache`].
    ResourceReady(ResourceReadyUpdate),
    /// All queued background subresources for this navigation have settled.
    AllComplete {
        /// Correlation token.
        token: NavigationToken,
        /// Count of background subresources loaded successfully.
        loaded_count: usize,
        /// Count of background subresources that failed or timed out.
        failed_count: usize,
    },
    /// Main-document navigation failed with a typed [`NavigationFailure`].
    Failed {
        /// Correlation token.
        token: NavigationToken,
        /// Typed failure reason constructed at the source.
        failure: NavigationFailure,
    },
}

/// Optional wake callback invoked by background workers when new
/// [`ProgressiveEvent`]s are queued (for example waking the macOS runloop).
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ResourcePriority {
    High = 0,
    Normal = 1,
    Low = 2,
}

#[derive(Debug, Clone)]
struct QueuedResource {
    priority: ResourcePriority,
    kind: ProgressiveResourceKind,
    url: String,
}

struct DynamicQueueState {
    pending: VecDeque<QueuedResource>,
    seen: HashSet<String>,
    total_enqueued: usize,
    base_url: Option<Url>,
    partition: Option<NetworkPartitionKey>,
}

/// Cancellable handle to an off-thread progressive navigation.
///
/// Dropping the handle cancels any remaining background fetches immediately.
pub struct ProgressiveNavigation {
    token: NavigationToken,
    rx: mpsc::Receiver<ProgressiveEvent>,
    cancelled: Arc<AtomicBool>,
    complete: Arc<AtomicBool>,
    dynamic_queue: Arc<Mutex<DynamicQueueState>>,
    shared_cache: SharedSubresourceCache,
    policy: NetworkPolicy,
    profile: Option<NetworkProfile>,
    wake: Option<WakeCallback>,
    tx: mpsc::Sender<ProgressiveEvent>,
}

impl std::fmt::Debug for ProgressiveNavigation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgressiveNavigation")
            .field("token", &self.token)
            .field("cancelled", &self.is_cancelled())
            .field("complete", &self.is_complete())
            .finish_non_exhaustive()
    }
}

impl Drop for ProgressiveNavigation {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl ProgressiveNavigation {
    /// Starts a non-blocking two-phase navigation on a background worker thread.
    ///
    /// Pass `wake = None` to poll via [`Self::try_recv`] / [`Self::drain_events`],
    /// or `Some(cb)` to wake the host runloop immediately whenever an event
    /// arrives.
    #[must_use]
    pub fn start_with_wake(
        token: NavigationToken,
        request: ProgressiveRequest,
        shared_cache: SharedSubresourceCache,
        policy: NetworkPolicy,
        wake: Option<WakeCallback>,
    ) -> Self {
        match NetworkProfile::default_profile() {
            Ok(profile) => Self::start_with_profile_and_wake(
                token,
                request,
                shared_cache,
                policy,
                profile.clone(),
                wake,
            ),
            Err(err) => {
                let (tx, rx) = mpsc::channel();
                let cancelled = Arc::new(AtomicBool::new(false));
                let complete = Arc::new(AtomicBool::new(true));
                let dynamic_queue = Arc::new(Mutex::new(DynamicQueueState {
                    pending: VecDeque::new(),
                    seen: HashSet::new(),
                    total_enqueued: 0,
                    base_url: None,
                    partition: None,
                }));
                emit_event(
                    &tx,
                    &cancelled,
                    wake.as_ref(),
                    ProgressiveEvent::Failed {
                        token,
                        failure: err.to_navigation_failure(),
                    },
                );
                Self {
                    token,
                    rx,
                    cancelled,
                    complete,
                    dynamic_queue,
                    shared_cache,
                    policy,
                    profile: None,
                    wake,
                    tx,
                }
            }
        }
    }

    /// Starts a non-blocking two-phase navigation backed by `profile`'s shared
    /// [`ae_net::service::NetworkService`].
    #[must_use]
    pub fn start_with_profile_and_wake(
        token: NavigationToken,
        request: ProgressiveRequest,
        shared_cache: SharedSubresourceCache,
        policy: NetworkPolicy,
        profile: NetworkProfile,
        wake: Option<WakeCallback>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let complete = Arc::new(AtomicBool::new(false));
        let dynamic_queue = Arc::new(Mutex::new(DynamicQueueState {
            pending: VecDeque::new(),
            seen: HashSet::new(),
            total_enqueued: 0,
            base_url: None,
            partition: None,
        }));

        let ctx = ProgressiveWorkerCtx {
            token,
            shared_cache: shared_cache.clone(),
            policy,
            profile: profile.clone(),
            cancelled: Arc::clone(&cancelled),
            complete: Arc::clone(&complete),
            dynamic_queue: Arc::clone(&dynamic_queue),
            tx: tx.clone(),
            wake: wake.clone(),
        };

        thread::spawn(move || {
            run_progressive_navigation(&ctx, &request);
        });

        Self {
            token,
            rx,
            cancelled,
            complete,
            dynamic_queue,
            shared_cache,
            policy,
            profile: Some(profile),
            wake,
            tx,
        }
    }

    /// Navigation correlation token owned by this handle.
    #[must_use]
    pub const fn token(&self) -> NavigationToken {
        self.token
    }

    /// Non-blocking poll for the next [`ProgressiveEvent`].
    #[must_use]
    pub fn try_recv(&self) -> Option<ProgressiveEvent> {
        self.rx.try_recv().ok()
    }

    /// Drains all currently queued [`ProgressiveEvent`]s without blocking.
    #[must_use]
    pub fn drain_events(&self) -> Vec<ProgressiveEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            out.push(ev);
        }
        out
    }

    /// Cancels this navigation immediately. In-flight background workers check
    /// the cancellation flag before every fetch and before emitting any event.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.complete.store(true, Ordering::SeqCst);
    }

    /// Whether this navigation has been cancelled.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Whether this navigation has finished (critical + all background
    /// subresources settled, failed, or cancelled).
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.complete.load(Ordering::Acquire)
    }

    /// Enqueues late-discovered subresources (e.g. JS-inserted `<img>` or
    /// `SharedSubresourceCache::drain_pending_misses()`) for deduplicated
    /// background fetching under the same `token` and cancellation guard.
    ///
    /// Returns the canonical resolved URLs this call accepted (either newly
    /// queued or already queued by an earlier phase), so the caller can track
    /// completion by cache arrival without a wall-clock poll deadline. Every
    /// accepted URL is guaranteed to end in either a ready or failed cache
    /// entry, including resolution and transport failures.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn enqueue_missing(
        &self,
        kind: ProgressiveResourceKind,
        resolved_urls: &[String],
    ) -> Vec<String> {
        if self.is_cancelled() || resolved_urls.is_empty() {
            return Vec::new();
        }
        let (to_fetch, accepted, partition) = {
            let mut guard = self
                .dynamic_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut batch = Vec::new();
            let mut accepted = Vec::new();
            for raw in resolved_urls {
                let resolved = if let Some(base) = &guard.base_url {
                    resolve_reference(base, raw).ok()
                } else {
                    Some(raw.clone())
                };
                let Some(url) = resolved else {
                    continue;
                };
                if url.starts_with("data:") || self.shared_cache.contains(&url) {
                    continue;
                }
                if guard.seen.contains(&url) {
                    accepted.push(url);
                    continue;
                }
                if guard.total_enqueued >= MAX_PROGRESSIVE_SUBRESOURCES {
                    break;
                }
                guard.total_enqueued += 1;
                guard.seen.insert(url.clone());
                accepted.push(url.clone());
                batch.push(QueuedResource {
                    priority: ResourcePriority::High,
                    kind,
                    url,
                });
            }
            (batch, accepted, guard.partition.clone())
        };
        let Some(partition) = partition else {
            // Still in Phase 1; push into `pending` so Phase 2 picks them up.
            if !to_fetch.is_empty() {
                let mut guard = self
                    .dynamic_queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for item in to_fetch {
                    guard.pending.push_front(item);
                }
            }
            return accepted;
        };
        if to_fetch.is_empty() {
            return accepted;
        }

        let Some(profile) = self.profile.clone() else {
            return accepted;
        };
        // Phase 2 already started or finished: fetch this late batch on the
        // profile's single `NetworkService` reactor from one background thread.
        let token = self.token;
        let cache = self.shared_cache.clone();
        let policy = self.policy;
        let cancelled = Arc::clone(&self.cancelled);
        let tx = self.tx.clone();
        let wake = self.wake.clone();
        thread::spawn(move || {
            let deadline = Instant::now() + policy.page_deadline;
            let items_by_url: HashMap<String, ProgressiveResourceKind> = to_fetch
                .iter()
                .map(|item| (item.url.clone(), item.kind))
                .collect();
            let jobs: Vec<BatchJob> = to_fetch
                .into_iter()
                .map(|item| BatchJob {
                    key: item.url,
                    module_depth: None,
                })
                .collect();
            let _ = profile.execute_batch(
                &partition,
                jobs,
                super::net_loader::BatchConfig {
                    max_in_flight: policy.workers().min(6),
                    resource_timeout: policy.resource_timeout,
                    page_deadline: deadline,
                    cancelled: Some(&cancelled),
                },
                |job, outcome| {
                    let kind = items_by_url
                        .get(&job.key)
                        .copied()
                        .unwrap_or(ProgressiveResourceKind::Other);
                    record_noncritical_outcome(kind, &job.key, outcome, &cache);
                    if let Some(kind) = settled_kind(kind, outcome) {
                        emit_event(
                            &tx,
                            &cancelled,
                            wake.as_ref(),
                            ProgressiveEvent::ResourceReady(ResourceReadyUpdate {
                                token,
                                kind,
                                resolved_urls: vec![job.key.clone()],
                                invalidation: kind.invalidation(),
                            }),
                        );
                    }
                    Vec::new()
                },
            );
        });
        accepted
    }
}

fn emit_event(
    tx: &mpsc::Sender<ProgressiveEvent>,
    cancelled: &AtomicBool,
    wake: Option<&WakeCallback>,
    event: ProgressiveEvent,
) {
    if cancelled.load(Ordering::Acquire) {
        return;
    }
    if tx.send(event).is_ok()
        && let Some(cb) = wake
    {
        cb();
    }
}

struct ProgressiveWorkerCtx {
    token: NavigationToken,
    shared_cache: SharedSubresourceCache,
    policy: NetworkPolicy,
    profile: NetworkProfile,
    cancelled: Arc<AtomicBool>,
    complete: Arc<AtomicBool>,
    dynamic_queue: Arc<Mutex<DynamicQueueState>>,
    tx: mpsc::Sender<ProgressiveEvent>,
    wake: Option<WakeCallback>,
}

impl ProgressiveWorkerCtx {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn mark_complete(&self) {
        self.complete.store(true, Ordering::SeqCst);
    }

    fn emit(&self, event: ProgressiveEvent) {
        emit_event(&self.tx, &self.cancelled, self.wake.as_ref(), event);
    }
}

fn run_progressive_navigation(ctx: &ProgressiveWorkerCtx, request: &ProgressiveRequest) {
    if ctx.is_cancelled() {
        ctx.mark_complete();
        return;
    }

    let fetched = match fetch_main_document(&ctx.profile, request, ctx.policy.document_timeout) {
        Ok(doc) => doc,
        Err(failure) => {
            ctx.emit(ProgressiveEvent::Failed {
                token: ctx.token,
                failure,
            });
            ctx.mark_complete();
            return;
        }
    };
    if ctx.is_cancelled() {
        ctx.mark_complete();
        return;
    }

    emit_navigation_stages(ctx, request.url(), &fetched);

    let Some((base_url, partition)) = parse_http_url(&fetched.final_url)
        .ok()
        .and_then(|u| partition_for(&ctx.profile, &u).ok().map(|p| (u, p)))
    else {
        emit_critical_only(ctx, fetched, HashMap::new(), 0);
        return;
    };

    let discovered = discover_document_resources(&fetched.html, &base_url);
    let now = Instant::now();
    let page_deadline = now + ctx.policy.page_deadline;
    let critical_deadline = now + ctx.policy.page_deadline.min(CRITICAL_PHASE_BUDGET);
    let mut critical_policy = ctx.policy;
    critical_policy.resource_timeout = ctx.policy.resource_timeout.min(CRITICAL_RESOURCE_BUDGET);
    let (fetched_sheets, preloaded_scripts) = fetch_critical_resources(
        &ctx.profile,
        &discovered.stylesheets,
        &discovered.scripts,
        &discovered.inline_module_imports,
        &base_url,
        &partition,
        &ctx.shared_cache,
        critical_policy,
        critical_deadline,
        &ctx.cancelled,
    );
    if ctx.is_cancelled() {
        ctx.mark_complete();
        return;
    }

    let pending_count = seed_noncritical_queue(
        &discovered,
        &fetched_sheets,
        &base_url,
        &partition,
        &ctx.shared_cache,
        &ctx.dynamic_queue,
    );

    if pending_count == 0 {
        emit_critical_only(ctx, fetched, preloaded_scripts, 0);
        return;
    }

    ctx.emit(ProgressiveEvent::CriticalReady(CriticalDocumentReady {
        token: ctx.token,
        final_url: fetched.final_url,
        html: fetched.html,
        status: fetched.status,
        content_type: fetched.content_type,
        redirect_chain: fetched.redirect_chain,
        preloaded_scripts,
        pending_subresource_count: pending_count,
    }));

    run_background_subresource_pool(ctx, &partition, page_deadline);
}

fn emit_navigation_stages(
    ctx: &ProgressiveWorkerCtx,
    initial_url: &str,
    fetched: &FetchedDocument,
) {
    let mut prev_url = initial_url.to_owned();
    for (idx, hop_url) in fetched.redirect_chain.iter().enumerate() {
        let hop = u8::try_from(idx + 1).unwrap_or(u8::MAX);
        ctx.emit(ProgressiveEvent::Stage {
            token: ctx.token,
            stage: NavigationStage::Redirected {
                from_redacted: redact_url_for_trace(&prev_url),
                to_redacted: redact_url_for_trace(hop_url),
                hop,
            },
            url_redacted: redact_url_for_trace(hop_url),
        });
        prev_url.clone_from(hop_url);
    }
    ctx.emit(ProgressiveEvent::Stage {
        token: ctx.token,
        stage: NavigationStage::ResponseReceived {
            status: fetched.status,
            content_type: Some(fetched.content_type.clone()),
        },
        url_redacted: redact_url_for_trace(&fetched.final_url),
    });
    ctx.emit(ProgressiveEvent::Stage {
        token: ctx.token,
        stage: NavigationStage::ContentDecoded {
            bytes: fetched.html.len(),
        },
        url_redacted: redact_url_for_trace(&fetched.final_url),
    });
}

fn seed_noncritical_queue(
    discovered: &DiscoveredResources,
    fetched_sheets: &[(Url, String)],
    base_url: &Url,
    partition: &NetworkPartitionKey,
    shared_cache: &SharedSubresourceCache,
    dynamic_queue: &Arc<Mutex<DynamicQueueState>>,
) -> usize {
    let mut noncritical = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique =
        |priority: ResourcePriority, kind: ProgressiveResourceKind, url: String| {
            if noncritical.len() < MAX_PROGRESSIVE_SUBRESOURCES
                && !url.starts_with("data:")
                && !shared_cache.contains(&url)
                && seen.insert(url.clone())
            {
                noncritical.push(QueuedResource {
                    priority,
                    kind,
                    url,
                });
            }
        };

    for (priority, kind, url) in &discovered.noncritical {
        push_unique(*priority, *kind, url.clone());
    }
    let sheet_assets =
        discover_stylesheet_subresources(fetched_sheets, &discovered.inline_styles, base_url);
    for url in sheet_assets.fonts {
        push_unique(ResourcePriority::High, ProgressiveResourceKind::Font, url);
    }
    for url in sheet_assets.images {
        push_unique(
            ResourcePriority::Normal,
            ProgressiveResourceKind::Image,
            url,
        );
    }
    noncritical.sort_by_key(|item| item.priority);

    let mut guard = dynamic_queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.base_url = Some(base_url.clone());
    guard.partition = Some(partition.clone());
    guard.seen.extend(seen);
    for item in noncritical {
        guard.pending.push_back(item);
        guard.total_enqueued += 1;
    }
    guard.pending.len()
}

fn run_background_subresource_pool(
    ctx: &ProgressiveWorkerCtx,
    partition: &NetworkPartitionKey,
    page_deadline: Instant,
) {
    let mut loaded_count = 0usize;
    let mut failed_count = 0usize;
    let max_in_flight = ctx.policy.workers().clamp(1, 6);
    while !ctx.is_cancelled() {
        let batch: Vec<QueuedResource> = ctx
            .dynamic_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pending
            .drain(..)
            .collect();
        if batch.is_empty() {
            break;
        }
        let kinds: HashMap<String, ProgressiveResourceKind> = batch
            .iter()
            .map(|item| (item.url.clone(), item.kind))
            .collect();
        let jobs: Vec<BatchJob> = batch
            .into_iter()
            .map(|item| BatchJob {
                key: item.url,
                module_depth: None,
            })
            .collect();
        let _ = ctx.profile.execute_batch(
            partition,
            jobs,
            super::net_loader::BatchConfig {
                max_in_flight,
                resource_timeout: ctx.policy.resource_timeout,
                page_deadline,
                cancelled: Some(&ctx.cancelled),
            },
            |job, outcome| {
                let kind = kinds
                    .get(&job.key)
                    .copied()
                    .unwrap_or(ProgressiveResourceKind::Other);
                if record_noncritical_outcome(kind, &job.key, outcome, &ctx.shared_cache) {
                    loaded_count += 1;
                } else {
                    failed_count += 1;
                }
                if let Some(kind) = settled_kind(kind, outcome) {
                    ctx.emit(ProgressiveEvent::ResourceReady(ResourceReadyUpdate {
                        token: ctx.token,
                        kind,
                        resolved_urls: vec![job.key.clone()],
                        invalidation: kind.invalidation(),
                    }));
                }
                Vec::new()
            },
        );
    }

    ctx.mark_complete();
    ctx.emit(ProgressiveEvent::AllComplete {
        token: ctx.token,
        loaded_count,
        failed_count,
    });
}

fn emit_critical_only(
    ctx: &ProgressiveWorkerCtx,
    fetched: FetchedDocument,
    preloaded_scripts: HashMap<String, String>,
    pending_subresource_count: usize,
) {
    ctx.emit(ProgressiveEvent::CriticalReady(CriticalDocumentReady {
        token: ctx.token,
        final_url: fetched.final_url,
        html: fetched.html,
        status: fetched.status,
        content_type: fetched.content_type,
        redirect_chain: fetched.redirect_chain,
        preloaded_scripts,
        pending_subresource_count,
    }));
    ctx.mark_complete();
    ctx.emit(ProgressiveEvent::AllComplete {
        token: ctx.token,
        loaded_count: 0,
        failed_count: 0,
    });
}

fn fetch_main_document(
    profile: &NetworkProfile,
    request: &ProgressiveRequest,
    budget: Duration,
) -> Result<FetchedDocument, NavigationFailure> {
    match request {
        ProgressiveRequest::Get { url } => {
            fetch_document_navigation_with_profile(profile, url, budget)
        }
        ProgressiveRequest::Post {
            url,
            body,
            content_type,
        } => fetch_document_post_navigation_with_profile(profile, url, body, content_type, budget),
    }
}

fn record_noncritical_outcome(
    kind: ProgressiveResourceKind,
    url: &str,
    outcome: &Result<super::net_loader::ReadyBody, ResourceFailure>,
    cache: &SharedSubresourceCache,
) -> bool {
    match outcome {
        Ok(ready) => {
            if kind == ProgressiveResourceKind::Image
                && let Some((width, height, rgba)) = super::decode_image_bytes(&ready.body)
                && let Ok(img) = ae_raster::scene::Image::new(width, height, rgba)
            {
                cache.insert_decoded_image(url.to_owned(), Arc::new(img));
            }
            cache.insert_ready(
                url.to_owned(),
                ready.content_type.clone(),
                ready.body.clone(),
                ready.final_url.clone(),
            );
            true
        }
        Err(failure) => {
            cache.insert_failed(url.to_owned(), failure.clone());
            false
        }
    }
}

/// What to announce a settled download as, or `None` when nothing on the page
/// waits to hear of it.
///
/// A resource a render asked for late has no kind yet, so a font is recognized
/// by its container signature. A failed font, or a failed late request that
/// may have been one, is announced too: text that is invisible while it
/// downloads takes the fallback font at once (CSS Fonts 4 §4.9).
fn settled_kind(
    kind: ProgressiveResourceKind,
    outcome: &Result<super::net_loader::ReadyBody, ResourceFailure>,
) -> Option<ProgressiveResourceKind> {
    const FONT_SIGNATURES: [&[u8; 4]; 6] = [
        b"wOF2",
        b"wOFF",
        b"\x00\x01\x00\x00",
        b"OTTO",
        b"ttcf",
        b"true",
    ];
    match outcome {
        Ok(ready)
            if kind == ProgressiveResourceKind::Other
                && FONT_SIGNATURES
                    .iter()
                    .any(|signature| ready.body.starts_with(*signature)) =>
        {
            Some(ProgressiveResourceKind::Font)
        }
        Ok(_) => Some(kind),
        Err(_) => matches!(
            kind,
            ProgressiveResourceKind::Font | ProgressiveResourceKind::Other
        )
        .then_some(kind),
    }
}

#[derive(Default)]
struct DiscoveredResources {
    stylesheets: Vec<String>,
    inline_styles: Vec<String>,
    scripts: Vec<String>,
    inline_module_imports: Vec<String>,
    noncritical: Vec<(ResourcePriority, ProgressiveResourceKind, String)>,
}

fn discover_document_resources(html: &str, base_url: &Url) -> DiscoveredResources {
    let mut out = DiscoveredResources::default();
    let Ok(mut doc) = Document::new() else {
        return out;
    };
    if doc.set_document_html(html).is_err() {
        return out;
    }
    let mut eager_images_seen = 0usize;
    let mut stack = vec![doc.root()];
    while let Some(node) = stack.pop() {
        if doc.node_type(node).ok() == Some(1)
            && let Ok(tag) = doc.element_local_name(node)
        {
            match tag {
                "link" => collect_link_element(&doc, node, base_url, &mut out),
                "style" => {
                    if let Ok(css) = doc.text_content(node)
                        && !css.trim().is_empty()
                    {
                        out.inline_styles.push(css);
                    }
                }
                "script" => collect_script_element(&doc, node, base_url, &mut out),
                "img" => {
                    collect_image_element(&doc, node, base_url, &mut eager_images_seen, &mut out);
                }
                "video" => {
                    if let Ok(Some(poster)) = doc.attribute(node, "poster")
                        && let Ok(resolved) = resolve_reference(base_url, poster)
                    {
                        out.noncritical.push((
                            ResourcePriority::Normal,
                            ProgressiveResourceKind::Image,
                            resolved,
                        ));
                    }
                }
                _ => {}
            }
        }
        let mut child_list = Vec::new();
        let mut cursor = doc.first_child(node).ok().flatten();
        while let Some(child) = cursor {
            child_list.push(child);
            cursor = doc.next_sibling(child).ok().flatten();
        }
        for child in child_list.into_iter().rev() {
            stack.push(child);
        }
    }
    out
}

fn collect_link_element(
    doc: &Document,
    node: NodeSlot,
    base_url: &Url,
    out: &mut DiscoveredResources,
) {
    let Ok(Some(rel_raw)) = doc.attribute(node, "rel") else {
        return;
    };
    let Ok(Some(href)) = doc.attribute(node, "href") else {
        return;
    };
    let Ok(resolved) = resolve_reference(base_url, href) else {
        return;
    };
    if resolved.starts_with("data:") {
        return;
    }
    let has_rel = |needle: &str| {
        rel_raw
            .split_ascii_whitespace()
            .any(|tok| tok.eq_ignore_ascii_case(needle))
    };
    if has_rel("stylesheet") && !has_rel("alternate") {
        out.stylesheets.push(resolved);
    } else if has_rel("preload") || has_rel("modulepreload") {
        if has_rel("modulepreload") {
            out.scripts.push(resolved);
            return;
        }
        let as_attr = doc
            .attribute(node, "as")
            .ok()
            .flatten()
            .unwrap_or("")
            .to_ascii_lowercase();
        match as_attr.as_str() {
            "style" => out.stylesheets.push(resolved),
            "script" => out.scripts.push(resolved),
            "font" => out.noncritical.push((
                ResourcePriority::High,
                ProgressiveResourceKind::Font,
                resolved,
            )),
            "image" => out.noncritical.push((
                ResourcePriority::High,
                ProgressiveResourceKind::Image,
                resolved,
            )),
            _ => {}
        }
    }
}

fn collect_script_element(
    doc: &Document,
    node: NodeSlot,
    base_url: &Url,
    out: &mut DiscoveredResources,
) {
    let type_attr = doc
        .attribute(node, "type")
        .ok()
        .flatten()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if let Ok(Some(src)) = doc.attribute(node, "src") {
        let is_exec = type_attr.is_empty()
            || type_attr == "module"
            || MimeType::parse(&type_attr).is_some_and(|m| script_mime(&m));
        if is_exec && let Ok(resolved) = resolve_reference(base_url, src) {
            // Spec: WHATWG HTML §4.12.1.1 — skip slow cross-origin `<script async>`
            // third-party trackers before `CriticalReady`, but preload same-origin
            // `<script async>` app chunks (e.g. Next.js/Vite hydration bundles) so
            // progressive pages hydrate cleanly without stalling on third-party tags.
            if doc.attribute(node, "async").ok().flatten().is_some()
                && !is_same_site(base_url, &resolved)
            {
                return;
            }
            out.scripts.push(resolved);
        }
    } else if type_attr == "module"
        && let Ok(source) = doc.text_content(node)
    {
        for spec in extract_static_module_specifiers(&source) {
            if let Ok(resolved) = resolve_reference(base_url, &spec) {
                out.inline_module_imports.push(resolved);
            }
        }
    }
}

fn collect_image_element(
    doc: &Document,
    node: NodeSlot,
    base_url: &Url,
    eager_images_seen: &mut usize,
    out: &mut DiscoveredResources,
) {
    let Ok(Some(src)) = doc.attribute(node, "src") else {
        return;
    };
    let Ok(resolved) = resolve_reference(base_url, src) else {
        return;
    };
    if resolved.starts_with("data:") {
        return;
    }
    let loading = doc.attribute(node, "loading").ok().flatten().unwrap_or("");
    let fetch_priority = doc
        .attribute(node, "fetchpriority")
        .ok()
        .flatten()
        .unwrap_or("");
    let priority = if fetch_priority.eq_ignore_ascii_case("high") {
        *eager_images_seen += 1;
        ResourcePriority::High
    } else if loading.eq_ignore_ascii_case("lazy") || fetch_priority.eq_ignore_ascii_case("low") {
        ResourcePriority::Low
    } else {
        *eager_images_seen += 1;
        if *eager_images_seen <= HIGH_PRIORITY_IMAGE_COUNT {
            ResourcePriority::High
        } else {
            ResourcePriority::Normal
        }
    };
    out.noncritical
        .push((priority, ProgressiveResourceKind::Image, resolved));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CriticalKind {
    Stylesheet,
    Script,
}

/// Fetches the critical stylesheet and script/module graph on the profile's
/// single [`ae_net::service::NetworkService`] reactor. Independent initial
/// stylesheets and scripts start together, and newly discovered `@import` and
/// ES module edges enter the live wave as soon as their parent arrives.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn fetch_critical_resources(
    profile: &NetworkProfile,
    initial_stylesheets: &[String],
    initial_scripts: &[String],
    inline_module_imports: &[String],
    base_url: &Url,
    partition: &NetworkPartitionKey,
    shared_cache: &SharedSubresourceCache,
    policy: NetworkPolicy,
    page_deadline: Instant,
    cancelled: &AtomicBool,
) -> (Vec<(Url, String)>, HashMap<String, String>) {
    let mut fetched_sheets = Vec::new();
    let mut preloaded = HashMap::new();
    let mut seen_sheets = HashSet::new();
    let mut seen_scripts = HashSet::new();
    let mut meta: HashMap<String, (CriticalKind, usize)> = HashMap::new();
    let mut initial_jobs = Vec::new();
    for url in initial_stylesheets
        .iter()
        .filter(|url| !url.starts_with("data:") && seen_sheets.insert((*url).clone()))
        .take(MAX_CRITICAL_STYLESHEETS)
    {
        meta.insert(url.clone(), (CriticalKind::Stylesheet, 0));
        initial_jobs.push(BatchJob {
            key: url.clone(),
            module_depth: None,
        });
    }
    for url in initial_scripts
        .iter()
        .chain(inline_module_imports.iter())
        .filter(|url| !url.starts_with("data:") && seen_scripts.insert((*url).clone()))
        .take(MAX_CRITICAL_SCRIPTS)
    {
        meta.insert(url.clone(), (CriticalKind::Script, 0));
        initial_jobs.push(BatchJob {
            key: url.clone(),
            module_depth: Some(0),
        });
    }
    if initial_jobs.is_empty() {
        return (fetched_sheets, preloaded);
    }

    let _ = profile.execute_batch(
        partition,
        initial_jobs,
        super::net_loader::BatchConfig {
            max_in_flight: policy.workers().clamp(1, 6),
            resource_timeout: policy.resource_timeout,
            page_deadline,
            cancelled: Some(cancelled),
        },
        |job, outcome| {
            let Some((kind, depth)) = meta.get(&job.key).copied() else {
                return Vec::new();
            };
            let ready = match outcome {
                Ok(ready) => ready,
                Err(failure) => {
                    shared_cache.insert_failed(job.key.clone(), failure.clone());
                    return Vec::new();
                }
            };
            let content_type = ready.content_type.clone();
            let final_url = ready.final_url.clone();
            let base = Url::parse(&final_url).unwrap_or_else(|_| base_url.clone());
            let mut follow_ups = Vec::new();
            match kind {
                CriticalKind::Stylesheet => {
                    let text = decode_subresource(&ready.body, content_type.as_deref());
                    shared_cache.insert_ready(
                        job.key.clone(),
                        content_type,
                        ready.body.clone(),
                        final_url,
                    );
                    if depth < MAX_IMPORT_DEPTH {
                        let parsed = Stylesheet::parse(&text);
                        for imp in &parsed.imports {
                            if seen_sheets.len() >= MAX_CRITICAL_STYLESHEETS {
                                break;
                            }
                            if let Ok(resolved) = resolve_reference(&base, &imp.url)
                                && !resolved.starts_with("data:")
                                && seen_sheets.insert(resolved.clone())
                            {
                                meta.insert(
                                    resolved.clone(),
                                    (CriticalKind::Stylesheet, depth + 1),
                                );
                                follow_ups.push(BatchJob {
                                    key: resolved,
                                    module_depth: None,
                                });
                            }
                        }
                    }
                    fetched_sheets.push((base, text));
                }
                CriticalKind::Script => {
                    let is_js = content_type
                        .as_deref()
                        .and_then(MimeType::parse)
                        .is_some_and(|m| script_mime(&m));
                    if is_js {
                        let text = decode_subresource(&ready.body, content_type.as_deref());
                        shared_cache.insert_ready(
                            job.key.clone(),
                            content_type,
                            ready.body.clone(),
                            final_url,
                        );
                        if depth < MAX_MODULE_DEPTH {
                            for spec in extract_static_module_specifiers(&text) {
                                if seen_scripts.len() >= MAX_CRITICAL_SCRIPTS {
                                    break;
                                }
                                if names_a_url(&spec)
                                    && let Ok(resolved) = resolve_reference(&base, &spec)
                                    && !resolved.starts_with("data:")
                                    && seen_scripts.insert(resolved.clone())
                                {
                                    meta.insert(
                                        resolved.clone(),
                                        (CriticalKind::Script, depth + 1),
                                    );
                                    follow_ups.push(BatchJob {
                                        key: resolved,
                                        module_depth: Some(depth + 1),
                                    });
                                }
                            }
                        }
                        preloaded.insert(job.key.clone(), text);
                    }
                }
            }
            follow_ups
        },
    );
    (fetched_sheets, preloaded)
}

/// Returns `true` when `resolved` shares the same HTTP(S) scheme, effective
/// port, and site (via [`ae_url::Origin::is_same_site`]) as `base`.
///
/// Distinct localhost ports remain cross-site so local slow-tracker tests stay
/// non-blocking. Spec: WHATWG HTML §7.5 (schemefully same-site).
fn is_same_site(base: &Url, resolved: &str) -> bool {
    let Ok(other) = Url::parse(resolved) else {
        return false;
    };
    base.port_or_known_default() == other.port_or_known_default()
        && base.origin().is_same_site(&other.origin())
}

/// Lightweight static ES module `import`/`export ... from "..."` specifier scan
/// used purely for off-thread prefetch discovery (actual module resolution and
/// evaluation still run through `ae-js-vm`).
///
/// Handles both formatted and minified Rollup/Vite/esbuild syntax (multiple
/// statements per line, `import{a}from"./chunk.js"`, `export*from"./b.js"`,
/// and bare side-effect `import"./poly.js"`).
/// Extracts static `import`/`export ... from` and dynamic `import()` specifiers
/// from one ES module source in source order, ignoring strings and comments.
///
/// Used by the critical-path preloader and the shell fallback loader to
/// prefetch a complete module graph in parallel before executing entry scripts.
#[must_use]
pub fn extract_static_module_specifiers(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut specs = Vec::new();
    let mut i = 0usize;
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    while i < len {
        let b = bytes[i];
        // Skip string literals so `from "..."` inside strings is not misread.
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        // Skip `//` and `/* ... */` comments.
        if b == b'/' && i + 1 < len {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(len);
                continue;
            }
        }
        let prev_is_ident = i > 0 && is_ident(bytes[i - 1]);
        let matched_kw = if !prev_is_ident && bytes[i..].starts_with(b"from") {
            let after = i + 4;
            if after < len && is_ident(bytes[after]) {
                None
            } else {
                Some(after)
            }
        } else if !prev_is_ident && bytes[i..].starts_with(b"import") {
            let after = i + 6;
            if after < len && is_ident(bytes[after]) {
                None
            } else {
                Some(after)
            }
        } else {
            None
        };
        if let Some(mut j) = matched_kw {
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < len && (bytes[j] == b'"' || bytes[j] == b'\'') {
                let quote = bytes[j];
                let start = j + 1;
                let mut end = start;
                let mut escaped = false;
                while end < len && bytes[end] != quote {
                    if bytes[end] == b'\\' || bytes[end] == b'\n' || bytes[end] == b'\r' {
                        escaped = true;
                        break;
                    }
                    end += 1;
                }
                if !escaped && end < len && end > start {
                    if let Ok(spec) = std::str::from_utf8(&bytes[start..end]) {
                        specs.push(spec.to_owned());
                    }
                    i = end + 1;
                    continue;
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    specs
}

#[derive(Default)]
struct SheetSubresources {
    fonts: Vec<String>,
    images: Vec<String>,
}

fn discover_stylesheet_subresources(
    fetched_sheets: &[(Url, String)],
    inline_styles: &[String],
    doc_base: &Url,
) -> SheetSubresources {
    let mut out = SheetSubresources::default();
    for (sheet_base, text) in fetched_sheets {
        let parsed = Stylesheet::parse(text);
        collect_sheet_assets(&parsed, sheet_base, &mut out);
    }
    for text in inline_styles {
        let parsed = Stylesheet::parse(text);
        collect_sheet_assets(&parsed, doc_base, &mut out);
    }
    out
}

fn collect_sheet_assets(sheet: &Stylesheet, base: &Url, out: &mut SheetSubresources) {
    for face in &sheet.font_faces {
        let descriptors = face.parse_descriptors();
        if !descriptors.is_valid() {
            continue;
        }
        if let Some(url) = descriptors.sources.iter().find_map(|src| match src {
            ae_css::FontFaceSource::Url { url, formats, .. }
                if formats.is_empty()
                    || formats.iter().any(|fmt| {
                        matches!(
                            fmt.to_ascii_lowercase().as_str(),
                            "woff2" | "woff" | "truetype" | "opentype"
                        )
                    }) =>
            {
                Some(url.as_str())
            }
            _ => None,
        }) && let Ok(resolved) = resolve_reference(base, url)
        {
            out.fonts.push(resolved);
        }
    }
    for rule in &sheet.style_rules {
        for decl in &rule.declarations {
            if !matches!(
                decl.name.to_ascii_lowercase().as_str(),
                "background" | "background-image" | "mask" | "mask-image" | "list-style-image"
            ) {
                continue;
            }
            collect_component_value_urls(&decl.value, base, out);
        }
    }
}

fn collect_component_value_urls(
    values: &[ComponentValue],
    base: &Url,
    out: &mut SheetSubresources,
) {
    let mut stack = vec![values];
    while let Some(slice) = stack.pop() {
        for cv in slice {
            match cv {
                ComponentValue::PreservedToken(Token::Url(raw)) => {
                    if let Ok(resolved) = resolve_reference(base, raw) {
                        out.images.push(resolved);
                    }
                }
                ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("url") => {
                    for arg in value {
                        if let ComponentValue::PreservedToken(Token::String(raw) | Token::Url(raw)) =
                            arg
                            && let Ok(resolved) = resolve_reference(base, raw)
                        {
                            out.images.push(resolved);
                        }
                    }
                }
                ComponentValue::Function { value, .. }
                | ComponentValue::SimpleBlock { value, .. } => {
                    stack.push(value);
                }
                ComponentValue::PreservedToken(_) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spec: CSS Fonts 4 §4.9 — a late font must be announced as a font, and a
    /// failed one must end the wait of the text it styles.
    #[test]
    fn a_settled_download_is_announced_as_what_the_page_waits_for() {
        use super::{ProgressiveResourceKind as Kind, ResourceFailure, settled_kind};
        use crate::load::net_loader::ReadyBody;
        use crate::load::page_loader::ResourceFailureReason;
        let ready = |body: &[u8]| {
            Ok(ReadyBody {
                content_type: None,
                body: body.to_vec().into(),
                final_url: String::new(),
            })
        };
        let failed = Err(ResourceFailure::new(
            "u",
            None,
            ResourceFailureReason::HttpStatus(404),
        ));
        assert_eq!(
            settled_kind(Kind::Other, &ready(b"wOF2 rest")),
            Some(Kind::Font)
        );
        assert_eq!(
            settled_kind(Kind::Other, &ready(b"\x89PNG")),
            Some(Kind::Other)
        );
        assert_eq!(settled_kind(Kind::Font, &failed), Some(Kind::Font));
        assert_eq!(settled_kind(Kind::Other, &failed), Some(Kind::Other));
        assert_eq!(settled_kind(Kind::Image, &failed), None);
    }

    #[test]
    fn extract_static_module_specifiers_handles_minified_bundles() {
        let minified = r#"import{a as b,c}from"./chunk-1.js";import"./poly.js";export*from'./reexp.js';const s="from \"./not-a-dep.js\"";/* from "./comment.js" */export{x}from"https://cdn.example/m.js";"#;
        let specs = extract_static_module_specifiers(minified);
        assert_eq!(
            specs,
            vec![
                "./chunk-1.js".to_owned(),
                "./poly.js".to_owned(),
                "./reexp.js".to_owned(),
                "https://cdn.example/m.js".to_owned(),
            ]
        );
    }

    #[test]
    fn discover_preloads_same_site_async_scripts_but_skips_cross_site_async()
    -> Result<(), Box<dyn std::error::Error>> {
        let base = Url::parse("https://app.example/page")?;
        let html = r#"<!doctype html><head>
            <script src="/_next/static/chunks/app.js" async></script>
            <script src="https://static.app.example/chunks/vendor.js" async></script>
            <script src="https://tracker.other/tag.js" async></script>
            <script src="https://cdn.other/lib.js" defer></script>
        </head><body></body>"#;
        let discovered = discover_document_resources(html, &base);
        assert_eq!(
            discovered.scripts,
            vec![
                "https://app.example/_next/static/chunks/app.js".to_owned(),
                "https://static.app.example/chunks/vendor.js".to_owned(),
                "https://cdn.other/lib.js".to_owned(),
            ]
        );
        Ok(())
    }

    #[test]
    fn same_site_uses_public_suffix_list() -> Result<(), Box<dyn std::error::Error>> {
        let a_uk = Url::parse("https://a.co.uk/")?;
        let a_gh = Url::parse("https://a.github.io/")?;
        let app_uk = Url::parse("https://app.example.co.uk/")?;
        let p1 = Url::parse("http://127.0.0.1:8001/")?;
        assert!(!super::is_same_site(&a_uk, "https://b.co.uk/app.js"));
        assert!(!super::is_same_site(&a_gh, "https://b.github.io/app.js"));
        assert!(super::is_same_site(
            &app_uk,
            "https://cdn.example.co.uk/app.js"
        ));
        assert!(!super::is_same_site(&p1, "http://127.0.0.1:8002/app.js"));
        Ok(())
    }
}
