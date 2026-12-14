//! Classic-xref PDF reader for page content streams.
//!
//! Spec: ISO 32000-1 §7.3 (objects), §7.5.4 (cross-reference), §7.5.5 (trailer),
//! and §7.5.8 (`startxref`). Cross-reference streams are rejected.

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

#[derive(Debug, Clone)]
enum Value {
    Null,
    Bool,
    Int(i64),
    Name(String),
    Bytes,
    Array(Vec<Value>),
    Dict(Vec<(String, Value)>),
    Ref(u32, u16),
    Stream(Vec<(String, Value)>, Vec<u8>),
}

#[derive(Debug, Clone)]
struct XrefEntry {
    offset: usize,
    generation: u16,
    in_use: bool,
}

struct Pdf<'a> {
    bytes: &'a [u8],
    xref: Vec<Option<XrefEntry>>,
    cache: Vec<Option<Value>>,
}

/// Extracts text shown by page content streams.
///
/// Decompression accepts only `FlateDecode` and refuses output larger than
/// [`MAX_DECOMPRESSED_BYTES`]. No network or external file is consulted.
///
/// # Errors
/// Returns [`PdfError`] for a truncated file, a bad xref, an unknown filter,
/// or a stream that exceeds the decompression bound.
pub fn extract_text(pdf: &[u8]) -> Result<String, PdfError> {
    if pdf.len() > MAX_PDF_BYTES {
        return Err(PdfError::Limit("file"));
    }
    let mut document = Pdf::parse(pdf)?;
    let mut text = String::new();
    let (root, generation) = document.trailer_root()?;
    document.walk(root, generation, 0, &mut text)?;
    Ok(text)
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
        Some(_) => Err(PdfError::Unsupported("filter")),
    }
}

fn map_inflate(error: CodecError) -> PdfError {
    match error {
        CodecError::Truncated => PdfError::Truncated("flate"),
        CodecError::OversizedOutput | CodecError::OversizedChunk | CodecError::OversizedImage => {
            PdfError::Limit("flate")
        }
        CodecError::BadChecksum => PdfError::Invalid("flate checksum"),
        CodecError::Unsupported(_) => PdfError::Unsupported("flate"),
        // The inflate path never sniffs a container, so the format-agnostic
        // variants cannot arise from a PDF stream; reporting them as invalid
        // input keeps the mapping total without inventing a fallback.
        CodecError::Invalid(_) | CodecError::UnknownFormat | CodecError::Malformed(_) => {
            PdfError::Invalid("flate")
        }
    }
}

