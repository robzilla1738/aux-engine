//! Subresource loading, prefetching, image decoding, and srcset selection.

pub mod net_loader;
pub(crate) mod page_loader;
pub mod progressive;

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_css::{FontFaceSource, Stylesheet};
use ae_dom::{Document, DomError};

use self::net_loader::NetLoader;
use self::page_loader::{FilePageLoader, PageLoader};
use crate::layout::media_environment;
use crate::paint::{DocumentCharset, format_is_supported};
use crate::render::{RenderError, RenderOptions};
use crate::script::XHTML_NAMESPACE;

/// Decoded raster images referenced by one page: intrinsic sizes for layout
/// plus shared pixels and URL resolution for paint.
pub(crate) struct PageImages {
    /// Intrinsic sizes for layout, keyed by `img` DOM slot.
    pub(crate) intrinsic: std::collections::HashMap<NodeSlot, (u32, u32)>,
    /// Decoded alpha masks for `shape-outside` images, keyed by float slot.
    pub(crate) shape_images: ae_layout::ShapeImageMap,
    /// Paint store: shared pixels plus slot/URL resolution.
    pub(crate) paint: ae_paint::ImagePaintStore,
}

/// Decodes every raster image the page references.
///
/// Walks `img[src]` elements and computed `content` and background URLs, resolving
/// each through the file roots. PNG decodes through `ae-codec` with any
/// embedded ICC profile applied; anything else stays unloadable and keeps
/// the typed refusal its use site always produced.
#[allow(clippy::too_many_lines)]
pub(crate) fn load_page_images(
    document: &Document,
    styles: &ae_render_tree::StyleMap,
    media: &MediaEnvironment,
    loader: Option<&dyn PageLoader>,
    mut cache: Option<
        &mut std::collections::HashMap<String, std::sync::Arc<ae_raster::scene::Image>>,
    >,
) -> Result<PageImages, DomError> {
    let mut pixels: std::collections::HashMap<String, std::sync::Arc<ae_raster::scene::Image>> =
        std::collections::HashMap::new();
    let mut by_slot: std::collections::HashMap<NodeSlot, String> = std::collections::HashMap::new();
    let mut intrinsic: std::collections::HashMap<NodeSlot, (u32, u32)> =
        std::collections::HashMap::new();
    // Every native source plus every `background-image` / `content` URL in the
    // computed cascade is independent, so they are warmed together before the
    // decode loop. The loop, its keys, and its type decisions stay unchanged.
    if let Some(loader) = loader {
        let mut hrefs = img_references(document, media)?;
        hrefs.extend(style_image_references(styles));
        if let Some(cached) = cache.as_deref() {
            hrefs.retain(|raw| {
                loader
                    .resolve_key(raw)
                    .is_none_or(|key| !cached.contains_key(&key))
            });
        }
        if !hrefs.is_empty() {
            loader.prefetch(&hrefs);
        }
    }
    let mut svg_intrinsic: std::collections::HashMap<String, (u32, u32)> =
        std::collections::HashMap::new();
    // Natural intrinsic axes per paint key for CSS `background-size: auto`
    // (CSS Images 3 §4.3.1): a `None` axis is an image without an intrinsic
    // dimension there, which resolves to the positioning area instead of the
    // decoded fallback raster.
    #[allow(clippy::type_complexity)]
    let mut image_natural: std::collections::HashMap<
        String,
        (Option<f64>, Option<f64>, Option<f64>),
    > = std::collections::HashMap::new();
    // Key URLs by their resolved absolute form so layout, paint, and the
    // `background-image` resolver all name one decode. A missing loader or a
    // failed read leaves the image out of the store.
    let mut load_url = |raw: &str| -> Option<String> {
        let loader = loader?;
        let key = loader.resolve_key(raw)?;
        let mut record_natural = |key: &str| {
            let bytes = loader.read_bytes(raw)?;
            let size = ae_runtime::dom::svg::svg_intrinsic_size(&bytes)?;
            let fragment_ratio = svg_view_fragment_ratio(&bytes, raw);
            image_natural.insert(
                key.to_owned(),
                (
                    size.width,
                    size.height,
                    size.aspect_ratio.or(fragment_ratio),
                ),
            );
            if let Some(dims) = svg_natural_intrinsic_px(&bytes) {
                svg_intrinsic.insert(key.to_owned(), dims);
            }
            Some(())
        };
        if !pixels.contains_key(&key) {
            if let Some(image) = cache.as_deref().and_then(|c| c.get(&key)).cloned() {
                pixels.insert(key.clone(), image);
                record_natural(&key);
            } else if let Some(image) = loader.read_decoded_image(&key) {
                if let Some(cached) = cache.as_deref_mut() {
                    cached.insert(key.clone(), std::sync::Arc::clone(&image));
                }
                pixels.insert(key.clone(), image);
                record_natural(&key);
            } else {
                let bytes = loader.read_bytes(raw)?;
                if let Some(size) = ae_runtime::dom::svg::svg_intrinsic_size(&bytes) {
                    image_natural.insert(
                        key.clone(),
                        (
                            size.width,
                            size.height,
                            size.aspect_ratio
                                .or_else(|| svg_view_fragment_ratio(&bytes, raw)),
                        ),
                    );
                }
                if let Some(dims) = svg_natural_intrinsic_px(&bytes) {
                    svg_intrinsic.insert(key.clone(), dims);
                }
                let (width, height, rgba) = decode_image_bytes(&bytes)?;
                let image =
                    std::sync::Arc::new(ae_raster::scene::Image::new(width, height, rgba).ok()?);
                if let Some(cached) = cache.as_deref_mut() {
                    cached.insert(key.clone(), std::sync::Arc::clone(&image));
                }
                pixels.insert(key.clone(), image);
            }
        }
        Some(key)
    };
    collect_img_urls(document, Some(styles), media, &mut load_url, &mut by_slot)?;
    for url in style_image_references(styles) {
        load_url(&url);
    }
    // Intrinsic sizes for layout come from the natural SVG dimensions when
    // available (CSS Images 3 §4.3.1 / SVG 2 §8.12), otherwise the decoded
    // raster pixel dimensions.
    for (slot, key) in &by_slot {
        if let Some(&dims) = svg_intrinsic.get(key) {
            intrinsic.insert(*slot, dims);
        } else if let Some(image) = pixels.get(key) {
            intrinsic.insert(*slot, (image.width, image.height));
        }
    }
    let mut shape_images = ae_layout::ShapeImageMap::new();
    for (&slot, element_style) in styles.map() {
        let Some(ae_style::computed::PropertyValue::Tokens(tokens)) =
            element_style.get("shape-outside")
        else {
            continue;
        };
        let mut hrefs = Vec::new();
        collect_page_urls(tokens, &mut hrefs);
        let Some(raw) = hrefs.first() else {
            continue;
        };
        let Some(key) = loader.and_then(|loader| loader.resolve_key(raw)) else {
            continue;
        };
        let Some(image) = pixels.get(&key) else {
            continue;
        };
        if let Some(mask) =
            ae_layout::ShapeImage::from_rgba(image.width, image.height, &image.pixels)
        {
            shape_images.insert(slot, mask);
        }
    }
    let mut canvas = collect_canvas_bitmaps(document);
    canvas.retain(|slot, _| !by_slot.contains_key(slot));
    Ok(PageImages {
        intrinsic,
        shape_images,
        paint: ae_paint::ImagePaintStore {
            by_url: pixels,
            by_slot,
            natural: image_natural,
            resolve_url: loader.map(PageLoader::url_resolver),
            canvas,
            frames: std::collections::HashMap::new(),
            svg: std::collections::HashMap::new(),
        },
    })
}

