//! Documents visible to one transform.
//!
//! Spec: XSLT 1.0 §12.1. This crate does not resolve or fetch URIs. `document()`
//! asks the caller-supplied loader for the literal reference and a base href.
//! A repeated `(href, base)` returns the same root, so a later template walk can
//! see that it has already visited that node. A load that re-enters the same pair
//! is an error.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use ae_xml::{XmlDocument, XmlParser};

use crate::{StylesheetLoader, XsltError};

struct LoadedDocument {
    href: String,
    base: String,
    id: u32,
}

struct LoadGuard<'a> {
    loading: &'a RefCell<Vec<(String, String)>>,
}

impl Drop for LoadGuard<'_> {
    fn drop(&mut self) {
        self.loading.borrow_mut().pop();
    }
}

pub(crate) struct DocSet<'a> {
    source: Arc<XmlDocument>,
    documents: RefCell<Vec<Arc<XmlDocument>>>,
    /// Document id of the assembled stylesheet. Absent for a bare `XPath` evaluation.
    stylesheet_id: Option<u32>,
    /// Top-level stylesheet element → href of the module that contributed it.
    module_bases: BTreeMap<usize, String>,
    loaded: RefCell<Vec<LoadedDocument>>,
    loading: RefCell<Vec<(String, String)>>,
    loader: RefCell<&'a mut dyn StylesheetLoader>,
}

impl fmt::Debug for DocSet<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DocSet")
            .field("documents", &self.documents.borrow().len())
            .finish_non_exhaustive()
    }
}

impl<'a> DocSet<'a> {
    pub(crate) fn new(
        source: Arc<XmlDocument>,
        stylesheet: Option<Arc<XmlDocument>>,
        module_bases: BTreeMap<usize, String>,
        loader: &'a mut dyn StylesheetLoader,
    ) -> Self {
        let mut documents = vec![Arc::clone(&source)];
        let stylesheet_id = stylesheet.map(|sheet| {
            documents.push(sheet);
            1
        });
        Self {
            source,
            documents: RefCell::new(documents),
            stylesheet_id,
            module_bases,
            loaded: RefCell::new(Vec::new()),
            loading: RefCell::new(Vec::new()),
            loader: RefCell::new(loader),
        }
    }

    pub(crate) fn stylesheet_id(&self) -> Option<u32> {
        self.stylesheet_id
    }

    /// Document for `id`. Every id this transform creates is present.
    pub(crate) fn get(&self, id: u32) -> Arc<XmlDocument> {
        let documents = self.documents.borrow();
        documents
            .get(usize::try_from(id).unwrap_or(0))
            .cloned()
            .unwrap_or_else(|| Arc::clone(&self.source))
    }

    /// Base href of a node. The source document has none. A loaded document uses
    /// the literal href that produced it. A stylesheet node uses its module href.
    pub(crate) fn base_of(&self, doc_id: u32, tree_index: usize) -> String {
        if doc_id == 0 {
            return String::new();
        }
        if self.stylesheet_id == Some(doc_id) {
            return self.module_base_at(tree_index).to_owned();
        }
        self.loaded
            .borrow()
            .iter()
            .find(|item| item.id == doc_id)
            .map(|item| item.href.clone())
            .unwrap_or_default()
    }

    /// Href of the stylesheet module that contains `tree_index`. The main sheet is `""`.
    pub(crate) fn module_base_at(&self, tree_index: usize) -> &str {
        let index = self.stylesheet_top_level(tree_index);
        self.module_bases.get(&index).map_or("", String::as_str)
    }

    fn stylesheet_top_level(&self, mut tree_index: usize) -> usize {
        let Some(id) = self.stylesheet_id else {
            return tree_index;
        };
        let sheet = self.get(id);
        let Some(root) = sheet.root_element() else {
            return tree_index;
        };
        if tree_index == 0 {
            return tree_index;
        }
        while let Some(parent) = sheet.parent(tree_index) {
            if parent == root || parent == 0 {
                break;
            }
            tree_index = parent;
        }
        tree_index
    }

    /// Loads `href` relative to `base` through the caller-supplied loader.
    ///
    /// # Errors
    /// A fragment identifier, a loader failure, a parse failure, or a load that
    /// re-enters the same `(href, base)` is an error.
    pub(crate) fn load(&self, href: &str, base: &str) -> Result<u32, XsltError> {
        if href.contains('#') {
            return Err(XsltError::new(
                "document() fragment identifier cannot be resolved",
            ));
        }
        if let Some(id) = self.cached(href, base) {
            return Ok(id);
        }
        if self
            .loading
            .borrow()
            .iter()
            .any(|(active_href, active_base)| active_href == href && active_base == base)
        {
            return Err(XsltError::new("document() load cycle"));
        }
        self.loading
            .borrow_mut()
            .push((href.to_owned(), base.to_owned()));
        let guard = LoadGuard {
            loading: &self.loading,
        };
        let xml = {
            let mut loader = self
                .loader
                .try_borrow_mut()
                .map_err(|_| XsltError::new("document() load cycle"))?;
            loader.load(href, base)?
        };
        drop(guard);
        if let Some(id) = self.cached(href, base) {
            return Ok(id);
        }
        let parsed =
            XmlParser::parse_document(&xml).map_err(|error| XsltError::new(error.to_string()))?;
        let id = u32::try_from(self.documents.borrow().len())
            .map_err(|_| XsltError::new("document() id overflowed"))?;
        self.documents.borrow_mut().push(Arc::new(parsed));
        self.loaded.borrow_mut().push(LoadedDocument {
            href: href.to_owned(),
            base: base.to_owned(),
            id,
        });
        Ok(id)
    }

    fn cached(&self, href: &str, base: &str) -> Option<u32> {
        self.loaded
            .borrow()
            .iter()
            .find(|item| item.href == href && item.base == base)
            .map(|item| item.id)
    }
}
