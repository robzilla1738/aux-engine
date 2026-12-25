//! Subresource loading, prefetching, image decoding, and srcset selection.

pub(crate) mod images;
pub mod live;
pub mod net_loader;
pub(crate) mod page_loader;
pub mod policy;
pub mod progressive;

#[cfg(test)]
pub(crate) use self::images::style_image_references;
#[cfg(test)]
pub(crate) use self::images::svg_natural_intrinsic_px;
pub use self::images::{
    DEFAULT_IMAGE_CACHE_BYTES, ImageDecodeStats, SandboxedImageDecoder, SandboxedRasterDecode,
    image_decode_stats, install_sandboxed_image_decoder, sandboxed_decode_counters,
};
pub(crate) use self::images::{
    PageImages, decode_image_bytes, is_supported_image_mime, load_page_images,
};

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_css::{FontFaceSource, Stylesheet};
use ae_dom::{Document, DomError};

use self::net_loader::NetLoader;
use self::page_loader::{FilePageLoader, PageLoader, ResourceUse};
use crate::layout::media_environment;
use crate::paint::{DocumentCharset, format_is_supported};
use crate::render::{RenderError, RenderOptions};
use crate::script::XHTML_NAMESPACE;

// Image loading, decoding, downscaling, and LRU caching live in `images.rs`.

#[derive(Debug, Clone, PartialEq)]
enum SrcsetDescriptor {
    Width(f64),
    Density(f64),
}

#[derive(Debug, Clone, PartialEq)]
struct SrcsetCandidate {
    url: String,
    descriptor: SrcsetDescriptor,
}

/// Parses an HTML `srcset` attribute into candidates, preserving commas inside URLs.
///
/// Spec: WHATWG HTML §4.8.4.3.3 (parsing a `srcset` attribute).
fn parse_srcset_candidates(value: &str) -> Vec<SrcsetCandidate> {
    let bytes = value.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < len {
        // 4. Collect leading ASCII whitespace and commas.
        while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= len {
            break;
        }
        // 6. Collect URL up to ASCII whitespace.
        let url_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let raw_url = &value[url_start..i];
        // 8. Trailing commas terminate the candidate with no descriptor (1x).
        if raw_url.ends_with(',') {
            let trimmed = raw_url.trim_end_matches(',');
            if !trimmed.is_empty() {
                out.push(SrcsetCandidate {
                    url: trimmed.to_owned(),
                    descriptor: SrcsetDescriptor::Density(1.0),
                });
            }
            continue;
        }
        // 9. Collect descriptor string up to the next top-level comma.
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let desc_start = i;
        let mut parens = 0u32;
        while i < len {
            match bytes[i] {
                b'(' => parens = parens.saturating_add(1),
                b')' => parens = parens.saturating_sub(1),
                b',' if parens == 0 => break,
                _ => {}
            }
            i += 1;
        }
        let desc_str = value[desc_start..i].trim();
        if i < len && bytes[i] == b',' {
            i += 1;
        }
        let tokens: Vec<&str> = desc_str.split_ascii_whitespace().collect();
        let descriptor = if tokens.is_empty() {
            Some(SrcsetDescriptor::Density(1.0))
        } else if tokens.len() == 1 {
            let tok = tokens[0];
            if let Some(num_str) = tok.strip_suffix('w')
                && !num_str.starts_with('-')
                && let Ok(w) = num_str.parse::<u32>()
                && w > 0
            {
                Some(SrcsetDescriptor::Width(f64::from(w)))
            } else if let Some(num_str) = tok.strip_suffix('x')
                && let Ok(x) = num_str.parse::<f64>()
                && x.is_finite()
                && x > 0.0
            {
                Some(SrcsetDescriptor::Density(x))
            } else {
                None
            }
        } else {
            None
        };
        if let Some(descriptor) = descriptor
            && !raw_url.is_empty()
        {
            out.push(SrcsetCandidate {
                url: raw_url.to_owned(),
                descriptor,
            });
        }
    }
    out
}

/// Evaluates an HTML `sizes` attribute to a source CSS width in pixels.
///
/// Spec: WHATWG HTML §4.8.4.3.4 (parsing a `sizes` attribute).
fn parse_sizes_source_width(sizes: &str, media: &MediaEnvironment) -> f64 {
    for raw_item in sizes.split(',') {
        let item = raw_item.trim();
        if item.is_empty() {
            continue;
        }
        let (cond_part, len_part) = split_sizes_item(item);
        if !cond_part.is_empty() {
            let list =
                ae_css::parse_media_query_list(&ae_css::parse_component_values_str(cond_part));
            if !list.matches(media) {
                continue;
            }
        }
        if let Some(px) = parse_sizes_length(len_part, media) {
            return px.max(1.0);
        }
    }
    media.width.max(1.0)
}

