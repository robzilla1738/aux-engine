//! Document stylesheet collection for the render pipeline.
//!
//! Spec: WHATWG HTML §4.2.4 (the `link` element, link type "stylesheet"), §4.2.6 (the
//! `style` element), CSS Cascade Level 5 §6.2 and §6.4.4 (cascade origins and order of
//! appearance), CSS Style Attributes Level 1 §3 (inline declarations), and Media Queries
//! Level 4 §3 (the `media` attribute).
//!
//! [`collect_stylesheets`] walks a real [`Document`] in tree order and returns the author
//! participants the cascade needs, kept separate by kind:
//!
//! - `<style>` sheets parsed from the element's child text, and `<link rel=stylesheet>`
//!   sheets whose text a host loader supplied, in document order. Feed
//!   [`CollectedStyles::sheets_matching`] to `RenderTree::build_with_sheets`.
//! - Inline `style` attribute declarations, one entry per element. They are deliberately
//!   *not* merged into a sheet: CSS Cascade 5 §6.1 ranks element-attached declarations
//!   separately, so the resolver applies them itself through
//!   [`ae_style::element::Element::style_attribute`] at the correct origin and rank.
//! - Inert styling elements — unloaded links, alternate, disabled, non-CSS `type`, foreign
//!   namespaces — with a typed [`InertReason`] instead of a silent drop.
//!
//! # Media is a hook, not a decision
//!
//! A styling element's `media` attribute is parsed into a typed [`MediaQueryList`] and
//! attached to the sheet record; collection never evaluates it, because the viewport is the
//! embedder's fact. [`CollectedStyles::sheets()`] therefore keeps every sheet observable,
//! and [`CollectedStyles::sheets_matching`] is the hook that selects for one
//! [`MediaEnvironment`]. Pass the same environment to
//! `RenderTree::build_with_sheets_and_media` so `@media` rules inside the CSS and the
//! element-level condition agree.
//!
//! # One-shot snapshot
//!
//! The result reflects the tree at call time. A `<style>` text edit, an attribute change, or
//! a completed link load requires a fresh collection; this module never mutates the
//! document and owns no CSSOM.
//!
//! # Known gaps, stated rather than approximated
//!
//! - Template contents stay inert. Shadow-tree sheets are collected by host
//!   and kept separate from the document sheets.
//! - Imported sheets use the same loader and tree scope as their parent.
//!   Unsupported import conditions appear in [`CollectedStyles::import_failures`].
//! - Alternate style sheets are reported inert and never selected; title-based style sheet
//!   sets are an embedder UI feature this tier does not have.
//! - `<style>` and `<link>` in SVG/MathML are reported inert: this tier has no foreign
//!   content styling.

mod imports;
pub use imports::{ImportFailure, ImportFailureReason};

use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::media::{MediaEnvironment, MediaQueryList, parse_media_query_list};
use ae_css::parser::{
    ComponentValue, RawDeclaration, parse_component_values_str, parse_declaration_list,
};
use ae_css::stylesheet::Stylesheet;
use ae_css::tokenizer::Token;
use ae_dom::{Document, DomError};

#[cfg(test)]
use super::collect_preorder;
use super::{HTML_NAMESPACE_URI, SVG_NAMESPACE_URI};

/// `Node.ELEMENT_NODE` (WHATWG DOM §4.4).
#[cfg(test)]
const NODE_TYPE_ELEMENT: u16 = 1;
/// `Node.TEXT_NODE` (WHATWG DOM §4.4).
const NODE_TYPE_TEXT: u16 = 3;

/// Host hook that resolves a `<link rel=stylesheet>` to CSS text.
///
/// Fetching, base-URL resolution, and caching belong to the embedder's networking layer;
/// this collector only decides which links are stylesheet links and in what order their
/// sheets participate. Returning `None` keeps the link inert with
/// [`InertReason::Unsupported`] — the element is reported, never approximated with an empty
/// sheet.
///
/// The blanket implementation accepts a closure:
///
/// ```ignore
/// collect_stylesheets(&document, &mut |request| fetch_css(request.href))?;
/// ```
pub trait StylesheetLoader {
    /// Returns the stylesheet text for `request`, or `None` when the host cannot supply it.
    fn load(&mut self, request: &LinkRequest) -> Option<String>;

    /// Resolves an import against its parent sheet, or the document for an
    /// inline stylesheet. Network loaders use their own URL and scheme checks.
    fn resolve_import(&self, parent: Option<&str>, href: &str) -> Option<String> {
        imports::file_reference(parent, href)
    }

    /// Returns the effective base URL of the stylesheet loaded via `href`
    /// (including any HTTP redirect target resolved during loading).
    fn sheet_base_url(&self, href: &str) -> Option<String> {
        self.resolve_import(None, href)
    }

    /// Resolves a CSS `url(...)` resource reference declared inside a stylesheet
    /// whose effective URL is `sheet_url`, or `None` to leave it as authored.
    ///
    /// Spec: CSS Values and Units Level 4 §4.3.1 (relative URLs inside an
    /// external stylesheet resolve relative to that stylesheet's URL).
    fn resolve_sheet_url(&self, sheet_url: &str, href: &str) -> Option<String> {
        let trimmed = href.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return None;
        }
        let resolved = imports::file_reference(Some(sheet_url), trimmed)?;
        match trimmed.find(['?', '#']) {
            Some(index) => Some(format!("{resolved}{}", &trimmed[index..])),
            None => Some(resolved),
        }
    }

    /// Returns a previously parsed and URL-rewritten stylesheet for
    /// `(base_url, text)` when the loader maintains a parsed-stylesheet cache.
    fn cached_parsed_stylesheet(
        &self,
        _base_url: Option<&str>,
        _text: &str,
    ) -> Option<Arc<Stylesheet>> {
        None
    }

    /// Stores a parsed and URL-rewritten stylesheet for `(base_url, text)`.
    fn store_parsed_stylesheet(
        &mut self,
        _base_url: Option<&str>,
        _text: &str,
        _sheet: &Arc<Stylesheet>,
    ) {
    }
}

impl<F> StylesheetLoader for F
where
    F: FnMut(&LinkRequest) -> Option<String>,
{
    fn load(&mut self, request: &LinkRequest) -> Option<String> {
        self(request)
    }
}

/// Loader for hosts that only collect `<style>` text.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoLoader;

impl StylesheetLoader for NoLoader {
    fn load(&mut self, _request: &LinkRequest) -> Option<String> {
        None
    }
}

/// File-system stylesheet loader for offline rendering.
///
/// Resolves `href` like a static file server: a relative reference resolves
/// against the document's directory, a server-absolute path (leading `/`)
/// against `server_root` (WPT harness parity: `/fonts/ahem.css` lives at the
/// corpus root, not beside the test). Absolute URLs with a scheme, protocol-
/// relative references, fragments, query strings, and paths that escape both
/// roots stay inert (`None`). A relative URL may reach a sibling directory
/// only within a server root containing the document. The canonical path
/// must remain inside the permitted tree after symlink resolution.
#[derive(Debug, Clone, Default)]
pub struct FileLoader {
    /// Directory of the document being rendered, for relative references.
    pub document_dir: Option<std::path::PathBuf>,
    /// File-system root for server-absolute (`/...`) references.
    pub server_root: Option<std::path::PathBuf>,
}

impl FileLoader {
    /// Loader with both roots set.
    #[must_use]
    pub fn new(
        document_dir: Option<std::path::PathBuf>,
        server_root: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            document_dir,
            server_root,
        }
    }

    /// Resolves `href` to a file inside one of the roots, or `None`.
    #[must_use]
    pub fn resolve(&self, href: &str) -> Option<std::path::PathBuf> {
        let href = href.trim();
        if href.is_empty() {
            return None;
        }
        let href = href.split(['#', '?']).next().unwrap_or("");
        if href.is_empty() || href.starts_with("data:") || href.starts_with("//") {
            return None;
        }
        // An already-absolute `file:` reference resolves straight to disk; the
        // document root still bounds it.
        if let Some(rest) = href.strip_prefix("file://") {
            let path = std::path::PathBuf::from(rest).canonicalize().ok()?;
            if let Some(dir) = &self.document_dir {
                let root = dir.canonicalize().ok()?;
                return path.starts_with(&root).then_some(path);
            }
            return Some(path);
        }
        if href.contains("://") {
            return None;
        }
        // Spec: WHATWG URL §4.4 (relative state, path state). The
        // document directory supplies the starting point. A configured
        // server root supplies the upper bound when it contains the page.
        let (base, tail, absolute) = if let Some(path) = href.strip_prefix('/') {
            (self.server_root.as_ref()?, path, true)
        } else {
            (self.document_dir.as_ref()?, href, false)
        };
        let mut path = base.canonicalize().ok()?;
        let boundary = if absolute {
            path.clone()
        } else {
            self.server_root
                .as_ref()
                .and_then(|root| root.canonicalize().ok())
                .filter(|root| path.starts_with(root))
                .unwrap_or_else(|| path.clone())
        };
        for part in tail.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    if path == boundary || !path.pop() {
                        return None;
                    }
                }
                _ => path.push(part),
            }
        }
        if !path.starts_with(&boundary) {
            return None;
        }
        let resolved = path.canonicalize().ok()?;
        (resolved.starts_with(boundary) && resolved.is_file()).then_some(resolved)
    }

    /// Reads one resolved stylesheet as UTF-8 text.
    #[must_use]
    pub fn read(&self, href: &str) -> Option<String> {
        let path = self.resolve(href)?;
        if path.extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case("png")
                || ext.eq_ignore_ascii_case("jpg")
                || ext.eq_ignore_ascii_case("ttf")
        }) {
            return None;
        }
        std::fs::read_to_string(path).ok()
    }

    /// Reads one resolved URL as raw bytes (images, fonts, ICC profiles).
    #[must_use]
    pub fn read_bytes(&self, href: &str) -> Option<Vec<u8>> {
        let path = self.resolve(href)?;
        std::fs::read(path).ok()
    }
}

