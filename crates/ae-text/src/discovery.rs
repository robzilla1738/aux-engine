#![forbid(unsafe_code)]

//! System font enumeration.
//!
//! Spec: CSS Fonts 4 §2.1.5 (generic families), §5.2 (matching font styles),
//! and §5.3 (cluster matching). The macOS path asks Core Text for descriptors
//! and reads the font files itself. Other targets return
//! [`TextError::DiscoveryUnavailable`] instead of an empty success.
//!
//! Enumerator output is normalized (sorted and de-duplicated) so fallback order
//! is stable, and [`candidate_order`] ranks descriptors with the §2.1.5 generic
//! keywords and the §5.2 weight/stretch/style rules before any file is read.

use std::collections::{HashMap, HashSet};

use skrifa::raw::model::Blob;

use crate::error::TextError;
use crate::face::{Face, FontQuery, GenericFamily, generic_default_rank};
use crate::matching::weight_rank;

/// A face Core Text (or another enumerator) can load from a file.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemFont {
    /// CSS family name.
    pub family: String,
    /// PostScript name, when the descriptor has one.
    pub postscript: String,
    /// Style name from the descriptor.
    pub style: String,
    /// Filesystem path of the font file.
    pub path: String,
    /// CSS weight approximated from the Core Text weight trait.
    pub weight: u16,
    /// CSS stretch percentage approximated from the width trait.
    pub stretch: f64,
    /// Italic or oblique trait.
    pub italic: bool,
}

impl SystemFont {
    /// Generic keywords this descriptor can resolve (CSS Fonts 4 §2.1.5), from
    /// [`GenericFamily::classify`].
    #[must_use]
    pub fn generic_families(&self) -> Vec<GenericFamily> {
        GenericFamily::classify(&self.family, &self.postscript)
    }

    /// Reads the file and parses a face, preferring the collection index whose
    /// PostScript name matches.
    ///
    /// # Errors
    /// Returns [`TextError::Io`] when the file cannot be read and
    /// [`TextError::InvalidFont`] when no index parses.
    pub fn load(&self) -> Result<Face, TextError> {
        let bytes = std::fs::read(&self.path).map_err(TextError::Io)?;
        self.load_from_blob(&Blob::from(bytes))
    }

    /// Parses a face from a pre-read shared [`Blob`] without copying its bytes,
    /// preferring the collection index whose PostScript name matches.
    fn load_from_blob(&self, blob: &Blob) -> Result<Face, TextError> {
        let mut fallback = None;
        for index in 0..64u32 {
            let family = Some(self.family.clone()).filter(|name| !name.is_empty());
            let face = Face::from_blob_named(blob.clone(), index, family);
            let Ok(face) = face else {
                if index == 0 && fallback.is_none() {
                    continue;
                }
                break;
            };
            if self.postscript.is_empty()
                || face.postscript().eq_ignore_ascii_case(&self.postscript)
            {
                return Ok(face);
            }
            if fallback.is_none() {
                fallback = Some(face);
            }
        }
        fallback.ok_or(TextError::InvalidFont)
    }
}

/// Enumerates installed fonts.
///
/// The result is normalized by [`normalize_fonts`].
///
/// # Errors
/// Non-Apple targets return [`TextError::DiscoveryUnavailable`]. Apple targets
/// return [`TextError::DiscoveryFailed`] when Core Text yields no loadable file.
pub fn discover_system_fonts() -> Result<Vec<SystemFont>, TextError> {
    #[cfg(target_vendor = "apple")]
    {
        let mut fonts = crate::coretext::enumerate()?;
        fonts.extend(apple_system_ui_fonts());
        Ok(normalize_fonts(fonts))
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        Err(TextError::DiscoveryUnavailable)
    }
}

/// Apple's hidden system UI variable fonts in `/System/Library/Fonts/`.
///
/// Core Text's `CTFontCollectionCreateFromAvailableFonts(NULL)` intentionally
/// omits dot-prefixed platform UI faces (`.AppleSystemUIFont`, `.SF NS Mono`,
/// `.SF NS Rounded`, `.New York`), which prevents `system-ui`, `-apple-system`,
/// `BlinkMacSystemFont`, and `ui-*` generic families from resolving to native
/// San Francisco / New York faces on macOS.
///
/// Spec: CSS Fonts 4 §2.1.5 (`system-ui`, `ui-sans-serif`, `ui-serif`,
/// `ui-monospace`, `ui-rounded`).
#[cfg(target_vendor = "apple")]
fn apple_system_ui_fonts() -> Vec<SystemFont> {
    const UI_FONTS: [(&str, &str, &str, &str, bool); 7] = [
        (
            ".AppleSystemUIFont",
            ".SFNS-Regular",
            "Regular",
            "/System/Library/Fonts/SFNS.ttf",
            false,
        ),
        (
            ".AppleSystemUIFont",
            ".SFNS-RegularItalic",
            "Regular Italic",
            "/System/Library/Fonts/SFNSItalic.ttf",
            true,
        ),
        (
            ".SF NS Mono",
            ".SFNSMono-Light",
            "Regular",
            "/System/Library/Fonts/SFNSMono.ttf",
            false,
        ),
        (
            ".SF NS Mono",
            ".SFNSMono-LightItalic",
            "Italic",
            "/System/Library/Fonts/SFNSMonoItalic.ttf",
            true,
        ),
        (
            ".SF NS Rounded",
            ".SFNSRounded-Regular",
            "Regular",
            "/System/Library/Fonts/SFNSRounded.ttf",
            false,
        ),
        (
            ".New York",
            ".NewYork-Regular",
            "Regular",
            "/System/Library/Fonts/NewYork.ttf",
            false,
        ),
        (
            ".New York",
            ".NewYork-RegularItalic",
            "Regular Italic",
            "/System/Library/Fonts/NewYorkItalic.ttf",
            true,
        ),
    ];
    UI_FONTS
        .into_iter()
        .filter(|(_, _, _, path, _)| std::path::Path::new(path).is_file())
        .map(|(family, postscript, style, path, italic)| SystemFont {
            family: family.to_owned(),
            postscript: postscript.to_owned(),
            style: style.to_owned(),
            path: path.to_owned(),
            weight: 400,
            stretch: 100.0,
            italic,
        })
        .collect()
}

