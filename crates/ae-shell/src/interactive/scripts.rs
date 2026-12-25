use super::{
    Arc, CachedScript, Cell, Document, DocumentView, DomHostError, HashMap, HashSet, Instant,
    InteractionError, LiveRenderCache, MAX_SCRIPT_PREFETCH_WORKERS, NodeSlot, Path, PathBuf, Rc,
    RefCell, RenderOptions, ScriptCache, SharedSubresourceCache, Url, WebView,
    layout_live_document, resolve_live_document_styles,
};
use ae_shell_headless::net_loader::NetworkProfile;

/// Maximum wall-clock budget spent fetching un-preloaded non-`async` scripts or
/// minified ES module dependencies during a progressive `CriticalReady` commit.
///
/// Restored to its pre-raise 12 s value; nested module graphs are prefetched in
/// parallel so slow serial module walks no longer need a 20 s allowance.
pub(super) const PRELOADED_FALLBACK_BUDGET: std::time::Duration =
    std::time::Duration::from_secs(12);

/// External script URLs discovered in one document scan, partitioned for the
/// progressive commit preloader.
#[derive(Default)]
struct DocumentScriptUrls {
    /// Non-`async` critical/deferred/module script URLs in document order.
    critical: Vec<String>,
    /// ES module seeds (external module scripts and inline module imports)
    /// whose transitive static dependency graph must be prefetched in parallel.
    modules: HashSet<String>,
    /// Cross-site classic `<script async>` URLs skipped through initial commit.
    async_urls: HashSet<String>,
}

/// Collects unique external HTTP(S) `<script src="...">` URLs and inline ES
/// module import seeds from `document`, partitioning non-`async`
/// critical/deferred/module scripts from `<script async>` URLs
/// (WHATWG HTML §4.12.1.1).
fn collect_document_script_urls(document: &Document, document_url: &str) -> DocumentScriptUrls {
    let Ok(base) = Url::parse(document_url) else {
        return DocumentScriptUrls::default();
    };
    let mut critical_urls = Vec::new();
    let mut module_seeds = HashSet::new();
    let mut seen_critical = HashSet::new();
    let mut async_urls = HashSet::new();
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        let is_elem = document.node_type(slot).ok() == Some(1);
        if is_elem
            && document
                .element_local_name(slot)
                .is_ok_and(|name| name.eq_ignore_ascii_case("script"))
        {
            let has_nomodule = document
                .attribute(slot, "nomodule")
                .ok()
                .flatten()
                .is_some();
            let has_async = document.attribute(slot, "async").ok().flatten().is_some();
            let script_type = document.attribute(slot, "type").ok().flatten().map(|raw| {
                raw.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            });
            let is_module = script_type.as_deref() == Some("module");
            let executable = match script_type.as_deref() {
                Some("module") => true,
                None
                | Some(
                    ""
                    | "text/javascript"
                    | "application/javascript"
                    | "application/ecmascript"
                    | "text/ecmascript",
                ) => !has_nomodule,
                Some(_) => false,
            };
            if executable {
                if let Some(src) = document.attribute(slot, "src").ok().flatten()
                    && let Ok(resolved) = base.join(src)
                    && matches!(resolved.protocol().as_str(), "http:" | "https:")
                {
                    let href = resolved.href();
                    if is_module {
                        module_seeds.insert(href.clone());
                    }
                    let same_site = is_same_site_url(&base, &resolved);
                    // Align with `ae-shell-headless::progressive`: same-site
                    // `<script async>` bundles (e.g. Next.js App Router chunks
                    // on origin or first-party `static.<site>` CDN subdomains)
                    // and `<script type="module">` CDN bundles stay eligible
                    // for commit, while third-party classic `<script async>`
                    // trackers never block initial progressive paint
                    // (WHATWG HTML §4.12.1.1).
                    if has_async && !is_module && !same_site {
                        async_urls.insert(href);
                    } else if seen_critical.insert(href.clone()) {
                        critical_urls.push(href);
                    }
                } else if is_module && let Ok(source) = document.text_content(slot) {
                    for spec in
                        ae_shell_headless::progressive::extract_static_module_specifiers(&source)
                    {
                        if let Ok(resolved) = base.join(&spec)
                            && matches!(resolved.protocol().as_str(), "http:" | "https:")
                        {
                            module_seeds.insert(resolved.href());
                        }
                    }
                }
            }
            continue;
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot).ok().flatten();
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node).ok().flatten();
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    async_urls.retain(|url| !seen_critical.contains(url));
    DocumentScriptUrls {
        critical: critical_urls,
        modules: module_seeds,
        async_urls,
    }
}