impl StylesheetLoader for FileLoader {
    fn load(&mut self, request: &LinkRequest) -> Option<String> {
        self.read(&request.href)
    }
}

/// Everything the collector knows about one applicable `<link rel=stylesheet>` before the
/// host supplies its text.
///
/// `href` is the attribute text verbatim: resolving it against the document base URL and
/// fetching it are the loader's job (WHATWG HTML §4.2.4). The collector only asks for links
/// that would participate in the cascade if text arrived, so `href` is always present here.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkRequest {
    /// The `<link>` element the text will be applied for.
    pub element: NodeSlot,
    /// `href` attribute text, verbatim.
    pub href: String,
    /// `type` attribute when present; already known to be absent, empty, or `text/css`.
    pub type_hint: Option<String>,
    /// `media` attribute parsed as a typed condition.
    pub media: MediaQueryList,
    /// `title` attribute, the selection key for an alternate style sheet set.
    pub title: Option<String>,
}

/// Where a collected author sheet came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetSource {
    /// Text of a `<style>` element (WHATWG HTML §4.2.6).
    StyleElement,
    /// Text a [`StylesheetLoader`] supplied for a `<link rel=stylesheet>` (WHATWG HTML
    /// §4.2.4).
    LinkElement,
}

/// One author sheet in document order, with the element-level condition that gates it.
#[derive(Debug, Clone, PartialEq)]
pub struct CollectedSheet {
    /// Host for a shadow-tree sheet. Document sheets have no host.
    pub host: Option<NodeSlot>,
    /// The `<style>` or `<link>` element the sheet belongs to.
    pub element: NodeSlot,
    /// Which kind of element produced the sheet.
    pub source: SheetSource,
    /// Parsed `media` attribute; an empty query list matches every environment.
    ///
    /// Spec: WHATWG HTML §4.2.4 (`link`) and §4.2.6 (`style`), Media Queries Level 4 §3.
    pub media: MediaQueryList,
    /// Conditions on all ancestors of this imported stylesheet.
    pub ancestor_media: Vec<MediaQueryList>,
    /// The parsed stylesheet, with its diagnostics preserved.
    pub sheet: Arc<Stylesheet>,
}

impl CollectedSheet {
    /// Whether the element's `media` attribute matches `environment`.
    ///
    /// An invalid `media` attribute parses to the spec's error-recovery form (Media Queries
    /// Level 4 §3, `not all`) and therefore matches nothing; the typed list keeps that
    /// visible instead of turning a parse failure into "all".
    #[must_use]
    pub fn matches(&self, environment: &MediaEnvironment) -> bool {
        self.media.matches(environment)
            && self
                .ancestor_media
                .iter()
                .all(|query| query.matches(environment))
    }
}

/// Declarations parsed from one element's `style` attribute.
///
/// Spec: CSS Style Attributes Level 1 §3 and CSS Syntax Level 3 §5.4.4. Invalid
/// declarations are dropped by the declaration-list parse exactly as the cascade boundary
/// drops them; `text` keeps the authored attribute observable so a host CSSOM can report
/// what recovery discarded.
#[derive(Debug, Clone, PartialEq)]
pub struct InlineStyle {
    /// Element carrying the attribute.
    pub element: NodeSlot,
    /// Attribute text exactly as authored.
    pub text: String,
    /// Declarations in source order.
    pub declarations: Vec<RawDeclaration>,
}

/// Why a styling element contributed no author sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InertReason {
    /// A `<link rel=stylesheet>` whose text the host loader did not supply.
    ///
    /// Fetching is an embedder capability; this collector reports the gap rather than
    /// substituting an empty sheet.
    Unsupported,
    /// A `<link rel=stylesheet>` with no `href`, which is not a stylesheet link (WHATWG
    /// HTML §4.2.4).
    NoHref,
    /// `<link rel="alternate stylesheet">`: displaced until the embedder selects its title.
    Alternate,
    /// A disabled element or sheet stays in its tree but does not participate in the cascade.
    Disabled,
    /// The `type` attribute names a language that is not CSS, so the sheet is not applied
    /// (WHATWG HTML §4.2.4 and §4.2.6).
    NotCssType {
        /// The attribute value as authored.
        type_hint: String,
    },
    /// A `style` or `link` element in a namespace this collector does not style.
    ForeignNamespace {
        /// Namespace URI, `None` for the null namespace.
        namespace: Option<String>,
    },
}

/// One styling element that did not reach the author cascade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InertStyle {
    /// The `<style>` or `<link>` element.
    pub element: NodeSlot,
    /// `href` attribute when the element is a link.
    pub href: Option<String>,
    /// `title` attribute, the selection key for an alternate sheet set.
    pub title: Option<String>,
    /// Why the element contributes nothing.
    pub reason: InertReason,
}

impl InertStyle {
    /// Records `element` and its link attributes with `reason`.
    fn new(document: &Document, element: NodeSlot, reason: InertReason) -> Result<Self, DomError> {
        Ok(Self {
            element,
            href: document.attribute(element, "href")?.map(str::to_owned),
            title: document.attribute(element, "title")?.map(str::to_owned),
            reason,
        })
    }
}

/// Everything one collection pass found, in tree order.
///
/// `sheets` and `inert` partition the elements that claim a stylesheet role: such a
/// `<style>` or `<link>` appears in exactly one of them, while a `<link>` whose `rel` lacks
/// `stylesheet` appears in neither because it never claimed that role. `inline` cuts across
/// both, because any element may carry a `style` attribute and inline declarations
/// participate in the cascade beside (not inside) the sheet list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CollectedStyles {
    sheets: Vec<CollectedSheet>,
    inline: Vec<InlineStyle>,
    inert: Vec<InertStyle>,
    import_failures: Vec<ImportFailure>,
}

impl CollectedStyles {
    /// Applies `@color-profile` rules to `color(--name ...)` uses.
    ///
    /// Spec: W3C CSS Color Module Level 5 §7 (custom profiles) & §4.2 (the
    /// `color()` function with a custom profile name).
    ///
    /// Scans every collected sheet for
    /// `@color-profile --name { src: <url> }`, fetches each profile once
    /// through `fetch`, and rewrites literal-channel
    /// `color(--name c1 c2 c3 [/ a])` functions to the ICC-computed
    /// `color(srgb r g b [/ a])` in the cascade's flattened rules. Returns
    /// the profile names that resolved.
    ///
    /// Only all-literal channels rewrite; anything dynamic (`var()`,
    /// `currentcolor`, `calc()` with references, `none`) stays as authored
    /// and fails closed at parse time. A missing or undecodable profile
    /// leaves its uses untouched (the typed `InvalidColorSpace` refusal).
    /// Inline `style` attributes are not sheets and are not rewritten.
    pub fn apply_color_profiles(&mut self, fetch: &dyn Fn(&str) -> Option<Vec<u8>>) -> Vec<String> {
        use ae_codec::parse_icc_profile;
        use ae_css::stylesheet::CssRule;

        let mut by_host = std::collections::HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for collected in &self.sheets {
            for rule in &collected.sheet.rules {
                let CssRule::Unknown(at) = rule else {
                    continue;
                };
                if !at.name.eq_ignore_ascii_case("color-profile") {
                    continue;
                }
                let Some(name) = color_profile_name(&at.prelude) else {
                    continue;
                };
                let profiles = by_host
                    .entry(collected.host)
                    .or_insert_with(std::collections::HashMap::new);
                if profiles.contains_key(&name) {
                    continue;
                }
                let block = at.block.as_deref().unwrap_or(&[]);
                let Some(src) = color_profile_src(block) else {
                    continue;
                };
                let Some(bytes) = fetch(&src) else {
                    continue;
                };
                if let Ok(profile) = parse_icc_profile(&bytes) {
                    profiles.insert(name.clone(), profile);
                    order.push(name);
                }
            }
        }
        for collected in &mut self.sheets {
            let Some(profiles) = by_host.get(&collected.host) else {
                continue;
            };
            let mut sheet = (*collected.sheet).clone();
            let mut changed = false;
            for rule in &mut sheet.style_rules {
                for declaration in &mut rule.declarations {
                    changed |= rewrite_profile_colors(&mut declaration.value, profiles);
                }
            }
            if changed {
                collected.sheet = std::sync::Arc::new(sheet);
            }
        }
        order
    }