impl<'a> Pdf<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self, PdfError> {
        if bytes.len() < 8 || !bytes.starts_with(b"%PDF-") {
            return Err(PdfError::Invalid("header"));
        }
        let xref_at = read_startxref(bytes)?;
        let mut cursor = Cursor { pos: xref_at };
        cursor.expect_line(bytes, b"xref")?;
        let mut found = Vec::new();
        loop {
            let line = cursor.read_line(bytes)?;
            if line == b"trailer" {
                break;
            }
            let (start, count) = two_ints(line)?;
            if count > MAX_OBJECTS {
                return Err(PdfError::Limit("xref"));
            }
            for index in 0..count {
                let id = start.checked_add(index).ok_or(PdfError::Limit("xref"))?;
                let raw = cursor.read_exact(bytes, 20)?;
                found.push((id, parse_xref_entry(raw)?));
            }
        }
        let Value::Dict(trailer) = cursor.read_value(bytes, 0)? else {
            return Err(PdfError::Invalid("trailer"));
        };
        let size = dict_int(&trailer, "Size")?;
        if size <= 0 {
            return Err(PdfError::Invalid("size"));
        }
        let size = usize::try_from(size).map_err(|_| PdfError::Limit("size"))?;
        if size > MAX_OBJECTS {
            return Err(PdfError::Limit("size"));
        }
        let mut xref = vec![None; size];
        for (id, entry) in found {
            if id >= size {
                return Err(PdfError::Invalid("xref"));
            }
            let slot = xref.get_mut(id).ok_or(PdfError::Invalid("xref"))?;
            if slot.is_some() {
                return Err(PdfError::Invalid("xref"));
            }
            *slot = Some(entry);
        }
        dict_ref(&trailer, "Root")?;
        Ok(Self {
            bytes,
            cache: vec![None; size],
            xref,
        })
    }

    fn trailer_root(&self) -> Result<(u32, u16), PdfError> {
        // The trailer was consumed while building the xref. Re-read it from startxref
        // so the root ref stays with the table that was validated.
        let xref_at = read_startxref(self.bytes)?;
        let mut cursor = Cursor { pos: xref_at };
        cursor.expect_line(self.bytes, b"xref")?;
        loop {
            let line = cursor.read_line(self.bytes)?;
            if line == b"trailer" {
                break;
            }
            let (_, count) = two_ints(line)?;
            cursor.pos = cursor
                .pos
                .checked_add(count.checked_mul(20).ok_or(PdfError::Limit("xref"))?)
                .ok_or(PdfError::Truncated("xref"))?;
        }
        let Value::Dict(trailer) = cursor.read_value(self.bytes, 0)? else {
            return Err(PdfError::Invalid("trailer"));
        };
        dict_ref(&trailer, "Root")
    }

    fn walk(
        &mut self,
        id: u32,
        generation: u16,
        depth: usize,
        text: &mut String,
    ) -> Result<(), PdfError> {
        if depth > 8 {
            return Err(PdfError::Limit("page tree"));
        }
        let value = self.load(id, generation, &mut Vec::new())?;
        let dict = dict_of(&value)?;
        match dict_name(dict, "Type") {
            Some("Catalog") => {
                let (pages, generation) = dict_ref(dict, "Pages")?;
                self.walk(pages, generation, depth + 1, text)
            }
            Some("Pages") => {
                let kids = dict_array(dict, "Kids")?;
                let refs: Vec<(u32, u16)> = kids
                    .iter()
                    .map(|kid| match kid {
                        Value::Ref(id, generation) => Ok((*id, *generation)),
                        _ => Err(PdfError::Invalid("kids")),
                    })
                    .collect::<Result<_, _>>()?;
                for (kid, generation) in refs {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    self.walk(kid, generation, depth + 1, text)?;
                }
                Ok(())
            }
            Some("Page") => self.append_page(dict, text),
            _ => Err(PdfError::Invalid("page")),
        }
    }

    fn append_page(&mut self, dict: &[(String, Value)], text: &mut String) -> Result<(), PdfError> {
        let Some(contents) = dict_get(dict, "Contents") else {
            return Ok(());
        };
        let refs = match contents {
            Value::Ref(id, generation) => vec![(*id, *generation)],
            Value::Array(items) => items
                .iter()
                .map(|item| match item {
                    Value::Ref(id, generation) => Ok((*id, *generation)),
                    _ => Err(PdfError::Invalid("contents")),
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => return Err(PdfError::Invalid("contents")),
        };
        for (id, generation) in refs {
            let value = self.load(id, generation, &mut Vec::new())?;
            let Value::Stream(_dict, data) = value else {
                return Err(PdfError::Invalid("contents"));
            };
            text.push_str(&shown_text(&data)?);
        }
        Ok(())
    }

    fn load(&mut self, id: u32, generation: u16, stack: &mut Vec<u32>) -> Result<Value, PdfError> {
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
            .ok_or(PdfError::Invalid("object"))?;
        if !entry.in_use || entry.generation != generation {
            return Err(PdfError::Invalid("object"));
        }
        let offset = entry.offset;
        stack.push(id);
        let value = self.parse_object(id, generation, offset, stack)?;
        stack.pop();
        let slot = self
            .cache
            .get_mut(index)
            .ok_or(PdfError::Invalid("object"))?;
        *slot = Some(value.clone());
        Ok(value)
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
        reject_predictor(&dict)?;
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
        let filter = filter_name(&dict)?;
        let data = decode_stream(filter.as_deref(), &raw, MAX_DECOMPRESSED_BYTES)?;
        Ok(Value::Stream(dict, data))
    }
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

fn reject_predictor(dict: &[(String, Value)]) -> Result<(), PdfError> {
    let Some(parms) = dict_get(dict, "DecodeParms").or_else(|| dict_get(dict, "DP")) else {
        return Ok(());
    };
    match parms {
        Value::Null => Ok(()),
        Value::Dict(entries) => match dict_get(entries, "Predictor") {
            None | Some(Value::Int(1)) => Ok(()),
            Some(_) => Err(PdfError::Unsupported("predictor")),
        },
        _ => Err(PdfError::Invalid("decode parms")),
    }
}

fn filter_name(dict: &[(String, Value)]) -> Result<Option<String>, PdfError> {
    match dict_get(dict, "Filter").or_else(|| dict_get(dict, "F")) {
        None => Ok(None),
        Some(Value::Name(name)) => Ok(Some(name.clone())),
        Some(Value::Array(items)) if items.len() == 1 => match items.first() {
            Some(Value::Name(name)) => Ok(Some(name.clone())),
            _ => Err(PdfError::Invalid("filter")),
        },
        Some(Value::Array(_)) => Err(PdfError::Unsupported("filter")),
        Some(_) => Err(PdfError::Invalid("filter")),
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
    let in_use = match entry.get(17) {
        Some(b'n') => true,
        Some(b'f') => false,
        _ => Err(PdfError::Invalid("xref"))?,
    };
    Ok(XrefEntry {
        offset,
        generation,
        in_use,
    })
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

fn dict_of(value: &Value) -> Result<&[(String, Value)], PdfError> {
    match value {
        Value::Dict(entries) => Ok(entries),
        _ => Err(PdfError::Invalid("dictionary")),
    }
}

fn dict_get<'a>(dict: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    dict.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn dict_name<'a>(dict: &'a [(String, Value)], key: &str) -> Option<&'a str> {
    match dict_get(dict, key) {
        Some(Value::Name(name)) => Some(name),
        _ => None,
    }
}

fn dict_ref(dict: &[(String, Value)], key: &str) -> Result<(u32, u16), PdfError> {
    match dict_get(dict, key) {
        Some(Value::Ref(id, generation)) => Ok((*id, *generation)),
        _ => Err(PdfError::Invalid(key_error(key))),
    }
}

fn dict_int(dict: &[(String, Value)], key: &str) -> Result<i64, PdfError> {
    match dict_get(dict, key) {
        Some(Value::Int(value)) => Ok(*value),
        _ => Err(PdfError::Invalid("integer")),
    }
}

fn dict_array<'a>(dict: &'a [(String, Value)], key: &str) -> Result<&'a [Value], PdfError> {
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
            b'+' | b'-' | b'0'..=b'9' => self.read_number_or_ref(bytes),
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
        let first = self.read_int(bytes)?;
        let save = self.pos;
        if let Some((generation, pos)) = self.probe_ref(bytes) {
            let id = u32::try_from(first).map_err(|_| PdfError::Limit("reference"))?;
            self.pos = pos;
            return Ok(Value::Ref(id, generation));
        }
        self.pos = save;
        Ok(Value::Int(first))
    }

    fn probe_ref(&self, bytes: &[u8]) -> Option<(u16, usize)> {
        let mut probe = Cursor { pos: self.pos };
        probe.skip_ws(bytes).ok()?;
        if !matches!(bytes.get(probe.pos), Some(b'+' | b'-' | b'0'..=b'9')) {
            return None;
        }
        let generation = probe.read_int(bytes).ok()?;
        let generation = u16::try_from(generation).ok()?;
        probe.skip_ws(bytes).ok()?;
        if !probe.consume_word(bytes, b"R").ok()? {
            return None;
        }
        Some((generation, probe.pos))
    }

    fn read_int(&mut self, bytes: &[u8]) -> Result<i64, PdfError> {
        self.skip_ws(bytes)?;
        let start = self.pos;
        if matches!(bytes.get(self.pos), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        let digits = self.pos;
        while bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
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
        text.parse::<i64>().map_err(|_| PdfError::Limit("number"))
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
}