/// Sorts enumerator output into a stable order and drops duplicate descriptors.
///
/// Descriptors order by family, style, weight, PostScript name, and path, all
/// compared ASCII case-insensitively except the path. Two descriptors are
/// duplicates when family, style, PostScript name, and path all agree: the same
/// file can be reported once per Core Text collection.
#[must_use]
pub fn normalize_fonts(mut fonts: Vec<SystemFont>) -> Vec<SystemFont> {
    fonts.sort_by(|left, right| {
        left.family
            .to_ascii_lowercase()
            .cmp(&right.family.to_ascii_lowercase())
            .then_with(|| {
                left.style
                    .to_ascii_lowercase()
                    .cmp(&right.style.to_ascii_lowercase())
            })
            .then_with(|| left.weight.cmp(&right.weight))
            .then_with(|| {
                left.postscript
                    .to_ascii_lowercase()
                    .cmp(&right.postscript.to_ascii_lowercase())
            })
            .then_with(|| left.path.cmp(&right.path))
    });
    fonts.dedup_by(|left, right| {
        left.family.eq_ignore_ascii_case(&right.family)
            && left.style.eq_ignore_ascii_case(&right.style)
            && left.postscript.eq_ignore_ascii_case(&right.postscript)
            && left.path == right.path
    });
    fonts
}

/// Ranks discovered fonts for `query` in CSS Fonts 4 §2.1.5 and §5.2 order.
///
/// 1. `query.families` in list order. An entry matches by name first, then as a
///    generic keyword ([`GenericFamily`]) against
///    [`SystemFont::generic_families`].
/// 2. The remaining fonts, so a caller that walks the whole list still reaches
///    a covering face (§5.3 leaves this order to the user agent).
/// 3. Within one family: italic when requested, then the CSS weight distance,
///    then the closest stretch.
/// 4. Name, style, PostScript, and path break ties, so the order is
///    deterministic across platforms.
///
/// Only descriptors are examined; no font file is read.
#[must_use]
pub fn candidate_order(fonts: &[SystemFont], query: &FontQuery) -> Vec<usize> {
    let mut order = Vec::with_capacity(fonts.len());
    let mut used = vec![false; fonts.len()];
    for family in &query.families {
        let generic = GenericFamily::parse(family.trim());
        let mut group: Vec<usize> = fonts
            .iter()
            .enumerate()
            .filter(|(index, font)| !used[*index] && matches_family(font, family))
            .map(|(index, _)| index)
            .collect();
        sort_group(fonts, &mut group, query, generic);
        for index in &group {
            used[*index] = true;
        }
        order.extend(group);
    }
    let mut rest: Vec<usize> = (0..fonts.len()).filter(|index| !used[*index]).collect();
    sort_group(fonts, &mut rest, query, None);
    order.extend(rest);
    order
}

/// Loads the first font in [`candidate_order`] whose file parses.
///
/// An unreadable or unparsable file is skipped so one broken descriptor does not
/// disable fallback for the rest of the list.
///
/// # Errors
/// Returns [`TextError::DiscoveryFailed`] when `fonts` is empty or no candidate
/// can be loaded.
pub fn load_matching_face(fonts: &[SystemFont], query: &FontQuery) -> Result<Face, TextError> {
    for index in candidate_order(fonts, query) {
        if let Some(font) = fonts.get(index)
            && let Ok(face) = font.load()
        {
            return Ok(face);
        }
    }
    Err(TextError::DiscoveryFailed)
}

/// Magic prefix identifying a packed read-only brokered font bundle (`"AEFB"`).
pub const FONT_BUNDLE_MAGIC: [u8; 4] = *b"AEFB";
/// Wire format version for packed brokered font bundles.
pub const FONT_BUNDLE_VERSION: u32 = 1;
/// Maximum accepted size of a brokered font bundle (64 MiB).
pub const MAX_FONT_BUNDLE_BYTES: usize = 64 * 1024 * 1024;
const MAX_FONT_BUNDLE_FACES: usize = 512;
const MAX_FONT_BUNDLE_BLOBS: usize = 256;

const STANDARD_FAMILIES: [&str; 15] = [
    "serif",
    "sans-serif",
    "monospace",
    "system-ui",
    "ui-sans-serif",
    "ui-serif",
    "ui-monospace",
    "ui-rounded",
    "Helvetica Neue",
    "Arial",
    "Verdana",
    "Georgia",
    "Times New Roman",
    "Menlo",
    "Courier New",
];