/// Returns `true` when `resolved` shares the same scheme, effective port, and
/// first-party site (via [`ae_url::Origin::is_same_site`]) as `base`. Distinct
/// localhost ports remain cross-site.
pub(super) fn is_same_site_url(base: &Url, resolved: &Url) -> bool {
    base.port_or_known_default() == resolved.port_or_known_default()
        && base.origin().is_same_site(&resolved.origin())
}

/// Prefetches uncached external HTTP(S) scripts in parallel with bounded
/// concurrency into `cache` so sequential script execution avoids serial TLS
/// round-trips. When `deadline` is provided, stops pulling new URLs once
/// expired so fallback fetches remain bounded.
fn prefetch_external_scripts(
    urls: &[String],
    cache: &ScriptCache,
    profile: &NetworkProfile,
    deadline: Option<Instant>,
) {
    let missing: Vec<String> = urls
        .iter()
        .filter(|url| cache.get(url).is_none())
        .cloned()
        .collect();
    if missing.is_empty() {
        return;
    }
    let workers = missing.len().min(MAX_SCRIPT_PREFETCH_WORKERS);
    for (url, body) in
        ae_shell_headless::net_loader::fetch_scripts_batch(profile, &missing, workers, deadline)
    {
        cache.insert(url, body);
    }
}

/// Upper bound on module URLs prefetched for one initial script graph, and on
/// static import traversal depth.
const MAX_MODULE_PREFETCH_URLS: usize = 256;
const MAX_MODULE_PREFETCH_DEPTH: usize = 16;

/// Resolves a static import specifier against its importing module URL when it
/// names an absolute or relative HTTP(S) dependency (WHATWG HTML §8.1.3.2).
pub(super) fn resolve_module_specifier(importer_url: &str, specifier: &str) -> Option<String> {
    let specifier = specifier.trim();
    if !(specifier.starts_with("./")
        || specifier.starts_with("../")
        || specifier.starts_with('/')
        || specifier.starts_with("http://")
        || specifier.starts_with("https://"))
    {
        return None;
    }
    let base = Url::parse(importer_url).ok()?;
    let resolved = base.join(specifier).ok()?;
    matches!(resolved.protocol().as_str(), "http:" | "https:").then(|| resolved.href())
}

/// Prefetches a complete static ES module dependency graph in parallel breadth
/// rounds into `cache`, so sequential module-graph loading by the VM never pays
/// serial network round-trips for nested imports. Completions are collected by
/// joining the scoped fetch workers (event-driven, no polling sleeps); when
/// `deadline` is provided, no new fetch or frontier round starts after it.
fn prefetch_module_graph(
    seeds: &HashSet<String>,
    cache: &ScriptCache,
    profile: &NetworkProfile,
    deadline: Option<Instant>,
) {
    if seeds.is_empty() {
        return;
    }
    let mut seen: HashSet<String> = seeds
        .iter()
        .take(MAX_MODULE_PREFETCH_URLS)
        .cloned()
        .collect();
    let mut frontier: Vec<(String, usize)> = seen.iter().cloned().map(|url| (url, 0)).collect();
    // Preserve deterministic order for tests/receipts.
    frontier.sort_by(|a, b| a.0.cmp(&b.0));
    while !frontier.is_empty() {
        if deadline.is_some_and(|limit| Instant::now() >= limit) {
            break;
        }
        let urls: Vec<String> = frontier.iter().map(|(url, _)| url.clone()).collect();
        prefetch_external_scripts(&urls, cache, profile, deadline);
        let mut next = Vec::new();
        for (url, depth) in frontier {
            let Some(CachedScript::Hit(body)) = cache.get(&url) else {
                continue;
            };
            if depth >= MAX_MODULE_PREFETCH_DEPTH {
                continue;
            }
            for specifier in ae_shell_headless::progressive::extract_static_module_specifiers(&body)
            {
                if seen.len() >= MAX_MODULE_PREFETCH_URLS {
                    break;
                }
                if let Some(href) = resolve_module_specifier(&url, &specifier)
                    && seen.insert(href.clone())
                {
                    next.push((href, depth + 1));
                }
            }
        }
        next.sort_by(|a, b| a.0.cmp(&b.0));
        frontier = next;
    }
}