fn split_sizes_item(item: &str) -> (&str, &str) {
    // Find the last top-level ASCII whitespace separating optional media condition and length.
    let bytes = item.as_bytes();
    let mut parens = 0u32;
    let mut split_at = None;
    for (idx, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => parens = parens.saturating_add(1),
            b')' => parens = parens.saturating_sub(1),
            b if b.is_ascii_whitespace() && parens == 0 => split_at = Some(idx),
            _ => {}
        }
    }
    match split_at {
        Some(idx) => (item[..idx].trim(), item[idx..].trim()),
        None => ("", item),
    }
}

fn parse_sizes_length(token: &str, media: &MediaEnvironment) -> Option<f64> {
    let lower = token.trim().to_ascii_lowercase();
    if let Some(v) = lower.strip_suffix("px") {
        let n = v.parse::<f64>().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(n);
    }
    if let Some(v) = lower.strip_suffix("vw") {
        let n = v.parse::<f64>().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(media.width * n / 100.0);
    }
    if let Some(v) = lower.strip_suffix("vh") {
        let n = v.parse::<f64>().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(media.height * n / 100.0);
    }
    if let Some(v) = lower
        .strip_suffix("rem")
        .or_else(|| lower.strip_suffix("em"))
    {
        let n = v.parse::<f64>().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(n * 16.0);
    }
    None
}

/// Selects the best candidate URL from `srcset` for `media` (WHATWG HTML §4.8.4.3.5).
fn select_srcset_candidate(
    value: &str,
    sizes: Option<&str>,
    fallback_src: Option<&str>,
    media: &MediaEnvironment,
) -> Option<String> {
    let mut candidates = parse_srcset_candidates(value);
    if candidates.is_empty() {
        return None;
    }
    let dppx = media.resolution_dppx.max(1.0);
    let has_width = candidates
        .iter()
        .any(|c| matches!(c.descriptor, SrcsetDescriptor::Width(_)));
    if has_width {
        let source_width = sizes.map_or_else(
            || media.width.max(1.0),
            |s| parse_sizes_source_width(s, media),
        );
        let target_px = source_width * dppx;
        let mut best_ge: Option<(f64, &str)> = None;
        let mut largest: Option<(f64, &str)> = None;
        for c in &candidates {
            let SrcsetDescriptor::Width(w) = c.descriptor else {
                continue;
            };
            if w >= target_px && best_ge.is_none_or(|(bw, _)| w < bw) {
                best_ge = Some((w, c.url.as_str()));
            }
            if largest.is_none_or(|(lw, _)| w > lw) {
                largest = Some((w, c.url.as_str()));
            }
        }
        return best_ge.or(largest).map(|(_, url)| url.to_owned());
    }
    if let Some(src) = fallback_src {
        let has_1x = candidates.iter().any(
            |c| matches!(c.descriptor, SrcsetDescriptor::Density(d) if (d - 1.0).abs() < 1e-6),
        );
        if !has_1x {
            candidates.push(SrcsetCandidate {
                url: src.to_owned(),
                descriptor: SrcsetDescriptor::Density(1.0),
            });
        }
    }
    let mut best_ge: Option<(f64, &str)> = None;
    let mut largest: Option<(f64, &str)> = None;
    for c in &candidates {
        let SrcsetDescriptor::Density(d) = c.descriptor else {
            continue;
        };
        if d >= dppx && best_ge.is_none_or(|(bd, _)| d < bd) {
            best_ge = Some((d, c.url.as_str()));
        }
        if largest.is_none_or(|(ld, _)| d > ld) {
            largest = Some((d, c.url.as_str()));
        }
    }
    best_ge.or(largest).map(|(_, url)| url.to_owned())
}

/// The first image URL in a `srcset` attribute.
///
/// Spec: WHATWG HTML §4.8.4.3.3 (parse a `srcset` attribute).
#[cfg(test)]
pub(crate) fn srcset_first_candidate(value: &str) -> Option<String> {
    parse_srcset_candidates(value)
        .into_iter()
        .next()
        .map(|c| c.url)
}