const SYMBOL_FALLBACK_FAMILIES: [&str; 4] = [
    "Apple Symbols",
    "DejaVu Sans",
    "Noto Sans Symbols",
    "Lucida Grande",
];

/// Packs the standard system font selection into a compact, deduplicated binary
/// bundle suitable for placing in a read-only sealed shared-memory buffer and
/// sending to a sandboxed child renderer (`R03`).
///
/// Each distinct font file is stored exactly once even when multiple faces
/// share a `.ttc` collection.
#[must_use]
pub fn pack_font_bundle(fonts: &[SystemFont]) -> Vec<u8> {
    if fonts.is_empty() {
        return Vec::new();
    }
    let index = FontIndex::build(fonts);
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut blob_index_by_path: HashMap<String, Option<usize>> = HashMap::new();
    let mut blobs: Vec<Vec<u8>> = Vec::new();
    let mut entries: Vec<(&SystemFont, usize)> = Vec::new();
    let mut total_blob_bytes = 0_usize;

    let mut pick = |family: &str, weight: u16, italic: bool| -> bool {
        let Some(font) = pick_indexed_descriptor(fonts, &index, family, weight, italic, &mut seen)
        else {
            return false;
        };
        let blob_idx = match blob_index_by_path.get(&font.path) {
            Some(Some(idx)) => *idx,
            Some(None) => return false,
            None => {
                let Ok(bytes) = std::fs::read(&font.path) else {
                    blob_index_by_path.insert(font.path.clone(), None);
                    return false;
                };
                if blobs.len() >= MAX_FONT_BUNDLE_BLOBS
                    || total_blob_bytes.saturating_add(bytes.len()) > MAX_FONT_BUNDLE_BYTES - 4096
                {
                    blob_index_by_path.insert(font.path.clone(), None);
                    return false;
                }
                let idx = blobs.len();
                total_blob_bytes = total_blob_bytes.saturating_add(bytes.len());
                blobs.push(bytes);
                blob_index_by_path.insert(font.path.clone(), Some(idx));
                idx
            }
        };
        if entries.len() < MAX_FONT_BUNDLE_FACES {
            entries.push((font, blob_idx));
            true
        } else {
            false
        }
    };

    for family in STANDARD_FAMILIES {
        for weight in [400u16, 500u16, 600u16, 700u16] {
            for italic in [false, true] {
                let _ = pick(family, weight, italic);
            }
        }
    }
    for symbol_family in SYMBOL_FALLBACK_FAMILIES {
        if pick(symbol_family, 400, false) {
            break;
        }
    }
    encode_font_bundle(&entries, &blobs)
}

fn encode_font_bundle(entries: &[(&SystemFont, usize)], blobs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&FONT_BUNDLE_MAGIC);
    out.extend_from_slice(&FONT_BUNDLE_VERSION.to_le_bytes());
    out.extend_from_slice(&u32::try_from(entries.len()).unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&u32::try_from(blobs.len()).unwrap_or(0).to_le_bytes());
    for (font, blob_idx) in entries {
        let fam = font.family.as_bytes();
        let ps = font.postscript.as_bytes();
        out.extend_from_slice(&u32::try_from(fam.len()).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(fam);
        out.extend_from_slice(&u32::try_from(ps.len()).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(ps);
        out.extend_from_slice(&font.weight.to_le_bytes());
        out.push(u8::from(font.italic));
        out.push(0);
        out.extend_from_slice(&u32::try_from(*blob_idx).unwrap_or(0).to_le_bytes());
    }
    for blob in blobs {
        out.extend_from_slice(&u32::try_from(blob.len()).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(blob);
    }
    out
}

fn take_u32_le(rest: &mut &[u8]) -> Result<u32, TextError> {
    if rest.len() < 4 {
        return Err(TextError::InvalidFont);
    }
    let val = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
    *rest = &rest[4..];
    Ok(val)
}

fn take_bytes<'a>(rest: &mut &'a [u8], len: usize) -> Result<&'a [u8], TextError> {
    if rest.len() < len {
        return Err(TextError::InvalidFont);
    }
    let (head, tail) = rest.split_at(len);
    *rest = tail;
    Ok(head)
}