    /// Import edges omitted during stylesheet loading, in traversal order.
    #[must_use]
    pub fn import_failures(&self) -> &[ImportFailure] {
        &self.import_failures
    }

    /// Author sheets in cascade order, including imports immediately before their owner.
    #[must_use]
    pub fn sheets(&self) -> &[CollectedSheet] {
        &self.sheets
    }

    /// Author sheets whose `media` attribute matches `environment`, in document order.
    ///
    /// This is the list `RenderTree::build_with_sheets` consumes. A non-matching sheet is
    /// displaced for this environment but stays observable through [`Self::sheets`], so no
    /// collection decision is silent.
    #[must_use]
    pub fn sheets_matching(&self, environment: &MediaEnvironment) -> Vec<Arc<Stylesheet>> {
        self.sheets
            .iter()
            .filter(|entry| entry.host.is_none() && entry.matches(environment))
            .map(|entry| Arc::clone(&entry.sheet))
            .collect()
    }

    /// Media-matched stylesheets by shadow host, in tree order within each root.
    ///
    /// Spec: CSS Scoping §3.1, shadow trees and their descendants.
    #[must_use]
    pub fn shadow_sheets_matching(
        &self,
        environment: &MediaEnvironment,
    ) -> std::collections::HashMap<NodeSlot, Vec<Arc<Stylesheet>>> {
        let mut groups = std::collections::HashMap::<_, Vec<_>>::new();
        for entry in &self.sheets {
            if let Some(host) = entry.host
                && entry.matches(environment)
            {
                groups
                    .entry(host)
                    .or_default()
                    .push(Arc::clone(&entry.sheet));
            }
        }
        groups
    }

    /// Inline `style` attribute declarations, one entry per element that carries the
    /// attribute, in tree order.
    #[must_use]
    pub fn inline(&self) -> &[InlineStyle] {
        &self.inline
    }

    /// The inline declarations for `element`, or `None` when it has no `style` attribute.
    #[must_use]
    pub fn inline_for(&self, element: NodeSlot) -> Option<&InlineStyle> {
        self.inline.iter().find(|entry| entry.element == element)
    }

    /// Styling elements that contributed no author sheet, in tree order.
    #[must_use]
    pub fn inert(&self) -> &[InertStyle] {
        &self.inert
    }
}

/// Spec: CSSOM §6.2.3 and §6.4. A live list contains associated sheets
/// in tree order, including disabled and media-mismatched sheets. Ordinary
/// child links keep nested shadow trees and inert template contents separate.
pub(super) fn sheet_owners(document: &Document, root: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
    if root != document.root() && document.shadow_host(root)?.is_none() {
        return Err(DomError::TypeMismatch);
    }
    let mut result = Vec::new();
    if !document.is_connected(root)? {
        return Ok(result);
    }
    let mut pending = Vec::new();
    if let Some(child) = document.first_child(root)? {
        pending.push(child);
    }
    while let Some(node) = pending.pop() {
        if let Some(next) = document.next_sibling(node)? {
            pending.push(next);
        }
        if let Some(child) = document.first_child(node)? {
            pending.push(child);
        }
        if is_sheet_owner(document, node)? {
            result.push(node);
        }
    }
    Ok(result)
}

/// Whether an element of `local_name` in `namespace` can own a style sheet: an
/// HTML `style` or `link`, or an SVG `style`.
///
/// Spec: WHATWG HTML §4.2.4 and §4.2.6, and SVG 2 §6.2 (the SVG `style`
/// element applies to the whole document it is in).
fn styles_document(namespace: Option<&str>, local_name: &str) -> bool {
    match namespace {
        Some(HTML_NAMESPACE_URI) => matches!(local_name, "style" | "link"),
        Some(SVG_NAMESPACE_URI) => local_name == "style",
        _ => false,
    }
}

pub(super) fn is_sheet_owner(document: &Document, node: NodeSlot) -> Result<bool, DomError> {
    if document.node_type(node)? != 1 {
        return Ok(false);
    }
    let name = document.element_local_name(node)?;
    if !styles_document(document.element_namespace_uri(node)?, name)
        || !document.attribute(node, "type")?.is_none_or(is_css_type)
    {
        return Ok(false);
    }
    if name == "style" {
        return Ok(true);
    }
    Ok(document
        .attribute(node, "href")?
        .is_some_and(|href| !href.trim().is_empty())
        && document.attribute(node, "rel")?.is_some_and(|rel| {
            rel.split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("stylesheet"))
        }))
}

/// Returns whether `node` is an HTML `<link>` element whose attributes describe
/// an active, fetchable external stylesheet (`rel` includes `stylesheet` and not
/// `alternate`, `disabled` is absent, `type` is absent or CSS, `href` is non-empty).
///
/// Spec: WHATWG HTML §4.2.4 & §4.2.4.11 ("Link type `stylesheet`").
pub(crate) fn is_active_stylesheet_link(
    document: &Document,
    node: NodeSlot,
) -> Result<bool, DomError> {
    if document.node_type(node)? != 1
        || document.element_namespace_uri(node)? != Some(HTML_NAMESPACE_URI)
        || document.element_local_name(node)? != "link"
    {
        return Ok(false);
    }
    if document.attribute(node, "disabled")?.is_some()
        || !document.attribute(node, "type")?.is_none_or(is_css_type)
    {
        return Ok(false);
    }
    let Some(href) = document.attribute(node, "href")? else {
        return Ok(false);
    };
    if href.trim().is_empty() {
        return Ok(false);
    }
    let Some(rel) = document.attribute(node, "rel")? else {
        return Ok(false);
    };
    let mut has_stylesheet = false;
    for token in rel.split_ascii_whitespace() {
        if token.eq_ignore_ascii_case("alternate") {
            return Ok(false);
        }
        if token.eq_ignore_ascii_case("stylesheet") {
            has_stylesheet = true;
        }
    }
    Ok(has_stylesheet)
}

/// Builds a [`LinkRequest`] for an HTML `<link>` element with a non-empty `href`.
///
/// # Errors
/// Returns [`DomError`] if the element attributes cannot be inspected.
pub fn link_request_for_element(
    document: &Document,
    owner: NodeSlot,
) -> Result<Option<LinkRequest>, DomError> {
    let Some(href) = document.attribute(owner, "href")? else {
        return Ok(None);
    };
    if href.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(LinkRequest {
        element: owner,
        href: href.to_owned(),
        type_hint: document.attribute(owner, "type")?.map(str::to_owned),
        media: media_attribute(document, owner)?,
        title: document.attribute(owner, "title")?.map(str::to_owned),
    }))
}

/// Effective CSS source text for a connected `<style>` or `<link rel=stylesheet>` owner,
/// honoring any active CSSOM rule override (`insertRule`, `deleteRule`, `style` edits).
///
/// # Errors
/// Returns [`DomError`] if the element cannot be inspected.
pub fn effective_sheet_text<S: std::hash::BuildHasher>(
    document: &Document,
    owner: NodeSlot,
    loader: &mut dyn StylesheetLoader,
    overrides: &std::collections::HashMap<NodeSlot, String, S>,
) -> Result<Option<String>, DomError> {
    if !document.is_connected(owner)? || !is_sheet_owner(document, owner)? {
        return Ok(None);
    }
    if let Some(text) = overrides.get(&owner) {
        return Ok(Some(text.clone()));
    }
    if document.element_local_name(owner)? == "style" {
        return child_text_content(document, owner).map(Some);
    }
    let Some(href) = document.attribute(owner, "href")? else {
        return Ok(None);
    };
    let request = LinkRequest {
        element: owner,
        href: href.to_owned(),
        type_hint: document.attribute(owner, "type")?.map(str::to_owned),
        media: media_attribute(document, owner)?,
        title: document.attribute(owner, "title")?.map(str::to_owned),
    };
    Ok(Some(loader.load(&request).unwrap_or_default()))
}