/// Selects the active image URL for an `<img>` element, honoring a parent
/// `<picture>`'s preceding `<source media/type/srcset/sizes>` children before
/// falling back to `<img>`'s own `srcset` and `src`.
///
/// Spec: WHATWG HTML §4.8.4.3.5 ("Updating the image data" — select an image source).
fn select_img_source(
    document: &Document,
    node: NodeSlot,
    media: &MediaEnvironment,
) -> Result<Option<String>, DomError> {
    if let Some(parent) = document.parent(node)?
        && document.node_type(parent)? == 1
        && document.element_namespace_uri(parent)? == Some("http://www.w3.org/1999/xhtml")
        && document.element_local_name(parent)? == "picture"
    {
        let mut sibling = document.first_child(parent)?;
        while let Some(child) = sibling {
            if child == node {
                break;
            }
            if document.node_type(child)? == 1
                && document.element_namespace_uri(child)? == Some("http://www.w3.org/1999/xhtml")
                && document.element_local_name(child)? == "source"
                && let Some(srcset) = document
                    .attribute(child, "srcset")?
                    .filter(|s| !s.trim().is_empty())
            {
                let type_ok = document
                    .attribute(child, "type")?
                    .is_none_or(is_supported_image_mime);
                let media_ok = document
                    .attribute(child, "media")?
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .is_none_or(|m| {
                        ae_css::parse_media_query_list(&ae_css::parse_component_values_str(m))
                            .matches(media)
                    });
                if type_ok && media_ok {
                    let sizes = document.attribute(child, "sizes")?;
                    if let Some(url) = select_srcset_candidate(srcset, sizes, None, media) {
                        return Ok(Some(url));
                    }
                }
            }
            sibling = document.next_sibling(child)?;
        }
    }
    let src = document
        .attribute(node, "src")?
        .map(str::trim)
        .filter(|src| !src.is_empty());
    if let Some(srcset) = document
        .attribute(node, "srcset")?
        .filter(|s| !s.trim().is_empty())
    {
        let sizes = document.attribute(node, "sizes")?;
        if let Some(url) = select_srcset_candidate(srcset, sizes, src, media) {
            return Ok(Some(url));
        }
    }
    Ok(src.map(str::to_owned))
}

/// Appends every `url()` reference in a token stream to `out`.
pub(crate) fn collect_page_urls(tokens: &[ae_css::ComponentValue], out: &mut Vec<String>) {
    for token in tokens {
        match token {
            ae_css::ComponentValue::PreservedToken(ae_css::Token::Url(url)) => {
                out.push(url.clone());
            }
            ae_css::ComponentValue::Function { name, value }
                if name.eq_ignore_ascii_case("url") =>
            {
                for arg in value {
                    if let ae_css::ComponentValue::PreservedToken(ae_css::Token::String(text)) = arg
                    {
                        out.push(text.clone());
                        break;
                    }
                }
            }
            _ => {}
        }
    }
}

/// Spec: CSS Content 3 §1. An HTML element's replacement image wins over
/// its own source. Unboxing discards the replacement along with the box.
pub(crate) fn collect_img_urls(
    document: &Document,
    styles: Option<&ae_render_tree::StyleMap>,
    media: &MediaEnvironment,
    load_url: &mut dyn FnMut(&str) -> Option<String>,
    by_slot: &mut std::collections::HashMap<NodeSlot, String>,
) -> Result<(), DomError> {
    document.visit_shadow_including_elements(|node, _| {
        // The pre-script preload pass has no cascade and fetches native sources.
        let style = styles.and_then(|map| map.style(node));
        if document.element_namespace_uri(node)? != Some("http://www.w3.org/1999/xhtml")
            || matches!(style.and_then(|s| s.get("display")), Some(ae_style::PropertyValue::Keyword(display)) if matches!(display.as_str(), "none" | "contents"))
        {
            return Ok(());
        }
        let source: Option<String> = if let Some(url) = style.and_then(|s| s.replacement_url()) {
            Some(url.to_owned())
        } else if document.element_local_name(node)? == "img" {
            select_img_source(document, node, media)?
        } else if document.element_local_name(node)? == "video" {
            // Spec: WHATWG HTML §4.8.9 (`poster` frame for `<video>` elements).
            document
                .attribute(node, "poster")?
                .filter(|src| !src.trim().is_empty())
                .map(str::to_owned)
        } else {
            None
        };
        if let Some(src) = source.filter(|src| !src.is_empty())
            && let Some(key) = load_url(&src)
        {
            by_slot.insert(node, key);
        }
        Ok(())
    })
}
pub(crate) enum OpenedLoader {
    Net(Box<NetLoader>),
    File(FilePageLoader),
    None,
}