/// Unpacks a read-only brokered font bundle without touching the filesystem (`R03`).
///
/// # Errors
/// Returns [`TextError::InvalidFont`] on bad magic, version, bounds, or UTF-8.
pub fn unpack_font_bundle(bytes: &[u8]) -> Result<crate::face::FontSet, TextError> {
    if bytes.len() > MAX_FONT_BUNDLE_BYTES || bytes.len() < 16 {
        return Err(TextError::InvalidFont);
    }
    let (magic, mut rest) = bytes.split_at(4);
    if magic != FONT_BUNDLE_MAGIC {
        return Err(TextError::InvalidFont);
    }
    if take_u32_le(&mut rest)? != FONT_BUNDLE_VERSION {
        return Err(TextError::InvalidFont);
    }
    let face_count =
        usize::try_from(take_u32_le(&mut rest)?).map_err(|_| TextError::InvalidFont)?;
    let blob_count =
        usize::try_from(take_u32_le(&mut rest)?).map_err(|_| TextError::InvalidFont)?;
    if face_count > MAX_FONT_BUNDLE_FACES || blob_count > MAX_FONT_BUNDLE_BLOBS {
        return Err(TextError::InvalidFont);
    }
    let mut descriptors = Vec::with_capacity(face_count);
    for _ in 0..face_count {
        let fam_len =
            usize::try_from(take_u32_le(&mut rest)?).map_err(|_| TextError::InvalidFont)?;
        let family = std::str::from_utf8(take_bytes(&mut rest, fam_len)?)
            .map_err(|_| TextError::InvalidFont)?
            .to_owned();
        let ps_len =
            usize::try_from(take_u32_le(&mut rest)?).map_err(|_| TextError::InvalidFont)?;
        let postscript = std::str::from_utf8(take_bytes(&mut rest, ps_len)?)
            .map_err(|_| TextError::InvalidFont)?
            .to_owned();
        if rest.len() < 4 {
            return Err(TextError::InvalidFont);
        }
        let weight = u16::from_le_bytes([rest[0], rest[1]]);
        let italic_byte = rest[2];
        if italic_byte > 1 {
            return Err(TextError::InvalidFont);
        }
        rest = &rest[4..];
        let blob_idx =
            usize::try_from(take_u32_le(&mut rest)?).map_err(|_| TextError::InvalidFont)?;
        if blob_idx >= blob_count {
            return Err(TextError::InvalidFont);
        }
        descriptors.push((
            SystemFont {
                family,
                postscript,
                style: String::new(),
                path: String::new(),
                weight,
                stretch: 100.0,
                italic: italic_byte == 1,
            },
            blob_idx,
        ));
    }
    let mut blobs = Vec::with_capacity(blob_count);
    for _ in 0..blob_count {
        let len = usize::try_from(take_u32_le(&mut rest)?).map_err(|_| TextError::InvalidFont)?;
        let raw = take_bytes(&mut rest, len)?;
        blobs.push(Blob::from(raw.to_vec()));
    }
    if !rest.is_empty() {
        return Err(TextError::InvalidFont);
    }
    let mut faces = Vec::with_capacity(descriptors.len());
    for (desc, blob_idx) in descriptors {
        if let Ok(face) = desc.load_from_blob(&blobs[blob_idx]) {
            faces.push(face);
        }
    }
    Ok(crate::face::FontSet::new(faces))
}

fn pick_indexed_descriptor<'a>(
    fonts: &'a [SystemFont],
    index: &FontIndex,
    family: &str,
    weight: u16,
    italic: bool,
    seen: &mut HashSet<(String, String)>,
) -> Option<&'a SystemFont> {
    let trimmed = family.trim();
    let generic = GenericFamily::parse(trimmed);
    let literal = crate::face::family_name(trimmed).to_ascii_lowercase();
    let mut candidates = Vec::new();
    if let Some(named) = index.by_family.get(&literal) {
        candidates.extend_from_slice(named);
    }
    if let Some(gen_family) = generic {
        for &idx in &index.by_generic[gen_family.index()] {
            if !candidates.contains(&idx) {
                candidates.push(idx);
            }
        }
    }
    if candidates.is_empty() {
        return None;
    }
    let query = FontQuery {
        families: vec![trimmed.to_owned()],
        weight,
        italic,
        ..Default::default()
    };
    sort_group(fonts, &mut candidates, &query, generic);
    let idx = candidates.into_iter().next()?;
    let font = fonts.get(idx)?;
    let key = (
        font.family.to_ascii_lowercase(),
        font.postscript.to_ascii_lowercase(),
    );
    if !seen.insert(key) {
        return None;
    }
    Some(font)
}

/// Loads a deduplicated set of standard host faces covering CSS generic families
/// (regular/medium/semibold/bold, upright/italic), widely used web-safe named
/// families, and a compact symbol/arrow fallback face.
///
/// Broad CJK/pan-Unicode fallback faces are intentionally excluded from eager
/// startup to avoid pulling multi-tens-of-megabytes collections into every
/// Latin-only process; callers with CJK text (see [`needs_cjk_fallback`]) should
/// load them lazily with [`load_cjk_fallback_faces`].
///
/// Spec: CSS Fonts 4 §2.1.5 (generic families), §5.2 (matching font styles), &
/// §5.3 (system fallback).
#[must_use]
pub fn load_standard_system_faces(fonts: &[SystemFont]) -> Vec<Face> {
    if fonts.is_empty() {
        return Vec::new();
    }
    let index = FontIndex::build(fonts);
    let mut loaded = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut blobs: HashMap<String, Option<Blob>> = HashMap::new();

    for family in STANDARD_FAMILIES {
        for weight in [400u16, 500u16, 600u16, 700u16] {
            for italic in [false, true] {
                try_load_indexed(
                    fonts,
                    &index,
                    family,
                    weight,
                    italic,
                    &mut seen,
                    &mut blobs,
                    &mut loaded,
                );
            }
        }
    }
    // Load at most one compact symbol/arrow fallback face (e.g., Apple Symbols
    // on macOS ~0.9 MB) so arrows and UI symbols render without pulling multiple
    // multi-megabyte fallback collections into every process.
    for symbol_family in SYMBOL_FALLBACK_FAMILIES {
        if try_load_indexed(
            fonts,
            &index,
            symbol_family,
            400,
            false,
            &mut seen,
            &mut blobs,
            &mut loaded,
        ) {
            break;
        }
    }
    loaded
}