/// Collects every styling element of `document` in tree order.
///
/// Spec: WHATWG HTML §4.2.4 and §4.2.6, CSS Cascade Level 5 §6.4.4, CSS Style Attributes
/// Level 1 §3.
///
/// `<style>` text is parsed with [`Stylesheet::parse`], so malformed CSS is retained as a
/// sheet with diagnostics. `<link rel=stylesheet>` text comes from `loader` and nothing is
/// fetched here. Inline `style` attributes are parsed but never folded into a sheet.
///
/// # Errors
/// Returns [`DomError`] when a tree or attribute read fails. Collection is all-or-nothing:
/// a document that cannot be walked yields no partial [`CollectedStyles`].
pub fn collect_stylesheets(
    document: &Document,
    loader: &mut dyn StylesheetLoader,
) -> Result<CollectedStyles, DomError> {
    collect_stylesheets_with_overrides(document, loader, &std::collections::HashMap::new())
}

/// Collects every styling element of `document` in tree order, substituting CSSOM
/// rule-list overrides from `overrides` when present (CSSOM §6.4).
///
/// # Errors
/// Returns [`DomError`] when a tree or attribute read fails.
#[allow(clippy::implicit_hasher)]
pub fn collect_stylesheets_with_overrides(
    document: &Document,
    loader: &mut dyn StylesheetLoader,
    overrides: &std::collections::HashMap<NodeSlot, String>,
) -> Result<CollectedStyles, DomError> {
    let mut collected = CollectedStyles::default();
    document.visit_shadow_including_elements(|node, host| {
        if let Some(text) = document.attribute(node, "style")? {
            collected.inline.push(InlineStyle {
                element: node,
                text: text.to_owned(),
                declarations: parse_declaration_list(text),
            });
        }
        let local_name = document.element_local_name(node)?;
        if !matches!(local_name, "style" | "link") {
            return Ok(());
        }
        let namespace = document.element_namespace_uri(node)?;
        if !styles_document(namespace, local_name) {
            let namespace = namespace.map(str::to_owned);
            collected.inert.push(InertStyle::new(
                document,
                node,
                InertReason::ForeignNamespace { namespace },
            )?);
            return Ok(());
        }
        if document.style_sheet_disabled(node)? {
            collected
                .inert
                .push(InertStyle::new(document, node, InertReason::Disabled)?);
            return Ok(());
        }
        if local_name == "style" {
            collect_style_element(document, node, host, loader, overrides, &mut collected)
        } else {
            collect_link_element(document, node, host, loader, overrides, &mut collected)
        }
    })?;
    imports::expand(document, loader, &mut collected)?;
    Ok(collected)
}

/// Collects one HTML `<style>` element.
///
/// The sheet text is the element's child text content (or its active CSSOM override), so a
/// nested element's text (reached only through DOM manipulation, never the parser's RAWTEXT
/// tokenization) is not part of the sheet.
/// Parses `text` and rewrites relative URLs against `base_url`, reusing a
/// loader-owned parsed stylesheet cache when available.
pub(super) fn parse_stylesheet_cached(
    loader: &mut dyn StylesheetLoader,
    base_url: Option<&str>,
    text: &str,
) -> Arc<Stylesheet> {
    if let Some(cached) = loader.cached_parsed_stylesheet(base_url, text) {
        return cached;
    }
    let parsed = rewrite_sheet_urls(Stylesheet::parse(text), base_url, loader);
    loader.store_parsed_stylesheet(base_url, text, &parsed);
    parsed
}

fn collect_style_element(
    document: &Document,
    element: NodeSlot,
    host: Option<NodeSlot>,
    loader: &mut dyn StylesheetLoader,
    overrides: &std::collections::HashMap<NodeSlot, String>,
    collected: &mut CollectedStyles,
) -> Result<(), DomError> {
    let type_hint = document.attribute(element, "type")?.map(str::to_owned);
    if let Some(hint) = type_hint.as_deref()
        && !is_css_type(hint)
    {
        collected.inert.push(InertStyle::new(
            document,
            element,
            InertReason::NotCssType {
                type_hint: hint.to_owned(),
            },
        )?);
        return Ok(());
    }
    let css_text = match overrides.get(&element) {
        Some(override_text) => override_text.clone(),
        None => child_text_content(document, element)?,
    };
    collected.sheets.push(CollectedSheet {
        host,
        element,
        source: SheetSource::StyleElement,
        ancestor_media: Vec::new(),
        media: media_attribute(document, element)?,
        sheet: parse_stylesheet_cached(loader, None, &css_text),
    });
    Ok(())
}

/// Collects one `<link>` element, or reports why it is not a stylesheet link.
///
/// Spec: WHATWG HTML §4.2.4. The `rel` token list decides whether the element is a
/// stylesheet link at all; a link that never claimed the type is not our business and is
/// skipped without an inert record.
fn collect_link_element(
    document: &Document,
    element: NodeSlot,
    host: Option<NodeSlot>,
    loader: &mut dyn StylesheetLoader,
    overrides: &std::collections::HashMap<NodeSlot, String>,
    collected: &mut CollectedStyles,
) -> Result<(), DomError> {
    let Some(rel) = document.attribute(element, "rel")? else {
        return Ok(());
    };
    let mut stylesheet = false;
    let mut alternate = false;
    for token in rel.split_ascii_whitespace() {
        if token.eq_ignore_ascii_case("stylesheet") {
            stylesheet = true;
        } else if token.eq_ignore_ascii_case("alternate") {
            alternate = true;
        }
    }
    if !stylesheet {
        return Ok(());
    }
    if alternate {
        collected
            .inert
            .push(InertStyle::new(document, element, InertReason::Alternate)?);
        return Ok(());
    }
    if document.attribute(element, "disabled")?.is_some() {
        collected
            .inert
            .push(InertStyle::new(document, element, InertReason::Disabled)?);
        return Ok(());
    }
    let type_hint = document.attribute(element, "type")?.map(str::to_owned);
    if let Some(hint) = type_hint.as_deref()
        && !is_css_type(hint)
    {
        collected.inert.push(InertStyle::new(
            document,
            element,
            InertReason::NotCssType {
                type_hint: hint.to_owned(),
            },
        )?);
        return Ok(());
    }
    let Some(href) = document.attribute(element, "href")? else {
        collected
            .inert
            .push(InertStyle::new(document, element, InertReason::NoHref)?);
        return Ok(());
    };
    let media = media_attribute(document, element)?;
    if let Some(override_text) = overrides.get(&element) {
        let base_url = loader.sheet_base_url(href);
        collected.sheets.push(CollectedSheet {
            host,
            element,
            source: SheetSource::LinkElement,
            ancestor_media: Vec::new(),
            media,
            sheet: parse_stylesheet_cached(loader, base_url.as_deref(), override_text),
        });
        return Ok(());
    }
    let request = LinkRequest {
        element,
        href: href.to_owned(),
        type_hint,
        media: media.clone(),
        title: document.attribute(element, "title")?.map(str::to_owned),
    };
    match loader.load(&request) {
        Some(text) => {
            let base_url = loader.sheet_base_url(href);
            collected.sheets.push(CollectedSheet {
                host,
                element,
                source: SheetSource::LinkElement,
                ancestor_media: Vec::new(),
                media,
                sheet: parse_stylesheet_cached(loader, base_url.as_deref(), &text),
            });
        }
        None => collected.inert.push(InertStyle::new(
            document,
            element,
            InertReason::Unsupported,
        )?),
    }
    Ok(())
}

/// Whether a `type` attribute value names CSS; an absent or empty hint means CSS.
fn is_css_type(hint: &str) -> bool {
    let hint = hint.trim_ascii();
    hint.is_empty() || hint.eq_ignore_ascii_case("text/css")
}

/// Parses a styling element's `media` attribute for a cascade step that reads it.
///
/// Spec: WHATWG HTML §4.2.4 and §4.2.6, Media Queries Level 4 §3. A `media` attribute that
/// fails to parse takes the spec's `not all` recovery form rather than being treated as
/// "all".
fn media_attribute(document: &Document, element: NodeSlot) -> Result<MediaQueryList, DomError> {
    let Some(text) = document.attribute(element, "media")? else {
        return Ok(parse_media_query_list(&[]));
    };
    Ok(parse_media_query_list(&parse_component_values_str(text)))
}

/// CSSOM "child text content": the element's direct `Text` children, concatenated.
///
/// Spec: CSSOM §3 (CSS style sheets). A `<style>` element's sheet text is its child text
/// content, so text inside a nested element is not part of the sheet.
fn child_text_content(document: &Document, element: NodeSlot) -> Result<String, DomError> {
    let mut text = String::new();
    let mut child = document.first_child(element)?;
    while let Some(node) = child {
        if document.node_type(node)? == NODE_TYPE_TEXT {
            text.push_str(&document.text_content(node)?);
        }
        child = document.next_sibling(node)?;
    }
    Ok(text)
}

