//! PDF parser for classic xref tables, cross-reference streams, object
//! streams, `FlateDecode` with PNG predictors, and page content streams.
//!
//! Spec: ISO 32000-1 §7.3 (objects), §7.4.4.4 (predictors), §7.5.4 (classic
//! cross-reference table), §7.5.5 (trailer), §7.5.8 (cross-reference streams),
//! §7.5.7 (object streams), §7.5.6 (incremental updates), §7.7.3 (page tree).

use std::collections::HashMap;

use ae_codec::{CodecError, inflate_zlib};

use crate::bytestr::{is_ws, read_hex, read_literal};
use crate::content::shown_text;
use crate::error::PdfError;

/// Largest PDF this reader will accept.
pub const MAX_PDF_BYTES: usize = 8 * 1024 * 1024;

/// Largest decompressed content or other stream.
pub const MAX_DECOMPRESSED_BYTES: usize = 1024 * 1024;

const MAX_OBJECTS: usize = 4096;
const MAX_NESTING: usize = 32;
const MAX_STREAM_BYTES: usize = MAX_DECOMPRESSED_BYTES + 64 * 1024;
const MAX_PAGE_TREE_DEPTH: usize = 16;
const MAX_PAGES: usize = 1024;

#[derive(Debug, Clone)]
pub(crate) enum Value {
    Null,
    Bool,
    Int(i64),
    Real(f64),
    Name(String),
    Bytes,
    Array(Vec<Value>),
    Dict(Vec<(String, Value)>),
    Ref(u32, u16),
    Stream(Vec<(String, Value)>, Vec<u8>),
}

#[derive(Debug, Clone)]
pub(crate) enum XrefEntry {
    Free,
    File { offset: usize, generation: u16 },
    Compressed { stream_id: u32, index: usize },
}

#[derive(Debug, Clone)]
pub(crate) struct PageRecord {
    pub(crate) contents: Vec<(u32, u16)>,
    pub(crate) resources: Vec<(String, Value)>,
    pub(crate) media_box: [f64; 4],
    pub(crate) crop_box: Option<[f64; 4]>,
    pub(crate) rotate: i32,
}

#[derive(Debug)]
pub(crate) struct Pdf<'a> {
    pub(crate) bytes: &'a [u8],
    xref: Vec<Option<XrefEntry>>,
    cache: Vec<Option<Value>>,
    root: (u32, u16),
}

/// Extracts text shown by page content streams.
///
/// Decompression accepts `FlateDecode`, `ASCIIHexDecode`, `ASCII85Decode`,
/// and `RunLengthDecode` with PNG/TIFF predictors and refuses output larger than
/// [`MAX_DECOMPRESSED_BYTES`]. Cross-reference streams and object streams are
/// read alongside classic xref tables. No network or external file is consulted.
///
/// # Errors
/// Returns [`PdfError`] for a truncated file, a bad xref, an unknown filter,
/// or a stream that exceeds the decompression bound.
pub fn extract_text(pdf: &[u8]) -> Result<String, PdfError> {
    let mut document = Pdf::parse(pdf)?;
    let pages = document.pages()?;
    let mut text = String::new();
    for (index, page) in pages.iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        for &(id, generation) in &page.contents {
            let value = document.load(id, generation, &mut Vec::new())?;
            let Value::Stream(_dict, data) = value else {
                return Err(PdfError::Invalid("contents"));
            };
            text.push_str(&shown_text(&data)?);
        }
    }
    Ok(text)
}

/// Parses a PDF into a page-addressable document.
///
/// # Errors
/// Returns [`PdfError`] for malformed headers, xref tables/streams, object
/// streams, or limits.
pub(crate) fn parse_document(pdf: &[u8]) -> Result<Pdf<'_>, PdfError> {
    Pdf::parse(pdf)
}

/// Inflates or copies one stream under an explicit output cap.
///
/// # Errors
/// Returns [`PdfError::Limit`] when inflation would pass `max_out`.
pub(crate) fn decode_stream(
    filter: Option<&str>,
    raw: &[u8],
    max_out: usize,
) -> Result<Vec<u8>, PdfError> {
    match filter {
        None => {
            if raw.len() > max_out {
                return Err(PdfError::Limit("stream"));
            }
            Ok(raw.to_vec())
        }
        Some("FlateDecode" | "Fl") => inflate_zlib(raw, max_out).map_err(map_inflate),
        Some("ASCIIHexDecode" | "AHx") => decode_ascii_hex(raw, max_out),
        Some("ASCII85Decode" | "A85") => decode_ascii85(raw, max_out),
        Some("RunLengthDecode" | "RL") => decode_run_length(raw, max_out),
        Some(_) => Err(PdfError::Unsupported("filter")),
    }
}

/// Applies a filter chain and each filter's decode parameters.
fn decode_stream_chain(
    dict: &[(String, Value)],
    raw: &[u8],
    max_out: usize,
) -> Result<Vec<u8>, PdfError> {
    let filters = filter_names(dict)?;
    let parms = decode_parms(dict, filters.len())?;
    let mut data = raw.to_vec();
    if data.len() > max_out {
        return Err(PdfError::Limit("stream"));
    }
    for (filter, parm) in filters.iter().zip(parms.iter()) {
        data = decode_stream(Some(filter.as_str()), &data, max_out)?;
        if let Some(parm) = parm {
            data = apply_predictor(&data, parm, max_out)?;
        }
    }
    Ok(data)
}

fn filter_names(dict: &[(String, Value)]) -> Result<Vec<String>, PdfError> {
    match dict_get(dict, "Filter").or_else(|| dict_get(dict, "F")) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Name(name)) => Ok(vec![name.clone()]),
        Some(Value::Array(items)) => {
            if items.len() > 8 {
                return Err(PdfError::Limit("filter array"));
            }
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                let Value::Name(name) = item else {
                    return Err(PdfError::Invalid("filter"));
                };
                names.push(name.clone());
            }
            Ok(names)
        }
        Some(_) => Err(PdfError::Invalid("filter")),
    }
}

type DecodeParms<'a> = Option<&'a [(String, Value)]>;

fn decode_parms(
    dict: &[(String, Value)],
    filter_count: usize,
) -> Result<Vec<DecodeParms<'_>>, PdfError> {
    let parms = dict_get(dict, "DecodeParms").or_else(|| dict_get(dict, "DP"));
    match parms {
        None | Some(Value::Null) => Ok(vec![None; filter_count]),
        Some(Value::Dict(entries)) => {
            if filter_count > 1 {
                return Err(PdfError::Invalid("decode parms"));
            }
            Ok(vec![Some(entries.as_slice())])
        }
        Some(Value::Array(items)) => {
            if items.len() != filter_count {
                return Err(PdfError::Invalid("decode parms"));
            }
            let mut out = Vec::with_capacity(filter_count);
            for item in items {
                match item {
                    Value::Null => out.push(None),
                    Value::Dict(entries) => out.push(Some(entries.as_slice())),
                    _ => return Err(PdfError::Invalid("decode parms")),
                }
            }
            Ok(out)
        }
        Some(_) => Err(PdfError::Invalid("decode parms")),
    }
}