/// Image URLs named by computed background, mask, list-marker, and generated
/// content image properties across elements and `::before`/`::after`
/// pseudo-elements, in style-map order (CSS Pseudo-Elements 4 §2.1, CSS Images
/// 3 §2). The paint store resolves each through the loader.
pub(crate) fn style_image_references(styles: &ae_render_tree::StyleMap) -> Vec<String> {
    let mut hrefs = Vec::new();
    for (&slot, element_style) in styles.map() {
        for style in [Some(element_style), styles.before(slot), styles.after(slot)]
            .into_iter()
            .flatten()
        {
            for property in [
                "background-image",
                "background",
                "mask-image",
                "-webkit-mask-image",
                "mask",
                "-webkit-mask",
                "list-style-image",
                "content",
                "shape-outside",
            ] {
                let Some(ae_style::computed::PropertyValue::Tokens(tokens)) = style.get(property)
                else {
                    continue;
                };
                collect_page_urls(tokens, &mut hrefs);
            }
        }
    }
    hrefs
}

/// Copies canvas 2D bitmaps onto the paint store, keyed by DOM slot.
fn collect_canvas_bitmaps(
    document: &Document,
) -> std::collections::HashMap<NodeSlot, std::sync::Arc<ae_raster::Image>> {
    let mut canvas = std::collections::HashMap::new();
    for (slot, bitmap) in document.canvas_bitmaps() {
        if bitmap.width == 0 || bitmap.height == 0 {
            continue;
        }
        let rgba = if bitmap.color_space == ae_dom::CanvasColorSpace::DisplayP3 {
            let mut converted = bitmap.rgba.clone();
            for px in converted.as_chunks_mut::<4>().0 {
                let mapped = ae_css::color::convert_pixel_color_space(
                    [px[0], px[1], px[2], px[3]],
                    ae_css::color::PredefinedColorSpace::DisplayP3,
                    ae_css::color::PredefinedColorSpace::Srgb,
                );
                px.copy_from_slice(&mapped);
            }
            converted
        } else {
            bitmap.rgba.clone()
        };
        let Ok(image) = ae_raster::Image::new(bitmap.width, bitmap.height, rgba) else {
            continue;
        };
        canvas.insert(*slot, std::sync::Arc::new(image));
    }
    canvas
}