/// Extracts the `--name` from an `@color-profile` prelude.
fn color_profile_name(prelude: &[ComponentValue]) -> Option<String> {
    let mut idents = prelude
        .iter()
        .filter(|item| !matches!(item, ComponentValue::PreservedToken(Token::Whitespace)));
    match (idents.next(), idents.next()) {
        (Some(ComponentValue::PreservedToken(Token::Ident(name))), None)
            if name.starts_with("--") =>
        {
            Some(name.to_ascii_lowercase())
        }
        _ => None,
    }
}

/// Extracts the first `src` URL from an `@color-profile` block.
fn color_profile_src(block: &[ComponentValue]) -> Option<String> {
    let mut items = block.iter().peekable();
    while let Some(item) = items.next() {
        let is_src = matches!(item, ComponentValue::PreservedToken(Token::Ident(name)) if name.eq_ignore_ascii_case("src"));
        if !is_src {
            continue;
        }
        let mut colon = false;
        for next in items.by_ref() {
            match next {
                ComponentValue::PreservedToken(Token::Whitespace) => {}
                ComponentValue::PreservedToken(Token::Colon) => {
                    colon = true;
                    break;
                }
                _ => break,
            }
        }
        if !colon {
            continue;
        }
        for next in items.by_ref() {
            match next {
                ComponentValue::PreservedToken(Token::Semicolon | Token::Comma) => break,
                ComponentValue::PreservedToken(Token::Url(url)) => return Some(url.clone()),
                ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("url") => {
                    for arg in value {
                        if let ComponentValue::PreservedToken(Token::String(text)) = arg {
                            return Some(text.clone());
                        }
                    }
                    break;
                }
                _ => {}
            }
        }
    }
    None
}

/// Rewrites `color(--name ...)` functions with literal channels to ICC-computed
/// `color(srgb ...)` in place; returns whether anything changed.
fn rewrite_profile_colors(
    values: &mut [ComponentValue],
    profiles: &std::collections::HashMap<String, ae_codec::IccMatrixProfile>,
) -> bool {
    let mut changed = false;
    for value in values.iter_mut() {
        match value {
            ComponentValue::Function { name, value: args } => {
                changed |= rewrite_profile_colors(args, profiles);
                if name.eq_ignore_ascii_case("color") {
                    changed |= rewrite_one_profile_color(args, profiles);
                }
            }
            ComponentValue::SimpleBlock { value: inner, .. } => {
                changed |= rewrite_profile_colors(inner, profiles);
            }
            ComponentValue::PreservedToken(_) => {}
        }
    }
    changed
}

/// Rewrites one `color(--name c1 c2 c3 [/ a])` with literal channels.
fn rewrite_one_profile_color(
    args: &mut Vec<ComponentValue>,
    profiles: &std::collections::HashMap<String, ae_codec::IccMatrixProfile>,
) -> bool {
    let mut channels: Vec<&ComponentValue> = Vec::new();
    let mut alpha: Option<&ComponentValue> = None;
    let mut seen_slash = false;
    for item in args.iter() {
        match item {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Delim('/')) if !seen_slash => {
                seen_slash = true;
            }
            _ if seen_slash => {
                if alpha.is_some() {
                    return false;
                }
                alpha = Some(item);
            }
            _ => channels.push(item),
        }
    }
    if seen_slash && alpha.is_none() {
        return false;
    }
    if channels.len() != 4 {
        return false;
    }
    let ComponentValue::PreservedToken(Token::Ident(profile_name)) = channels[0] else {
        return false;
    };
    if !profile_name.starts_with("--") {
        return false;
    }
    let Some(profile) = profiles.get(&profile_name.to_ascii_lowercase()) else {
        return false;
    };
    let mut literal = [0.0f64; 3];
    for (index, channel) in channels[1..4].iter().enumerate() {
        let Some(value) = profile_channel_literal(channel) else {
            return false;
        };
        literal[index] = value;
    }
    let alpha_value = match alpha {
        None => 1.0,
        Some(item) => {
            let Some(value) = profile_channel_literal(item) else {
                return false;
            };
            value.clamp(0.0, 1.0)
        }
    };
    let srgb = profile.map_rgb(literal);
    // `map_rgb` yields linear-light sRGB; `color(srgb ...)` takes gamma-encoded
    // channels, so encode here (sign-preserving for extended values).
    let encoded = [
        ae_css::color::linear_to_srgb(srgb[0]),
        ae_css::color::linear_to_srgb(srgb[1]),
        ae_css::color::linear_to_srgb(srgb[2]),
    ];
    let mut rewritten = vec![
        ComponentValue::PreservedToken(Token::Ident("srgb".to_owned())),
        number_token(encoded[0]),
        number_token(encoded[1]),
        number_token(encoded[2]),
    ];
    if seen_slash {
        rewritten.push(ComponentValue::PreservedToken(Token::Delim('/')));
        rewritten.push(number_token(alpha_value));
    }
    *args = rewritten;
    true
}

/// Reads one literal profile channel (`<number>` or `<percentage>` as written).
fn profile_channel_literal(item: &ComponentValue) -> Option<f64> {
    match item {
        ComponentValue::PreservedToken(Token::Number { value, .. }) => Some(*value),
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => Some(*value / 100.0),
        _ => None,
    }
}

/// Builds a `<number>` token with full `f64` precision.
fn number_token(value: f64) -> ComponentValue {
    ComponentValue::PreservedToken(Token::Number {
        value,
        int_value: None,
        has_sign: value < 0.0,
    })
}

/// Rewrites relative `url(...)` component values in an external or imported
/// stylesheet against `sheet_url` (CSS Values 4 §4.3.1).
pub(super) fn rewrite_sheet_urls(
    sheet: Arc<Stylesheet>,
    sheet_url: Option<&str>,
    loader: &dyn StylesheetLoader,
) -> Arc<Stylesheet> {
    let Some(sheet_url) = sheet_url else {
        return sheet;
    };
    if !sheet_has_url(&sheet) {
        return sheet;
    }
    let mut owned = (*sheet).clone();
    let mut changed = false;
    for rule in &mut owned.style_rules {
        for declaration in &mut rule.declarations {
            changed |= rewrite_values_urls(&mut declaration.value, sheet_url, loader);
        }
    }
    for font_face in &mut owned.font_faces {
        for descriptor in &mut font_face.descriptors {
            changed |= rewrite_values_urls(&mut descriptor.value, sheet_url, loader);
        }
    }
    for keyframe in owned.keyframes.values_mut() {
        for block in &mut keyframe.keyframes {
            for declaration in &mut block.declarations {
                changed |= rewrite_values_urls(&mut declaration.value, sheet_url, loader);
            }
        }
    }
    for prop in &mut owned.property_rules {
        if let Some(initial) = &mut prop.initial_value {
            changed |= rewrite_values_urls(initial, sheet_url, loader);
        }
    }
    for prop in owned.properties.values_mut() {
        if let Some(initial) = &mut prop.initial_value {
            changed |= rewrite_values_urls(initial, sheet_url, loader);
        }
    }
    for scoped in &mut owned.scoped_definitions {
        if let ae_css::stylesheet::NamedDefinition::Animation(keyframe) = &mut scoped.definition {
            for block in &mut keyframe.keyframes {
                for declaration in &mut block.declarations {
                    changed |= rewrite_values_urls(&mut declaration.value, sheet_url, loader);
                }
            }
        }
    }
    for rule in &mut owned.rules {
        changed |= rewrite_rule_urls(rule, sheet_url, loader);
    }
    if changed { Arc::new(owned) } else { sheet }
}

fn sheet_has_url(sheet: &Stylesheet) -> bool {
    use ae_css::stylesheet::{CssRule, NamedDefinition};

    fn values_have_url(values: &[ComponentValue]) -> bool {
        values.iter().any(|cv| match cv {
            ComponentValue::PreservedToken(Token::Url(_)) => true,
            ComponentValue::Function { name, value } => {
                name.eq_ignore_ascii_case("url") || values_have_url(value)
            }
            ComponentValue::SimpleBlock { value, .. } => values_have_url(value),
            ComponentValue::PreservedToken(_) => false,
        })
    }

    fn decls_have_url(decls: &[RawDeclaration]) -> bool {
        decls.iter().any(|d| values_have_url(&d.value))
    }

    fn rules_have_url(rules: &[CssRule]) -> bool {
        rules.iter().any(|rule| match rule {
            CssRule::Unknown(at) => at.block.as_deref().is_some_and(values_have_url),
            CssRule::LayerBlock { rules, .. }
            | CssRule::Media { rules, .. }
            | CssRule::Supports { rules, .. }
            | CssRule::Container { rules, .. }
            | CssRule::Scope { rules, .. } => rules_have_url(rules),
            _ => false,
        })
    }

    sheet
        .style_rules
        .iter()
        .any(|r| decls_have_url(&r.declarations))
        || sheet
            .font_faces
            .iter()
            .any(|f| decls_have_url(&f.descriptors))
        || sheet
            .keyframes
            .values()
            .any(|k| k.keyframes.iter().any(|b| decls_have_url(&b.declarations)))
        || sheet
            .property_rules
            .iter()
            .any(|p| p.initial_value.as_deref().is_some_and(values_have_url))
        || sheet
            .scoped_definitions
            .iter()
            .any(|s| match &s.definition {
                NamedDefinition::Animation(k) => {
                    k.keyframes.iter().any(|b| decls_have_url(&b.declarations))
                }
                NamedDefinition::Counter(_) | NamedDefinition::FeatureValues(_) => false,
            })
        || rules_have_url(&sheet.rules)
}

