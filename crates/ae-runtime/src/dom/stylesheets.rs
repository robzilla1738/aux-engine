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
//! - Shadow trees and `<template>` contents are not traversed (the same boundary the render
//!   tree takes): a `<style>` inside them is not collected.
//! - `@import` stays in the parsed [`Stylesheet`]'s `imports` list and is never fetched; the
//!   host must substitute imported text.
//! - Alternate style sheets are reported inert and never selected; title-based style sheet
//!   sets are an embedder UI feature this tier does not have.
//! - `<style>` and `<link>` in SVG/MathML are reported inert: this tier has no foreign
//!   content styling.

use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::media::{MediaEnvironment, MediaQueryList, parse_media_query_list};
use ae_css::parser::{RawDeclaration, parse_component_values_str, parse_declaration_list};
use ae_css::stylesheet::Stylesheet;
use ae_dom::{Document, DomError};

use super::{HTML_NAMESPACE_URI, collect_preorder};

/// `Node.ELEMENT_NODE` (WHATWG DOM §4.4).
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
    /// The `<style>` or `<link>` element the sheet belongs to.
    pub element: NodeSlot,
    /// Which kind of element produced the sheet.
    pub source: SheetSource,
    /// Parsed `media` attribute; an empty query list matches every environment.
    ///
    /// Spec: WHATWG HTML §4.2.4 (`link`) and §4.2.6 (`style`), Media Queries Level 4 §3.
    pub media: MediaQueryList,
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
    /// A `<link rel=stylesheet>` carrying `disabled`: present in the document, not applied.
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
}

impl CollectedStyles {
    /// Author sheets in document order, each with its element and media condition.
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
            .filter(|entry| entry.matches(environment))
            .map(|entry| Arc::clone(&entry.sheet))
            .collect()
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
    let mut nodes = Vec::new();
    collect_preorder(document, document.root(), &mut nodes)?;
    let mut collected = CollectedStyles::default();
    for node in nodes {
        if document.node_type(node)? != NODE_TYPE_ELEMENT {
            continue;
        }
        if let Some(text) = document.attribute(node, "style")? {
            collected.inline.push(InlineStyle {
                element: node,
                text: text.to_owned(),
                declarations: parse_declaration_list(text),
            });
        }
        let local_name = document.element_local_name(node)?;
        if !matches!(local_name, "style" | "link") {
            continue;
        }
        let namespace = document.element_namespace_uri(node)?;
        if namespace != Some(HTML_NAMESPACE_URI) {
            let namespace = namespace.map(str::to_owned);
            collected.inert.push(InertStyle::new(
                document,
                node,
                InertReason::ForeignNamespace { namespace },
            )?);
            continue;
        }
        if local_name == "style" {
            collect_style_element(document, node, &mut collected)?;
        } else {
            collect_link_element(document, node, loader, &mut collected)?;
        }
    }
    Ok(collected)
}

/// Collects one HTML `<style>` element.
///
/// The sheet text is the element's child text content, so a nested element's text (reached
/// only through DOM manipulation, never the parser's RAWTEXT tokenization) is not part of
/// the sheet.
fn collect_style_element(
    document: &Document,
    element: NodeSlot,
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
    collected.sheets.push(CollectedSheet {
        element,
        source: SheetSource::StyleElement,
        media: media_attribute(document, element)?,
        sheet: Stylesheet::parse(&child_text_content(document, element)?),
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
    loader: &mut dyn StylesheetLoader,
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
    let request = LinkRequest {
        element,
        href: href.to_owned(),
        type_hint,
        media: media.clone(),
        title: document.attribute(element, "title")?.map(str::to_owned),
    };
    match loader.load(&request) {
        Some(text) => collected.sheets.push(CollectedSheet {
            element,
            source: SheetSource::LinkElement,
            media,
            sheet: Stylesheet::parse(&text),
        }),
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
        let style = document.create_element_ns_uri(Some("http://www.w3.org/2000/svg"), "style")?;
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
                namespace: Some("http://www.w3.org/2000/svg".to_owned())
            }
        );
        Ok(())
    }
}