/// Runs one view's classic scripts, import maps, and ES modules, resolving
/// external sources against the document URL (or the shell's document directory
/// for a non-URL base) with parallel prefetch and per-tab script caching.
pub(super) fn run_view_scripts(
    view: &mut WebView,
    document_url: &str,
    html: &str,
    base_dir: Option<&std::path::Path>,
    cache: &ScriptCache,
    profile: &NetworkProfile,
) -> Result<ae_embed::ScriptRunReport, InteractionError> {
    run_view_scripts_with_mode(view, document_url, html, base_dir, cache, true, profile)
}

pub(super) fn run_view_scripts_with_mode(
    view: &mut WebView,
    document_url: &str,
    html: &str,
    base_dir: Option<&std::path::Path>,
    cache: &ScriptCache,
    include_async_scripts: bool,
    profile: &NetworkProfile,
) -> Result<ae_embed::ScriptRunReport, InteractionError> {
    let _ = view.embed_mut().set_url_base(document_url);
    if document_url.starts_with("http://") || document_url.starts_with("https://") {
        let fetch_doc_url = document_url.to_owned();
        let fetch_profile = profile.clone();
        view.set_fetch_handler(move |req| {
            ae_shell_headless::net_loader::fetch_for_script_url_with_profile(
                &fetch_profile,
                &fetch_doc_url,
                req,
            )
        });
    }
    let fallback_deadline =
        (!include_async_scripts).then(|| Instant::now() + PRELOADED_FALLBACK_BUDGET);
    // Scan the source markup for script references instead of reading the
    // live shadow document: the preload decision depends only on what the
    // document declares, before any script mutates it.
    let scan_document = Document::new()
        .and_then(|mut document| {
            document.set_document_html(html)?;
            Ok(document)
        })
        .ok();
    let skipped_async_urls: Arc<HashSet<String>> = if let Some(document) = scan_document.as_ref() {
        let mut urls = collect_document_script_urls(document, document_url);
        if include_async_scripts {
            for url in urls.async_urls.drain() {
                urls.critical.push(url);
            }
            prefetch_external_scripts(&urls.critical, cache, profile, None);
            prefetch_module_graph(&urls.modules, cache, profile, None);
            Arc::new(HashSet::new())
        } else {
            // Prefetch any critical/deferred/module scripts that exceeded
            // Phase 1's preload cap under a bounded fallback deadline, while
            // never blocking first paint on `<script async>` trackers
            // (WHATWG HTML §4.12.1.1).
            prefetch_external_scripts(&urls.critical, cache, profile, fallback_deadline);
            prefetch_module_graph(&urls.modules, cache, profile, fallback_deadline);
            Arc::new(urls.async_urls)
        }
    } else {
        Arc::new(HashSet::new())
    };
    let doc_url = document_url.to_owned();
    let dir = base_dir.map(std::path::Path::to_path_buf);
    let mod_cache = cache.clone();
    let mod_profile = profile.clone();
    view.embed_mut().set_module_loader(move |spec| {
        load_script_source_with_budget(
            spec,
            &doc_url,
            dir.as_deref(),
            &mod_cache,
            &mod_profile,
            None,
            fallback_deadline,
        )
        .ok_or_else(|| format!("module load refused: {spec}"))
    });
    let mut load = |src: &str| {
        load_script_source_with_budget(
            src,
            document_url,
            base_dir,
            cache,
            profile,
            Some(&skipped_async_urls),
            fallback_deadline,
        )
    };
    // Dynamic scripts appended by an inline script during the initial parse
    // (for example a DOMContentLoaded loader) resolve through the persistent
    // network-backed loader, so install it before running the page scripts.
    let dyn_doc_url = document_url.to_owned();
    let dyn_dir = base_dir.map(std::path::Path::to_path_buf);
    let dyn_cache = cache.clone();
    let dyn_profile = profile.clone();
    view.set_script_loader(move |src| {
        load_script_source_with_budget(
            src,
            &dyn_doc_url,
            dyn_dir.as_deref(),
            &dyn_cache,
            &dyn_profile,
            None,
            None,
        )
    });
    let report = view.run_page_scripts(&mut load)?;
    // Initial `<script async>` trackers stay skipped through `run_page_scripts`;
    // dynamic post-load chunks resolve through the persistent loader above
    // without blocking initial progressive paint.
    if !include_async_scripts {
        let post_doc_url = document_url.to_owned();
        let post_dir = base_dir.map(std::path::Path::to_path_buf);
        let post_cache = cache.clone();
        let post_profile = profile.clone();
        view.embed_mut().set_module_loader(move |spec| {
            load_script_source_with_budget(
                spec,
                &post_doc_url,
                post_dir.as_deref(),
                &post_cache,
                &post_profile,
                None,
                None,
            )
            .ok_or_else(|| format!("module load refused: {spec}"))
        });
    }
    Ok(report)
}

