#![forbid(unsafe_code)]

//! Replaced elements: image decoding, intrinsic size, and used-size resolution.
//!
//! Spec: CSS 2.2 §10.3.2 and §10.6.2 (used size of an inline replaced
//! element; the identical rule covers the block-level, float, and absolutely
//! positioned replaced boxes of §10.3.4, §10.3.6, §10.3.8, §10.6.4, §10.6.6,
//! and §10.6.8), §10.5 (percentage heights); CSS Sizing 4 §5 (`aspect-ratio`);
//! CSS Images 3 §4.1 (intrinsic dimensions); WHATWG HTML
//! §2.4.4 (rules for parsing non-negative integers), §4.8.4 (`img`), and
//! §4.8.16 (dimension attributes); PNG Specification (Second Edition); RFC 1950
//! and RFC 1951 (zlib); RFC 2397 and WHATWG Fetch (`data:` URLs); WHATWG Infra
//! Standard (forgiving-base64 decode); RFC 4648 §4 (base64 alphabet).
//!
//! # Scope
//!
//! An `<img>` is a replaced element: its used size comes from the decoded
//! image's intrinsic size, from the presentational `width`/`height` hints, and
//! from the cascaded `width`/`height` — never from its content. This module owns
//! the three pieces layout and painting share:
//!
//! 1. [`decode_image`] turns encoded bytes into a [`DecodedImage`] through
//!    `ae-codec`, the crate's image decoder. PNG is decoded; every other
//!    format returns [`ImageError::UnsupportedFormat`] instead of a guessed
//!    size. [`decode_data_url`] handles `data:` URLs, which are a transport
//!    (RFC 2397), not a second image decoder.
//! 2. [`ImageResources`] holds one [`ImageState`] per source URL, so layout and
//!    painting share one decode. A missing, pending, failed, or unsupported
//!    resource is a state, never a size.
//! 3. [`ReplacedElement`] resolves the used content-box size from the resource
//!    state, the `width`/`height` attributes, and the cascaded sizes, keeping
//!    the intrinsic aspect ratio when exactly one axis is definite.
//!
//! `ae-raster` is not a dependency of this crate. Painting takes the pixels with
//! [`DecodedImage::raster_pixels`] (or [`DecodedImage::into_raster_pixels`]),
//! which is exactly the `(width, height, straight RGBA8)` shape
//! `ae_raster::scene::Image::new` accepts, so neither tier needs a second decode
//! or a second pixel format.
//!
//! # Gaps, stated rather than approximated
//!
//! - No 300×150 default object size is substituted for a resource that is
//!   absent or failed. CSS Images 3 §4.3.1's default object size is for an image
//!   that exists but has no intrinsic dimensions, which a decoded PNG cannot be;
//!   the typed [`ImageError`] is returned instead.
//! - `min-width`, `max-width`, `min-height`, and `max-height` are layout's
//!   constraint layer (CSS 2.2 §10.4); this module resolves the preferred size.
//! - `srcset`, `sizes`, and density correction belong to the fetch layer: one
//!   decoded image pixel is one CSS pixel here.
//! - `image-orientation` and EXIF orientation are not applied, and the codec
//!   decodes non-interlaced 8-bit PNG only (the decoder's own documented limit).
//! - The computed `aspect-ratio` value is not parsed out of
//!   [`ComputedStyle`] tokens. A caller that resolves
//!   the property passes the ratio through [`ReplacedElement::aspect_ratio`].

use std::collections::HashMap;
use std::fmt;

use ae_base::NodeSlot;
use ae_codec::{CodecError, Image as CodecImage, decode_image as codec_decode_image};
use ae_css::values::{LengthPercentage, LengthUnit, ValueContext};
use ae_dom::{Document, DomError, Namespace};
use ae_style::{ComputedStyle, PropertyValue};
use ae_url::{Url, percent_decode_bytes};

/// WHATWG DOM §4.4 `ELEMENT_NODE`.
const ELEMENT_NODE: u16 = 1;

/// Bytes scanned for an SVG root when sniffing a text-encoded image.
const SVG_SNIFF_BYTES: usize = 1024;

/// The container format of an encoded image, sniffed from its first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    /// PNG (including APNG), decoded by `ae-codec`.
    Png,
    /// JPEG (JFIF/EXIF), decoded by `ae-codec`.
    Jpeg,
    /// `GIF87a` or `GIF89a`, decoded by `ae-codec`.
    Gif,
    /// WebP (RIFF container), decoded by `ae-codec`.
    WebP,
    /// AVIF/AVIS (ISO BMFF `ftyp`), decoded by `ae-codec`.
    Avif,
    /// JPEG XL (codestream or container), decoded by `ae-codec`.
    Jxl,
    /// Windows BMP, decoded by `ae-codec`.
    Bmp,
    /// Windows ICO/CUR, decoded by `ae-codec`.
    Ico,
    /// SVG (XML text). No raster decoder in this tier; `ae-layout` sizes inline SVG.
    Svg,
    /// No image signature matched.
    Unknown,
}

impl ImageFormat {
    /// The format's name, for error messages.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::WebP => "WebP",
            Self::Avif => "AVIF",
            Self::Jxl => "JPEG XL",
            Self::Bmp => "BMP",
            Self::Ico => "ICO",
            Self::Svg => "SVG",
            Self::Unknown => "unknown",
        }
    }
}

/// Identifies the container format of `bytes` without decoding them.
///
/// The signature tests are the format specifications': PNG (§5.2), JPEG
/// (`SOI`+marker), `GIF87a`/`GIF89a`, WebP (`RIFF`/`WEBP`), AVIF (`ftyp`),
/// JPEG XL (codestream/container), BMP, ICO, and an SVG root element.
#[must_use]
pub fn sniff_format(bytes: &[u8]) -> ImageFormat {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        ImageFormat::Png
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        ImageFormat::Jpeg
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        ImageFormat::Gif
    } else if is_webp(bytes) {
        ImageFormat::WebP
    } else if is_avif(bytes) {
        ImageFormat::Avif
    } else if is_jxl(bytes) {
        ImageFormat::Jxl
    } else if bytes.starts_with(b"BM") {
        ImageFormat::Bmp
    } else if bytes.len() >= 6
        && bytes
            .get(..4)
            .is_some_and(|magic| magic == [0, 0, 1, 0] || magic == [0, 0, 2, 0])
        && bytes.get(4..6) != Some([0, 0].as_slice())
    {
        ImageFormat::Ico
    } else if looks_like_svg(bytes) {
        ImageFormat::Svg
    } else {
        ImageFormat::Unknown
    }
}

