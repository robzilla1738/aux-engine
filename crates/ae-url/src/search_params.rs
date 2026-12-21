//! WHATWG `application/x-www-form-urlencoded` and `URLSearchParams`.
//!
//! Spec: WHATWG URL §5 (`application/x-www-form-urlencoded`) & §6.2 (`URLSearchParams`).

use std::fmt;

use crate::percent::{form_urlencoded_encode_bytes, percent_decode_bytes};

/// Order-preserving query parameter list implementing WHATWG `URLSearchParams`.
///
/// Spec: WHATWG URL §6.2 (`URLSearchParams` class).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UrlSearchParams {
    entries: Vec<(String, String)>,
}

impl UrlSearchParams {
    /// Creates an empty `UrlSearchParams`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Parses an `application/x-www-form-urlencoded` string (stripping an optional leading `?`).
    ///
    /// This is the constructor-style entry point: `new URLSearchParams("?a=b")`
    /// removes one leading `?` before invoking the parser, while a second `?`
    /// remains data (`"??a=b"` parses to the name `"?a"`).
    ///
    /// Spec: WHATWG URL §6.2 (`URLSearchParams` constructor) and §5.1
    /// (`application/x-www-form-urlencoded` parser).
    #[must_use]
    pub fn parse(input: &str) -> Self {
        let stripped = input.strip_prefix('?').unwrap_or(input);
        Self::parse_bytes(stripped.as_bytes())
    }

    /// Parses a URL's raw query string without removing a leading `?`.
    ///
    /// `URL.prototype.searchParams` parses the URL's query directly, so a URL
    /// like `https://example/? ?a=b` (query `"?a=b"`) yields the name `"?a"`.
    /// Removing the leading `?` here would lose that code point.
    ///
    /// Spec: WHATWG URL §6.2 (`URL.searchParams` getter) and §5.1
    /// (`application/x-www-form-urlencoded` parser).
    #[must_use]
    pub fn parse_query(query: &str) -> Self {
        Self::parse_bytes(query.as_bytes())
    }

    /// Parses raw `application/x-www-form-urlencoded` bytes.
    ///
    /// Spec: WHATWG URL §5.1.
    #[must_use]
    pub fn parse_bytes(bytes: &[u8]) -> Self {
        let mut entries = Vec::new();
        for sequence in bytes.split(|&b| b == b'&') {
            if sequence.is_empty() {
                continue;
            }
            let (raw_name, raw_value) = match sequence.iter().position(|&b| b == b'=') {
                Some(eq) => (&sequence[..eq], &sequence[eq + 1..]),
                None => (sequence, &[][..]),
            };
            let name = decode_form_component(raw_name);
            let value = decode_form_component(raw_value);
            entries.push((name, value));
        }
        Self { entries }
    }

    /// Serializes all pairs per WHATWG URL §5.1 (`application/x-www-form-urlencoded` serializer).
    ///
    /// Spec: WHATWG URL §5.1.
    #[must_use]
    pub fn serialize(&self) -> String {
        let mut out = String::new();
        for (idx, (name, value)) in self.entries.iter().enumerate() {
            if idx > 0 {
                out.push('&');
            }
            out.push_str(&form_urlencoded_encode_bytes(name.as_bytes()));
            out.push('=');
            out.push_str(&form_urlencoded_encode_bytes(value.as_bytes()));
        }
        out
    }

    /// Appends a `(name, value)` pair.
    ///
    /// Spec: WHATWG URL §6.2 (`append(name, value)`).
    pub fn append(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.entries.push((name.into(), value.into()));
    }

    /// Removes all pairs matching `name`, or only those matching `(name, value)` if `value` is `Some`.
    ///
    /// Spec: WHATWG URL §6.2 (`delete(name, value)`).
    pub fn delete(&mut self, name: &str, value: Option<&str>) {
        self.entries.retain(|(k, v)| match value {
            Some(target) => !(k == name && v == target),
            None => k != name,
        });
    }

    /// Returns the first value associated with `name`.
    ///
    /// Spec: WHATWG URL §6.2 (`get(name)`).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// Returns all values associated with `name` in insertion order.
    ///
    /// Spec: WHATWG URL §6.2 (`getAll(name)`).
    #[must_use]
    pub fn get_all(&self, name: &str) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    /// Returns `true` if a pair matching `name` (and `value` when `Some`) exists.
    ///
    /// Spec: WHATWG URL §6.2 (`has(name, value)`).
    #[must_use]
    pub fn has(&self, name: &str, value: Option<&str>) -> bool {
        self.entries.iter().any(|(k, v)| match value {
            Some(target) => k == name && v == target,
            None => k == name,
        })
    }

    /// Replaces the first entry matching `name` with `value` and removes subsequent duplicates,
    /// or appends `(name, value)` if `name` is absent.
    ///
    /// Spec: WHATWG URL §6.2 (`set(name, value)`).
    pub fn set(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        let value = value.into();
        let mut found = false;
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].0 == name {
                if found {
                    self.entries.remove(i);
                } else {
                    self.entries[i].1.clone_from(&value);
                    found = true;
                    i += 1;
                }
            } else {
                i += 1;
            }
        }
        if !found {
            self.entries.push((name, value));
        }
    }

    /// Stably sorts all entries by name in UTF-16 code-unit order.
    ///
    /// Spec: WHATWG URL §6.2 (`sort()`).
    pub fn sort(&mut self) {
        self.entries
            .sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
    }

    /// Number of parameter entries.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if there are no entries.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterates over `(name, value)` pairs in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

impl fmt::Display for UrlSearchParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.serialize())
    }
}

fn decode_form_component(bytes: &[u8]) -> String {
    let replaced: Vec<u8> = bytes
        .iter()
        .map(|&b| if b == b'+' { b' ' } else { b })
        .collect();
    String::from_utf8_lossy(&percent_decode_bytes(&replaced)).into_owned()
}
