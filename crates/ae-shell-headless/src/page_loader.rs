//! Page subresource loader shared by filesystem and HTTP renders.
//!
//! [`FilePageLoader`] is the offline root [`ae_runtime::dom::stylesheets::FileLoader`]
//! already used for `<link>`, classic scripts, images, and `@font-face`.
//! [`crate::net_loader::NetLoader`] is the HTTP sibling: the same operations,
//! with references resolved against the document URL.

use std::path::PathBuf;
use std::sync::Arc;

use ae_dom::{Document, DomError};
use ae_paint::UrlResolver;
use ae_runtime::dom::stylesheets::{
    CollectedStyles, FileLoader, LinkRequest, StylesheetLoader, collect_stylesheets,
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
    /// Image, font, or profile bytes, or `None` when they cannot be supplied.
    fn read_bytes(&self, href: &str) -> Option<Vec<u8>>;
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
        self.inner.read(href)
    }

    fn read_script(&self, href: &str) -> Option<String> {
        let path = self.inner.resolve(href)?;
        std::fs::read_to_string(path).ok()
    }

    fn read_bytes(&self, href: &str) -> Option<Vec<u8>> {
        self.inner.read_bytes(href)
    }

    fn resolve_key(&self, href: &str) -> Option<String> {
        self.inner
            .resolve(href)
            .map(|path| path.to_string_lossy().into_owned())
    }

    fn url_resolver(&self) -> UrlResolver {
        let document_dir = self.inner.document_dir.clone();
        let server_root = self.inner.server_root.clone();
        Arc::new(move |href: &str| {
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
}