#[allow(clippy::too_many_lines)]
fn apply_predictor(
    data: &[u8],
    parms: &[(String, Value)],
    max_out: usize,
) -> Result<Vec<u8>, PdfError> {
    let predictor = dict_int_default(parms, "Predictor", 1)?;
    if predictor == 1 {
        return Ok(data.to_vec());
    }
    let colors = dict_int_default(parms, "Colors", 1)?;
    let bits = dict_int_default(parms, "BitsPerComponent", 8)?;
    let columns = dict_int_default(parms, "Columns", 1)?;
    if !(1..=32).contains(&colors)
        || !matches!(bits, 1 | 2 | 4 | 8 | 16)
        || columns <= 0
        || columns > i64::try_from(MAX_DECOMPRESSED_BYTES).unwrap_or(i64::MAX)
    {
        return Err(PdfError::Invalid("predictor parameters"));
    }
    let colors = usize::try_from(colors).map_err(|_| PdfError::Invalid("predictor"))?;
    let bits = usize::try_from(bits).map_err(|_| PdfError::Invalid("predictor"))?;
    let columns = usize::try_from(columns).map_err(|_| PdfError::Invalid("predictor"))?;
    let row_bits = colors
        .checked_mul(bits)
        .and_then(|value| value.checked_mul(columns))
        .ok_or(PdfError::Limit("predictor"))?;
    let row_bytes = row_bits.div_ceil(8);
    let bpp = (colors * bits).div_ceil(8).max(1);
    match predictor {
        2 => {
            // TIFF Predictor 2: horizontal differencing per component.
            if bits != 8 {
                return Err(PdfError::Unsupported("TIFF predictor depth"));
            }
            if data.len() > max_out {
                return Err(PdfError::Limit("predictor"));
            }
            if !data.len().is_multiple_of(row_bytes) {
                return Err(PdfError::Invalid("predictor row"));
            }
            let mut out = data.to_vec();
            for row in out.chunks_exact_mut(row_bytes) {
                for index in bpp..row.len() {
                    let left = row[index - bpp];
                    row[index] = row[index].wrapping_add(left);
                }
            }
            Ok(out)
        }
        10..=15 => {
            let stride = row_bytes
                .checked_add(1)
                .ok_or(PdfError::Limit("predictor"))?;
            if data.len() > max_out {
                return Err(PdfError::Limit("predictor"));
            }
            if !data.len().is_multiple_of(stride) {
                return Err(PdfError::Invalid("predictor row"));
            }
            let rows = data.len() / stride;
            let out_len = rows
                .checked_mul(row_bytes)
                .ok_or(PdfError::Limit("predictor"))?;
            let mut out = vec![0_u8; out_len];
            for row in 0..rows {
                let raw_row = data
                    .get(row * stride..(row + 1) * stride)
                    .ok_or(PdfError::Invalid("predictor row"))?;
                let filter = *raw_row.first().ok_or(PdfError::Invalid("predictor"))?;
                let source = raw_row.get(1..).ok_or(PdfError::Invalid("predictor"))?;
                for col in 0..row_bytes {
                    let sample = *source.get(col).ok_or(PdfError::Invalid("predictor"))?;
                    let left = if col >= bpp {
                        *out.get(row * row_bytes + col - bpp)
                            .ok_or(PdfError::Invalid("predictor"))?
                    } else {
                        0
                    };
                    let up = if row > 0 {
                        *out.get((row - 1) * row_bytes + col)
                            .ok_or(PdfError::Invalid("predictor"))?
                    } else {
                        0
                    };
                    let up_left = if row > 0 && col >= bpp {
                        *out.get((row - 1) * row_bytes + col - bpp)
                            .ok_or(PdfError::Invalid("predictor"))?
                    } else {
                        0
                    };
                    let predicted = match filter {
                        0 => 0,
                        1 => left,
                        2 => up,
                        3 => u16::midpoint(u16::from(left), u16::from(up))
                            .try_into()
                            .map_err(|_| PdfError::Invalid("predictor"))?,
                        4 => paeth(left, up, up_left),
                        _ => return Err(PdfError::Invalid("predictor filter")),
                    };
                    let slot = out
                        .get_mut(row * row_bytes + col)
                        .ok_or(PdfError::Invalid("predictor"))?;
                    *slot = sample.wrapping_add(predicted);
                }
            }
            Ok(out)
        }
        _ => Err(PdfError::Unsupported("predictor")),
    }
}

fn paeth(left: u8, up: u8, up_left: u8) -> u8 {
    let a = i32::from(left);
    let b = i32::from(up);
    let c = i32::from(up_left);
    let estimate = a + b - c;
    let dist_left = (estimate - a).abs();
    let dist_up = (estimate - b).abs();
    let dist_up_left = (estimate - c).abs();
    if dist_left <= dist_up && dist_left <= dist_up_left {
        left
    } else if dist_up <= dist_up_left {
        up
    } else {
        up_left
    }
}

pub(crate) fn dict_int_default(
    dict: &[(String, Value)],
    key: &str,
    default: i64,
) -> Result<i64, PdfError> {
    match dict_get(dict, key) {
        None => Ok(default),
        Some(Value::Int(value)) => Ok(*value),
        Some(_) => Err(PdfError::Invalid("integer")),
    }
}

fn push_byte(out: &mut Vec<u8>, byte: u8, max_out: usize) -> Result<(), PdfError> {
    if out.len() >= max_out {
        return Err(PdfError::Limit("stream"));
    }
    out.push(byte);
    Ok(())
}

fn decode_ascii_hex(input: &[u8], max_out: usize) -> Result<Vec<u8>, PdfError> {
    let mut out = Vec::new();
    let mut pending: Option<u8> = None;
    for &byte in input {
        if is_ws(byte) {
            continue;
        }
        if byte == b'>' {
            break;
        }
        let nibble = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return Err(PdfError::Invalid("ascii hex")),
        };
        if let Some(hi) = pending.take() {
            push_byte(&mut out, (hi << 4) | nibble, max_out)?;
        } else {
            pending = Some(nibble);
        }
    }
    if let Some(hi) = pending {
        push_byte(&mut out, hi << 4, max_out)?;
    }
    Ok(out)
}

fn decode_ascii85(input: &[u8], max_out: usize) -> Result<Vec<u8>, PdfError> {
    let mut out = Vec::new();
    let mut group = [0_u8; 5];
    let mut count = 0_usize;
    let mut index = 0_usize;
    while index < input.len() {
        let byte = *input.get(index).ok_or(PdfError::Truncated("ascii85"))?;
        index += 1;
        if is_ws(byte) {
            continue;
        }
        if byte == b'~' {
            if input.get(index) == Some(&b'>') {
                break;
            }
            continue;
        }
        if byte == b'z' {
            if count != 0 {
                return Err(PdfError::Invalid("ascii85"));
            }
            for _ in 0..4 {
                push_byte(&mut out, 0, max_out)?;
            }
            continue;
        }
        if !(b'!'..=b'u').contains(&byte) {
            return Err(PdfError::Invalid("ascii85"));
        }
        if let Some(slot) = group.get_mut(count) {
            *slot = byte - b'!';
        }
        count += 1;
        if count == 5 {
            let mut value = 0_u32;
            for &digit in &group {
                value = value
                    .checked_mul(85)
                    .and_then(|base| base.checked_add(u32::from(digit)))
                    .ok_or(PdfError::Limit("ascii85"))?;
            }
            for shift in [24_u32, 16, 8, 0] {
                let byte = u8::try_from((value >> shift) & 0xff)
                    .map_err(|_| PdfError::Invalid("ascii85"))?;
                push_byte(&mut out, byte, max_out)?;
            }
            count = 0;
        }
    }
    if count == 1 {
        return Err(PdfError::Invalid("ascii85"));
    }
    if count > 1 {
        let mut value = 0_u32;
        for (slot, &stored) in group.iter().enumerate() {
            let digit = if slot < count { stored } else { 84 };
            value = value
                .checked_mul(85)
                .and_then(|base| base.checked_add(u32::from(digit)))
                .ok_or(PdfError::Limit("ascii85"))?;
        }
        for shift in [24_u32, 16, 8, 0].into_iter().take(count - 1) {
            let byte =
                u8::try_from((value >> shift) & 0xff).map_err(|_| PdfError::Invalid("ascii85"))?;
            push_byte(&mut out, byte, max_out)?;
        }
    }
    Ok(out)
}

fn decode_run_length(input: &[u8], max_out: usize) -> Result<Vec<u8>, PdfError> {
    let mut out = Vec::new();
    let mut index = 0_usize;
    while index < input.len() {
        let length = *input.get(index).ok_or(PdfError::Truncated("run length"))?;
        index += 1;
        match length {
            128 => break,
            0..=127 => {
                let count = usize::from(length) + 1;
                let end = index
                    .checked_add(count)
                    .ok_or(PdfError::Truncated("run length"))?;
                let chunk = input
                    .get(index..end)
                    .ok_or(PdfError::Truncated("run length"))?;
                if out.len().saturating_add(chunk.len()) > max_out {
                    return Err(PdfError::Limit("stream"));
                }
                out.extend_from_slice(chunk);
                index = end;
            }
            _ => {
                let byte = *input.get(index).ok_or(PdfError::Truncated("run length"))?;
                index += 1;
                let count = 257 - usize::from(length);
                for _ in 0..count {
                    push_byte(&mut out, byte, max_out)?;
                }
            }
        }
    }
    Ok(out)
}