/// Loads at most one broad CJK/pan-Unicode host fallback face so CJK scripts
/// (Hanzi, Kana, Hangul) render cleanly when a document actually contains CJK
/// text (see [`needs_cjk_fallback`]).
///
/// Spec: CSS Fonts 4 §5.3 (system fallback).
#[must_use]
pub fn load_cjk_fallback_faces(fonts: &[SystemFont]) -> Vec<Face> {
    if fonts.is_empty() {
        return Vec::new();
    }
    let index = FontIndex::build(fonts);
    let mut loaded = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut blobs: HashMap<String, Option<Blob>> = HashMap::new();
    for cjk_family in [
        "Hiragino Sans GB",
        "PingFang SC",
        "Noto Sans CJK SC",
        "WenQuanYi Zen Hei",
        "Arial Unicode MS",
    ] {
        let mut loaded_any = false;
        for weight in [400u16, 700u16] {
            if try_load_indexed(
                fonts,
                &index,
                cjk_family,
                weight,
                false,
                &mut seen,
                &mut blobs,
                &mut loaded,
            ) {
                loaded_any = true;
            }
        }
        if loaded_any {
            break;
        }
    }
    loaded
}

/// Whether `ch` belongs to a CJK, Kana, Hangul, or fullwidth Unicode block that
/// requires a CJK fallback face beyond standard Latin system fonts.
///
/// Spec: CSS Fonts 4 §5.3 (system fallback) and Unicode Han/Kana/Hangul blocks.
#[must_use]
pub const fn char_needs_cjk_fallback(ch: char) -> bool {
    let code = ch as u32;
    matches!(
        code,
        0x1100..=0x11FF
            | 0x2E80..=0x9FFF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7AF
            | 0xD7B0..=0xD7FF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x323AF
    )
}

/// Whether `text` contains any scalar requiring CJK fallback faces.
///
/// Fast-paths pure ASCII strings in `O(n)` byte scans without decoding UTF-8.
///
/// Spec: CSS Fonts 4 §5.3 (system fallback).
#[must_use]
pub fn needs_cjk_fallback(text: &str) -> bool {
    if text.is_ascii() {
        return false;
    }
    text.chars().any(char_needs_cjk_fallback)
}

struct FontIndex {
    by_family: HashMap<String, Vec<usize>>,
    by_generic: [Vec<usize>; GenericFamily::ALL.len()],
}