fn is_avif(bytes: &[u8]) -> bool {
    if bytes.len() < 16 || bytes.get(4..8) != Some(b"ftyp".as_slice()) {
        return false;
    }
    let box_size =
        usize::try_from(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])).unwrap_or(0);
    let end = if box_size == 0 {
        bytes.len()
    } else if box_size < 16 {
        return false;
    } else {
        box_size.min(bytes.len())
    };
    let matches_avif = |brand: &[u8]| matches!(brand, b"avif" | b"avis");
    if bytes.get(8..12).is_some_and(matches_avif) {
        return true;
    }
    if matches!(bytes.get(8..12), Some(b"mif1" | b"msf1" | b"miaf")) {
        let mut pos = 16_usize;
        while pos.saturating_add(4) <= end {
            if bytes.get(pos..pos + 4).is_some_and(matches_avif) {
                return true;
            }
            pos += 4;
        }
    }
    false
}

fn is_jxl(bytes: &[u8]) -> bool {
    const JXL_CONTAINER: [u8; 12] = [
        0x00, 0x00, 0x00, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
    ];
    bytes.starts_with(&[0xFF, 0x0A]) || bytes.starts_with(&JXL_CONTAINER)
}

/// Whether `bytes` is a RIFF container tagged `WEBP`.
fn is_webp(bytes: &[u8]) -> bool {
    bytes.starts_with(b"RIFF")
        && bytes
            .get(8..12)
            .is_some_and(|tag| tag.eq_ignore_ascii_case(b"WEBP"))
}

/// Whether `bytes` starts an XML document that contains an `svg` root.
fn looks_like_svg(bytes: &[u8]) -> bool {
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let Some(start) = text.iter().position(|byte| !byte.is_ascii_whitespace()) else {
        return false;
    };
    let head = &text[start..];
    if !head.starts_with(b"<") {
        return false;
    }
    let window = &head[..head.len().min(SVG_SNIFF_BYTES)];
    window
        .windows(4)
        .any(|candidate| candidate.eq_ignore_ascii_case(b"<svg"))
}

/// Why a replaced element has no usable intrinsic size.
///
/// Every variant is a fact about the resource or the transport. None of them
/// stands for a guessed dimension: a caller that needs a size for a failed
/// image gets this reason instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    /// The element carries no `src`, so it has no image resource at all.
    NoSource,
    /// The resource table holds no bytes for this URL: the fetch has not run.
    NotLoaded,
    /// The fetch is in flight; a slow resource is pending, not failed.
    Loading,
    /// The fetch failed (network error, HTTP error status, blocked scheme).
    FetchFailed(String),
    /// No decoder exists in this tier for the sniffed format.
    UnsupportedFormat(ImageFormat),
    /// The decoder rejected the bytes.
    Decode(CodecError),
    /// The `data:` URL is malformed.
    InvalidDataUrl(&'static str),
}

impl ImageError {
    /// Whether the resource may still produce an intrinsic size later.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        matches!(self, Self::Loading)
    }
}

impl fmt::Display for ImageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSource => formatter.write_str("the element has no image source"),
            Self::NotLoaded => formatter.write_str("no bytes are available for the image source"),
            Self::Loading => formatter.write_str("the image is still loading"),
            Self::FetchFailed(reason) => write!(formatter, "the image fetch failed: {reason}"),
            Self::UnsupportedFormat(format) => {
                write!(formatter, "unsupported image format: {}", format.name())
            }
            Self::Decode(error) => write!(formatter, "the image bytes are not decodable: {error}"),
            Self::InvalidDataUrl(reason) => {
                write!(formatter, "the data: URL is invalid: {reason}")
            }
        }
    }
}

impl std::error::Error for ImageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Decode(error) => Some(error),
            _ => None,
        }
    }
}

/// The intrinsic size of an image, in CSS pixels.
///
/// CSS Images 3 §4.1: the intrinsic width and height of a raster image are its
/// pixel dimensions. Density correction is the fetch layer's (see the module
/// docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IntrinsicSize {
    /// Intrinsic width in CSS px.
    pub width: u32,
    /// Intrinsic height in CSS px.
    pub height: u32,
}

impl IntrinsicSize {
    /// The intrinsic aspect ratio `width / height`, when both are positive.
    #[must_use]
    pub fn ratio(self) -> Option<f64> {
        (self.width > 0 && self.height > 0).then(|| f64::from(self.width) / f64::from(self.height))
    }
}

/// Decoded pixels and the intrinsic size of one image.
///
/// The buffer is `ae-codec`'s straight (non-premultiplied) RGBA8, row-major,
/// top to bottom. `ae-runtime` has no second image decoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedImage {
    /// The decoder's buffer.
    image: CodecImage,
}

impl DecodedImage {
    /// Wraps an already-decoded `ae-codec` image.
    #[must_use]
    pub fn from_codec_image(image: CodecImage) -> Self {
        Self { image }
    }

    /// Width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.image.width()
    }

    /// Height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.image.height()
    }

    /// The intrinsic size (CSS Images 3 §4.1).
    #[must_use]
    pub const fn intrinsic_size(&self) -> IntrinsicSize {
        IntrinsicSize {
            width: self.image.width(),
            height: self.image.height(),
        }
    }

    /// Straight RGBA8 pixels, four bytes per pixel.
    #[must_use]
    pub fn rgba(&self) -> &[u8] {
        self.image.rgba()
    }

    /// The pixels in the shape the raster tier paints from.
    ///
    /// `(width, height, straight RGBA8)` is exactly what
    /// `ae_raster::scene::Image::new` consumes, borrowed instead of owned.
    #[must_use]
    pub fn raster_pixels(&self) -> (u32, u32, &[u8]) {
        (self.width(), self.height(), self.rgba())
    }

    /// Owned pixels for a raster `Image`, copying the decoder's buffer.
    #[must_use]
    pub fn into_raster_pixels(self) -> (u32, u32, Vec<u8>) {
        (self.width(), self.height(), self.rgba().to_vec())
    }

    /// The decoder's image, for a caller that needs the codec type itself.
    #[must_use]
    pub const fn codec_image(&self) -> &CodecImage {
        &self.image
    }
}