fn map_inflate(error: CodecError) -> PdfError {
    match error {
        CodecError::Truncated => PdfError::Truncated("flate"),
        CodecError::OversizedOutput | CodecError::OversizedChunk | CodecError::OversizedImage => {
            PdfError::Limit("flate")
        }
        CodecError::BadChecksum => PdfError::Invalid("flate checksum"),
        CodecError::Unsupported(_) => PdfError::Unsupported("flate"),
        CodecError::Invalid(_) | CodecError::UnknownFormat | CodecError::Malformed(_) => {
            PdfError::Invalid("flate")
        }
    }
}

impl<'a> Pdf<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self, PdfError> {
        if bytes.len() > MAX_PDF_BYTES {
            return Err(PdfError::Limit("file"));
        }
        if bytes.len() < 8 || !bytes.starts_with(b"%PDF-") {
            return Err(PdfError::Invalid("header"));
        }
        let startxref = read_startxref(bytes)?;
        let mut sections = Vec::new();
        let mut pending = vec![startxref];
        let mut visited = Vec::new();
        while let Some(offset) = pending.pop() {
            if visited.contains(&offset) {
                return Err(PdfError::Invalid("xref cycle"));
            }
            if visited.len() >= 32 {
                return Err(PdfError::Limit("xref chain"));
            }
            visited.push(offset);
            let section = parse_xref_section(bytes, offset)?;
            if let Some(prev) = section.prev {
                pending.push(prev);
            }
            sections.push(section);
        }
        let mut trailer: Option<Vec<(String, Value)>> = None;
        let mut entries: HashMap<u32, XrefEntry> = HashMap::new();
        for section in sections {
            let section_size = dict_int(&section.trailer, "Size")?;
            let section_size =
                usize::try_from(section_size).map_err(|_| PdfError::Limit("size"))?;
            if section_size == 0 || section_size > MAX_OBJECTS {
                return Err(PdfError::Limit("size"));
            }
            if trailer.is_none() {
                trailer = Some(section.trailer.clone());
            }
            for (id, entry) in section.entries {
                let id_usize = usize::try_from(id).map_err(|_| PdfError::Limit("xref"))?;
                if id_usize >= section_size && id_usize >= MAX_OBJECTS {
                    return Err(PdfError::Limit("xref"));
                }
                entries.entry(id).or_insert(entry);
            }
        }
        let trailer = trailer.ok_or(PdfError::Invalid("trailer"))?;
        dict_ref(&trailer, "Root")?;
        let size = dict_int(&trailer, "Size")?;
        let size = usize::try_from(size).map_err(|_| PdfError::Limit("size"))?;
        if size == 0 || size > MAX_OBJECTS {
            return Err(PdfError::Limit("size"));
        }
        for &id in entries.keys() {
            if usize::try_from(id).map_err(|_| PdfError::Limit("xref"))? >= size {
                return Err(PdfError::Invalid("xref"));
            }
        }
        let mut xref = vec![None; size.max(entries.len())];
        for (id, entry) in entries {
            let index = usize::try_from(id).map_err(|_| PdfError::Limit("xref"))?;
            if let Some(slot) = xref.get_mut(index)
                && slot.is_none()
            {
                *slot = Some(entry);
            }
        }
        let xref = xref.get(..size).ok_or(PdfError::Invalid("xref"))?.to_vec();
        let cache = vec![None; size];
        let root = dict_ref(&trailer, "Root")?;
        Ok(Self {
            bytes,
            xref,
            cache,
            root,
        })
    }

    /// Collects page records with inherited page-tree attributes.
    pub(crate) fn pages(&mut self) -> Result<Vec<PageRecord>, PdfError> {
        let (root, generation) = self.root;
        let value = self.load(root, generation, &mut Vec::new())?;
        let dict = dict_of(&value)?;
        if dict_name(dict, "Type") != Some("Catalog") {
            return Err(PdfError::Invalid("catalog"));
        }
        let (pages, generation) = dict_ref(dict, "Pages")?;
        let mut visited = Vec::new();
        let mut out = Vec::new();
        let inherited = PageAttrs::default();
        self.walk_pages(pages, generation, 0, &inherited, &mut visited, &mut out)?;
        Ok(out)
    }

    fn walk_pages(
        &mut self,
        id: u32,
        generation: u16,
        depth: usize,
        inherited: &PageAttrs,
        visited: &mut Vec<u32>,
        out: &mut Vec<PageRecord>,
    ) -> Result<(), PdfError> {
        if depth > MAX_PAGE_TREE_DEPTH {
            return Err(PdfError::Limit("page tree"));
        }
        if visited.contains(&id) {
            return Err(PdfError::Invalid("cycle"));
        }
        if visited.len() >= MAX_OBJECTS {
            return Err(PdfError::Limit("page tree"));
        }
        visited.push(id);
        let value = self.load(id, generation, &mut Vec::new())?;
        let dict = dict_of(&value)?;
        let attrs = inherited.merge(dict)?;
        match dict_name(dict, "Type") {
            Some("Pages") => {
                let kids = dict_array(dict, "Kids")?;
                for kid in kids {
                    let Value::Ref(kid_id, kid_gen) = kid else {
                        return Err(PdfError::Invalid("kids"));
                    };
                    self.walk_pages(*kid_id, *kid_gen, depth + 1, &attrs, visited, out)?;
                    if out.len() > MAX_PAGES {
                        return Err(PdfError::Limit("pages"));
                    }
                }
                Ok(())
            }
            Some("Page") => {
                if out.len() >= MAX_PAGES {
                    return Err(PdfError::Limit("pages"));
                }
                let media_box = attrs.media_box.ok_or(PdfError::Invalid("MediaBox"))?;
                let contents = match dict_get(dict, "Contents") {
                    None => Vec::new(),
                    Some(Value::Ref(contents_id, contents_gen)) => {
                        vec![(*contents_id, *contents_gen)]
                    }
                    Some(Value::Array(items)) => items
                        .iter()
                        .map(|item| match item {
                            Value::Ref(content_id, content_gen) => Ok((*content_id, *content_gen)),
                            _ => Err(PdfError::Invalid("contents")),
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                    Some(_) => return Err(PdfError::Invalid("contents")),
                };
                out.push(PageRecord {
                    contents,
                    resources: attrs.resources,
                    media_box,
                    crop_box: attrs.crop_box,
                    rotate: attrs.rotate,
                });
                Ok(())
            }
            _ => Err(PdfError::Invalid("page")),
        }
    }

    pub(crate) fn load(
        &mut self,
        id: u32,
        generation: u16,
        stack: &mut Vec<u32>,
    ) -> Result<Value, PdfError> {
        if stack.contains(&id) {
            return Err(PdfError::Invalid("cycle"));
        }
        let index = usize::try_from(id).map_err(|_| PdfError::Limit("object"))?;
        if let Some(Some(cached)) = self.cache.get(index) {
            return Ok(cached.clone());
        }
        let entry = self
            .xref
            .get(index)
            .and_then(Option::as_ref)
            .ok_or(PdfError::Invalid("object"))?
            .clone();
        let value = match entry {
            XrefEntry::Free => return Err(PdfError::Invalid("object")),
            XrefEntry::File {
                offset,
                generation: entry_generation,
            } => {
                if entry_generation != generation {
                    return Err(PdfError::Invalid("object"));
                }
                stack.push(id);
                let value = self.parse_object(id, generation, offset, stack)?;
                stack.pop();
                value
            }
            XrefEntry::Compressed { stream_id, index } => {
                if generation != 0 {
                    return Err(PdfError::Invalid("object"));
                }
                stack.push(id);
                let value = self.load_compressed(id, stream_id, index, stack)?;
                stack.pop();
                value
            }
        };
        let slot = self
            .cache
            .get_mut(index)
            .ok_or(PdfError::Invalid("object"))?;
        *slot = Some(value.clone());
        Ok(value)
    }

    fn load_compressed(
        &mut self,
        id: u32,
        stream_id: u32,
        index: usize,
        stack: &mut Vec<u32>,
    ) -> Result<Value, PdfError> {
        if stack.contains(&stream_id) {
            return Err(PdfError::Invalid("cycle"));
        }
        let stream_index = usize::try_from(stream_id).map_err(|_| PdfError::Limit("object"))?;
        let stream_generation = match self
            .xref
            .get(stream_index)
            .and_then(Option::as_ref)
            .ok_or(PdfError::Invalid("object"))?
        {
            XrefEntry::File { generation, .. } => *generation,
            XrefEntry::Compressed { .. } | XrefEntry::Free => {
                return Err(PdfError::Invalid("object stream"));
            }
        };
        let stream = self.load(stream_id, stream_generation, stack)?;
        let Value::Stream(dict, data) = stream else {
            return Err(PdfError::Invalid("object stream"));
        };
        if dict_name(&dict, "Type") != Some("ObjStm") {
            return Err(PdfError::Invalid("object stream"));
        }
        let count = dict_int(&dict, "N")?;
        let first = dict_int(&dict, "First")?;
        let count = usize::try_from(count).map_err(|_| PdfError::Limit("object stream"))?;
        let first = usize::try_from(first).map_err(|_| PdfError::Limit("object stream"))?;
        if count > MAX_OBJECTS || first > data.len() {
            return Err(PdfError::Limit("object stream"));
        }
        let header = data
            .get(..first)
            .ok_or(PdfError::Truncated("object stream"))?;
        let mut header_cursor = Cursor { pos: 0 };
        let mut offsets = Vec::with_capacity(count);
        for _ in 0..count {
            let object_number = header_cursor.read_int(header)?;
            let offset = header_cursor.read_int(header)?;
            let object_number =
                u32::try_from(object_number).map_err(|_| PdfError::Limit("object stream"))?;
            let offset = usize::try_from(offset).map_err(|_| PdfError::Limit("object stream"))?;
            offsets.push((object_number, offset));
        }
        let (target_number, target_offset) = offsets
            .get(index)
            .copied()
            .or_else(|| offsets.iter().copied().find(|(number, _)| *number == id))
            .ok_or(PdfError::Invalid("object stream"))?;
        if target_number != id {
            return Err(PdfError::Invalid("object stream"));
        }
        let start = first
            .checked_add(target_offset)
            .ok_or(PdfError::Truncated("object stream"))?;
        if start >= data.len() {
            return Err(PdfError::Truncated("object stream"));
        }
        let slice = data
            .get(start..)
            .ok_or(PdfError::Truncated("object stream"))?;
        let mut cursor = Cursor { pos: 0 };
        cursor.read_value(slice, 0)
    }

    fn parse_object(
        &mut self,
        id: u32,
        generation: u16,
        offset: usize,
        stack: &mut Vec<u32>,
    ) -> Result<Value, PdfError> {
        let bytes = self.bytes;
        let mut cursor = Cursor { pos: offset };
        let object_id = cursor.read_int(bytes)?;
        let object_gen = cursor.read_int(bytes)?;
        if u32::try_from(object_id).ok() != Some(id)
            || u16::try_from(object_gen).ok() != Some(generation)
        {
            return Err(PdfError::Invalid("object"));
        }
        cursor.expect_word(bytes, b"obj")?;
        let value = cursor.read_value(bytes, 0)?;
        let Value::Dict(dict) = value else {
            return Ok(value);
        };
        if !cursor.consume_word(bytes, b"stream")? {
            return Ok(Value::Dict(dict));
        }
        let length = stream_length(self, &dict, stack)?;
        if length > MAX_STREAM_BYTES {
            return Err(PdfError::Limit("stream"));
        }
        cursor.consume_stream_eol(bytes)?;
        let raw = cursor.read_exact(bytes, length)?.to_vec();
        if matches!(bytes.get(cursor.pos), Some(b'\r' | b'\n')) {
            let newline = *bytes.get(cursor.pos).ok_or(PdfError::Invalid("stream"))?;
            cursor.pos += 1;
            if newline == b'\r' && bytes.get(cursor.pos) == Some(&b'\n') {
                cursor.pos += 1;
            }
        }
        cursor.expect_word(bytes, b"endstream")?;
        let data = decode_stream_chain(&dict, &raw, MAX_DECOMPRESSED_BYTES)?;
        Ok(Value::Stream(dict, data))
    }
}

#[derive(Debug, Clone, Default)]
struct PageAttrs {
    media_box: Option<[f64; 4]>,
    crop_box: Option<[f64; 4]>,
    rotate: i32,
    resources: Vec<(String, Value)>,
}

impl PageAttrs {
    fn merge(&self, dict: &[(String, Value)]) -> Result<Self, PdfError> {
        let mut out = self.clone();
        if let Some(value) = dict_get(dict, "MediaBox") {
            out.media_box = Some(read_box(value)?);
        }
        if let Some(value) = dict_get(dict, "CropBox") {
            out.crop_box = Some(read_box(value)?);
        }
        if let Some(value) = dict_get(dict, "Rotate") {
            let rotate = value_as_i64(value)?;
            let rotate = i32::try_from(rotate).map_err(|_| PdfError::Invalid("Rotate"))?;
            if rotate % 90 != 0 {
                return Err(PdfError::Invalid("Rotate"));
            }
            out.rotate = rotate.rem_euclid(360);
        }
        if let Some(value) = dict_get(dict, "Resources") {
            match value {
                Value::Dict(entries) => out.resources.clone_from(entries),
                _ => return Err(PdfError::Invalid("Resources")),
            }
        }
        Ok(out)
    }
}

pub(crate) fn read_box(value: &Value) -> Result<[f64; 4], PdfError> {
    let Value::Array(items) = value else {
        return Err(PdfError::Invalid("page box"));
    };
    if items.len() != 4 {
        return Err(PdfError::Invalid("page box"));
    }
    let mut out = [0.0; 4];
    for (slot, item) in out.iter_mut().zip(items) {
        *slot = value_as_f64(item)?;
    }
    if out[2] <= out[0] || out[3] <= out[1] {
        return Err(PdfError::Invalid("page box"));
    }
    Ok(out)
}

#[allow(clippy::cast_precision_loss)]
pub(crate) fn value_as_f64(value: &Value) -> Result<f64, PdfError> {
    match value {
        Value::Int(value) => Ok(*value as f64),
        Value::Real(value) => Ok(*value),
        _ => Err(PdfError::Invalid("number")),
    }
}

#[allow(clippy::cast_possible_truncation)]
pub(crate) fn value_as_i64(value: &Value) -> Result<i64, PdfError> {
    match value {
        Value::Int(value) => Ok(*value),
        Value::Real(value) => {
            if !value.is_finite() || value.fract() != 0.0 {
                return Err(PdfError::Invalid("integer"));
            }
            Ok(*value as i64)
        }
        _ => Err(PdfError::Invalid("number")),
    }
}

struct XrefSection {
    entries: Vec<(u32, XrefEntry)>,
    trailer: Vec<(String, Value)>,
    prev: Option<usize>,
}

fn parse_xref_section(bytes: &[u8], offset: usize) -> Result<XrefSection, PdfError> {
    if offset >= bytes.len() {
        return Err(PdfError::Truncated("xref"));
    }
    let mut probe = Cursor { pos: offset };
    probe.skip_ws(bytes)?;
    if bytes.get(probe.pos..probe.pos.saturating_add(4)) == Some(b"xref".as_slice()) {
        parse_classic_xref(bytes, offset)
    } else {
        parse_xref_stream(bytes, offset)
    }
}

fn parse_classic_xref(bytes: &[u8], offset: usize) -> Result<XrefSection, PdfError> {
    let mut cursor = Cursor { pos: offset };
    cursor.expect_line(bytes, b"xref")?;
    let mut entries = Vec::new();
    let mut count_total = 0_usize;
    loop {
        let line = cursor.read_line(bytes)?;
        if line == b"trailer" {
            break;
        }
        let (start, count) = two_ints(line)?;
        if count > MAX_OBJECTS || count_total.saturating_add(count) > MAX_OBJECTS {
            return Err(PdfError::Limit("xref"));
        }
        count_total += count;
        for index in 0..count {
            let id = start.checked_add(index).ok_or(PdfError::Limit("xref"))?;
            let raw = cursor.read_exact(bytes, 20)?;
            let entry = parse_xref_entry(raw)?;
            let id = u32::try_from(id).map_err(|_| PdfError::Limit("xref"))?;
            entries.push((id, entry));
        }
    }
    let Value::Dict(trailer) = cursor.read_value(bytes, 0)? else {
        return Err(PdfError::Invalid("trailer"));
    };
    let prev = trailer_prev(&trailer)?;
    Ok(XrefSection {
        entries,
        trailer,
        prev,
    })
}

fn trailer_prev(trailer: &[(String, Value)]) -> Result<Option<usize>, PdfError> {
    match dict_get(trailer, "Prev") {
        None => Ok(None),
        Some(Value::Int(offset)) => {
            if *offset < 0 {
                return Err(PdfError::Invalid("prev"));
            }
            Ok(Some(
                usize::try_from(*offset).map_err(|_| PdfError::Limit("prev"))?,
            ))
        }
        Some(_) => Err(PdfError::Invalid("prev")),
    }
}

#[allow(clippy::too_many_lines)]
fn parse_xref_stream(bytes: &[u8], offset: usize) -> Result<XrefSection, PdfError> {
    let mut cursor = Cursor { pos: offset };
    let _object_id = cursor.read_int(bytes)?;
    let _object_gen = cursor.read_int(bytes)?;
    cursor.expect_word(bytes, b"obj")?;
    let value = cursor.read_value(bytes, 0)?;
    let Value::Dict(dict) = value else {
        return Err(PdfError::Invalid("xref stream"));
    };
    if dict_name(&dict, "Type") != Some("XRef") {
        return Err(PdfError::Invalid("xref stream"));
    }
    cursor.expect_word(bytes, b"stream")?;
    let length = dict_int(&dict, "Length")?;
    let length = usize::try_from(length).map_err(|_| PdfError::Limit("xref stream"))?;
    if length > MAX_STREAM_BYTES {
        return Err(PdfError::Limit("xref stream"));
    }
    cursor.consume_stream_eol(bytes)?;
    let raw = cursor.read_exact(bytes, length)?.to_vec();
    let data = decode_stream_chain(&dict, &raw, MAX_DECOMPRESSED_BYTES)?;
    let width = dict_array(&dict, "W")?;
    if width.len() != 3 {
        return Err(PdfError::Invalid("xref W"));
    }
    let mut w = [0_usize; 3];
    for (slot, entry) in w.iter_mut().zip(width) {
        let value = value_as_i64(entry)?;
        *slot = usize::try_from(value).map_err(|_| PdfError::Invalid("xref W"))?;
        if *slot > 8 {
            return Err(PdfError::Limit("xref W"));
        }
    }
    let entry_size = w[0]
        .checked_add(w[1])
        .and_then(|sum| sum.checked_add(w[2]))
        .ok_or(PdfError::Limit("xref W"))?;
    if entry_size == 0 {
        return Err(PdfError::Invalid("xref W"));
    }
    let size = dict_int(&dict, "Size")?;
    let size = usize::try_from(size).map_err(|_| PdfError::Limit("size"))?;
    if size == 0 || size > MAX_OBJECTS {
        return Err(PdfError::Limit("size"));
    }
    let mut index_pairs: Vec<(u32, usize)> = Vec::new();
    if let Some(value) = dict_get(&dict, "Index") {
        let Value::Array(items) = value else {
            return Err(PdfError::Invalid("xref Index"));
        };
        if !items.len().is_multiple_of(2) {
            return Err(PdfError::Invalid("xref Index"));
        }
        for pair in items.as_chunks::<2>().0 {
            let start = value_as_i64(pair.first().ok_or(PdfError::Invalid("xref Index"))?)?;
            let count = value_as_i64(pair.get(1).ok_or(PdfError::Invalid("xref Index"))?)?;
            if start < 0 || count < 0 {
                return Err(PdfError::Invalid("xref Index"));
            }
            index_pairs.push((
                u32::try_from(start).map_err(|_| PdfError::Invalid("xref Index"))?,
                usize::try_from(count).map_err(|_| PdfError::Limit("xref Index"))?,
            ));
        }
    } else {
        index_pairs.push((0, size));
    }
    let total_entries = index_pairs
        .iter()
        .try_fold(0_usize, |total, (_, count)| total.checked_add(*count))
        .ok_or(PdfError::Limit("xref Index"))?;
    if total_entries > MAX_OBJECTS {
        return Err(PdfError::Limit("xref Index"));
    }
    let expected = total_entries
        .checked_mul(entry_size)
        .ok_or(PdfError::Limit("xref"))?;
    if data.len() < expected {
        return Err(PdfError::Truncated("xref stream"));
    }
    let mut entries = Vec::with_capacity(total_entries);
    let mut pos = 0_usize;
    for &(start_id, count) in &index_pairs {
        for index in 0..count {
            let id = start_id
                .checked_add(u32::try_from(index).map_err(|_| PdfError::Limit("xref"))?)
                .ok_or(PdfError::Limit("xref"))?;
            let field = |width: usize, pos: &mut usize| -> Result<u64, PdfError> {
                let mut value = 0_u64;
                for _ in 0..width {
                    let byte = *data.get(*pos).ok_or(PdfError::Truncated("xref stream"))?;
                    *pos += 1;
                    value = (value << 8) | u64::from(byte);
                }
                Ok(value)
            };
            let kind = if w[0] == 0 {
                1_u64
            } else {
                field(w[0], &mut pos)?
            };
            let second = field(w[1], &mut pos)?;
            let third = field(w[2], &mut pos)?;
            let entry = match kind {
                0 => XrefEntry::Free,
                1 => {
                    let offset = usize::try_from(second).map_err(|_| PdfError::Limit("xref"))?;
                    let generation =
                        u16::try_from(third).map_err(|_| PdfError::Limit("generation"))?;
                    if offset >= bytes.len() {
                        return Err(PdfError::Truncated("xref"));
                    }
                    XrefEntry::File { offset, generation }
                }
                2 => XrefEntry::Compressed {
                    stream_id: u32::try_from(second).map_err(|_| PdfError::Limit("xref"))?,
                    index: usize::try_from(third).map_err(|_| PdfError::Limit("xref"))?,
                },
                _ => return Err(PdfError::Invalid("xref entry")),
            };
            entries.push((id, entry));
        }
    }
    let prev = trailer_prev(&dict)?;
    Ok(XrefSection {
        entries,
        trailer: dict,
        prev,
    })
}

fn stream_length(
    pdf: &mut Pdf<'_>,
    dict: &[(String, Value)],
    stack: &mut Vec<u32>,
) -> Result<usize, PdfError> {
    match dict_get(dict, "Length") {
        Some(Value::Int(length)) => non_negative_len(*length),
        Some(Value::Ref(id, generation)) => match pdf.load(*id, *generation, stack)? {
            Value::Int(length) => non_negative_len(length),
            _ => Err(PdfError::Invalid("length")),
        },
        _ => Err(PdfError::Invalid("length")),
    }
}

fn non_negative_len(length: i64) -> Result<usize, PdfError> {
    if length < 0 {
        return Err(PdfError::Invalid("length"));
    }
    usize::try_from(length).map_err(|_| PdfError::Limit("length"))
}

fn dict_of(value: &Value) -> Result<&[(String, Value)], PdfError> {
    match value {
        Value::Dict(entries) => Ok(entries),
        _ => Err(PdfError::Invalid("dictionary")),
    }
}

pub(crate) fn dict_get<'a>(dict: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    dict.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

pub(crate) fn dict_name<'a>(dict: &'a [(String, Value)], key: &str) -> Option<&'a str> {
    match dict_get(dict, key) {
        Some(Value::Name(name)) => Some(name),
        _ => None,
    }
}