impl FontIndex {
    fn build(fonts: &[SystemFont]) -> Self {
        let mut by_family: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_generic: [Vec<usize>; GenericFamily::ALL.len()] =
            std::array::from_fn(|_| Vec::new());
        for (idx, font) in fonts.iter().enumerate() {
            by_family
                .entry(font.family.to_ascii_lowercase())
                .or_default()
                .push(idx);
            for generic in font.generic_families() {
                by_generic[generic.index()].push(idx);
            }
        }
        Self {
            by_family,
            by_generic,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn try_load_indexed(
    fonts: &[SystemFont],
    index: &FontIndex,
    family: &str,
    weight: u16,
    italic: bool,
    seen: &mut HashSet<(String, String)>,
    blobs: &mut HashMap<String, Option<Blob>>,
    loaded: &mut Vec<Face>,
) -> bool {
    let trimmed = family.trim();
    let generic = GenericFamily::parse(trimmed);
    let literal = crate::face::family_name(trimmed).to_ascii_lowercase();
    let mut candidates = Vec::new();
    if let Some(named) = index.by_family.get(&literal) {
        candidates.extend_from_slice(named);
    }
    if let Some(gen_family) = generic {
        for &idx in &index.by_generic[gen_family.index()] {
            if !candidates.contains(&idx) {
                candidates.push(idx);
            }
        }
    }
    if candidates.is_empty() {
        return false;
    }
    let query = FontQuery {
        families: vec![trimmed.to_owned()],
        weight,
        italic,
        ..Default::default()
    };
    sort_group(fonts, &mut candidates, &query, generic);
    for idx in candidates {
        let Some(font) = fonts.get(idx) else {
            continue;
        };
        let key = (
            font.family.to_ascii_lowercase(),
            font.postscript.to_ascii_lowercase(),
        );
        if !seen.insert(key) {
            return false;
        }
        let blob = blobs
            .entry(font.path.clone())
            .or_insert_with(|| std::fs::read(&font.path).ok().map(Blob::from))
            .as_ref();
        if let Some(blob) = blob
            && let Ok(face) = font.load_from_blob(blob)
        {
            loaded.push(face);
            return true;
        }
    }
    false
}

fn matches_family(font: &SystemFont, family: &str) -> bool {
    let family = family.trim();
    font.family
        .eq_ignore_ascii_case(crate::face::family_name(family))
        || GenericFamily::parse(family)
            .is_some_and(|generic| font.generic_families().contains(&generic))
}

fn sort_group(
    fonts: &[SystemFont],
    group: &mut [usize],
    query: &FontQuery,
    generic: Option<GenericFamily>,
) {
    // Spec: CSS Fonts 4 §5.2 — generic family keywords map to the user agent's
    // preferred family first, then match italic/weight/stretch within that family
    // rather than jumping to an unrelated family (e.g. a CJK collection) that
    // happens to define an intermediate static weight.
    group.sort_by(|left, right| {
        let (left, right) = (&fonts[*left], &fonts[*right]);
        generic_default_rank(&left.family, generic)
            .cmp(&generic_default_rank(&right.family, generic))
            .then_with(|| (left.italic != query.italic).cmp(&(right.italic != query.italic)))
            .then_with(|| {
                weight_rank(query.weight, left.weight).cmp(&weight_rank(query.weight, right.weight))
            })
            .then_with(|| stretch_gap(left, query).total_cmp(&stretch_gap(right, query)))
            .then_with(|| {
                left.family
                    .to_ascii_lowercase()
                    .cmp(&right.family.to_ascii_lowercase())
            })
            .then_with(|| {
                left.style
                    .to_ascii_lowercase()
                    .cmp(&right.style.to_ascii_lowercase())
            })
            .then_with(|| left.postscript.cmp(&right.postscript))
            .then_with(|| left.path.cmp(&right.path))
    });
}

fn stretch_gap(font: &SystemFont, query: &FontQuery) -> f64 {
    (font.stretch - query.stretch).abs()
}

/// Maps a Core Text weight trait in −1..=1 onto CSS 1..=1000.
///
/// The anchors are the Core Text trait samples `WebKit` uses (−0.8 → 100 through
/// 0.62 → 900). Values between anchors are linear. The result is clamped.
#[cfg(any(target_vendor = "apple", test))]
#[must_use]
pub(crate) fn weight_from_trait(trait_value: f64) -> u16 {
    const STOPS: [(f64, f64); 9] = [
        (-0.8, 100.0),
        (-0.6, 200.0),
        (-0.4, 300.0),
        (0.0, 400.0),
        (0.23, 500.0),
        (0.3, 600.0),
        (0.4, 700.0),
        (0.56, 800.0),
        (0.62, 900.0),
    ];
    let weight = if trait_value <= STOPS[0].0 {
        lerp_edge(-1.0, 1.0, STOPS[0].0, STOPS[0].1, trait_value)
    } else if trait_value >= STOPS[8].0 {
        lerp_edge(STOPS[8].0, STOPS[8].1, 1.0, 1000.0, trait_value)
    } else {
        let mut found = STOPS[8].1;
        for pair in STOPS.windows(2) {
            let (left, right) = (pair[0], pair[1]);
            if trait_value <= right.0 {
                let span = right.0 - left.0;
                let t = if span.abs() <= f64::EPSILON {
                    0.0
                } else {
                    (trait_value - left.0) / span
                };
                found = left.1 + (right.1 - left.1) * t;
                break;
            }
        }
        found
    };
    round_weight(weight.clamp(1.0, 1000.0))
}

/// Maps a Core Text width trait onto a CSS stretch percentage, clamped to 50..=200.
#[cfg(any(target_vendor = "apple", test))]
#[must_use]
pub(crate) fn stretch_from_trait(trait_value: f64) -> f64 {
    (100.0 + trait_value * 100.0).clamp(50.0, 200.0)
}

#[cfg(any(target_vendor = "apple", test))]
fn lerp_edge(x0: f64, y0: f64, x1: f64, y1: f64, x: f64) -> f64 {
    let span = x1 - x0;
    if span.abs() <= f64::EPSILON {
        return y0;
    }
    y0 + (y1 - y0) * ((x - x0) / span)
}

#[cfg(any(target_vendor = "apple", test))]
fn round_weight(value: f64) -> u16 {
    let mut whole = 0u16;
    let mut rest = value;
    while rest >= 1.0 {
        rest -= 1.0;
        whole = whole.saturating_add(1);
    }
    if rest >= 0.5 {
        whole = whole.saturating_add(1);
    }
    whole.clamp(1, 1000)
}

#[cfg(test)]
mod tests {
    use super::{
        SystemFont, candidate_order, load_matching_face, normalize_fonts, stretch_from_trait,
        weight_from_trait,
    };
    use crate::error::TextError;
    use crate::face::{FontQuery, GenericFamily};

    fn font(
        family: &str,
        style: &str,
        weight: u16,
        stretch: f64,
        italic: bool,
        path: &str,
    ) -> SystemFont {
        SystemFont {
            family: family.to_owned(),
            postscript: format!("{}-{style}", family.replace(' ', "")),
            style: style.to_owned(),
            path: path.to_owned(),
            weight,
            stretch,
            italic,
        }
    }

    fn query(families: &[&str]) -> FontQuery {
        FontQuery {
            families: families.iter().map(|name| (*name).to_owned()).collect(),
            ..FontQuery::default()
        }
    }

    #[test]
    fn trait_anchors() {
        assert_eq!(weight_from_trait(0.0), 400);
        assert_eq!(weight_from_trait(0.4), 700);
        assert_eq!(weight_from_trait(-0.4), 300);
        let stretch = stretch_from_trait(0.0);
        assert!(stretch > 99.0 && stretch < 101.0, "{stretch}");
    }

    #[test]
    fn generic_families_follow_the_names() {
        let menlo = font("Menlo", "Regular", 400, 100.0, false, "/menlo.ttf");
        assert!(menlo.generic_families().contains(&GenericFamily::Monospace));
        let ui = font(
            ".AppleSystemUIFont",
            "Regular",
            400,
            100.0,
            false,
            "/ui.ttf",
        );
        assert!(ui.generic_families().contains(&GenericFamily::SystemUi));
        let serif = font("Aux Serif", "Regular", 400, 100.0, false, "/serif.ttf");
        assert_eq!(
            serif.generic_families(),
            vec![GenericFamily::Serif, GenericFamily::UiSerif]
        );
    }

    #[test]
    fn normalize_sorts_and_drops_duplicates() {
        let fonts = vec![
            font("Beta", "Regular", 400, 100.0, false, "/b.ttf"),
            font("Alpha", "Regular", 400, 100.0, false, "/a.ttf"),
            font("Alpha", "Regular", 400, 100.0, false, "/a.ttf"),
            font("alpha", "regular", 400, 100.0, false, "/a.ttf"),
        ];
        let normalized = normalize_fonts(fonts);
        assert_eq!(normalized.len(), 2);
        assert_eq!(normalized[0].family, "Alpha");
        assert_eq!(normalized[1].family, "Beta");
    }

    #[test]
    fn candidate_order_follows_the_family_list() {
        let fonts = vec![
            font("Alpha", "Regular", 400, 100.0, false, "/a.ttf"),
            font("Alpha", "Bold", 700, 100.0, false, "/a-bold.ttf"),
            font("Beta", "Regular", 400, 100.0, false, "/b.ttf"),
            font("Gamma", "Regular", 400, 100.0, false, "/g.ttf"),
        ];
        let order = candidate_order(&fonts, &query(&["Beta", "Alpha"]));
        assert_eq!(order, vec![2, 0, 1, 3]);
    }

    #[test]
    fn candidate_order_resolves_generic_keywords() {
        let fonts = vec![
            font("Menlo", "Regular", 400, 100.0, false, "/mono.ttf"),
            font("Aux Serif", "Regular", 400, 100.0, false, "/serif.ttf"),
            font("Helvetica", "Regular", 400, 100.0, false, "/sans.ttf"),
            font("Fangsong", "Regular", 400, 100.0, false, "/fang.ttf"),
        ];
        assert_eq!(candidate_order(&fonts, &query(&["serif"]))[0], 1);
        assert_eq!(candidate_order(&fonts, &query(&["monospace"]))[0], 0);
        assert_eq!(candidate_order(&fonts, &query(&["ui-monospace"]))[0], 0);
        assert_eq!(
            candidate_order(&fonts, &query(&["generic(fangsong)"]))[0],
            3
        );
        // A generic no descriptor classifies still yields the whole list.
        assert_eq!(candidate_order(&fonts, &query(&["fantasy"])).len(), 4);
    }

    #[test]
    fn candidate_order_ranks_weight_then_stretch() {
        let fonts = vec![
            font("Alpha", "Regular", 400, 100.0, false, "/a400.ttf"),
            font("Alpha", "Bold", 700, 100.0, false, "/a700.ttf"),
            font("Alpha", "ExtraBold", 800, 100.0, false, "/a800.ttf"),
        ];
        let mut bold = query(&["Alpha"]);
        bold.weight = 700;
        assert_eq!(candidate_order(&fonts, &bold), vec![1, 2, 0]);
        let mut light = query(&["Alpha"]);
        light.weight = 300;
        // 400 is the only face above 300 and §5.2 prefers that side first.
        assert_eq!(candidate_order(&fonts, &light), vec![0, 1, 2]);

        let stretched = vec![
            font("Alpha", "Condensed", 400, 75.0, false, "/ac.ttf"),
            font("Alpha", "Regular", 400, 100.0, false, "/ar.ttf"),
        ];
        let normal = query(&["Alpha"]);
        assert_eq!(candidate_order(&stretched, &normal), vec![1, 0]);
    }

    #[test]
    fn candidate_order_prefers_the_requested_italic() {
        let fonts = vec![
            font("Alpha", "Regular", 400, 100.0, false, "/a.ttf"),
            font("Alpha", "Italic", 400, 100.0, true, "/ai.ttf"),
        ];
        let mut italic = query(&["Alpha"]);
        italic.italic = true;
        assert_eq!(candidate_order(&fonts, &italic), vec![1, 0]);
        assert_eq!(candidate_order(&fonts, &query(&["Alpha"])), vec![0, 1]);
    }

    #[test]
    fn candidate_order_is_deterministic_and_complete() {
        let fonts = vec![
            font("Zeta", "Regular", 400, 100.0, false, "/z.ttf"),
            font("Alpha", "Regular", 400, 100.0, false, "/a.ttf"),
            font("Alpha", "Regular", 400, 100.0, false, "/a2.ttf"),
        ];
        let empty = query(&[]);
        let order = candidate_order(&fonts, &empty);
        assert_eq!(order, vec![1, 2, 0]);
        let mut seen = order.clone();
        seen.sort_unstable();
        assert_eq!(seen, vec![0, 1, 2]);
    }

    #[test]
    fn load_matching_face_reports_failure_without_files() {
        assert!(matches!(
            load_matching_face(&[], &query(&["Aux Mono"])),
            Err(TextError::DiscoveryFailed)
        ));
        let fonts = vec![font(
            "Aux Mono",
            "Regular",
            400,
            100.0,
            false,
            "/nonexistent/aux50-font.ttf",
        )];
        assert!(matches!(
            load_matching_face(&fonts, &query(&["Aux Mono"])),
            Err(TextError::DiscoveryFailed)
        ));
    }

    #[test]
    fn load_standard_system_faces_handles_empty_and_deduplicates() {
        assert!(super::load_standard_system_faces(&[]).is_empty());
        assert!(super::load_cjk_fallback_faces(&[]).is_empty());
        #[cfg(target_vendor = "apple")]
        if let Ok(system) = super::discover_system_fonts() {
            let faces = super::load_standard_system_faces(&system);
            assert!(!faces.is_empty());
            assert!(
                faces.iter().any(|face| face.covers("↗")),
                "expected at least one compact host fallback face covering U+2197"
            );
            assert!(
                !faces
                    .iter()
                    .any(|face| face.family().eq_ignore_ascii_case("Arial Unicode MS")),
                "standard startup faces must not eagerly load multi-tens-of-MB CJK collections"
            );
        }
    }

    #[test]
    fn load_cjk_fallback_faces_covers_hanzi_on_demand() {
        assert!(super::load_cjk_fallback_faces(&[]).is_empty());
        #[cfg(target_vendor = "apple")]
        if let Ok(system) = super::discover_system_fonts() {
            let cjk = super::load_cjk_fallback_faces(&system);
            assert!(
                cjk.iter().any(|face| face.covers("中")),
                "expected lazy CJK fallback face covering U+4E2D"
            );
        }
    }

    #[test]
    fn needs_cjk_fallback_detects_cjk_and_skips_latin() {
        assert!(!super::needs_cjk_fallback(""));
        assert!(!super::needs_cjk_fallback("The quick brown fox 123 !@#"));
        assert!(!super::needs_cjk_fallback("Café naïve résumé — ↗ €"));
        assert!(!super::needs_cjk_fallback("Привет мир العربية"));
        assert!(super::needs_cjk_fallback("Hello 中文"));
        assert!(super::needs_cjk_fallback("日本語テスト"));
        assert!(super::needs_cjk_fallback("한국어"));
        assert!(super::needs_cjk_fallback("カタカナ"));
        assert!(super::needs_cjk_fallback("全角Ａ"));
    }

    #[test]
    fn candidate_order_keeps_preferred_generic_family_across_weights() {
        let fonts = vec![
            font("Helvetica", "Regular", 400, 100.0, false, "/helvetica.ttc"),
            font("Hiragino Sans", "W5", 500, 100.0, false, "/hiragino.ttc"),
        ];
        let mut q = query(&["sans-serif"]);
        q.weight = 500;
        assert_eq!(candidate_order(&fonts, &q)[0], 0);
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn macos_standard_faces_resolve_system_ui_and_aliases_to_sfns() {
        let Ok(system) = super::discover_system_fonts() else {
            return;
        };
        let faces = super::load_standard_system_faces(&system);
        let set = crate::face::FontSet::new(faces);
        for alias in [
            "-apple-system",
            "BlinkMacSystemFont",
            "system-ui",
            "ui-sans-serif",
        ] {
            let mut bold = query(&[alias, "Helvetica", "sans-serif"]);
            bold.weight = 700;
            let idx = set.match_family(&bold);
            let face = idx.and_then(|i| set.get(i));
            assert!(
                face.is_some_and(|f| {
                    f.family().eq_ignore_ascii_case(".AppleSystemUIFont")
                        && f.is_variable()
                        && f.weight_range().0 <= 400
                        && f.weight_range().1 >= 700
                }),
                "{alias} bold should match variable .AppleSystemUIFont, got {:?}",
                face.map(|f| (f.family(), f.weight_range(), f.is_variable()))
            );

            let mut italic = query(&[alias]);
            italic.italic = true;
            let italic_face = set.match_family(&italic).and_then(|i| set.get(i));
            assert!(
                italic_face.is_some_and(|f| {
                    f.family().eq_ignore_ascii_case(".AppleSystemUIFont") && f.italic()
                }),
                "{alias} italic should match italic .AppleSystemUIFont, got {:?}",
                italic_face.map(|f| (f.family(), f.italic()))
            );
        }
    }

    #[test]
    fn font_bundle_round_trips_and_rejects_corrupt_headers() {
        let desc = font("Aux Test", "", 400, 100.0, false, "");
        let builtin = crate::builtin_face().ok();
        assert!(builtin.is_some());
        assert!(super::unpack_font_bundle(b"bad").is_err());
        assert!(super::unpack_font_bundle(b"XXXX\x01\0\0\0\0\0\0\0\0\0\0\0").is_err());
        let empty = super::encode_font_bundle(&[], &[]);
        assert!(super::unpack_font_bundle(&empty).is_ok_and(|set| set.is_empty()));
        let mut bad_idx = super::encode_font_bundle(&[(&desc, 0)], &[]);
        assert!(super::unpack_font_bundle(&bad_idx).is_err());
        bad_idx[4] = 99;
        assert!(super::unpack_font_bundle(&bad_idx).is_err());

        #[cfg(target_vendor = "apple")]
        if let Ok(system) = super::discover_system_fonts() {
            let packed = super::pack_font_bundle(&system);
            assert_ne!(packed.len(), 0);
            let unpacked = super::unpack_font_bundle(&packed).ok();
            assert!(
                unpacked.as_ref().is_some_and(|set| !set.is_empty()),
                "packed macOS font bundle must unpack without filesystem access"
            );
        }
    }
}