impl OpenedLoader {
    pub(crate) fn as_page(&mut self) -> Option<&mut dyn PageLoader> {
        match self {
            Self::Net(loader) => Some(loader.as_mut()),
            Self::File(loader) => Some(loader),
            Self::None => None,
        }
    }

    pub(crate) fn as_page_ref(&self) -> Option<&dyn PageLoader> {
        match self {
            Self::Net(loader) => Some(loader.as_ref()),
            Self::File(loader) => Some(loader),
            Self::None => None,
        }
    }
}

pub(crate) fn open_loader(base: &RenderOptions) -> Result<OpenedLoader, RenderError> {
    open_loader_with_profile(base, None)
}

pub(crate) fn open_loader_with_profile(
    base: &RenderOptions,
    profile: Option<&net_loader::NetworkProfile>,
) -> Result<OpenedLoader, RenderError> {
    if let Some(url) = &base.document_url {
        let profile = match profile.or(base.network_profile.as_ref()) {
            Some(profile) => profile.clone(),
            None => net_loader::NetworkProfile::default_profile()?.clone(),
        };
        let mut loader = NetLoader::open_with_profile(
            url,
            base.network,
            base.subresource_cache.clone(),
            profile,
        )?;
        loader.set_non_blocking(base.non_blocking_subresources);
        loader.set_document_policy(base.content_security_policy.clone());
        return Ok(OpenedLoader::Net(Box::new(loader)));
    }
    if base.document_dir.is_some() || base.server_root.is_some() {
        return Ok(OpenedLoader::File(FilePageLoader::new(
            base.document_dir.clone(),
            base.server_root.clone(),
        )));
    }
    Ok(OpenedLoader::None)
}
/// Discovers the independent references a page will read later.
///
/// Stylesheet links are independent because the cascade uses document order,
/// not fetch order; `@import` chains are not prefetched because a child URL is
/// only known after the parent text arrives. Images and fonts are independent
/// replacements; script sources are not collected because execution order is
/// the load order.
/// Collects external `<script src>` URLs from `document` into `out`, and the
/// modules its module scripts are or import into `modules`. A script the
/// document's policy blocks is left out, with all it would have imported.
fn collect_script_hrefs(
    document: &Document,
    loader: &dyn PageLoader,
    out: &mut Vec<String>,
    modules: &mut Vec<String>,
) -> Result<(), DomError> {
    document.visit_shadow_including_elements(|node, _| {
        if document.element_local_name(node)? != "script"
            || document.element_namespace_uri(node)? != Some(XHTML_NAMESPACE)
        {
            return Ok(());
        }
        let raw_type = document.attribute(node, "type")?.map(|v| {
            v.split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
        });
        let is_js_or_module = match raw_type.as_deref() {
            None | Some("" | "module") => true,
            Some(t) => matches!(
                t,
                "text/javascript"
                    | "application/javascript"
                    | "text/ecmascript"
                    | "application/ecmascript"
                    | "application/x-javascript"
                    | "text/javascript1.0"
                    | "text/javascript1.1"
                    | "text/javascript1.2"
                    | "text/javascript1.3"
                    | "text/javascript1.4"
                    | "text/javascript1.5"
                    | "text/jscript"
                    | "text/livescript"
                    | "text/x-ecmascript"
                    | "text/x-javascript"
            ),
        };
        if !is_js_or_module {
            return Ok(());
        }
        let is_module = raw_type.as_deref() == Some("module");
        if !is_module && document.attribute(node, "nomodule")?.is_some() {
            return Ok(());
        }
        let nonce = document.cryptographic_nonce(node)?;
        let nonce = (!nonce.is_empty()).then_some(nonce);
        if let Some(src) = document.attribute(node, "src")? {
            let trimmed = src.trim();
            if !trimmed.is_empty() && loader.permits_script_element(trimmed, nonce.as_deref()) {
                let hrefs = if is_module { &mut *modules } else { &mut *out };
                hrefs.push(trimmed.to_owned());
            }
        } else if is_module {
            let source = document.text_content(node)?;
            if loader.permits_inline_script(nonce.as_deref(), &source) {
                modules.extend(
                    progressive::extract_static_module_specifiers(&source)
                        .into_iter()
                        .filter(|specifier| {
                            net_loader::names_a_url(specifier)
                                && loader.permits(ResourceUse::Script, specifier)
                        }),
                );
            }
        }
        Ok(())
    })
}

