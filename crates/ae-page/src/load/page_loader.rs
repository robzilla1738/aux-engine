//! Page subresource loader shared by filesystem and HTTP renders.
//!
//! [`FilePageLoader`] is the offline root [`ae_runtime::dom::stylesheets::FileLoader`]
//! already used for `<link>`, classic scripts, images, and `@font-face`.
//! [`super::net_loader::NetLoader`] is the HTTP sibling: the same operations,
//! with references resolved against the document URL.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use ae_net::document_policy::DocumentPolicy;

use ae_base::NodeSlot;
use ae_dom::{Document, DomError};
use ae_paint::UrlResolver;
use ae_runtime::dom::stylesheets::{
    CollectedStyles, FileLoader, LinkRequest, StylesheetLoader, collect_stylesheets,
    collect_stylesheets_with_overrides,
};

/// Why one subresource was not supplied to layout or paint.
///
/// The page still renders. Callers count the failure and leave the image,
/// sheet, script, or face unloaded. Nothing is replaced with a placeholder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceFailure {
    /// Reference as it appeared in the document or stylesheet.
    pub reference: String,
    /// Absolute URL when resolution succeeded far enough to name one.
    pub resolved: Option<String>,
    /// Typed reason the bytes were not used.
    pub reason: ResourceFailureReason,
}

impl ResourceFailure {
    /// Builds one failure record.
    #[must_use]
    pub fn new(
        reference: impl Into<String>,
        resolved: Option<String>,
        reason: ResourceFailureReason,
    ) -> Self {
        Self {
            reference: reference.into(),
            resolved,
            reason,
        }
    }
}

/// Typed cause of a [`ResourceFailure`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceFailureReason {
    /// The reference was empty after trimming.
    Empty,
    /// The resolved scheme is not `http` or `https`.
    UnsupportedScheme(String),
    /// The reference did not parse against the document URL.
    Unresolvable(String),
    /// The client could not complete the fetch.
    Transport(String),
    /// The final response status was outside 200–299.
    HttpStatus(u16),
    /// The response `Content-Type` is not acceptable for this use.
    ContentType(String),
    /// The document's Content Security Policy does not allow this URL.
    Policy,
    /// The per-resource or per-page fetch budget expired before the bytes
    /// arrived. The page still renders; the use site stays unloaded.
    Deadline,
}

/// Resolved HTML subdocument (`iframe` `src` or `object` `data`) and its base context.
#[derive(Debug, Clone)]
pub(crate) struct SubdocumentLoad {
    /// Decoded HTML markup of the child document.
    pub html: String,
    /// Directory of the child document for offline relative subresource resolution.
    pub document_dir: Option<PathBuf>,
    /// Final URL of the child document for HTTP relative subresource resolution.
    pub document_url: Option<String>,
    /// The policy that rules the subdocument: its own from the response that
    /// brought it, or its creator's for inline markup.
    pub policy: Option<Arc<DocumentPolicy>>,
}

/// What a reference is fetched for, which decides the directive of the
/// document's policy that rules it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResourceUse {
    Style,
    Script,
    Image,
    Font,
    Frame,
    Object,
}

/// Bytes and text the render pipeline reads for one page.
///
/// Filesystem and HTTP loaders both implement this. Returning `None` leaves
/// the use site unloaded; HTTP loaders also record a [`ResourceFailure`].
pub(crate) trait PageLoader: StylesheetLoader {
    /// Stylesheet text, or `None` when it cannot be supplied.
    fn read_text(&self, href: &str) -> Option<String>;
    /// Classic script source, or `None` when it cannot be supplied.
    fn read_script(&self, href: &str) -> Option<String>;
    /// Image or profile bytes, or `None` when they cannot be supplied.
    fn read_bytes(&self, href: &str) -> Option<Vec<u8>>;
    /// Font bytes, or `None` when they cannot be supplied.
    fn read_font(&self, href: &str) -> Option<Vec<u8>> {
        self.read_bytes(href)
    }
    /// Whether the document's policy lets `href` be fetched for `_use_as`. A
    /// speculative fetch asks first; each `read_*` checks for itself.
    fn permits(&self, _use_as: ResourceUse, _href: &str) -> bool {
        true
    }
    /// Says what the document names `href` for, before a wave that fetches it.
    fn expect(&self, _use_as: ResourceUse, _href: &str) {}
    /// [`Self::permits`] for a script an element names: its `nonce` counts, and
    /// an element without one gets nothing a nonce would have given.
    fn permits_script_element(&self, _src: &str, _nonce: Option<&str>) -> bool {
        true
    }
    /// Whether the document's policy lets the inline script `source` run.
    fn permits_inline_script(&self, _nonce: Option<&str>, _source: &str) -> bool {
        true
    }
    /// Pre-decoded raster image cached off the window thread by a progressive
    /// loader, keyed by canonical resolved URL (`resolve_key`).
    fn read_decoded_image(&self, _key: &str) -> Option<Arc<ae_raster::scene::Image>> {
        None
    }
    /// HTML subdocument for a nested browsing context (`iframe` / `object`), or `None`.
    fn read_subdocument(&self, href: &str) -> Option<SubdocumentLoad>;
    /// Fetches independent references ahead of the ordered read loop.
    ///
    /// Each reference is independent: the caller never passes a reference whose
    /// bytes must be fetched in a specific order (scripts are executed in order;
    /// `@import` chains are discovered only after the parent text arrives). The
    /// results are cached by resolved URL and served by later `read_*` calls, so
    /// ordering, decoding, and per-use content-type decisions do not change.
    /// A no-op default keeps filesystem loading synchronous.
    fn prefetch(&self, hrefs: &[String]) {
        self.prefetch_with_modules(hrefs, &[]);
    }
    /// [`Self::prefetch`], and the graph of static imports below each ES module in
    /// `modules`.
    ///
    /// Following an import ahead of its evaluation is speculative the way
    /// `modulepreload` is (WHATWG HTML §4.6.7.9): modules still link and run in
    /// their own order, from the same cached sources.
    fn prefetch_with_modules(&self, _hrefs: &[String], _modules: &[String]) {}
    /// [`Self::prefetch`] for font files, which are fetched with CORS.
    fn prefetch_fonts(&self, hrefs: &[String]) {
        self.prefetch(hrefs);
    }
    /// Fetches the ES module at `url`, which the page is about to read, together
    /// with the graph of static imports below it. A module already followed costs
    /// a lookup.
    fn prefetch_module(&self, _url: &str) {}
    /// Canonical paint/cache key for `href`, without fetching.
    fn resolve_key(&self, href: &str) -> Option<String>;
    /// Resolver owned by the paint store. It must not borrow `self`.
    fn url_resolver(&self) -> UrlResolver;
    /// Failures recorded so far, in first-seen order.
    fn failures(&self) -> Vec<ResourceFailure>;
    /// Whether subresources must be fetched before the `load` event.
    fn settles_before_load(&self) -> bool;
    /// Collects author sheets, fetching `<link>` text through this loader.
    ///
    /// # Errors
    /// Returns the DOM error from stylesheet collection.
    fn collect_sheets(&mut self, document: &Document) -> Result<CollectedStyles, DomError>;
    /// Collects author sheets, applying any CSSOM rule-list overrides (`style.sheet.insertRule`).
    ///
    /// # Errors
    /// Returns the DOM error from stylesheet collection.
    fn collect_sheets_with_overrides(
        &mut self,
        document: &Document,
        overrides: &HashMap<NodeSlot, String>,
    ) -> Result<CollectedStyles, DomError> {
        if overrides.is_empty() {
            return self.collect_sheets(document);
        }
        self.collect_sheets(document)
    }
}