pub(crate) fn dict_ref(dict: &[(String, Value)], key: &str) -> Result<(u32, u16), PdfError> {
    match dict_get(dict, key) {
        Some(Value::Ref(id, generation)) => Ok((*id, *generation)),
        _ => Err(PdfError::Invalid(key_error(key))),
    }
}

#[allow(clippy::cast_possible_truncation)]
pub(crate) fn dict_int(dict: &[(String, Value)], key: &str) -> Result<i64, PdfError> {
    match dict_get(dict, key) {
        Some(Value::Int(value)) => Ok(*value),
        Some(Value::Real(value)) if value.is_finite() && value.fract() == 0.0 => Ok(*value as i64),
        _ => Err(PdfError::Invalid("integer")),
    }
}

pub(crate) fn dict_array<'a>(
    dict: &'a [(String, Value)],
    key: &str,
) -> Result<&'a [Value], PdfError> {
    match dict_get(dict, key) {
        Some(Value::Array(items)) => Ok(items),
        _ => Err(PdfError::Invalid("array")),
    }
}

fn key_error(key: &str) -> &'static str {
    match key {
        "Root" => "root",
        "Pages" => "pages",
        "Kids" => "kids",
        _ => "reference",
    }
}

fn read_startxref(bytes: &[u8]) -> Result<usize, PdfError> {
    let marker = b"startxref";
    let earliest = bytes.len().saturating_sub(8 * 1024);
    let mut index = bytes.len();
    let mut at = None;
    while index > earliest {
        index -= 1;
        let end = index.saturating_add(marker.len());
        if bytes.get(index..end) == Some(marker.as_slice()) {
            at = Some(end);
            break;
        }
    }
    let mut pos = at.ok_or(PdfError::Truncated("startxref"))?;
    let tail = bytes.get(index..).ok_or(PdfError::Truncated("startxref"))?;
    if !tail.windows(5).any(|window| window == b"%%EOF") {
        return Err(PdfError::Invalid("eof"));
    }
    skip_ws(bytes, &mut pos)?;
    let start = pos;
    while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
        pos += 1;
    }
    if pos == start {
        return Err(PdfError::Invalid("startxref"));
    }
    let text = std::str::from_utf8(
        bytes
            .get(start..pos)
            .ok_or(PdfError::Invalid("startxref"))?,
    )
    .map_err(|_| PdfError::Invalid("startxref"))?;
    let offset = text
        .parse::<usize>()
        .map_err(|_| PdfError::Invalid("startxref"))?;
    if offset >= bytes.len() {
        return Err(PdfError::Truncated("xref"));
    }
    Ok(offset)
}

