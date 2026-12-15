//! WHATWG HTML Import Maps.
//!
//! Spec: WHATWG HTML §8.1.6.5 ("Import maps": parse an import map string,
//! sort and normalize a module specifier map, sort and normalize scopes,
//! merge existing and new import maps) and §8.1.6.7 ("resolve a module
//! specifier" and "resolve an imports match").

use std::cmp::Ordering;
use std::collections::BTreeMap;

use ae_url::Url;

/// Sorted module specifier map entries `(normalized_key, resolved_url)`.
type SpecifierMap = Vec<(String, Option<String>)>;

/// Normalized import map owned by a realm / document.
///
/// Spec: WHATWG HTML §8.1.6.5.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ImportMap {
    /// Top-level `imports` sorted in descending UTF-16 code-unit order.
    imports: SpecifierMap,
    /// `scopes` sorted in descending UTF-16 code-unit order, each with a
    /// descending-sorted specifier map.
    scopes: Vec<(String, SpecifierMap)>,
    /// `integrity` URL -> integrity metadata string map.
    integrity: BTreeMap<String, String>,
}

impl ImportMap {
    /// Whether no import-map entries have been registered.
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.imports.is_empty() && self.scopes.is_empty() && self.integrity.is_empty()
    }

    /// Parses one `<script type="importmap">` JSON payload against `base_url`.
    ///
    /// Spec: WHATWG HTML §8.1.6.5 "parse an import map string".
    ///
    /// # Errors
    /// Returns a diagnostic message when the payload is invalid JSON or
    /// violates the top-level / `imports` / `scopes` / `integrity` object
    /// shape requirements.
    pub(crate) fn parse(input: &str, base_url: &str) -> Result<Self, String> {
        let parsed = parse_json(input)?;
        let JsonValue::Object(entries) = parsed else {
            return Err("Import map JSON must be an object".to_owned());
        };
        let base = Url::parse(base_url).ok();

        let mut imports = Vec::new();
        let mut scopes = Vec::new();
        let mut integrity = BTreeMap::new();

        for (key, value) in entries {
            match key.as_str() {
                "imports" => {
                    let JsonValue::Object(map_entries) = value else {
                        return Err("Import map 'imports' must be an object".to_owned());
                    };
                    imports = sort_and_normalize_specifier_map(map_entries, base.as_ref());
                }
                "scopes" => {
                    let JsonValue::Object(scope_entries) = value else {
                        return Err("Import map 'scopes' must be an object".to_owned());
                    };
                    scopes = sort_and_normalize_scopes(scope_entries, base.as_ref())?;
                }
                "integrity" => {
                    let JsonValue::Object(int_entries) = value else {
                        return Err("Import map 'integrity' must be an object".to_owned());
                    };
                    for (raw_url, raw_val) in int_entries {
                        let Some(resolved) = resolve_url_like(&raw_url, base.as_ref()) else {
                            continue;
                        };
                        let JsonValue::Str(metadata) = raw_val else {
                            continue;
                        };
                        integrity.insert(resolved.href(), metadata);
                    }
                }
                _ => {}
            }
        }

        Ok(Self {
            imports,
            scopes,
            integrity,
        })
    }

    /// Merges a newly parsed import map into `self`, preserving existing rules
    /// when a specifier key is already present.
    ///
    /// Spec: WHATWG HTML §8.1.6.5 "merge existing and new import maps".
    pub(crate) fn merge(&mut self, incoming: Self) {
        if incoming.is_empty() {
            return;
        }
        merge_specifier_map(&mut self.imports, incoming.imports);
        for (scope_prefix, scope_imports) in incoming.scopes {
            if let Some((_, existing_imports)) = self
                .scopes
                .iter_mut()
                .find(|(prefix, _)| *prefix == scope_prefix)
            {
                merge_specifier_map(existing_imports, scope_imports);
            } else {
                self.scopes.push((scope_prefix, scope_imports));
            }
        }
        self.scopes
            .sort_by(|(a, _), (b, _)| cmp_code_units_desc(a, b));
        for (url, meta) in incoming.integrity {
            self.integrity.entry(url).or_insert(meta);
        }
    }

    /// Attempts to resolve `specifier` relative to `base_url` using this import
    /// map.
    ///
    /// Returns:
    /// - `Ok(Some(url))` when an import map rule matched and resolved cleanly.
    /// - `Ok(None)` when no rule matched (caller falls back to URL-like
    ///   resolution or bare-specifier failure).
    /// - `Err(message)` when a rule matched a `null` entry or violated the
    ///   prefix backtracking guard (WHATWG HTML §8.1.6.7).
    pub(crate) fn resolve(
        &self,
        base_url: &str,
        specifier: &str,
    ) -> Result<Option<String>, String> {
        if self.is_empty() {
            return Ok(None);
        }
        let base = Url::parse(base_url).ok();
        let as_url = resolve_url_like(specifier, base.as_ref());
        let as_url_href = as_url.as_ref().map(Url::href);
        let normalized_specifier = as_url_href.as_deref().unwrap_or(specifier);
        let base_href = base.as_ref().map(Url::href);
        let base_serialized = base_href.as_deref().unwrap_or(base_url);

        for (scope_prefix, scope_imports) in &self.scopes {
            let matches_scope = scope_prefix == base_serialized
                || (scope_prefix.ends_with('/') && base_serialized.starts_with(scope_prefix));
            if matches_scope
                && let Some(resolved) = resolve_imports_match(
                    specifier,
                    normalized_specifier,
                    as_url.as_ref(),
                    scope_imports,
                )?
            {
                return Ok(Some(resolved));
            }
        }
        resolve_imports_match(
            specifier,
            normalized_specifier,
            as_url.as_ref(),
            &self.imports,
        )
    }
}