fn expect_all(loader: &dyn PageLoader, use_as: ResourceUse, hrefs: &[String]) {
    for href in hrefs {
        loader.expect(use_as, href);
    }
}

/// Prefetches external `<script src>` resources in parallel into `loader`'s
/// cache before ordered script execution (WHATWG HTML §4.12.1 & §13.2.5).
pub(crate) fn prefetch_scripts(
    document: &Document,
    loader: &dyn PageLoader,
) -> Result<(), DomError> {
    let (mut srcs, mut modules) = (Vec::new(), Vec::new());
    collect_script_hrefs(document, loader, &mut srcs, &mut modules)?;
    expect_all(loader, ResourceUse::Script, &srcs);
    loader.prefetch_with_modules(&srcs, &modules);
    Ok(())
}

/// Where [`collect_link_hrefs`] puts module preloads, and whose policy says
/// which scripts a `<link>` may ask for.
pub(crate) struct Preloads<'a> {
    loader: &'a dyn PageLoader,
    modules: &'a mut Vec<String>,
}

/// Collects `<link rel="stylesheet">` URLs, and with `preloads` also
/// `<link rel="preload">` ones and, into its list, `<link rel="modulepreload">`.
///
/// Spec: WHATWG HTML §4.6.7.9 (`rel=modulepreload`), §4.6.7.12 (`rel=preload`) and
/// §4.6.7.14 (`rel=stylesheet`).
pub(crate) fn collect_link_hrefs(
    document: &Document,
    mut preloads: Option<Preloads<'_>>,
    out: &mut Vec<String>,
) -> Result<(), DomError> {
    document.visit_shadow_including_elements(|node, _| {
        if document.element_local_name(node)? != "link"
            || document.element_namespace_uri(node)? != Some(XHTML_NAMESPACE)
        {
            return Ok(());
        }
        let nonce = document.cryptographic_nonce(node)?;
        let nonce = (!nonce.is_empty()).then_some(nonce);
        let rel = document.attribute(node, "rel")?.unwrap_or_default();
        let is_stylesheet = rel
            .split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("stylesheet"));
        if is_stylesheet && !document.style_sheet_disabled(node)? {
            if let Some(href) = document.attribute(node, "href")?
                && !href.trim().is_empty()
            {
                if let Some(preloads) = preloads.as_ref() {
                    preloads.loader.expect(ResourceUse::Style, href);
                }
                out.push(href.to_owned());
            }
            return Ok(());
        }
        if let Some(preloads) = preloads.as_mut()
            && rel
                .split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("modulepreload"))
        {
            // Spec: WHATWG HTML §4.6.7.9 (`modulepreload` fetches ES module graphs
            // ahead of evaluation so sequential module links read from cache).
            if let Some(href) = document.attribute(node, "href")?
                && !href.trim().is_empty()
                && preloads
                    .loader
                    .permits_script_element(href, nonce.as_deref())
            {
                preloads.loader.expect(ResourceUse::Script, href);
                preloads.modules.push(href.to_owned());
            }
            return Ok(());
        }
        if let Some(preloads) = preloads.as_ref()
            && rel
                .split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("preload"))
        {
            let as_attr = document
                .attribute(node, "as")?
                .map(|v| v.trim().to_ascii_lowercase());
            let preloadable = matches!(
                as_attr.as_deref(),
                None | Some("" | "script" | "style" | "font" | "image" | "fetch")
            );
            if preloadable
                && let Some(href) = document.attribute(node, "href")?
                && !href.trim().is_empty()
                && (!matches!(as_attr.as_deref(), None | Some("" | "script"))
                    || preloads
                        .loader
                        .permits_script_element(href, nonce.as_deref()))
            {
                let named = match as_attr.as_deref() {
                    Some("script") => Some(ResourceUse::Script),
                    Some("style") => Some(ResourceUse::Style),
                    Some("image") => Some(ResourceUse::Image),
                    Some("font") => Some(ResourceUse::Font),
                    _ => None,
                };
                if let Some(use_as) = named {
                    preloads.loader.expect(use_as, href);
                }
                out.push(href.to_owned());
            }
        }
        Ok(())
    })
}