/// Computes the CSS Images 3 §4.3.1 / SVG 2 §8.12 natural intrinsic size (in
/// CSS px) for a standalone `.svg` image asset, preventing ratio-only `viewBox`
/// SVGs from expanding to the rasterizer's fallback bitmap dimensions.
pub(crate) fn svg_natural_intrinsic_px(bytes: &[u8]) -> Option<(u32, u32)> {
    let size = ae_runtime::dom::svg::svg_intrinsic_size(bytes)?;
    let ratio = size.aspect_ratio.filter(|r| r.is_finite() && *r > 0.0);
    let (w, h) = match (size.width, size.height, ratio) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(r)) => (w, w / r),
        (None, Some(h), Some(r)) => (h * r, h),
        (Some(w), None, None) => (w, 150.0),
        (None, Some(h), None) => (300.0, h),
        (None, None, Some(r)) => {
            // CSS Images 3 §4.3.1 default object size (300×150) constrained by
            // the natural aspect ratio.
            if r >= 2.0 {
                (300.0, 300.0 / r)
            } else {
                (150.0 * r, 150.0)
            }
        }
        (None, None, None) => (300.0, 150.0),
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let w_px = w.round().clamp(1.0, 16_384.0) as u32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let h_px = h.round().clamp(1.0, 16_384.0) as u32;
    Some((w_px, h_px))
}

/// Aspect ratio of the `<view>` element named by a `#fragment`, when a root
/// `<svg>` has no `viewBox` of its own.
///
/// Spec: SVG 2 §7.2 (`<view>` establishes a viewport), SVG 2 §14.1.2 (SVG view
/// fragment identifiers select that viewport).
fn svg_view_fragment_ratio(bytes: &[u8], raw_url: &str) -> Option<f64> {
    let fragment = raw_url.split_once('#')?.1;
    let text = std::str::from_utf8(bytes).ok()?;
    let mut rest = text;
    while let Some(offset) = rest.find("<view") {
        let tag = &rest[offset..];
        let end = tag.find('>')?;
        let tag = &tag[..end];
        rest = &tag[end..];
        let attribute = |name: &str| -> Option<&str> {
            let start = tag.find(name)? + name.len();
            let value = tag
                .get(start..)?
                .trim_start()
                .strip_prefix('=')?
                .trim_start();
            let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let value = value.get(1..)?;
            value.split_once(quote).map(|(value, _)| value)
        };
        if attribute("id") != Some(fragment) {
            continue;
        }
        let view_box = attribute("viewBox")?;
        let mut numbers = view_box
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|part| !part.is_empty());
        let _min_x = numbers.next()?.parse::<f64>().ok()?;
        let _min_y = numbers.next()?.parse::<f64>().ok()?;
        let width = numbers.next()?.parse::<f64>().ok()?;
        let height = numbers.next()?.parse::<f64>().ok()?;
        return (width > 0.0 && height > 0.0).then_some(width / height);
    }
    None
}

/// Decodes one raster image or standalone `.svg` asset to straight RGBA8.
pub(crate) fn decode_image_bytes(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if let Ok(image) = ae_codec::decode_image(bytes) {
        let mut rgba = image.rgba().to_vec();
        if let Ok(Some(profile)) = ae_codec::extract_icc_profile(bytes)
            && let Ok(matrix) = ae_codec::parse_icc_profile(&profile)
        {
            matrix.apply_rgba(&mut rgba);
        }
        return Some((image.width(), image.height(), rgba));
    }
    let (width, height, draws) = ae_runtime::dom::svg::rasterizable_svg_draws(bytes)?;
    let image = ae_paint::rasterize_svg_draws(width, height, &draws)?;
    Some((image.width, image.height, image.pixels))
}