/// Spec: WHATWG HTML §8.1.6.7 "resolve an imports match".
fn resolve_imports_match(
    raw_specifier: &str,
    normalized_specifier: &str,
    as_url: Option<&Url>,
    specifier_map: &[(String, Option<String>)],
) -> Result<Option<String>, String> {
    for (specifier_key, resolution_result) in specifier_map {
        if specifier_key == normalized_specifier {
            let Some(address) = resolution_result else {
                return Err(format!(
                    "module specifier '{raw_specifier}' was blocked by a null import map entry"
                ));
            };
            return Ok(Some(address.clone()));
        }
        if specifier_key.ends_with('/')
            && normalized_specifier.starts_with(specifier_key)
            && as_url.is_none_or(is_special_url)
        {
            let Some(address) = resolution_result else {
                return Err(format!(
                    "module specifier '{raw_specifier}' was blocked by a null import map entry"
                ));
            };
            let after_prefix = &normalized_specifier[specifier_key.len()..];
            let base = Url::parse(address).map_err(|err| {
                format!("invalid import map address '{address}' for '{raw_specifier}': {err}")
            })?;
            let resolved = Url::parse_with_base(after_prefix, Some(&base)).map_err(|err| {
                format!("cannot resolve module specifier '{raw_specifier}': {err}")
            })?;
            let href = resolved.href();
            if !href.starts_with(address.as_str()) {
                return Err(format!(
                    "module specifier '{raw_specifier}' backtracked above its import map prefix"
                ));
            }
            return Ok(Some(href));
        }
    }
    Ok(None)
}

/// Spec: WHATWG HTML §8.1.6.5 "sort and normalize a module specifier map".
fn sort_and_normalize_specifier_map(
    entries: Vec<(String, JsonValue)>,
    base_url: Option<&Url>,
) -> SpecifierMap {
    let mut normalized: BTreeMap<String, Option<String>> = BTreeMap::new();
    for (specifier_key, value) in entries {
        if specifier_key.is_empty() {
            continue;
        }
        let key = normalize_specifier_key(&specifier_key, base_url);
        let mapped = match value {
            JsonValue::Str(ref raw_address) => {
                resolve_url_like(raw_address, base_url).and_then(|url| {
                    let href = url.href();
                    if key.ends_with('/') && !href.ends_with('/') {
                        None
                    } else {
                        Some(href)
                    }
                })
            }
            _ => None,
        };
        normalized.insert(key, mapped);
    }
    let mut sorted: Vec<(String, Option<String>)> = normalized.into_iter().collect();
    sorted.sort_by(|(a, _), (b, _)| cmp_code_units_desc(a, b));
    sorted
}

/// Spec: WHATWG HTML §8.1.6.5 "sort and normalize scopes".
fn sort_and_normalize_scopes(
    entries: Vec<(String, JsonValue)>,
    base_url: Option<&Url>,
) -> Result<Vec<(String, SpecifierMap)>, String> {
    let mut normalized: BTreeMap<String, SpecifierMap> = BTreeMap::new();
    for (scope_prefix, potential_map) in entries {
        let JsonValue::Object(map_entries) = potential_map else {
            return Err("Import map scope value must be an object".to_owned());
        };
        let Ok(resolved_prefix) = Url::parse_with_base(&scope_prefix, base_url) else {
            continue;
        };
        let specifier_map = sort_and_normalize_specifier_map(map_entries, base_url);
        normalized.insert(resolved_prefix.href(), specifier_map);
    }
    let mut sorted: Vec<(String, SpecifierMap)> = normalized.into_iter().collect();
    sorted.sort_by(|(a, _), (b, _)| cmp_code_units_desc(a, b));
    Ok(sorted)
}

fn merge_specifier_map(target: &mut SpecifierMap, incoming: SpecifierMap) {
    for (key, value) in incoming {
        if !target.iter().any(|(existing, _)| *existing == key) {
            target.push((key, value));
        }
    }
    target.sort_by(|(a, _), (b, _)| cmp_code_units_desc(a, b));
}