/// Spec: WHATWG HTML §13.2.5 — speculative initial subresource prefetch.
/// Warms external scripts, stylesheets, `<link rel="preload">` assets, and
/// initial `<img>`/`<video poster>` URLs in one parallel fetch wave.
pub(crate) fn prefetch_initial_resources(
    document: &Document,
    media: &MediaEnvironment,
    loader: &dyn PageLoader,
) -> Result<(), DomError> {
    let (mut hrefs, mut modules) = (Vec::new(), Vec::new());
    collect_script_hrefs(document, loader, &mut hrefs, &mut modules)?;
    expect_all(loader, ResourceUse::Script, &hrefs);
    let mut links = Vec::new();
    let preloads = Preloads {
        loader,
        modules: &mut modules,
    };
    collect_link_hrefs(document, Some(preloads), &mut links)?;
    // A link may name a sheet or a preload of any kind; one is fetched ahead
    // only if the policy would let it be either of the usual two.
    links.retain(|href| {
        loader.permits(ResourceUse::Style, href) && loader.permits(ResourceUse::Script, href)
    });
    hrefs.extend(links);
    let mut images = img_references(document, media)?;
    images.retain(|href| loader.permits(ResourceUse::Image, href));
    expect_all(loader, ResourceUse::Image, &images);
    hrefs.extend(images);
    loader.prefetch_with_modules(&hrefs, &modules);
    Ok(())
}

pub(crate) fn prefetch_sheets(
    document: &Document,
    loader: &dyn PageLoader,
) -> Result<(), DomError> {
    let mut hrefs = Vec::new();
    collect_link_hrefs(document, None, &mut hrefs)?;
    hrefs.retain(|href| loader.permits(ResourceUse::Style, href));
    expect_all(loader, ResourceUse::Style, &hrefs);
    loader.prefetch(&hrefs);
    Ok(())
}

/// Image references discovered without a cascade: `<picture>/<source>`, `img`, and `video[poster]`.
pub(crate) fn img_references(
    document: &Document,
    media: &MediaEnvironment,
) -> Result<Vec<String>, DomError> {
    let mut hrefs = Vec::new();
    let mut ignored = HashMap::new();
    collect_img_urls(
        document,
        None,
        media,
        &mut |src| {
            hrefs.push(src.to_owned());
            None
        },
        &mut ignored,
    )?;
    Ok(hrefs)
}
pub(crate) fn fetch_subresources(
    document: &Document,
    base: &RenderOptions,
    loader: &mut dyn PageLoader,
) -> Result<(), RenderError> {
    let media = media_environment(base);
    let mut hrefs = Vec::new();
    collect_link_hrefs(document, None, &mut hrefs).map_err(RenderError::Html)?;
    hrefs.retain(|href| loader.permits(ResourceUse::Style, href));
    expect_all(loader, ResourceUse::Style, &hrefs);
    let mut images = img_references(document, &media).map_err(RenderError::Html)?;
    images.retain(|href| loader.permits(ResourceUse::Image, href));
    expect_all(loader, ResourceUse::Image, &images);
    hrefs.extend(images);
    loader.prefetch(&hrefs);
    let collected = loader
        .collect_sheets(document)
        .map_err(RenderError::Styles)?;
    let sheets = collected.sheets_matching(&media);
    let shadow_sheets = collected.shadow_sheets_matching(&media);
    let charset = DocumentCharset::collect(document, &sheets, &shadow_sheets);
    prefetch_faces(&sheets, &charset, loader);
    Ok(())
}

fn prefetch_faces(sheets: &[Arc<Stylesheet>], charset: &DocumentCharset, loader: &dyn PageLoader) {
    let mut hrefs = Vec::new();
    for sheet in sheets {
        for rule in &sheet.font_faces {
            let descriptors = rule.parse_descriptors();
            if !descriptors.is_valid() || !charset.intersects_ranges(&descriptors.unicode_ranges) {
                continue;
            }
            // Only the first readable source is installed, so only that one is
            // worth fetching ahead.
            let first = descriptors.sources.iter().find_map(|source| match source {
                FontFaceSource::Url { url, formats, .. }
                    if formats.is_empty()
                        || formats.iter().any(|format| format_is_supported(format)) =>
                {
                    Some(url.clone())
                }
                FontFaceSource::Url { .. } | FontFaceSource::Local(_) => None,
            });
            if let Some(url) = first {
                hrefs.push(url);
            }
        }
    }
    hrefs.retain(|href| loader.permits(ResourceUse::Font, href));
    loader.prefetch_fonts(&hrefs);
}