/// Decodes encoded image bytes into straight RGBA8 through `ae-codec`.
///
/// # Errors
/// Returns [`ImageError::Decode`] when the bytes are empty, truncated, or fail
/// the PNG checks, and [`ImageError::UnsupportedFormat`] when the sniffed format
/// has no decoder in this tier.
pub fn decode_image(bytes: &[u8]) -> Result<DecodedImage, ImageError> {
    if bytes.is_empty() {
        return Err(ImageError::Decode(CodecError::Truncated));
    }
    match sniff_format(bytes) {
        ImageFormat::Png
        | ImageFormat::Jpeg
        | ImageFormat::Gif
        | ImageFormat::WebP
        | ImageFormat::Avif
        | ImageFormat::Jxl
        | ImageFormat::Bmp
        | ImageFormat::Ico => codec_decode_image(bytes)
            .map(DecodedImage::from_codec_image)
            .map_err(ImageError::Decode),
        format => Err(ImageError::UnsupportedFormat(format)),
    }
}

/// Parses an RFC 2397 `data:` URL into its content type and decoded raw bytes.
///
/// Spec: RFC 2397 (`data:[<mediatype>][;<parameter>...][;base64],<data>`) and
/// WHATWG Fetch (`data:` URLs).
///
/// # Errors
/// Returns a static diagnostic string when the URL scheme is not `data`, lacks
/// a comma delimiter, or contains an invalid base64 payload.
pub fn parse_data_url_bytes(text: &str) -> Result<(String, Vec<u8>), &'static str> {
    let url = Url::parse(text).map_err(|_| "the source is not a valid URL")?;
    if url.scheme() != "data" {
        return Err("the source scheme is not data");
    }
    let (metadata, after_comma) = text.split_once(',').ok_or("the data: URL has no comma")?;
    let payload = after_comma
        .split_once('#')
        .map_or(after_comma, |(data, _fragment)| data);
    let after_scheme = metadata.get(5..).unwrap_or_default();
    let mut parts = after_scheme.split(';');
    let first = parts.next().map(str::trim).unwrap_or_default();
    let mut base64 = false;
    let mut params = Vec::new();
    for parameter in parts {
        let trimmed = parameter.trim();
        if trimmed.eq_ignore_ascii_case("base64") {
            base64 = true;
        } else if !trimmed.is_empty() {
            params.push(trimmed);
        }
    }
    let mut mime = if first.is_empty() {
        "text/plain".to_owned()
    } else {
        first.to_ascii_lowercase()
    };
    for param in params {
        mime.push(';');
        mime.push_str(param);
    }
    let bytes = if base64 {
        forgiving_base64_decode(payload).ok_or("the base64 payload is invalid")?
    } else {
        percent_decode_bytes(payload.as_bytes())
    };
    Ok((mime, bytes))
}

/// Decodes an image carried inline by a `data:` URL.
///
/// Spec: RFC 2397 (`data:[<mediatype>][;<parameter>...][;base64],<data>`) and
/// WHATWG Fetch (`data:` URLs). The payload is taken verbatim from the source
/// text; [`ae_url::Url`] identifies and validates the scheme, the `base64`
/// parameter selects RFC 4648 §4 decoding, and everything else is
/// percent-decoded by [`ae_url::percent_decode_bytes`]. A fragment is not part
/// of the payload.
///
/// # Errors
/// Returns [`ImageError::InvalidDataUrl`] when the source is not a valid `data:`
/// URL or its base64 payload is malformed, and otherwise the failures
/// [`decode_image`] reports.
pub fn decode_data_url(text: &str) -> Result<DecodedImage, ImageError> {
    let (_mime, bytes) = parse_data_url_bytes(text).map_err(ImageError::InvalidDataUrl)?;
    decode_image(&bytes)
}

/// Decodes standard base64 with the leniency `data:` URLs require.
///
/// Spec: WHATWG Infra Standard, "forgiving-base64 decode"; RFC 4648 §4 for the
/// alphabet and padding. ASCII whitespace is ignored, padding is optional, and a
/// length congruent to one modulo four is a failure. Unused trailing bits are
/// ignored, as the forgiving algorithm specifies.
fn forgiving_base64_decode(input: &str) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = input
        .bytes()
        .filter(|byte| !is_ascii_whitespace_byte(*byte))
        .collect();
    if cleaned.is_empty() {
        return Some(Vec::new());
    }
    let body: &[u8] = if cleaned.len().is_multiple_of(4) {
        cleaned
            .strip_suffix(b"==")
            .or_else(|| cleaned.strip_suffix(b"="))
            .unwrap_or(&cleaned)
    } else {
        &cleaned
    };
    if body.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(body.len() / 4 * 3 + 2);
    for group in body.chunks(4) {
        let first = sextet(group.first().copied()?)?;
        let second = sextet(*group.get(1)?)?;
        let mut triple = u32::from(first) << 18 | u32::from(second) << 12;
        if let Some(third) = group.get(2) {
            triple |= u32::from(sextet(*third)?) << 6;
        }
        if let Some(fourth) = group.get(3) {
            triple |= u32::from(sextet(*fourth)?);
        }
        let [_, high, middle, low] = triple.to_be_bytes();
        out.push(high);
        if group.len() >= 3 {
            out.push(middle);
        }
        if group.len() == 4 {
            out.push(low);
        }
    }
    Some(out)
}

/// One base64 sextet, or `None` outside the RFC 4648 §4 alphabet.
fn sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Infra's ASCII whitespace: TAB, LF, FF, CR, and SPACE.
const fn is_ascii_whitespace_byte(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0C | b'\r')
}

/// Infra's ASCII whitespace, as a `char` predicate.
fn is_ascii_whitespace_char(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\n' | '\u{0C}' | '\r')
}

/// The state of one image resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageState {
    /// The fetch is in flight; no intrinsic size exists yet.
    Loading,
    /// The bytes decoded to pixels.
    Ready(DecodedImage),
    /// The resource is absent, failed, or undecodable, with the reason kept.
    Unavailable(ImageError),
}

/// One [`ImageState`] per source URL, shared by layout and painting.
///
/// The embedder installs a state when a fetch settles; layout asks for the
/// element's state and painting asks for the same pixels. An absent URL is not
/// invented into a size: [`ReplacedElement::image`] reports
/// [`ImageError::NotLoaded`] for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageResources {
    /// States keyed by the `src` text exactly as the element carries it.
    entries: HashMap<String, ImageState>,
}

impl ImageResources {
    /// Creates an empty resource table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes `bytes` and records the outcome for `url`.
    pub fn insert_encoded(&mut self, url: &str, bytes: &[u8]) {
        let state = match decode_image(bytes) {
            Ok(image) => ImageState::Ready(image),
            Err(error) => ImageState::Unavailable(error),
        };
        self.store(url, state);
    }

    /// Records already-decoded pixels for `url`.
    pub fn insert_ready(&mut self, url: &str, image: DecodedImage) {
        self.store(url, ImageState::Ready(image));
    }