fn parse_xref_entry(entry: &[u8]) -> Result<XrefEntry, PdfError> {
    if entry.len() != 20 || entry.get(10) != Some(&b' ') || entry.get(16) != Some(&b' ') {
        return Err(PdfError::Invalid("xref"));
    }
    let offset = fixed_int(entry.get(..10).ok_or(PdfError::Invalid("xref"))?)?;
    let generation = u16::try_from(fixed_int(
        entry.get(11..16).ok_or(PdfError::Invalid("xref"))?,
    )?)
    .map_err(|_| PdfError::Limit("generation"))?;
    match entry.get(17) {
        Some(b'n') => Ok(XrefEntry::File { offset, generation }),
        Some(b'f') => Ok(XrefEntry::Free),
        _ => Err(PdfError::Invalid("xref")),
    }
}

fn fixed_int(bytes: &[u8]) -> Result<usize, PdfError> {
    if bytes.is_empty() {
        return Err(PdfError::Invalid("xref"));
    }
    let mut value = 0_usize;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return Err(PdfError::Invalid("xref"));
        }
        value = value
            .checked_mul(10)
            .and_then(|scaled| scaled.checked_add(usize::from(byte - b'0')))
            .ok_or(PdfError::Limit("xref"))?;
    }
    Ok(value)
}