fn rewrite_rule_urls(
    rule: &mut ae_css::stylesheet::CssRule,
    sheet_url: &str,
    loader: &dyn StylesheetLoader,
) -> bool {
    use ae_css::stylesheet::{CssRule, StyleRuleContent};

    fn rewrite_contents(
        contents: &mut [StyleRuleContent],
        sheet_url: &str,
        loader: &dyn StylesheetLoader,
    ) -> bool {
        let mut changed = false;
        for item in contents {
            match item {
                StyleRuleContent::Declaration(decl) => {
                    changed |= rewrite_values_urls(&mut decl.value, sheet_url, loader);
                }
                StyleRuleContent::Rule(rule) => {
                    changed |= rewrite_rule_urls(rule, sheet_url, loader);
                }
            }
        }
        changed
    }

    match rule {
        CssRule::Style(style_rule) => rewrite_contents(&mut style_rule.contents, sheet_url, loader),
        CssRule::NestedDeclarations(decls) => decls.iter_mut().fold(false, |acc, d| {
            acc | rewrite_values_urls(&mut d.value, sheet_url, loader)
        }),
        CssRule::LayerBlock { rules, .. }
        | CssRule::Media { rules, .. }
        | CssRule::Supports { rules, .. }
        | CssRule::Container { rules, .. }
        | CssRule::Scope { rules, .. } => rules.iter_mut().fold(false, |acc, r| {
            acc | rewrite_rule_urls(r, sheet_url, loader)
        }),
        CssRule::StartingStyle(starting) => {
            rewrite_contents(&mut starting.contents, sheet_url, loader)
        }
        CssRule::FontFace(ff) => ff.descriptors.iter_mut().fold(false, |acc, d| {
            acc | rewrite_values_urls(&mut d.value, sheet_url, loader)
        }),
        CssRule::Property(prop) => prop
            .initial_value
            .as_mut()
            .is_some_and(|v| rewrite_values_urls(v, sheet_url, loader)),
        CssRule::Keyframes(kf) => kf.keyframes.iter_mut().fold(false, |acc, b| {
            acc | b.declarations.iter_mut().fold(false, |inner, d| {
                inner | rewrite_values_urls(&mut d.value, sheet_url, loader)
            })
        }),
        CssRule::Unknown(at) => at
            .block
            .as_mut()
            .is_some_and(|b| rewrite_values_urls(b, sheet_url, loader)),
        CssRule::FontPaletteValues(_)
        | CssRule::FontFeatureValues(_)
        | CssRule::Import(_)
        | CssRule::Namespace(_)
        | CssRule::LayerStatement(_)
        | CssRule::CounterStyle(_) => false,
    }
}

fn rewrite_values_urls(
    values: &mut [ComponentValue],
    sheet_url: &str,
    loader: &dyn StylesheetLoader,
) -> bool {
    let mut changed = false;
    for value in values {
        match value {
            ComponentValue::PreservedToken(Token::Url(raw)) => {
                if let Some(resolved) = rewrite_css_url(raw, sheet_url, loader) {
                    *raw = resolved;
                    changed = true;
                }
            }
            ComponentValue::Function { name, value: args } => {
                if name.eq_ignore_ascii_case("url") {
                    for arg in args.iter_mut() {
                        if let ComponentValue::PreservedToken(Token::String(raw)) = arg
                            && let Some(resolved) = rewrite_css_url(raw, sheet_url, loader)
                        {
                            *raw = resolved;
                            changed = true;
                        }
                    }
                } else {
                    changed |= rewrite_values_urls(args, sheet_url, loader);
                }
            }
            ComponentValue::SimpleBlock { value: inner, .. } => {
                changed |= rewrite_values_urls(inner, sheet_url, loader);
            }
            ComponentValue::PreservedToken(_) => {}
        }
    }
    changed
}

