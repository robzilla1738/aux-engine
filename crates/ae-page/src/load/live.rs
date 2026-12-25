//! Network resources of a live document inside a sandboxed renderer.

use ae_dom::Document;
use ae_runtime::{HostFetchRequest, HostFetchResponse};

use super::{OpenedLoader, open_loader, page_loader::PageLoader as _, prefetch_initial_resources};
use crate::layout::media_environment;
use crate::render::{RenderError, RenderOptions};

/// Scripts, modules and `fetch()` of one live document.
///
/// Rendering opens its own loader from the same [`RenderOptions`]; both read and
/// fill the options' `subresource_cache`, so nothing is fetched twice.
#[derive(Debug)]
pub struct PageResources {
    loader: Box<super::net_loader::NetLoader>,
}

impl PageResources {
    /// Opens the loader `options` describe, or `None` for a document that has no
    /// network URL.
    ///
    /// # Errors
    /// Returns [`RenderError`] when the document URL cannot own network loads.
    pub fn open(options: &RenderOptions) -> Result<Option<Self>, RenderError> {
        match open_loader(options)? {
            OpenedLoader::Net(loader) => Ok(Some(Self { loader })),
            OpenedLoader::File(_) | OpenedLoader::None => Ok(None),
        }
    }

    /// Fetches the scripts, stylesheets and images that `document` names in its
    /// markup in one parallel wave.
    ///
    /// Spec: WHATWG HTML §13.2.5 (speculative parsing).
    ///
    /// # Errors
    /// Returns [`RenderError`] when the document tree cannot be read.
    pub fn prefetch(
        &self,
        document: &Document,
        options: &RenderOptions,
    ) -> Result<(), RenderError> {
        prefetch_initial_resources(document, &media_environment(options), self.loader.as_ref())
            .map_err(|error| RenderError::Script(ae_runtime::RuntimeError::Dom(error)))
    }

    /// Source of the classic script at `src`.
    #[must_use]
    pub fn script(&self, src: &str) -> Option<String> {
        self.loader.renew_deadline();
        self.loader.read_script(src)
    }

    /// Source of the module at `specifier`, with its static imports on the way.
    ///
    /// # Errors
    /// Returns a message for the page's module failure when it cannot be read.
    pub fn module(&self, specifier: &str) -> Result<String, String> {
        self.loader.renew_deadline();
        self.loader.prefetch_module(specifier);
        self.loader
            .read_script(specifier)
            .ok_or_else(|| format!("Failed to fetch module '{specifier}'"))
    }

    /// Performs a page `fetch()` or `XMLHttpRequest`.
    ///
    /// # Errors
    /// Returns the network failure as text for the page's rejection.
    pub fn fetch(&self, request: &HostFetchRequest) -> Result<HostFetchResponse, String> {
        self.loader.renew_deadline();
        self.loader.fetch_for_script(request)
    }
}