fn two_ints(line: &[u8]) -> Result<(usize, usize), PdfError> {
    let text = std::str::from_utf8(line).map_err(|_| PdfError::Invalid("xref"))?;
    let mut parts = text.split_whitespace();
    let start = parts.next().ok_or(PdfError::Invalid("xref"))?;
    let count = parts.next().ok_or(PdfError::Invalid("xref"))?;
    if parts.next().is_some() {
        return Err(PdfError::Invalid("xref"));
    }
    Ok((
        start
            .parse::<usize>()
            .map_err(|_| PdfError::Invalid("xref"))?,
        count
            .parse::<usize>()
            .map_err(|_| PdfError::Invalid("xref"))?,
    ))
}

struct Cursor {
    pos: usize,
}

impl Cursor {
    fn read_line<'a>(&mut self, bytes: &'a [u8]) -> Result<&'a [u8], PdfError> {
        let start = self.pos;
        while let Some(byte) = bytes.get(self.pos).copied() {
            self.pos += 1;
            if byte == b'\n' {
                let mut end = self.pos - 1;
                if end > start && bytes.get(end - 1) == Some(&b'\r') {
                    end -= 1;
                }
                return bytes.get(start..end).ok_or(PdfError::Truncated("line"));
            }
        }
        Err(PdfError::Truncated("line"))
    }

    fn expect_line(&mut self, bytes: &[u8], expected: &[u8]) -> Result<(), PdfError> {
        let line = self.read_line(bytes)?;
        if line != expected {
            return Err(PdfError::Invalid("xref"));
        }
        Ok(())
    }

    fn read_exact<'a>(&mut self, bytes: &'a [u8], len: usize) -> Result<&'a [u8], PdfError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(PdfError::Truncated("xref"))?;
        let slice = bytes
            .get(self.pos..end)
            .ok_or(PdfError::Truncated("xref"))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_value(&mut self, bytes: &[u8], depth: usize) -> Result<Value, PdfError> {
        if depth > MAX_NESTING {
            return Err(PdfError::Limit("nesting"));
        }
        self.skip_ws(bytes)?;
        let byte = *bytes.get(self.pos).ok_or(PdfError::Truncated("object"))?;
        match byte {
            b'/' => Ok(Value::Name(self.read_name(bytes)?)),
            b'(' => {
                read_literal(bytes, &mut self.pos)?;
                Ok(Value::Bytes)
            }
            b'<' if bytes.get(self.pos.wrapping_add(1)) == Some(&b'<') => {
                self.read_dict(bytes, depth)
            }
            b'<' => {
                read_hex(bytes, &mut self.pos)?;
                Ok(Value::Bytes)
            }
            b'[' => self.read_array(bytes, depth),
            b't' => {
                self.expect_word(bytes, b"true")?;
                Ok(Value::Bool)
            }
            b'f' => {
                self.expect_word(bytes, b"false")?;
                Ok(Value::Bool)
            }
            b'n' => {
                self.expect_word(bytes, b"null")?;
                Ok(Value::Null)
            }
            b'+' | b'-' | b'0'..=b'9' | b'.' => self.read_number_or_ref(bytes),
            _ => Err(PdfError::Invalid("object")),
        }
    }

    fn read_dict(&mut self, bytes: &[u8], depth: usize) -> Result<Value, PdfError> {
        self.expect_word(bytes, b"<<")?;
        let mut entries = Vec::new();
        loop {
            self.skip_ws(bytes)?;
            if self.consume_word(bytes, b">>")? {
                break;
            }
            if entries.len() >= 4096 {
                return Err(PdfError::Limit("dictionary"));
            }
            let name = self.read_name(bytes)?;
            let value = self.read_value(bytes, depth + 1)?;
            entries.push((name, value));
        }
        Ok(Value::Dict(entries))
    }

    fn read_array(&mut self, bytes: &[u8], depth: usize) -> Result<Value, PdfError> {
        if bytes.get(self.pos) != Some(&b'[') {
            return Err(PdfError::Invalid("array"));
        }
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws(bytes)?;
            if bytes.get(self.pos) == Some(&b']') {
                self.pos += 1;
                break;
            }
            if items.len() >= 4096 {
                return Err(PdfError::Limit("array"));
            }
            items.push(self.read_value(bytes, depth + 1)?);
        }
        Ok(Value::Array(items))
    }

    fn read_number_or_ref(&mut self, bytes: &[u8]) -> Result<Value, PdfError> {
        let number = self.read_number(bytes)?;
        let Value::Int(first) = number else {
            return Ok(number);
        };
        let after_number = self.pos;
        if let Some((generation, pos)) = self.probe_ref(bytes) {
            let id = u32::try_from(first).map_err(|_| PdfError::Limit("reference"))?;
            self.pos = pos;
            return Ok(Value::Ref(id, generation));
        }
        self.pos = after_number;
        Ok(Value::Int(first))
    }

    fn read_number(&mut self, bytes: &[u8]) -> Result<Value, PdfError> {
        self.skip_ws(bytes)?;
        let start = self.pos;
        if matches!(bytes.get(self.pos), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        let digits = self.pos;
        while bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        let mut real = false;
        if bytes.get(self.pos) == Some(&b'.') {
            real = true;
            self.pos += 1;
            while bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
        }
        if self.pos == digits {
            return Err(PdfError::Invalid("number"));
        }
        let text = std::str::from_utf8(
            bytes
                .get(start..self.pos)
                .ok_or(PdfError::Invalid("number"))?,
        )
        .map_err(|_| PdfError::Invalid("number"))?;
        if real {
            text.parse::<f64>()
                .map(Value::Real)
                .map_err(|_| PdfError::Limit("number"))
        } else {
            text.parse::<i64>()
                .map(Value::Int)
                .map_err(|_| PdfError::Limit("number"))
        }
    }

    fn probe_ref(&self, bytes: &[u8]) -> Option<(u16, usize)> {
        let mut probe = Cursor { pos: self.pos };
        probe.skip_ws(bytes).ok()?;
        if !matches!(bytes.get(probe.pos), Some(b'+' | b'-' | b'0'..=b'9')) {
            return None;
        }
        let generation = match probe.read_number(bytes).ok()? {
            Value::Int(value) => u16::try_from(value).ok()?,
            _ => return None,
        };
        probe.skip_ws(bytes).ok()?;
        if !probe.consume_word(bytes, b"R").ok()? {
            return None;
        }
        Some((generation, probe.pos))
    }

    #[allow(clippy::cast_possible_truncation)]
    fn read_int(&mut self, bytes: &[u8]) -> Result<i64, PdfError> {
        match self.read_number(bytes)? {
            Value::Int(value) => Ok(value),
            Value::Real(value) if value.fract() == 0.0 && value.is_finite() => Ok(value as i64),
            _ => Err(PdfError::Invalid("number")),
        }
    }

    fn read_name(&mut self, bytes: &[u8]) -> Result<String, PdfError> {
        self.skip_ws(bytes)?;
        if bytes.get(self.pos) != Some(&b'/') {
            return Err(PdfError::Invalid("name"));
        }
        self.pos += 1;
        let mut name = String::new();
        while let Some(byte) = bytes.get(self.pos).copied() {
            if is_delim(byte) {
                break;
            }
            self.pos += 1;
            if name.len() >= 128 {
                return Err(PdfError::Limit("name"));
            }
            if byte == b'#' {
                let hi = hex_nibble(*bytes.get(self.pos).ok_or(PdfError::Truncated("name"))?)?;
                self.pos += 1;
                let lo = hex_nibble(*bytes.get(self.pos).ok_or(PdfError::Truncated("name"))?)?;
                self.pos += 1;
                name.push(char::from((hi << 4) | lo));
            } else {
                name.push(char::from(byte));
            }
        }
        if name.is_empty() {
            return Err(PdfError::Invalid("name"));
        }
        Ok(name)
    }

    fn expect_word(&mut self, bytes: &[u8], word: &[u8]) -> Result<(), PdfError> {
        if self.consume_word(bytes, word)? {
            Ok(())
        } else {
            Err(PdfError::Invalid("keyword"))
        }
    }

    fn consume_word(&mut self, bytes: &[u8], word: &[u8]) -> Result<bool, PdfError> {
        let save = self.pos;
        self.skip_ws(bytes)?;
        let end = self
            .pos
            .checked_add(word.len())
            .ok_or(PdfError::Truncated("keyword"))?;
        if bytes.get(self.pos..end) != Some(word) {
            self.pos = save;
            return Ok(false);
        }
        if bytes.get(end).is_some_and(|byte| !is_delim(*byte)) {
            self.pos = save;
            return Ok(false);
        }
        self.pos = end;
        Ok(true)
    }

    fn consume_stream_eol(&mut self, bytes: &[u8]) -> Result<(), PdfError> {
        match bytes.get(self.pos) {
            Some(b'\n') => {
                self.pos += 1;
                Ok(())
            }
            Some(b'\r') => {
                self.pos += 1;
                if bytes.get(self.pos) == Some(&b'\n') {
                    self.pos += 1;
                }
                Ok(())
            }
            _ => Err(PdfError::Invalid("stream")),
        }
    }

    fn skip_ws(&mut self, bytes: &[u8]) -> Result<(), PdfError> {
        skip_ws(bytes, &mut self.pos)
    }
}