    /// Records that the fetch for `url` is in flight.
    pub fn insert_loading(&mut self, url: &str) {
        self.store(url, ImageState::Loading);
    }

    /// Records that `url` is unavailable for `error`'s reason.
    pub fn insert_unavailable(&mut self, url: &str, error: ImageError) {
        self.store(url, ImageState::Unavailable(error));
    }

    /// Decodes a `data:` URL and records the outcome under its own text.
    ///
    /// A malformed URL or payload becomes an [`ImageState::Unavailable`] entry,
    /// exactly as a fetch failure does; [`Self::state`] reports the typed reason.
    pub fn insert_data_url(&mut self, text: &str) {
        let state = match decode_data_url(text) {
            Ok(image) => ImageState::Ready(image),
            Err(error) => ImageState::Unavailable(error),
        };
        self.store(text, state);
    }

    /// The recorded state of `url`, if any.
    #[must_use]
    pub fn state(&self, url: &str) -> Option<&ImageState> {
        self.entries.get(url)
    }

    /// The decoded image for `url`, if it decoded.
    #[must_use]
    pub fn image(&self, url: &str) -> Option<&DecodedImage> {
        match self.entries.get(url) {
            Some(ImageState::Ready(image)) => Some(image),
            Some(ImageState::Loading | ImageState::Unavailable(_)) | None => None,
        }
    }

    fn store(&mut self, url: &str, state: ImageState) {
        self.entries.insert(url.to_owned(), state);
    }
}

/// One specified dimension of a replaced element.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum SpecifiedSize {
    /// `auto`: the used value comes from the intrinsic size (CSS 2.2 §10.3.2).
    #[default]
    Auto,
    /// A `<length-percentage>` from the cascade or a dimension attribute.
    Css(LengthPercentage),
}

impl SpecifiedSize {
    /// A specified length in CSS pixels.
    #[must_use]
    pub fn px(value: f64) -> Self {
        Self::Css(LengthPercentage::Length(value, LengthUnit::Px))
    }

    /// A specified percentage; `50.0` is `50%`.
    #[must_use]
    pub fn percent(percent: f64) -> Self {
        Self::Css(LengthPercentage::Percentage(percent))
    }

    /// Reads one computed sizing property.
    ///
    /// A missing property, `auto`, and every value the cascade leaves as a
    /// keyword or token stream report [`Self::Auto`]. A keyword size such as
    /// `max-content` is layout's own sizing algorithm, not a definite px size,
    /// and this resolver must not guess one.
    #[must_use]
    pub fn from_computed_style(style: &ComputedStyle, property: &str) -> Self {
        match style.get(property) {
            Some(PropertyValue::LengthPercentage(value)) => Self::Css(value.clone()),
            Some(PropertyValue::Percentage(percent)) => {
                Self::Css(LengthPercentage::Percentage(*percent))
            }
            _ => Self::Auto,
        }
    }

    /// Resolves against `context`, `None` for `auto` and for a percentage with
    /// no basis. Negative and non-finite results are returned as-is; the sizing
    /// resolver rejects them.
    fn resolve(&self, context: &ValueContext) -> Option<f64> {
        match self {
            Self::Auto => None,
            Self::Css(value) => value.resolve(context),
        }
    }
}

/// The definite size of a containing block, in CSS px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContainingSize {
    /// The containing block's width; always definite for block layout.
    pub width: f64,
    /// The containing block's height; `None` when it depends on content.
    pub height: Option<f64>,
}

impl ContainingSize {
    /// One containing block size.
    #[must_use]
    pub const fn new(width: f64, height: Option<f64>) -> Self {
        Self { width, height }
    }
}

/// The used content-box size of a replaced element, in CSS px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UsedSize {
    /// Used width.
    pub width: f64,
    /// Used height.
    pub height: f64,
}

impl UsedSize {
    /// The used aspect ratio `width / height`, when both are positive.
    #[must_use]
    pub fn ratio(self) -> Option<f64> {
        (self.width > 0.0 && self.height > 0.0).then_some(self.width / self.height)
    }
}

/// The axis a sizing error belongs to, named as the CSS property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SizeAxis {
    /// The `width` property.
    Width,
    /// The `height` property.
    Height,
}

impl SizeAxis {
    /// The CSS property name of this axis.
    #[must_use]
    pub const fn property(self) -> &'static str {
        match self {
            Self::Width => "width",
            Self::Height => "height",
        }
    }
}

/// Why a replaced element's used size is not known.
#[derive(Debug, Clone, PartialEq)]
pub enum ReplacedSizeError {
    /// An `auto` dimension needs the intrinsic size, which the resource does
    /// not provide. The wrapped reason is the resource state.
    NoIntrinsicSize(ImageError),
    /// An `auto` dimension needs an aspect ratio, and no usable one applies.
    NoAspectRatio,
    /// A specified dimension resolved to a negative or non-finite value.
    InvalidSize(SizeAxis),
}

impl fmt::Display for ReplacedSizeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoIntrinsicSize(error) => {
                write!(
                    formatter,
                    "the replaced element has no intrinsic size: {error}"
                )
            }
            Self::NoAspectRatio => {
                formatter.write_str("no aspect ratio is available for the auto dimension")
            }
            Self::InvalidSize(axis) => write!(
                formatter,
                "the used {} is negative or not finite",
                axis.property()
            ),
        }
    }
}

impl std::error::Error for ReplacedSizeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NoIntrinsicSize(error) => Some(error),
            Self::NoAspectRatio | Self::InvalidSize(_) => None,
        }
    }
}

/// The replaced content behind one `<img>` element.
///
/// The fields are the inputs layout and painting need: the source URL, the
/// HTML dimension attributes, the cascaded `width`/`height`, and an explicit
/// aspect ratio. [`Self::used_size`] combines them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplacedElement {
    /// The `src` text, `None` when the attribute is absent or empty.
    pub source: Option<String>,
    /// The `width` attribute in CSS px (WHATWG HTML §4.8.16).
    pub width_attribute: Option<f64>,
    /// The `height` attribute in CSS px (WHATWG HTML §4.8.16).
    pub height_attribute: Option<f64>,
    /// The cascaded `width`; [`SpecifiedSize::Auto`] when not resolved.
    pub width: SpecifiedSize,
    /// The cascaded `height`; [`SpecifiedSize::Auto`] when not resolved.
    pub height: SpecifiedSize,
    /// An explicit ratio that overrides the intrinsic one (CSS Sizing 4 §5.1,
    /// `aspect-ratio` without `auto`). `None` uses the intrinsic ratio; a
    /// non-positive or non-finite value is ignored.
    pub aspect_ratio: Option<f64>,
}