/// Filesystem adapter around [`FileLoader`].
///
/// Resolution and the text-versus-bytes rules are unchanged from the offline
/// renderer. A missing file stays `None` and is not recorded as a network
/// failure.
pub(crate) struct FilePageLoader {
    inner: FileLoader,
}

impl FilePageLoader {
    /// Loader rooted at the document directory and the optional server root.
    #[must_use]
    pub(crate) fn new(document_dir: Option<PathBuf>, server_root: Option<PathBuf>) -> Self {
        Self {
            inner: FileLoader::new(document_dir, server_root),
        }
    }
}

impl StylesheetLoader for FilePageLoader {
    fn load(&mut self, request: &LinkRequest) -> Option<String> {
        self.read_text(&request.href)
    }
}

impl PageLoader for FilePageLoader {
    fn read_text(&self, href: &str) -> Option<String> {
        if let Some((_mime, bytes)) = decode_data_href(href) {
            return String::from_utf8(bytes).ok();
        }
        self.inner.read(href)
    }

    fn read_script(&self, href: &str) -> Option<String> {
        if let Some((_mime, bytes)) = decode_data_href(href) {
            return String::from_utf8(bytes).ok();
        }
        let path = self.inner.resolve(href)?;
        std::fs::read_to_string(path).ok()
    }

    fn read_bytes(&self, href: &str) -> Option<Vec<u8>> {
        if let Some((_mime, bytes)) = decode_data_href(href) {
            return Some(bytes);
        }
        self.inner.read_bytes(href)
    }

    fn read_subdocument(&self, href: &str) -> Option<SubdocumentLoad> {
        let path = self.inner.resolve(href)?;
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "png"
                        | "jpg"
                        | "jpeg"
                        | "gif"
                        | "webp"
                        | "ico"
                        | "ttf"
                        | "otf"
                        | "woff"
                        | "woff2"
                )
            })
        {
            return None;
        }
        let html = std::fs::read_to_string(&path).ok()?;
        Some(SubdocumentLoad {
            // A file comes without headers.
            policy: None,
            html,
            document_dir: path.parent().map(std::path::Path::to_path_buf),
            document_url: None,
        })
    }

    fn resolve_key(&self, href: &str) -> Option<String> {
        if href
            .trim_start()
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
        {
            return Some(href.trim().to_owned());
        }
        self.inner
            .resolve(href)
            .map(|path| path.to_string_lossy().into_owned())
    }

    fn url_resolver(&self) -> UrlResolver {
        let document_dir = self.inner.document_dir.clone();
        let server_root = self.inner.server_root.clone();
        Arc::new(move |href: &str| {
            if href
                .trim_start()
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
            {
                return Some(href.trim().to_owned());
            }
            FileLoader::new(document_dir.clone(), server_root.clone())
                .resolve(href)
                .map(|path| path.to_string_lossy().into_owned())
        })
    }

    fn failures(&self) -> Vec<ResourceFailure> {
        Vec::new()
    }

    fn settles_before_load(&self) -> bool {
        false
    }

    fn collect_sheets(&mut self, document: &Document) -> Result<CollectedStyles, DomError> {
        collect_stylesheets(document, self)
    }

    fn collect_sheets_with_overrides(
        &mut self,
        document: &Document,
        overrides: &HashMap<NodeSlot, String>,
    ) -> Result<CollectedStyles, DomError> {
        collect_stylesheets_with_overrides(document, self, overrides)
    }
}

fn decode_data_href(href: &str) -> Option<(String, Vec<u8>)> {
    let trimmed = href.trim();
    if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        ae_runtime::dom::replaced::parse_data_url_bytes(trimmed).ok()
    } else {
        None
    }
}