fn rewrite_css_url(raw: &str, sheet_url: &str, loader: &dyn StylesheetLoader) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let resolved = loader.resolve_sheet_url(sheet_url, trimmed)?;
    (resolved != raw).then_some(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_css::values::{LengthPercentage, LengthUnit};
    use ae_render_tree::{RenderTree, StyleMap};
    use ae_style::ComputedStyle;
    use ae_style::computed::PropertyValue;

    fn parse(html: &str) -> Result<Document, DomError> {
        let mut document = Document::new()?;
        document.set_document_html(html)?;
        Ok(document)
    }

    fn find_by_id(document: &Document, id: &str) -> Result<NodeSlot, DomError> {
        let mut nodes = Vec::new();
        collect_preorder(document, document.root(), &mut nodes)?;
        nodes
            .into_iter()
            .find(|node| {
                document
                    .node_type(*node)
                    .is_ok_and(|kind| kind == NODE_TYPE_ELEMENT)
                    && document
                        .attribute(*node, "id")
                        .is_ok_and(|value| value == Some(id))
            })
            .ok_or(DomError::InvalidNode)
    }

    fn style_of(map: &StyleMap, node: NodeSlot) -> Result<&ComputedStyle, DomError> {
        map.style(node)
            .map(Arc::as_ref)
            .ok_or(DomError::InvalidNode)
    }

    fn color(style: &ComputedStyle, property: &str) -> Option<[u8; 4]> {
        match style.get(property) {
            Some(PropertyValue::Color(value)) => Some(value.to_u8_rgba()),
            _ => None,
        }
    }

    fn px(style: &ComputedStyle, property: &str) -> Option<f64> {
        match style.get(property) {
            Some(PropertyValue::LengthPercentage(LengthPercentage::Length(
                value,
                LengthUnit::Px,
            ))) => Some(*value),
            _ => None,
        }
    }

    #[derive(Debug, Default)]
    struct RecordingLoader {
        requests: Vec<LinkRequest>,
        text: Option<String>,
    }

    impl StylesheetLoader for RecordingLoader {
        fn load(&mut self, request: &LinkRequest) -> Option<String> {
            self.requests.push(request.clone());
            self.text.clone()
        }
    }

    #[test]
    fn style_elements_collect_in_document_order() -> Result<(), DomError> {
        let document = parse(concat!(
            "<!doctype html><html><head>",
            "<style id='first'>#target { color: rgb(255, 0, 0); }</style>",
            "</head><body><p id='target'>x</p>",
            "<style id='second'>#target { color: rgb(0, 128, 0); }</style>",
            "</body></html>",
        ))?;
        let mut loader = RecordingLoader::default();
        let collected = collect_stylesheets(&document, &mut loader)?;

        let first = find_by_id(&document, "first")?;
        let second = find_by_id(&document, "second")?;
        let elements: Vec<NodeSlot> = collected
            .sheets()
            .iter()
            .map(|entry| entry.element)
            .collect();
        assert_eq!(elements, vec![first, second]);
        assert!(
            collected
                .sheets()
                .iter()
                .all(|entry| entry.source == SheetSource::StyleElement)
        );
        assert!(
            collected.inert().is_empty(),
            "both style elements contribute sheets"
        );
        assert!(
            loader.requests.is_empty(),
            "style elements never need a loader"
        );

        // CSS Cascade 5 §6.4.4: at equal specificity the later sheet in document order wins.
        let sheets = collected.sheets_matching(&MediaEnvironment::default());
        let map = RenderTree::build_with_sheets(&document, &sheets);
        let style = style_of(&map, find_by_id(&document, "target")?)?;
        assert_eq!(color(style, "color"), Some([0, 128, 0, 255]));
        Ok(())
    }

    #[test]
    fn nested_style_elements_apply_in_tree_order() -> Result<(), DomError> {
        let document = parse(concat!(
            "<!doctype html><html><head></head><body>",
            "<div><section><style id='nested'>",
            ".hit { color: rgb(10, 20, 30); }",
            "</style></section></div>",
            "<style id='after'>.hit { color: rgb(40, 50, 60); }</style>",
            "<p id='target' class='hit'>x</p>",
            "</body></html>",
        ))?;
        let collected = collect_stylesheets(&document, &mut NoLoader)?;

        assert_eq!(collected.sheets().len(), 2);
        assert_eq!(
            collected.sheets()[0].element,
            find_by_id(&document, "nested")?
        );
        assert_eq!(
            collected.sheets()[1].element,
            find_by_id(&document, "after")?
        );

        // A style element is not confined to head: it participates where it appears in tree
        // order, so the later top-level style still wins.
        let map = RenderTree::build_with_sheets(
            &document,
            &collected.sheets_matching(&MediaEnvironment::default()),
        );
        let style = style_of(&map, find_by_id(&document, "target")?)?;
        assert_eq!(color(style, "color"), Some([40, 50, 60, 255]));
        Ok(())
    }

    #[test]
    fn media_attributes_are_typed_conditions_not_drops() -> Result<(), DomError> {
        let document = parse(concat!(
            "<!doctype html><html><head>",
            "<style id='print' media='print'>p { color: rgb(1, 2, 3); }</style>",
            "<style id='screen' media='screen'>p { color: rgb(4, 5, 6); }</style>",
            "</head><body><p id='target'>x</p></body></html>",
        ))?;
        let collected = collect_stylesheets(&document, &mut NoLoader)?;
        assert_eq!(collected.sheets().len(), 2);
        assert!(
            collected.inert().is_empty(),
            "a media mismatch displaces for one environment, it never drops the sheet"
        );

        let screen = MediaEnvironment::default();
        let print = MediaEnvironment {
            media_type: "print".to_owned(),
            ..MediaEnvironment::default()
        };
        let print_entry = &collected.sheets()[0];
        let screen_entry = &collected.sheets()[1];
        assert_eq!(
            print_entry.media.queries.len(),
            1,
            "the media attribute parses into a typed query list"
        );
        assert!(!print_entry.matches(&screen));
        assert!(print_entry.matches(&print));
        assert!(screen_entry.matches(&screen));
        assert_eq!(collected.sheets_matching(&screen).len(), 1);
        assert_eq!(collected.sheets_matching(&print).len(), 1);

        let target = find_by_id(&document, "target")?;
        let map = RenderTree::build_with_sheets(&document, &collected.sheets_matching(&screen));
        assert_eq!(
            color(style_of(&map, target)?, "color"),
            Some([4, 5, 6, 255])
        );

        let print_map = RenderTree::build_with_sheets_and_media(
            &document,
            &collected.sheets_matching(&print),
            print,
        );
        assert_eq!(
            color(style_of(&print_map, target)?, "color"),
            Some([1, 2, 3, 255])
        );
        Ok(())
    }

    #[test]
    fn link_stylesheets_are_inert_without_loader_text() -> Result<(), DomError> {
        let document = parse(concat!(
            "<!doctype html><html><head>",
            "<link id='sheet' rel='stylesheet' href='/site.css' media='screen'>",
            "<link id='icon' rel='icon' href='/favicon.ico'>",
            "</head><body><p id='target'>x</p></body></html>",
        ))?;
        let mut loader = RecordingLoader::default();
        let collected = collect_stylesheets(&document, &mut loader)?;

        assert!(
            collected.sheets().is_empty(),
            "no loader text means no author sheet"
        );
        assert_eq!(
            loader.requests.len(),
            1,
            "only the stylesheet link is offered to the host"
        );
        let request = &loader.requests[0];
        assert_eq!(request.element, find_by_id(&document, "sheet")?);
        assert_eq!(request.href, "/site.css");
        assert_eq!(request.media.queries.len(), 1);

        assert_eq!(collected.inert().len(), 1);
        let inert = &collected.inert()[0];
        assert_eq!(inert.element, request.element);
        assert_eq!(inert.href.as_deref(), Some("/site.css"));
        assert_eq!(inert.reason, InertReason::Unsupported);
        Ok(())
    }

    #[test]
    fn loader_text_becomes_an_author_sheet() -> Result<(), DomError> {
        let document = parse(concat!(
            "<!doctype html><html><head>",
            "<link id='sheet' rel='stylesheet'",
            " href='https://cdn.example/site.css' type='text/css'>",
            "</head><body><p id='target' class='hit'>x</p></body></html>",
        ))?;
        let mut loader = RecordingLoader {
            text: Some(".hit { color: rgb(7, 8, 9); }".to_owned()),
            ..RecordingLoader::default()
        };
        let collected = collect_stylesheets(&document, &mut loader)?;

        assert_eq!(collected.sheets().len(), 1);
        let entry = &collected.sheets()[0];
        assert_eq!(entry.source, SheetSource::LinkElement);
        assert_eq!(entry.element, find_by_id(&document, "sheet")?);
        assert!(
            collected.inert().is_empty(),
            "the loaded link contributes a sheet instead of an inert record"
        );
        assert_eq!(loader.requests.len(), 1);
        assert_eq!(loader.requests[0].href, "https://cdn.example/site.css");
        assert_eq!(loader.requests[0].type_hint.as_deref(), Some("text/css"));

        let map = RenderTree::build_with_sheets(
            &document,
            &collected.sheets_matching(&MediaEnvironment::default()),
        );
        let style = style_of(&map, find_by_id(&document, "target")?)?;
        assert_eq!(color(style, "color"), Some([7, 8, 9, 255]));
        Ok(())
    }

    #[test]
    fn alternate_disabled_and_non_css_links_are_displaced_with_typed_reasons()
    -> Result<(), DomError> {
        let document = parse(concat!(
            "<!doctype html><html><head>",
            "<link id='alt' rel='alternate stylesheet' title='Night' href='/night.css'>",
            "<link id='off' rel='stylesheet' href='/off.css' disabled>",
            "<link id='less' rel='stylesheet' href='/site.less' type='text/less'>",
            "<link id='nohref' rel='stylesheet'>",
            "</head><body></body></html>",
        ))?;
        let mut loader = RecordingLoader::default();
        let collected = collect_stylesheets(&document, &mut loader)?;

        assert!(
            collected.sheets().is_empty(),
            "displaced links never contribute a sheet"
        );
        assert!(
            loader.requests.is_empty(),
            "displaced links are never fetched"
        );
        assert_eq!(collected.inert().len(), 4);
        assert_eq!(collected.inert()[0].reason, InertReason::Alternate);
        assert_eq!(collected.inert()[0].title.as_deref(), Some("Night"));
        assert_eq!(collected.inert()[1].reason, InertReason::Disabled);
        assert_eq!(
            collected.inert()[2].reason,
            InertReason::NotCssType {
                type_hint: "text/less".to_owned()
            }
        );
        assert_eq!(collected.inert()[3].reason, InertReason::NoHref);
        assert!(collected.inert()[3].href.is_none());
        Ok(())
    }

    #[test]
    fn inline_style_attributes_are_declarations_not_sheet_rules() -> Result<(), DomError> {
        let document = parse(concat!(
            "<!doctype html><html><head></head><body>",
            "<p id='target'",
            " style='color: rgb(1, 2, 3) !important; padding-top: 4px'>x</p>",
            "<p id='plain'>y</p>",
            "</body></html>",
        ))?;
        let collected = collect_stylesheets(&document, &mut NoLoader)?;

        assert!(
            collected.sheets().is_empty(),
            "inline declarations never join a sheet"
        );
        assert_eq!(collected.inline().len(), 1);
        let inline = &collected.inline()[0];
        assert_eq!(inline.element, find_by_id(&document, "target")?);
        assert_eq!(
            inline.text,
            "color: rgb(1, 2, 3) !important; padding-top: 4px"
        );
        assert_eq!(inline.declarations.len(), 2);
        assert_eq!(inline.declarations[0].name, "color");
        assert!(inline.declarations[0].important);
        assert_eq!(inline.declarations[1].name, "padding-top");
        assert!(!inline.declarations[1].important);
        assert!(
            collected
                .inline_for(find_by_id(&document, "target")?)
                .is_some()
        );
        assert!(
            collected
                .inline_for(find_by_id(&document, "plain")?)
                .is_none()
        );

        // The resolver applies the attribute itself, at the element-attached rank.
        let map = RenderTree::build_with_sheets(&document, &[]);
        let style = style_of(&map, inline.element)?;
        assert_eq!(color(style, "color"), Some([1, 2, 3, 255]));
        assert_eq!(px(style, "padding-top"), Some(4.0));
        Ok(())
    }

    #[test]
    fn malformed_sheet_text_survives_with_diagnostics() -> Result<(), DomError> {
        let document = parse(concat!(
            "<!doctype html><html><head>",
            "<style id='bad'>@layer a, b { p { color: rgb(255, 0, 0); } }</style>",
            "<style id='good'>p { color: rgb(0, 0, 255); }</style>",
            "</head><body><p id='target'>x</p></body></html>",
        ))?;
        let collected = collect_stylesheets(&document, &mut NoLoader)?;

        assert_eq!(
            collected.sheets().len(),
            2,
            "the malformed sheet is retained, not silently dropped"
        );
        let bad = &collected.sheets()[0];
        assert!(
            !bad.sheet.diagnostics.is_empty(),
            "the parse failure is a preserved diagnostic"
        );
        assert!(
            bad.sheet.style_rules.is_empty(),
            "the invalid layer block contributes no rules"
        );
        assert!(
            collected.sheets()[1].sheet.diagnostics.is_empty(),
            "the valid sheet parses cleanly"
        );

        let map = RenderTree::build_with_sheets(
            &document,
            &collected.sheets_matching(&MediaEnvironment::default()),
        );
        let style = style_of(&map, find_by_id(&document, "target")?)?;
        assert_eq!(color(style, "color"), Some([0, 0, 255, 255]));
        Ok(())
    }

    #[test]
    fn resolve_pass_honours_collected_order_media_and_inline_origin() -> Result<(), DomError> {
        let document = parse(concat!(
            "<!doctype html><html><head>",
            "<style id='base'>#target { color: rgb(9, 9, 9); padding-left: 1px; }</style>",
            "<style id='override'>#target { color: rgb(200, 100, 50); }</style>",
            "<style id='print' media='print'>#target { color: rgb(255, 0, 0); }</style>",
            "</head><body>",
            "<p id='target' style='padding-left: 7px'>x</p>",
            "</body></html>",
        ))?;
        let collected = collect_stylesheets(&document, &mut NoLoader)?;
        let sheets = collected.sheets_matching(&MediaEnvironment::default());
        assert_eq!(
            sheets.len(),
            2,
            "the print sheet is displaced by the media hook, not by the sheet list"
        );

        let map = RenderTree::build_with_sheets(&document, &sheets);
        let style = style_of(&map, find_by_id(&document, "target")?)?;
        // The later sheet collected from the tree wins at equal specificity.
        assert_eq!(color(style, "color"), Some([200, 100, 50, 255]));
        // The element-attached declaration outranks the author rule.
        assert_eq!(px(style, "padding-left"), Some(7.0));
        Ok(())
    }

    #[test]
    fn foreign_namespace_style_is_inert() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let root = document.root();
        let html = document.create_element("html")?;
        document.append_child(root, html)?;
        let body = document.create_element("body")?;
        document.append_child(html, body)?;
        let style =
            document.create_element_ns_uri(Some("http://www.w3.org/1998/Math/MathML"), "style")?;
        let text = document.create_text("p { color: rgb(1, 2, 3); }")?;
        document.append_child(style, text)?;
        document.append_child(body, style)?;

        let collected = collect_stylesheets(&document, &mut NoLoader)?;
        assert!(
            collected.sheets().is_empty(),
            "a foreign namespace style element is not parsed as CSS"
        );
        assert_eq!(collected.inert().len(), 1);
        assert_eq!(
            collected.inert()[0].reason,
            InertReason::ForeignNamespace {
                namespace: Some("http://www.w3.org/1998/Math/MathML".to_owned())
            }
        );
        Ok(())
    }

    #[test]
    fn svg_style_elements_join_the_author_cascade() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let root = document.root();
        let svg = document.create_element_ns_uri(Some(SVG_NAMESPACE_URI), "svg")?;
        document.append_child(root, svg)?;
        let style = document.create_element_ns_uri(Some(SVG_NAMESPACE_URI), "style")?;
        let text = document.create_text("rect { fill: rgb(1, 2, 3); }")?;
        document.append_child(style, text)?;
        document.append_child(svg, style)?;

        let collected = collect_stylesheets(&document, &mut NoLoader)?;
        assert_eq!(collected.sheets().len(), 1);
        assert_eq!(collected.inert().len(), 0);
        Ok(())
    }

    #[test]
    fn external_stylesheet_urls_resolve_against_stylesheet_url() -> Result<(), DomError> {
        let mut document = Document::new()?;
        document.set_document_html(
            "<style>div { background-image: url(doc-bg.png); }</style>
             <link rel=stylesheet href='assets/css/theme.css'>",
        )?;
        let collected = collect_stylesheets(&document, &mut |request: &LinkRequest| {
            match request
            .href
            .as_str()
        {
            "assets/css/theme.css" => Some(
                "@import './sub/font.css';
                 body { background-image: url(../img/bg.png); clip-path: url(#mask); }"
                    .to_owned(),
            ),
            "assets/css/sub/font.css" => Some(
                "@font-face { font-family: Test; src: url('../../fonts/test.woff') format('woff'); }"
                    .to_owned(),
            ),
            _ => None,
        }
        })?;
        assert_eq!(collected.sheets().len(), 3);
        let inline_bg = &collected.sheets()[0].sheet.style_rules[0].declarations[0].value;
        assert!(matches!(
            inline_bg.as_slice(),
            [ComponentValue::PreservedToken(Token::Url(u))] if u == "doc-bg.png"
        ));
        let font_src = &collected.sheets()[1].sheet.font_faces[0].descriptors[1].value;
        assert!(matches!(
            font_src.first(),
            Some(ComponentValue::Function { name, value })
                if name == "url"
                    && matches!(value.as_slice(), [ComponentValue::PreservedToken(Token::String(s))] if s == "assets/fonts/test.woff")
        ));
        let link_decls = &collected.sheets()[2].sheet.style_rules[0].declarations;
        assert!(matches!(
            link_decls[0].value.as_slice(),
            [ComponentValue::PreservedToken(Token::Url(u))] if u == "assets/img/bg.png"
        ));
        assert!(matches!(
            link_decls[1].value.as_slice(),
            [ComponentValue::PreservedToken(Token::Url(u))] if u == "#mask"
        ));
        Ok(())
    }
}

#[cfg(test)]
mod resource_root_tests {
    use super::FileLoader;
    use std::path::PathBuf;

    #[test]
    fn relative_assets_resolve_within_the_document_server_root() -> std::io::Result<()> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).canonicalize()?;
        let directory = root.join("src/dom");
        let scoped = FileLoader::new(Some(directory.clone()), Some(root.clone()));
        let asset = root.join("src/lib.rs");
        assert_eq!(scoped.resolve("../lib.rs?v=1#x"), Some(asset.clone()));
        assert_eq!(scoped.resolve("/src/lib.rs"), Some(asset));
        assert_eq!(scoped.resolve("../../../Cargo.toml"), None);
        assert_eq!(scoped.resolve("/../Cargo.toml"), None);
        let local = FileLoader::new(Some(directory.clone()), None);
        assert_eq!(local.resolve("../lib.rs"), None);
        assert_eq!(
            local.resolve("stylesheets.rs"),
            Some(directory.join("stylesheets.rs"))
        );
        let separate = FileLoader::new(Some(directory), Some(root.join("tests")));
        assert_eq!(separate.resolve("../lib.rs"), None);
        Ok(())
    }

    #[test]
    fn stylesheet_loader_parsed_cache_reuses_arc_for_identical_text()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{LinkRequest, StylesheetLoader, collect_stylesheets};
        use ae_css::Stylesheet;
        use ae_dom::Document;
        use std::collections::HashMap;
        use std::sync::Arc;

        #[derive(Default)]
        struct CachingLoader {
            css: String,
            cache: HashMap<(Option<String>, String), Arc<Stylesheet>>,
            hits: std::cell::Cell<usize>,
            stores: usize,
        }

        impl StylesheetLoader for CachingLoader {
            fn load(&mut self, _request: &LinkRequest) -> Option<String> {
                Some(self.css.clone())
            }
            fn cached_parsed_stylesheet(
                &self,
                base_url: Option<&str>,
                text: &str,
            ) -> Option<Arc<Stylesheet>> {
                let hit = self
                    .cache
                    .get(&(base_url.map(str::to_owned), text.to_owned()))
                    .cloned();
                if hit.is_some() {
                    self.hits.set(self.hits.get() + 1);
                }
                hit
            }
            fn store_parsed_stylesheet(
                &mut self,
                base_url: Option<&str>,
                text: &str,
                sheet: &Arc<Stylesheet>,
            ) {
                self.stores += 1;
                self.cache.insert(
                    (base_url.map(str::to_owned), text.to_owned()),
                    Arc::clone(sheet),
                );
            }
        }

        let mut doc = Document::new()?;
        doc.set_document_html(
            "<!doctype html><link rel=stylesheet href='a.css'><style>p{color:red}</style>",
        )?;
        let mut loader = CachingLoader {
            css: "body { margin: 0; }".to_owned(),
            ..CachingLoader::default()
        };
        let first = collect_stylesheets(&doc, &mut loader)?;
        assert_eq!(loader.stores, 2);
        assert_eq!(loader.hits.get(), 0);
        let second = collect_stylesheets(&doc, &mut loader)?;
        assert_eq!(loader.hits.get(), 2);
        assert!(Arc::ptr_eq(
            &first.sheets()[0].sheet,
            &second.sheets()[0].sheet
        ));
        assert!(Arc::ptr_eq(
            &first.sheets()[1].sheet,
            &second.sheets()[1].sheet
        ));
        Ok(())
    }
}