impl ReplacedElement {
    /// Reads an `<img>` element's replaced-content inputs.
    ///
    /// Spec: WHATWG HTML §4.8.4 (`src`) and §4.8.16 (`width`/`height`). An
    /// invalid dimension attribute is ignored, and an empty `src` is treated as
    /// no source: this tier has no document base URL to resolve it against.
    ///
    /// Returns `Ok(None)` for any node that is not an HTML `<img>` element, so a
    /// caller walking the tree can pass every node.
    ///
    /// # Errors
    /// Returns [`DomError`] when the node or an attribute cannot be read.
    pub fn from_img(document: &Document, slot: NodeSlot) -> Result<Option<Self>, DomError> {
        if !is_html_img(document, slot)? {
            return Ok(None);
        }
        let source = document
            .attribute(slot, "src")?
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let width_attribute = document
            .attribute(slot, "width")?
            .and_then(parse_dimension_attribute);
        let height_attribute = document
            .attribute(slot, "height")?
            .and_then(parse_dimension_attribute);
        Ok(Some(Self {
            source,
            width_attribute,
            height_attribute,
            ..Self::default()
        }))
    }

    /// Applies the cascaded `width` and `height`.
    ///
    /// An author's `width: auto` is indistinguishable from the initial value in
    /// [`ComputedStyle`], so the dimension attribute hint still applies through
    /// [`SpecifiedSize::from_computed_style`].
    #[must_use]
    pub fn with_style(mut self, style: &ComputedStyle) -> Self {
        self.width = SpecifiedSize::from_computed_style(style, "width");
        self.height = SpecifiedSize::from_computed_style(style, "height");
        self
    }

    /// The decoded image behind this element.
    ///
    /// # Errors
    /// Returns the typed resource reason: [`ImageError::NoSource`] when the
    /// element has no `src`, [`ImageError::NotLoaded`] when the table holds no
    /// bytes for it, [`ImageError::Loading`] while the fetch is in flight, and
    /// the recorded fetch, format, or decode failure otherwise.
    pub fn image<'a>(&self, resources: &'a ImageResources) -> Result<&'a DecodedImage, ImageError> {
        let Some(url) = self.source.as_deref() else {
            return Err(ImageError::NoSource);
        };
        match resources.state(url) {
            Some(ImageState::Ready(image)) => Ok(image),
            Some(ImageState::Unavailable(error)) => Err(error.clone()),
            Some(ImageState::Loading) => Err(ImageError::Loading),
            None => Err(ImageError::NotLoaded),
        }
    }

    /// Computes the used content-box size.
    ///
    /// Spec: CSS 2.2 §10.3.2 and §10.6.2 (used size of a replaced element),
    /// §10.5 (a percentage height against an indefinite containing block is
    /// `auto`), CSS Sizing 4 §5.1 (aspect ratio). The dimension attributes are
    /// presentational hints below author CSS, so a definite cascaded size wins
    /// and an `auto` one keeps the hint.
    ///
    /// Both axes `auto` uses the intrinsic size. One defined axis preserves the
    /// intrinsic (or explicit) ratio on the other. Two defined axes are used as
    /// given. An `auto` axis with no intrinsic size or ratio is
    /// [`ReplacedSizeError::NoIntrinsicSize`] — the typed reason, never a
    /// placeholder dimension. Explicit dimensions still size a failed image's
    /// box, which is what a broken-image placeholder occupies.
    ///
    /// # Errors
    /// Returns [`ReplacedSizeError::NoIntrinsicSize`] when an `auto` axis needs
    /// a missing or undecodable image, [`ReplacedSizeError::NoAspectRatio`] when
    /// the image has no usable ratio, and [`ReplacedSizeError::InvalidSize`] for
    /// a negative or non-finite specified dimension.
    pub fn used_size(
        &self,
        resources: &ImageResources,
        containing: ContainingSize,
        context: &ValueContext,
    ) -> Result<UsedSize, ReplacedSizeError> {
        let intrinsic = self.image(resources).map(DecodedImage::intrinsic_size);
        let ratio = self
            .aspect_ratio
            .filter(|ratio| ratio.is_finite() && *ratio > 0.0)
            .or_else(|| intrinsic.as_ref().ok().and_then(|size| size.ratio()));
        let mut width_context = *context;
        width_context.percentage_basis = Some(containing.width);
        let width = resolve_size(&self.effective_width(), &width_context, SizeAxis::Width)?;
        let mut height_context = *context;
        height_context.percentage_basis = containing.height;
        let height = resolve_size(&self.effective_height(), &height_context, SizeAxis::Height)?;
        match (width, height) {
            (Some(width), Some(height)) => Ok(UsedSize { width, height }),
            (Some(width), None) => match ratio {
                Some(ratio) => Ok(UsedSize {
                    width,
                    height: width / ratio,
                }),
                None => Err(no_ratio_error(&intrinsic)),
            },
            (None, Some(height)) => match ratio {
                Some(ratio) => Ok(UsedSize {
                    width: height * ratio,
                    height,
                }),
                None => Err(no_ratio_error(&intrinsic)),
            },
            (None, None) => match intrinsic {
                Ok(size) => Ok(UsedSize {
                    width: f64::from(size.width),
                    height: f64::from(size.height),
                }),
                Err(error) => Err(ReplacedSizeError::NoIntrinsicSize(error)),
            },
        }
    }

    /// The width after applying the presentational hint.
    fn effective_width(&self) -> SpecifiedSize {
        match &self.width {
            SpecifiedSize::Auto => self
                .width_attribute
                .map_or(SpecifiedSize::Auto, SpecifiedSize::px),
            SpecifiedSize::Css(_) => self.width.clone(),
        }
    }

    /// The height after applying the presentational hint.
    fn effective_height(&self) -> SpecifiedSize {
        match &self.height {
            SpecifiedSize::Auto => self
                .height_attribute
                .map_or(SpecifiedSize::Auto, SpecifiedSize::px),
            SpecifiedSize::Css(_) => self.height.clone(),
        }
    }
}

/// Parses an HTML dimension attribute into CSS pixels.
///
/// Spec: WHATWG HTML §2.4.4, "rules for parsing non-negative integers". A
/// value that is not a non-negative integer (including a negative number, a
/// fraction, a unit suffix, or an overflow) is invalid, and HTML §4.8.16 makes
/// an invalid dimension attribute contribute nothing.
#[must_use]
pub fn parse_dimension_attribute(value: &str) -> Option<f64> {
    let trimmed = value.trim_matches(is_ascii_whitespace_char);
    if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let pixels: u32 = trimmed.parse().ok()?;
    Some(f64::from(pixels))
}