/// Reads one external classic script or ES module, consulting `cache` first for
/// HTTP(S) URLs.
///
/// `http`/`https` consult `cache` first, skip URLs in `skip_urls` (such as
/// non-blocking `<script async>` elements during initial progressive commit),
/// and otherwise fetch through the network loader with the JavaScript MIME gate
/// if `deadline` has not expired.
/// `file` is read from disk ONLY when the owning document's own URL scheme is
/// `file:` (never from `http:`/`https:` documents, preventing cross-scheme
/// local file reads). A refused load returns `None`.
/// Resolves a `file:` target URL to a canonical regular file strictly inside
/// `base_dir` when the owning document is also a `file:` document.
pub(super) fn confined_local_path(
    target: &Url,
    document_url: &str,
    base_dir: Option<&std::path::Path>,
) -> Option<PathBuf> {
    let doc = Url::parse(document_url).ok()?;
    if doc.protocol() != "file:" || target.protocol() != "file:" {
        return None;
    }
    let host = target.hostname();
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let dir = std::fs::canonicalize(base_dir?).ok()?;
    let decoded = ae_url::percent_decode_str(target.pathname().trim_start_matches('/'));
    if decoded.contains('\0') {
        return None;
    }
    let candidate = std::fs::canonicalize(format!("/{decoded}")).ok()?;
    if !candidate.starts_with(&dir) || !candidate.is_file() {
        return None;
    }
    Some(candidate)
}

fn load_script_source_with_budget(
    src: &str,
    document_url: &str,
    base_dir: Option<&std::path::Path>,
    cache: &ScriptCache,
    profile: &NetworkProfile,
    skip_urls: Option<&HashSet<String>>,
    deadline: Option<Instant>,
) -> Option<String> {
    let base = Url::parse(document_url).ok()?;
    let resolved = base.join(src).ok()?;
    match resolved.protocol().as_str() {
        "http:" | "https:" => {
            let href = resolved.href();
            if let Some(cached) = cache.get(&href) {
                return match cached {
                    CachedScript::Hit(body) => Some(body),
                    CachedScript::Refused => None,
                };
            }
            if skip_urls.is_some_and(|set| set.contains(&href)) {
                return None;
            }
            if deadline.is_some_and(|limit| Instant::now() >= limit) {
                return None;
            }
            let body =
                ae_shell_headless::net_loader::fetch_script_with_profile(profile, &href).ok();
            cache.insert(href, body.clone());
            body
        }
        "file:" if base.protocol() == "file:" => {
            let path = confined_local_path(&resolved, document_url, base_dir)?;
            std::fs::read_to_string(path).ok()
        }
        _ => None,
    }
}

