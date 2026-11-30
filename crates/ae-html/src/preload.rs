//! Speculative preload scanning for HTML resources.
//!
//! Spec: WHATWG HTML §13.2.7 (speculative parsing) and resource-fetching element definitions.

use crate::tokenizer::{TagToken, Token, Tokenizer};

/// The kind of subresource discovered by the speculative scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreloadKind {
    Script,
    Style,
    Image,
    Media,
    Font,
    Fetch,
    Document,
    Module,
    Other,
}

/// A speculative resource reference. URLs are scanner outputs, not yet resolved or fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preload {
    pub kind: PreloadKind,
    pub url: String,
    pub element: String,
    pub as_destination: Option<String>,
    pub crossorigin: Option<String>,
    pub integrity: Option<String>,
    pub referrerpolicy: Option<String>,
}

fn attr<'a>(tag: &'a TagToken, name: &str) -> Option<&'a str> {
    tag.attrs
        .iter()
        .find(|attr| attr.name == name)
        .map(|attr| attr.value.as_str())
}

fn preload_for(tag: &TagToken) -> Vec<(PreloadKind, String)> {
    let mut out = Vec::new();
    let push = |out: &mut Vec<(PreloadKind, String)>, kind, value: Option<&str>| {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            out.push((kind, value.to_owned()));
        }
    };
    match tag.name.as_str() {
        "script" => push(&mut out, PreloadKind::Script, attr(tag, "src")),
        "img" | "input" => {
            push(&mut out, PreloadKind::Image, attr(tag, "src"));
            push(
                &mut out,
                PreloadKind::Image,
                attr(tag, "srcset")
                    .and_then(|s| s.split(',').next())
                    .and_then(|s| s.split_whitespace().next()),
            );
        }
        "link" => {
            let rel = attr(tag, "rel").unwrap_or("").to_ascii_lowercase();
            let kind = if rel.split_ascii_whitespace().any(|x| x == "stylesheet") {
                PreloadKind::Style
            } else if rel.split_ascii_whitespace().any(|x| x == "modulepreload") {
                PreloadKind::Module
            } else if rel
                .split_ascii_whitespace()
                .any(|x| x == "preload" || x == "icon" || x == "apple-touch-icon")
            {
                match attr(tag, "as") {
                    Some("font") => PreloadKind::Font,
                    Some("image") => PreloadKind::Image,
                    Some("script") => PreloadKind::Script,
                    Some("style") => PreloadKind::Style,
                    Some("fetch") => PreloadKind::Fetch,
                    _ => PreloadKind::Other,
                }
            } else {
                PreloadKind::Other
            };
            if kind != PreloadKind::Other
                || rel
                    .split_ascii_whitespace()
                    .any(|x| matches!(x, "preload" | "icon" | "apple-touch-icon"))
            {
                push(&mut out, kind, attr(tag, "href"));
            }
        }
        "source" => {
            push(&mut out, PreloadKind::Media, attr(tag, "src"));
            push(
                &mut out,
                PreloadKind::Media,
                attr(tag, "srcset")
                    .and_then(|s| s.split(',').next())
                    .and_then(|s| s.split_whitespace().next()),
            );
        }
        "video" => {
            push(&mut out, PreloadKind::Media, attr(tag, "src"));
            push(&mut out, PreloadKind::Image, attr(tag, "poster"));
        }
        "audio" | "track" => push(&mut out, PreloadKind::Media, attr(tag, "src")),
        "embed" | "iframe" | "frame" => push(&mut out, PreloadKind::Document, attr(tag, "src")),
        "object" => push(&mut out, PreloadKind::Document, attr(tag, "data")),
        _ => {}
    }
    out
}

/// Scans a complete HTML input and returns resource references in token order.
///
/// This scanner is intentionally side-effect free: it neither resolves nor fetches URLs.
#[must_use]
pub fn scan_preloads(input: &str) -> Vec<Preload> {
    let mut tokenizer = Tokenizer::new(input);
    let mut out = Vec::new();
    loop {
        match tokenizer.next_token() {
            Token::Tag(tag) if !tag.is_end_tag => {
                for (kind, url) in preload_for(&tag) {
                    out.push(Preload {
                        kind,
                        url,
                        element: tag.name.clone(),
                        as_destination: attr(&tag, "as").map(str::to_owned),
                        crossorigin: attr(&tag, "crossorigin").map(str::to_owned),
                        integrity: attr(&tag, "integrity").map(str::to_owned),
                        referrerpolicy: attr(&tag, "referrerpolicy").map(str::to_owned),
                    });
                }
            }
            Token::Eof => break,
            _ => {}
        }
    }
    out
}