fn skip_ws(bytes: &[u8], pos: &mut usize) -> Result<(), PdfError> {
    loop {
        let Some(byte) = bytes.get(*pos).copied() else {
            return Ok(());
        };
        if is_ws(byte) {
            *pos += 1;
            continue;
        }
        if byte == b'%' {
            *pos += 1;
            while let Some(next) = bytes.get(*pos).copied() {
                *pos += 1;
                if next == b'\n' || next == b'\r' {
                    break;
                }
            }
            continue;
        }
        return Ok(());
    }
}

fn is_delim(byte: u8) -> bool {
    is_ws(byte)
        || matches!(
            byte,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

fn hex_nibble(byte: u8) -> Result<u8, PdfError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(PdfError::Invalid("name")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored_zlib(raw: &[u8]) -> Result<Vec<u8>, PdfError> {
        let len = u16::try_from(raw.len()).map_err(|_| PdfError::Limit("test stream"))?;
        let mut out = vec![0x78, 0x01, 0x01];
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(raw);
        let mut a = 1_u32;
        let mut b = 0_u32;
        for &byte in raw {
            a = (a + u32::from(byte)) % 65521;
            b = (b + a) % 65521;
        }
        out.extend_from_slice(&((b << 16) | a).to_be_bytes());
        Ok(out)
    }

    fn build_pdf(content: &[u8], flate: bool) -> Result<Vec<u8>, PdfError> {
        let stream = if flate {
            stored_zlib(content)?
        } else {
            content.to_vec()
        };
        let mut stream_object = Vec::new();
        stream_object.extend_from_slice(b"<< /Length ");
        stream_object.extend_from_slice(stream.len().to_string().as_bytes());
        if flate {
            stream_object.extend_from_slice(b" /Filter /FlateDecode");
        }
        stream_object.extend_from_slice(b" >>\nstream\n");
        stream_object.extend_from_slice(&stream);
        stream_object.extend_from_slice(b"\nendstream");
        let objects = [
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << >> >>"
                .to_vec(),
            stream_object,
        ];
        let mut file = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(file.len());
            file.extend_from_slice((index + 1).to_string().as_bytes());
            file.extend_from_slice(b" 0 obj\n");
            file.extend_from_slice(object);
            file.extend_from_slice(b"\nendobj\n");
        }
        let xref_at = file.len();
        let size = objects.len() + 1;
        file.extend_from_slice(b"xref\n0 ");
        file.extend_from_slice(size.to_string().as_bytes());
        file.extend_from_slice(b"\n0000000000 65535 f \n");
        for offset in offsets {
            file.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        file.extend_from_slice(b"trailer\n<< /Size ");
        file.extend_from_slice(size.to_string().as_bytes());
        file.extend_from_slice(b" /Root 1 0 R >>\nstartxref\n");
        file.extend_from_slice(xref_at.to_string().as_bytes());
        file.extend_from_slice(b"\n%%EOF\n");
        Ok(file)
    }

    #[test]
    fn extracts_text_from_generated_flate_pdf() -> Result<(), PdfError> {
        let pdf = build_pdf(b"BT (Hello) Tj ET", true)?;
        assert_eq!(extract_text(&pdf)?, "Hello");
        let plain = build_pdf(b"BT (Hello) Tj ET", false)?;
        assert_eq!(extract_text(&plain)?, "Hello");
        Ok(())
    }

    #[test]
    fn rejects_truncated_pdf_and_oversized_flate() -> Result<(), PdfError> {
        assert!(extract_text(b"%PDF-1.4").is_err());
        let raw = stored_zlib(b"0123456789abcdef")?;
        assert_eq!(
            decode_stream(Some("FlateDecode"), &raw, 8),
            Err(PdfError::Limit("flate"))
        );
        Ok(())
    }

    #[test]
    fn decodes_ascii_hex_ascii85_and_run_length_filters() -> Result<(), PdfError> {
        assert_eq!(
            decode_stream(Some("ASCIIHexDecode"), b"48 65 6c 6c 6f>", 16)?,
            b"Hello"
        );
        assert_eq!(decode_stream(Some("ASCIIHexDecode"), b"4 6>", 16)?, b"F");
        assert_eq!(
            decode_stream(Some("ASCII85Decode"), b"87cURDZ~>", 16)?,
            b"Hello"
        );
        assert_eq!(
            decode_stream(Some("ASCII85Decode"), b"z~>", 16)?,
            [0, 0, 0, 0]
        );
        assert_eq!(
            decode_stream(
                Some("RunLengthDecode"),
                &[2, b'A', b'B', b'C', 254, b'Z', 128],
                16
            )?,
            b"ABCZZZ"
        );
        assert_eq!(
            decode_stream(Some("ASCIIHexDecode"), b"4865>", 1),
            Err(PdfError::Limit("stream"))
        );
        assert_eq!(
            decode_stream(Some("DCTDecode"), b"x", 16),
            Err(PdfError::Unsupported("filter"))
        );
        Ok(())
    }

    #[test]
    fn applies_png_and_tiff_predictors() -> Result<(), PdfError> {
        let png_sub = [
            (String::from("Predictor"), Value::Int(12)),
            (String::from("Colors"), Value::Int(1)),
            (String::from("BitsPerComponent"), Value::Int(8)),
            (String::from("Columns"), Value::Int(4)),
        ];
        let input = [1, 10, 1, 1, 1, 0, 20, 21, 22, 23];
        assert_eq!(
            apply_predictor(&input, &png_sub, 64)?,
            [10, 11, 12, 13, 20, 21, 22, 23]
        );

        let png_up = [
            (String::from("Predictor"), Value::Int(12)),
            (String::from("Colors"), Value::Int(1)),
            (String::from("BitsPerComponent"), Value::Int(8)),
            (String::from("Columns"), Value::Int(2)),
        ];
        let input = [0, 1, 2, 2, 1, 1];
        assert_eq!(apply_predictor(&input, &png_up, 64)?, [1, 2, 2, 3]);

        let tiff = [
            (String::from("Predictor"), Value::Int(2)),
            (String::from("Colors"), Value::Int(3)),
            (String::from("BitsPerComponent"), Value::Int(8)),
            (String::from("Columns"), Value::Int(2)),
        ];
        let input = [10, 20, 30, 1, 2, 3];
        assert_eq!(
            apply_predictor(&input, &tiff, 64)?,
            [10, 20, 30, 11, 22, 33]
        );

        assert_eq!(
            apply_predictor(&[1, 2, 3, 4], &png_up, 64),
            Err(PdfError::Invalid("predictor row"))
        );
        let bad = [(String::from("Predictor"), Value::Int(9))];
        assert_eq!(
            apply_predictor(&[0], &bad, 64),
            Err(PdfError::Unsupported("predictor"))
        );
        Ok(())
    }

    #[test]
    fn reads_xref_stream_with_png_predictor_and_object_stream() -> Result<(), PdfError> {
        let content = b"BT (Modern) Tj ET";
        let mut file = b"%PDF-1.5\n".to_vec();
        let mut stream4 = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream4.extend_from_slice(content);
        stream4.extend_from_slice(b"\nendstream");
        let offset4 = file.len();
        file.extend_from_slice(b"4 0 obj\n");
        file.extend_from_slice(&stream4);
        file.extend_from_slice(b"\nendobj\n");

        let object1 = b"<< /Type /Catalog /Pages 2 0 R >>".to_vec();
        let object2 = b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec();
        let object3 = b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R /Resources << >> >>".to_vec();
        let mut body = Vec::new();
        let mut object_offsets = Vec::new();
        for object in [&object1, &object2, &object3] {
            object_offsets.push(body.len());
            body.extend_from_slice(object);
            body.push(b'\n');
        }
        let header = format!(
            "1 0 2 {} 3 {} ",
            object_offsets.get(1).copied().unwrap_or(0),
            object_offsets.get(2).copied().unwrap_or(0)
        );
        let first = header.len();
        let mut object_stream = header.into_bytes();
        object_stream.extend_from_slice(&body);
        let offset5 = file.len();
        file.extend_from_slice(
            format!(
                "5 0 obj\n<< /Type /ObjStm /N 3 /First {first} /Length {} >>\nstream\n",
                object_stream.len()
            )
            .as_bytes(),
        );
        file.extend_from_slice(&object_stream);
        file.extend_from_slice(b"\nendstream\nendobj\n");

        let offset6 = file.len();
        let entries: [[u8; 4]; 7] = [
            [0, 0, 0, 0],
            [2, 0, 5, 0],
            [2, 0, 5, 1],
            [2, 0, 5, 2],
            [
                1,
                u8::try_from(offset4 >> 8).unwrap_or(0),
                u8::try_from(offset4 & 0xff).unwrap_or(0),
                0,
            ],
            [
                1,
                u8::try_from(offset5 >> 8).unwrap_or(0),
                u8::try_from(offset5 & 0xff).unwrap_or(0),
                0,
            ],
            [
                1,
                u8::try_from(offset6 >> 8).unwrap_or(0),
                u8::try_from(offset6 & 0xff).unwrap_or(0),
                0,
            ],
        ];
        let mut predicted = Vec::new();
        for row in entries {
            predicted.push(1_u8);
            let mut left = 0_u8;
            for byte in row {
                predicted.push(byte.wrapping_sub(left));
                left = byte;
            }
        }
        let compressed = stored_zlib(&predicted)?;
        file.extend_from_slice(
            format!(
                "6 0 obj\n<< /Type /XRef /Size 7 /W [1 2 1] /Root 1 0 R /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 4 >> /Length {} >>\nstream\n",
                compressed.len()
            )
            .as_bytes(),
        );
        file.extend_from_slice(&compressed);
        file.extend_from_slice(b"\nendstream\nendobj\nstartxref\n");
        file.extend_from_slice(offset6.to_string().as_bytes());
        file.extend_from_slice(b"\n%%EOF\n");

        assert_eq!(extract_text(&file)?, "Modern");
        Ok(())
    }

    #[test]
    fn follows_prev_chain_for_incremental_updates() -> Result<(), PdfError> {
        let mut file = build_pdf(b"BT (Old) Tj ET", false)?;
        let old_xref = read_startxref(&file)?;
        let content = b"BT (New) Tj ET";
        let offset4 = file.len();
        file.extend_from_slice(b"4 0 obj\n");
        file.extend_from_slice(format!("<< /Length {} >>\nstream\n", content.len()).as_bytes());
        file.extend_from_slice(content);
        file.extend_from_slice(b"\nendstream\nendobj\n");
        let new_xref = file.len();
        file.extend_from_slice(b"xref\n4 1\n");
        file.extend_from_slice(format!("{offset4:010} 00000 n \n").as_bytes());
        file.extend_from_slice(
            format!("trailer\n<< /Size 5 /Root 1 0 R /Prev {old_xref} >>\nstartxref\n{new_xref}\n%%EOF\n")
                .as_bytes(),
        );
        assert_eq!(extract_text(&file)?, "New");
        Ok(())
    }
}