/// Spec: WHATWG HTML §8.1.6.5 "normalize a specifier key".
fn normalize_specifier_key(specifier_key: &str, base_url: Option<&Url>) -> String {
    resolve_url_like(specifier_key, base_url)
        .map_or_else(|| specifier_key.to_owned(), |url| url.href())
}

/// Spec: WHATWG HTML §8.1.6.7 "resolve a URL-like module specifier".
pub(crate) fn resolve_url_like(specifier: &str, base_url: Option<&Url>) -> Option<Url> {
    if specifier.starts_with('/') || specifier.starts_with("./") || specifier.starts_with("../") {
        return base_url.and_then(|base| Url::parse_with_base(specifier, Some(base)).ok());
    }
    Url::parse(specifier).ok()
}

/// Spec: WHATWG URL §4.2 ("special scheme").
fn is_special_url(url: &Url) -> bool {
    matches!(
        url.scheme(),
        "ftp" | "file" | "http" | "https" | "ws" | "wss"
    )
}

/// Descending UTF-16 code-unit order (WHATWG HTML §8.1.6.5).
fn cmp_code_units_desc(a: &str, b: &str) -> Ordering {
    b.encode_utf16().cmp(a.encode_utf16())
}

/// Minimal RFC 8259 JSON AST for import map parsing without touching the GC heap.
enum JsonValue {
    Null,
    Bool,
    Number,
    Str(String),
    Array,
    Object(Vec<(String, JsonValue)>),
}

fn parse_json(input: &str) -> Result<JsonValue, String> {
    let mut parser = JsonReader {
        bytes: input.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let value = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err("Unexpected trailing characters in import map JSON".to_owned());
    }
    Ok(value)
}

struct JsonReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl JsonReader<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, String> {
        if depth > 64 {
            return Err("Import map JSON nesting too deep".to_owned());
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'"') => self.parse_string().map(JsonValue::Str),
            Some(b't') => self.expect_literal(b"true").map(|()| JsonValue::Bool),
            Some(b'f') => self.expect_literal(b"false").map(|()| JsonValue::Bool),
            Some(b'n') => self.expect_literal(b"null").map(|()| JsonValue::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_number().map(|()| JsonValue::Number),
            _ => Err("Invalid JSON token in import map".to_owned()),
        }
    }

    fn expect_literal(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err("Invalid JSON literal in import map".to_owned())
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // '{'
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err("Expected string key in import map JSON object".to_owned());
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err("Expected ':' in import map JSON object".to_owned());
            }
            self.pos += 1;
            let value = self.parse_value(depth)?;
            entries.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(entries));
                }
                _ => return Err("Expected ',' or '}' in import map JSON object".to_owned()),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // '['
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array);
        }
        loop {
            let _ = self.parse_value(depth)?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array);
                }
                _ => return Err("Expected ',' or ']' in import map JSON array".to_owned()),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.pos += 1; // '"'
        let mut out = String::new();
        while let Some(b) = self.peek() {
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b < 0x20 {
                return Err("Unescaped control character in import map JSON string".to_owned());
            }
            if b == b'\\' {
                self.pos += 1;
                let Some(esc) = self.peek() else {
                    return Err("Unterminated escape in import map JSON string".to_owned());
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                        {
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let combined = 0x10000
                                    + ((u32::from(code) - 0xD800) << 10)
                                    + (u32::from(low) - 0xDC00);
                                let ch = char::from_u32(combined).unwrap_or('\u{FFFD}');
                                out.push(ch);
                                continue;
                            }
                            out.push('\u{FFFD}');
                            out.push(char::from_u32(u32::from(low)).unwrap_or('\u{FFFD}'));
                        } else {
                            out.push(char::from_u32(u32::from(code)).unwrap_or('\u{FFFD}'));
                        }
                    }
                    _ => return Err("Invalid escape in import map JSON string".to_owned()),
                }
                continue;
            }
            let rest = std::str::from_utf8(&self.bytes[self.pos..])
                .map_err(|_| "Invalid UTF-8 in import map JSON string".to_owned())?;
            let Some(ch) = rest.chars().next() else {
                break;
            };
            out.push(ch);
            self.pos += ch.len_utf8();
        }
        Err("Unterminated string in import map JSON".to_owned())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let Some(slice) = self.bytes.get(self.pos..self.pos + 4) else {
            return Err("Truncated \\u escape in import map JSON".to_owned());
        };
        let text = std::str::from_utf8(slice)
            .map_err(|_| "Invalid \\u escape in import map JSON".to_owned())?;
        let value = u16::from_str_radix(text, 16)
            .map_err(|_| "Invalid hex digits in import map JSON".to_owned())?;
        self.pos += 4;
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<(), String> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err("Invalid number in import map JSON".to_owned()),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("Invalid fractional number in import map JSON".to_owned());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("Invalid exponent in import map JSON".to_owned());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        Ok(())
    }
}