/// Live [`DocumentView`] installed on each headed tab's [`WebView`] so in-page
/// CSSOM and geometry queries (`getComputedStyle`, `getBoundingClientRect`,
/// `offsetWidth`/`offsetHeight`, `matchMedia`, `window.innerWidth`/`innerHeight`)
/// observe the real tab viewport and already-prefetched external stylesheets
/// from [`SharedSubresourceCache`] without blocking on network I/O.
///
/// Spec: CSSOM View §§4–5, WHATWG HTML §4.2.4.11.
pub(super) struct ShellDocumentView {
    viewport: Rc<Cell<(f64, f64)>>,
    document_url: Option<String>,
    document_dir: Option<PathBuf>,
    subresource_cache: Option<SharedSubresourceCache>,
    system_fonts: bool,
    cache: RefCell<LiveRenderCache>,
}

impl ShellDocumentView {
    pub(super) fn new(
        viewport: Rc<Cell<(f64, f64)>>,
        url: &str,
        base_dir: Option<&Path>,
        subresource_cache: Option<SharedSubresourceCache>,
        system_fonts: bool,
    ) -> Self {
        let is_http = url.starts_with("http://") || url.starts_with("https://");
        let document_url = is_http.then(|| url.to_owned());
        let document_dir = (!is_http)
            .then(|| base_dir.map(Path::to_path_buf))
            .flatten();
        Self {
            viewport,
            document_url,
            document_dir,
            subresource_cache,
            system_fonts,
            cache: RefCell::new(LiveRenderCache::new()),
        }
    }

    fn render_options(&self) -> RenderOptions {
        let (vw, vh) = self.viewport.get();
        let mut opts = RenderOptions::new(vw.max(1.0));
        opts.viewport_height = vh.max(1.0);
        opts.canvas_covers_viewport = true;
        opts.system_fonts = self.system_fonts;
        opts.document_url.clone_from(&self.document_url);
        opts.document_dir.clone_from(&self.document_dir);
        if self.document_url.is_some() {
            opts.subresource_cache.clone_from(&self.subresource_cache);
            opts.non_blocking_subresources = true;
        }
        opts
    }
}

impl DocumentView for ShellDocumentView {
    fn viewport(&self) -> (f64, f64) {
        self.viewport.get()
    }

    fn styles(&self, document: &Document) -> Result<ae_render_tree::StyleMap, DomHostError> {
        let opts = self.render_options();
        let mut cache = self
            .cache
            .try_borrow_mut()
            .map_err(|err| DomHostError::Host(err.to_string()))?;
        resolve_live_document_styles(document, &opts, &mut cache)
            .map_err(|err| DomHostError::Host(err.to_string()))
    }

    fn layout(
        &self,
        document: &Document,
    ) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), DomHostError> {
        let opts = self.render_options();
        let mut cache = self
            .cache
            .try_borrow_mut()
            .map_err(|err| DomHostError::Host(err.to_string()))?;
        layout_live_document(document, &opts, &mut cache)
            .map_err(|err| DomHostError::Host(err.to_string()))
    }

    fn layout_in_viewport(
        &self,
        document: &Document,
        viewport: (f64, f64),
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &ae_runtime::dom::AdoptedSheetMap,
    ) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), DomHostError> {
        self.cache
            .try_borrow_mut()
            .map_err(|err| DomHostError::Host(err.to_string()))?
            .layout_nested_document(
                document,
                &self.render_options(),
                viewport,
                sheet_overrides,
                adopted_sheets,
            )
            .map_err(|err| DomHostError::Host(err.to_string()))
    }

    fn layout_with_cssom_classified(
        &self,
        document: &Document,
        _sheet_overrides: &HashMap<NodeSlot, String>,
        _adopted_sheets: &ae_runtime::dom::AdoptedSheetMap,
    ) -> Result<
        (
            ae_render_tree::StyleMap,
            ae_layout::Fragment,
            ae_runtime::dom::AnimationLayoutImpact,
        ),
        DomHostError,
    > {
        let (styles, fragment) = self.layout(document)?;
        let impact = if styles.has_active_animations() {
            ae_runtime::dom::AnimationLayoutImpact::FullRebuild
        } else {
            ae_runtime::dom::AnimationLayoutImpact::None
        };
        Ok((styles, fragment, impact))
    }
}