/// Whether the headless decoder supports an image MIME type on `<picture><source type>`.
///
/// Spec: WHATWG HTML §4.8.4.3.5 (skipping `<source>` elements whose `type` is an
/// unsupported MIME type so formats like `image/avif` fall through to WebP/PNG).
fn is_supported_image_mime(raw: &str) -> bool {
    let essence = raw.split(';').next().unwrap_or("").trim();
    essence.is_empty()
        || essence.eq_ignore_ascii_case("image/png")
        || essence.eq_ignore_ascii_case("image/jpeg")
        || essence.eq_ignore_ascii_case("image/jpg")
        || essence.eq_ignore_ascii_case("image/gif")
        || essence.eq_ignore_ascii_case("image/webp")
        || essence.eq_ignore_ascii_case("image/svg+xml")
}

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
fn collect_page_urls(tokens: &[ae_css::ComponentValue], out: &mut Vec<String>) {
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
fn collect_img_urls(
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
        let profile = match profile {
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
/// modules its module scripts are or import into `modules`.
fn collect_script_hrefs(
    document: &Document,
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
        if let Some(src) = document.attribute(node, "src")? {
            let trimmed = src.trim();
            if !trimmed.is_empty() {
                let hrefs = if is_module { &mut *modules } else { &mut *out };
                hrefs.push(trimmed.to_owned());
            }
        } else if is_module {
            let source = document.text_content(node)?;
            modules.extend(
                progressive::extract_static_module_specifiers(&source)
                    .into_iter()
                    .filter(|specifier| net_loader::names_a_url(specifier)),
            );
        }
        Ok(())
    })
}

/// Prefetches external `<script src>` resources in parallel into `loader`'s
/// cache before ordered script execution (WHATWG HTML §4.12.1 & §13.2.5).
pub(crate) fn prefetch_scripts(
    document: &Document,
    loader: &dyn PageLoader,
) -> Result<(), DomError> {
    let (mut srcs, mut modules) = (Vec::new(), Vec::new());
    collect_script_hrefs(document, &mut srcs, &mut modules)?;
    loader.prefetch_with_modules(&srcs, &modules);
    Ok(())
}

/// Collects `<link rel="stylesheet">` URLs, and with `preloaded_modules` also
/// `<link rel="preload">` ones and, into that list, `<link rel="modulepreload">`.
///
/// Spec: WHATWG HTML §4.6.7.9 (`rel=modulepreload`), §4.6.7.12 (`rel=preload`) and
/// §4.6.7.14 (`rel=stylesheet`).
pub(crate) fn collect_link_hrefs(
    document: &Document,
    mut preloaded_modules: Option<&mut Vec<String>>,
    out: &mut Vec<String>,
) -> Result<(), DomError> {
    document.visit_shadow_including_elements(|node, _| {
        if document.element_local_name(node)? != "link"
            || document.element_namespace_uri(node)? != Some(XHTML_NAMESPACE)
        {
            return Ok(());
        }
        let rel = document.attribute(node, "rel")?.unwrap_or_default();
        let is_stylesheet = rel
            .split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("stylesheet"));
        if is_stylesheet && !document.style_sheet_disabled(node)? {
            if let Some(href) = document.attribute(node, "href")?
                && !href.trim().is_empty()
            {
                out.push(href.to_owned());
            }
            return Ok(());
        }
        if let Some(modules) = preloaded_modules.as_deref_mut()
            && rel
                .split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("modulepreload"))
        {
            // Spec: WHATWG HTML §4.6.7.9 (`modulepreload` fetches ES module graphs
            // ahead of evaluation so sequential module links read from cache).
            if let Some(href) = document.attribute(node, "href")?
                && !href.trim().is_empty()
            {
                modules.push(href.to_owned());
            }
            return Ok(());
        }
        if preloaded_modules.is_some()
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
            {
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
    collect_script_hrefs(document, &mut hrefs, &mut modules)?;
    collect_link_hrefs(document, Some(&mut modules), &mut hrefs)?;
    hrefs.extend(img_references(document, media)?);
    loader.prefetch_with_modules(&hrefs, &modules);
    Ok(())
}

pub(crate) fn prefetch_sheets(
    document: &Document,
    loader: &dyn PageLoader,
) -> Result<(), DomError> {
    let mut hrefs = Vec::new();
    collect_link_hrefs(document, None, &mut hrefs)?;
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
    hrefs.extend(img_references(document, &media).map_err(RenderError::Html)?);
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
    loader.prefetch(&hrefs);
}