/// Resolves one specified axis, rejecting negative and non-finite values.
fn resolve_size(
    specified: &SpecifiedSize,
    context: &ValueContext,
    axis: SizeAxis,
) -> Result<Option<f64>, ReplacedSizeError> {
    let Some(value) = specified.resolve(context) else {
        return Ok(None);
    };
    if value.is_finite() && value >= 0.0 {
        Ok(Some(value))
    } else {
        Err(ReplacedSizeError::InvalidSize(axis))
    }
}

/// The typed reason a ratio-derived axis cannot be resolved.
fn no_ratio_error(intrinsic: &Result<IntrinsicSize, ImageError>) -> ReplacedSizeError {
    match intrinsic {
        Ok(_) => ReplacedSizeError::NoAspectRatio,
        Err(error) => ReplacedSizeError::NoIntrinsicSize(error.clone()),
    }
}

/// Whether `slot` is an HTML `<img>` element.
fn is_html_img(document: &Document, slot: NodeSlot) -> Result<bool, DomError> {
    if document.node_type(slot)? != ELEMENT_NODE {
        return Ok(false);
    }
    Ok(document.element_namespace(slot)? == Namespace::Html
        && document.element_local_name(slot)? == "img")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 3×2 straight RGBA8 PNG: three red pixels over three green pixels.
    const PNG_3X2: &str = concat!(
        "89504e470d0a1a0a0000000d49484452000000030000000208060000009d74661a",
        "0000001149444154789c63f8cfc0f01f8641080e0198810bf5a066ecb20000000049454e44ae426082"
    );

    /// A 1×1 RGBA PNG whose pixel is `#112233FF`.
    const PNG_1X1: &str = concat!(
        "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c489",
        "00000010494441547801010500faff00112233ff02140166b9e1fac10000000049454e44ae426082"
    );

    /// [`PNG_1X1`] as base64, for a `data:` URL.
    const PNG_1X1_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAEElEQVR4AQEFAPr/ABEiM/8CFAFmueH6wQAAAABJRU5ErkJggg==";

    /// [`PNG_1X1`] percent-encoded byte by byte, for a `data:` URL.
    const PNG_1X1_PERCENT: &str = concat!(
        "%89%50%4E%47%0D%0A%1A%0A%00%00%00%0D%49%48%44%52%00%00%00%01%00%00%00%01%08%06%00%00%00",
        "%1F%15%C4%89%00%00%00%10%49%44%41%54%78%01%01%05%00%FA%FF%00%11%22%33%FF%02%14%01%66%B9",
        "%E1%FA%C1%00%00%00%00%49%45%4E%44%AE%42%60%82"
    );

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    fn bytes(hex: &str) -> Result<Vec<u8>, String> {
        if !hex.len().is_multiple_of(2) {
            return Err("odd hex length".to_owned());
        }
        let mut out = Vec::with_capacity(hex.len() / 2);
        for pair in hex.as_bytes().chunks(2) {
            let pair = std::str::from_utf8(pair).map_err(|error| error.to_string())?;
            out.push(u8::from_str_radix(pair, 16).map_err(|error| error.to_string())?);
        }
        Ok(out)
    }

    fn decoded(hex: &str) -> TestResult<DecodedImage> {
        Ok(decode_image(&bytes(hex)?)?)
    }

    fn near(label: &str, actual: f64, expected: f64) -> Result<(), String> {
        if (actual - expected).abs() <= 0.01 {
            Ok(())
        } else {
            Err(format!("{label}: {actual} != {expected}"))
        }
    }

    fn check_size(label: &str, actual: UsedSize, width: f64, height: f64) -> TestResult {
        near(&format!("{label} width"), actual.width, width)?;
        near(&format!("{label} height"), actual.height, height)?;
        Ok(())
    }

    fn context() -> ValueContext {
        ValueContext::default()
    }

    fn resources_with_png() -> TestResult<ImageResources> {
        let mut resources = ImageResources::new();
        resources.insert_encoded("a.png", &bytes(PNG_3X2)?);
        Ok(resources)
    }

    fn element(source: Option<&str>) -> ReplacedElement {
        ReplacedElement {
            source: source.map(str::to_owned),
            ..ReplacedElement::default()
        }
    }

    fn style(entries: &[(&str, PropertyValue)]) -> ComputedStyle {
        let mut style = ComputedStyle::default();
        for (name, value) in entries {
            style.properties.insert((*name).to_owned(), value.clone());
        }
        style
    }

    fn px(value: f64) -> PropertyValue {
        PropertyValue::LengthPercentage(LengthPercentage::Length(value, LengthUnit::Px))
    }

    #[test]
    fn decodes_png_and_reports_the_intrinsic_size() -> TestResult {
        let image = decoded(PNG_3X2)?;
        assert_eq!(image.width(), 3);
        assert_eq!(image.height(), 2);
        assert_eq!(
            image.intrinsic_size(),
            IntrinsicSize {
                width: 3,
                height: 2
            }
        );
        assert_eq!(image.intrinsic_size().ratio(), Some(1.5));
        assert_eq!(image.rgba().len(), 3 * 2 * 4);
        // Row-major, straight RGBA: red row, then green row.
        assert_eq!(&image.rgba()[..4], [255, 0, 0, 255]);
        assert_eq!(&image.rgba()[12..16], [0, 255, 0, 255]);
        let (width, height, pixels) = image.raster_pixels();
        assert_eq!((width, height), (3, 2));
        assert_eq!(pixels.len(), image.rgba().len());
        let (width, height, owned) = image.into_raster_pixels();
        assert_eq!((width, height), (3, 2));
        assert_eq!(owned.len(), 3 * 2 * 4);
        Ok(())
    }

    #[test]
    fn both_auto_axes_use_the_intrinsic_size() -> TestResult {
        let resources = resources_with_png()?;
        let size = element(Some("a.png")).used_size(
            &resources,
            ContainingSize::new(800.0, Some(600.0)),
            &context(),
        )?;
        check_size("auto", size, 3.0, 2.0)?;
        Ok(())
    }

    #[test]
    fn dimension_attributes_override_the_intrinsic_size() -> TestResult {
        let resources = resources_with_png()?;
        let element = ReplacedElement {
            source: Some("a.png".to_owned()),
            width_attribute: Some(40.0),
            height_attribute: Some(30.0),
            ..ReplacedElement::default()
        };
        let size = element.used_size(
            &resources,
            ContainingSize::new(800.0, Some(600.0)),
            &context(),
        )?;
        check_size("attributes", size, 40.0, 30.0)
    }

    #[test]
    fn one_dimension_attribute_preserves_the_aspect_ratio() -> TestResult {
        let resources = resources_with_png()?;
        let containing = ContainingSize::new(800.0, Some(600.0));
        let wide = ReplacedElement {
            source: Some("a.png".to_owned()),
            width_attribute: Some(90.0),
            ..ReplacedElement::default()
        };
        check_size(
            "width hint",
            wide.used_size(&resources, containing, &context())?,
            90.0,
            60.0,
        )?;
        let tall = ReplacedElement {
            source: Some("a.png".to_owned()),
            height_attribute: Some(90.0),
            ..ReplacedElement::default()
        };
        check_size(
            "height hint",
            tall.used_size(&resources, containing, &context())?,
            135.0,
            90.0,
        )
    }

    #[test]
    fn css_size_overrides_the_dimension_attribute() -> TestResult {
        let resources = resources_with_png()?;
        let element = ReplacedElement {
            source: Some("a.png".to_owned()),
            width_attribute: Some(40.0),
            ..ReplacedElement::default()
        }
        .with_style(&style(&[("width", px(100.0))]));
        assert_eq!(element.width, SpecifiedSize::px(100.0));
        assert_eq!(element.height, SpecifiedSize::Auto);
        let size = element.used_size(
            &resources,
            ContainingSize::new(800.0, Some(600.0)),
            &context(),
        )?;
        check_size("css width", size, 100.0, 66.666_666_666_666_67)
    }

    #[test]
    fn percentage_width_resolves_against_the_containing_block() -> TestResult {
        let resources = resources_with_png()?;
        let by_length_percentage = element(Some("a.png")).with_style(&style(&[(
            "width",
            PropertyValue::LengthPercentage(LengthPercentage::Percentage(50.0)),
        )]));
        let size = by_length_percentage.used_size(
            &resources,
            ContainingSize::new(800.0, Some(600.0)),
            &context(),
        )?;
        check_size("50% width", size, 400.0, 266.666_666_666_666_7)?;

        let by_percentage = element(Some("a.png"))
            .with_style(&style(&[("width", PropertyValue::Percentage(25.0))]));
        let size = by_percentage.used_size(
            &resources,
            ContainingSize::new(800.0, Some(600.0)),
            &context(),
        )?;
        check_size("25% width", size, 200.0, 133.333_333_333_333_34)
    }

    #[test]
    fn percentage_height_resolves_against_the_containing_block_height() -> TestResult {
        let resources = resources_with_png()?;
        let element = element(Some("a.png")).with_style(&style(&[(
            "height",
            PropertyValue::LengthPercentage(LengthPercentage::Percentage(50.0)),
        )]));
        let size = element.used_size(
            &resources,
            ContainingSize::new(800.0, Some(600.0)),
            &context(),
        )?;
        check_size("50% height", size, 450.0, 300.0)
    }

    #[test]
    fn indefinite_percentage_height_falls_back_to_auto() -> TestResult {
        let resources = resources_with_png()?;
        let element = element(Some("a.png")).with_style(&style(&[(
            "height",
            PropertyValue::LengthPercentage(LengthPercentage::Percentage(50.0)),
        )]));
        let size = element.used_size(&resources, ContainingSize::new(800.0, None), &context())?;
        check_size("indefinite height", size, 3.0, 2.0)
    }

    #[test]
    fn missing_resource_is_typed_not_guessed() -> TestResult {
        let mut resources = resources_with_png()?;
        let containing = ContainingSize::new(800.0, Some(600.0));
        let absent = element(None);
        assert_eq!(absent.image(&resources), Err(ImageError::NoSource));
        assert_eq!(
            absent.used_size(&resources, containing, &context()),
            Err(ReplacedSizeError::NoIntrinsicSize(ImageError::NoSource))
        );

        let missing = element(Some("missing.png"));
        assert_eq!(missing.image(&resources), Err(ImageError::NotLoaded));
        assert_eq!(
            missing.used_size(&resources, containing, &context()),
            Err(ReplacedSizeError::NoIntrinsicSize(ImageError::NotLoaded))
        );

        resources.insert_loading("slow.png");
        let slow = element(Some("slow.png"));
        assert_eq!(slow.image(&resources), Err(ImageError::Loading));
        assert_eq!(
            slow.used_size(&resources, containing, &context()),
            Err(ReplacedSizeError::NoIntrinsicSize(ImageError::Loading))
        );
        assert!(ImageError::Loading.is_pending());

        resources.insert_unavailable("gone.png", ImageError::FetchFailed("404".to_owned()));
        let failed = element(Some("gone.png"));
        assert_eq!(
            failed.used_size(&resources, containing, &context()),
            Err(ReplacedSizeError::NoIntrinsicSize(ImageError::FetchFailed(
                "404".to_owned()
            )))
        );

        // Explicit dimensions do not need the image: the placeholder box keeps
        // the specified size instead of guessing one.
        let placeholder = ReplacedElement {
            source: Some("gone.png".to_owned()),
            width_attribute: Some(50.0),
            height_attribute: Some(20.0),
            ..ReplacedElement::default()
        };
        check_size(
            "placeholder",
            placeholder.used_size(&resources, containing, &context())?,
            50.0,
            20.0,
        )
    }

    #[test]
    fn corrupt_bytes_are_a_decode_error_not_a_size() -> TestResult {
        let mut corrupt = bytes(PNG_3X2)?;
        corrupt.truncate(20);
        let mut resources = ImageResources::new();
        resources.insert_encoded("corrupt.png", &corrupt);
        assert!(matches!(
            resources.state("corrupt.png"),
            Some(ImageState::Unavailable(ImageError::Decode(_)))
        ));
        assert!(resources.image("corrupt.png").is_none());
        let size = element(Some("corrupt.png")).used_size(
            &resources,
            ContainingSize::new(800.0, Some(600.0)),
            &context(),
        );
        assert!(matches!(
            size,
            Err(ReplacedSizeError::NoIntrinsicSize(ImageError::Decode(_)))
        ));

        let mut garbage = ImageResources::new();
        garbage.insert_encoded("garbage.png", b"not an image at all");
        assert_eq!(
            garbage.state("garbage.png"),
            Some(&ImageState::Unavailable(ImageError::UnsupportedFormat(
                ImageFormat::Unknown
            )))
        );

        let mut empty = ImageResources::new();
        empty.insert_encoded("empty.png", b"");
        assert_eq!(
            empty.state("empty.png"),
            Some(&ImageState::Unavailable(ImageError::Decode(
                CodecError::Truncated
            )))
        );
        Ok(())
    }

    #[test]
    fn unsupported_formats_are_named() {
        let svg = b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"/>";
        assert_eq!(sniff_format(svg), ImageFormat::Svg);
        assert_eq!(
            decode_image(svg),
            Err(ImageError::UnsupportedFormat(ImageFormat::Svg)),
            "SVG"
        );
        assert_eq!(sniff_format(b"\x00\x01\x02"), ImageFormat::Unknown);
        assert_eq!(
            decode_image(b"\x00\x01\x02"),
            Err(ImageError::UnsupportedFormat(ImageFormat::Unknown)),
        );
    }

    #[test]
    fn data_url_decodes_base64_and_percent_payloads() -> TestResult {
        let direct = decode_image(&bytes(PNG_1X1)?)?;
        let base64 = format!("data:image/png;base64,{PNG_1X1_BASE64}");
        let image = decode_data_url(&base64)?;
        assert_eq!(
            image.intrinsic_size(),
            IntrinsicSize {
                width: 1,
                height: 1
            }
        );
        assert_eq!(image.rgba(), [0x11, 0x22, 0x33, 0xFF]);
        assert_eq!(image, direct);

        let percent = format!("data:image/png,{PNG_1X1_PERCENT}");
        let image = decode_data_url(&percent)?;
        assert_eq!(
            image.intrinsic_size(),
            IntrinsicSize {
                width: 1,
                height: 1
            }
        );
        assert_eq!(image, direct);

        // Forgiving base64: padding is optional in the algorithm the Infra
        // standard defines for `data:` URL payloads.
        let unpadded = format!(
            "data:image/png;base64,{}",
            PNG_1X1_BASE64.trim_end_matches('=')
        );
        assert_eq!(decode_data_url(&unpadded)?, direct);

        let mut resources = ImageResources::new();
        resources.insert_data_url(&base64);
        let size = element(Some(base64.as_str())).used_size(
            &resources,
            ContainingSize::new(800.0, Some(600.0)),
            &context(),
        )?;
        check_size("data url", size, 1.0, 1.0)?;

        assert_eq!(
            decode_data_url(
                "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7"
            )?
            .intrinsic_size(),
            IntrinsicSize {
                width: 1,
                height: 1
            }
        );
        assert_eq!(
            decode_data_url("https://example.com/a.png"),
            Err(ImageError::InvalidDataUrl("the source scheme is not data"))
        );
        assert_eq!(
            decode_data_url("data:image/png;base64,!!!!"),
            Err(ImageError::InvalidDataUrl("the base64 payload is invalid"))
        );
        assert_eq!(
            decode_data_url("data:image/png"),
            Err(ImageError::InvalidDataUrl("the data: URL has no comma"))
        );
        Ok(())
    }

    #[test]
    fn explicit_aspect_ratio_overrides_the_intrinsic_one() -> TestResult {
        let resources = resources_with_png()?;
        let element = ReplacedElement {
            source: Some("a.png".to_owned()),
            width_attribute: Some(100.0),
            aspect_ratio: Some(2.0),
            ..ReplacedElement::default()
        };
        let size = element.used_size(
            &resources,
            ContainingSize::new(800.0, Some(600.0)),
            &context(),
        )?;
        check_size("ratio override", size, 100.0, 50.0)?;
        assert_eq!(size.ratio(), Some(2.0));
        Ok(())
    }

    #[test]
    fn dimension_attribute_parsing_follows_html() {
        assert_eq!(parse_dimension_attribute("40"), Some(40.0));
        assert_eq!(parse_dimension_attribute(" 40 "), Some(40.0));
        assert_eq!(parse_dimension_attribute("\u{0C}40\n"), Some(40.0));
        assert_eq!(parse_dimension_attribute("0040"), Some(40.0));
        assert_eq!(parse_dimension_attribute("0"), Some(0.0));
        assert_eq!(parse_dimension_attribute("4.5"), None);
        assert_eq!(parse_dimension_attribute("-1"), None);
        assert_eq!(parse_dimension_attribute("+1"), None);
        assert_eq!(parse_dimension_attribute("40px"), None);
        assert_eq!(parse_dimension_attribute(""), None);
        assert_eq!(parse_dimension_attribute("  "), None);
        assert_eq!(parse_dimension_attribute("4294967296"), None);
        assert_eq!(
            parse_dimension_attribute("4294967295"),
            Some(4_294_967_295.0)
        );
    }

    #[test]
    fn from_img_reads_the_element_and_ignores_invalid_attributes() -> TestResult {
        let mut document = Document::new()?;
        let root = document.root();
        let html = document.create_element("html")?;
        document.append_child(root, html)?;
        let body = document.create_element("body")?;
        document.append_child(html, body)?;
        let img = document.create_element("img")?;
        document.append_child(body, img)?;
        document.set_attribute(img, "src", "a.png")?;
        document.set_attribute(img, "width", "40")?;
        document.set_attribute(img, "height", "tall")?;

        let element = ReplacedElement::from_img(&document, img)?
            .ok_or("the img element produced no replaced element")?;
        assert_eq!(element.source.as_deref(), Some("a.png"));
        assert_eq!(element.width_attribute, Some(40.0));
        assert_eq!(element.height_attribute, None);
        assert_eq!(element.width, SpecifiedSize::Auto);

        let other = document.create_element("div")?;
        document.append_child(body, other)?;
        assert!(ReplacedElement::from_img(&document, other)?.is_none());
        let text = document.create_text("plain text")?;
        document.append_child(body, text)?;
        assert!(ReplacedElement::from_img(&document, text)?.is_none());

        document.set_attribute(img, "src", "")?;
        let empty = ReplacedElement::from_img(&document, img)?
            .ok_or("the img element produced no replaced element")?;
        assert_eq!(empty.source, None);
        Ok(())
    }

    #[test]
    fn invalid_sizes_are_reported_per_axis() -> TestResult {
        let resources = resources_with_png()?;
        let element = element(Some("a.png")).with_style(&style(&[("width", px(-5.0))]));
        let size = element.used_size(
            &resources,
            ContainingSize::new(800.0, Some(600.0)),
            &context(),
        );
        assert_eq!(size, Err(ReplacedSizeError::InvalidSize(SizeAxis::Width)));
        assert_eq!(SizeAxis::Width.property(), "width");
        assert_eq!(SizeAxis::Height.property(), "height");
        Ok(())
    }
}
