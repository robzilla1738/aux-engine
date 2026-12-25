//! Opaque-response blocking: what of another origin a `no-cors` request may be
//! handed. It is an allow list. Style sheets, scripts, SVG, and images, audio
//! and video recognised by their bytes pass; everything else stays behind.
//!
//! The decision is staged so that a response is never held longer than it
//! takes: the head, then the first [`SNIFF_BYTES`]. Nothing past them is read to
//! decide, and nothing is parsed as a script. Where the proposal parses the
//! whole body, this looks for the signs of a document or data in its first
//! bytes, which is the confirmation sniffing Chrome ships.
//!
//! Spec: the opaque-response blocking algorithm proposed for WHATWG Fetch
//! (`annevk/orb`), and MIME Sniffing §6 for the byte patterns.

use crate::headers::Headers;
use crate::mime::{MimeType, is_javascript_mime_type};

/// Bytes the sniffing step waits for.
pub const SNIFF_BYTES: usize = 1024;

/// What the response head already settles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadVerdict {
    /// Hand the response over.
    Allow,
    /// A network error, without reading the body.
    Block,
    /// The first bytes decide.
    Sniff,
}

/// What the first bytes settle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartVerdict {
    /// Hand the response over.
    Allow,
    /// Hand it over: it is audio or video, so its later ranges may follow.
    Media,
    /// A network error.
    Block,
}

/// The parts of a response head the algorithm reads.
#[derive(Debug, Clone)]
pub struct OpaqueResponse {
    status: u16,
    mime: Option<MimeType>,
    nosniff: bool,
    /// First byte position of `Content-Range`, when it names one.
    range_start: Option<u64>,
}

impl OpaqueResponse {
    /// Reads the head of a response.
    #[must_use]
    pub fn new(status: u16, headers: &Headers) -> Self {
        // Spec: Fetch §2.2.2 (extract a MIME type): the last value that parses.
        let mime = headers
            .get_all("content-type")
            .into_iter()
            .filter_map(|value| value.as_str())
            .flat_map(|value| value.split(','))
            .filter_map(MimeType::parse)
            .rfind(|mime| mime.essence() != "*/*");
        let nosniff = headers
            .get("x-content-type-options")
            .and_then(|value| value.as_str())
            .and_then(|value| value.split(',').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("nosniff"));
        let range_start = headers
            .get("content-range")
            .and_then(|value| value.as_str())
            .and_then(|value| value.trim().strip_prefix("bytes "))
            .and_then(|range| range.split_once('-'))
            .and_then(|(first, _)| first.trim().parse().ok());
        Self {
            status,
            mime,
            nosniff,
            range_start,
        }
    }

    /// Steps that need no body.
    #[must_use]
    pub fn on_head(&self) -> HeadVerdict {
        let Some(mime) = &self.mime else {
            return HeadVerdict::Sniff;
        };
        let essence = mime.essence();
        if is_javascript_mime_type(&mime.type_name, &mime.subtype)
            || matches!(essence.as_str(), "text/css" | "image/svg+xml")
        {
            return HeadVerdict::Allow;
        }
        let blocklisted = is_blocklisted(&essence);
        if is_never_sniffed(&essence)
            || (self.status == 206 && blocklisted)
            || (self.nosniff && (blocklisted || essence == "text/plain"))
        {
            return HeadVerdict::Block;
        }
        HeadVerdict::Sniff
    }

    /// Steps that need the first bytes: at most [`SNIFF_BYTES`] of them, and
    /// `complete` when they are the whole body. `continues_media` says that
    /// this URL was already handed over as audio or video, which the caller has
    /// to know from its own records and never from the requester.
    #[must_use]
    pub fn on_start(&self, bytes: &[u8], complete: bool, continues_media: bool) -> StartVerdict {
        if continues_media {
            return StartVerdict::Media;
        }
        // A range that does not start at the beginning has nothing to sniff.
        if self.status == 206 && self.range_start != Some(0) {
            return StartVerdict::Block;
        }
        let ok = (200..300).contains(&self.status);
        if ok && is_audio_or_video(bytes) {
            return StartVerdict::Media;
        }
        if self.status == 206 {
            return StartVerdict::Block;
        }
        if ae_codec::is_image_signature(bytes) {
            return StartVerdict::Allow;
        }
        if self.nosniff || !ok {
            return StartVerdict::Block;
        }
        match &self.mime {
            None => StartVerdict::Allow,
            Some(mime) if matches!(mime.type_name.as_str(), "audio" | "image" | "video") => {
                StartVerdict::Block
            }
            Some(_) if is_data(bytes, complete) => StartVerdict::Block,
            Some(_) => StartVerdict::Allow,
        }
    }
}

/// Prefixes servers put before JSON so that it cannot run as a script.
const SCRIPT_BREAKERS: [&[u8]; 5] = [b")]}'", b"{}&&", b"{} &&", b"for(;;);", b"while(1);"];

/// Whether the first bytes of a body show a document or data: markup, a JSON
/// object, a JSON guard prefix, or, for a body this short, any JSON value. No
/// script starts with a tag, or with a quoted key and its colon.
fn is_data(start: &[u8], complete: bool) -> bool {
    let text = start
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(start)
        .trim_ascii_start();
    let code = after_markup_comments(text);
    // A comment still open is also how a script may begin.
    let markup = code.starts_with(b"<") && !code.starts_with(b"<!--");
    let object = text
        .strip_prefix(b"{")
        .and_then(|rest| json_member_name(rest.trim_ascii_start()))
        .is_some();
    markup
        || object
        || SCRIPT_BREAKERS
            .iter()
            .any(|breaker| code.starts_with(breaker))
        || (complete && is_json(text))
}

/// `text` past any leading `<!-- -->` comments and white space.
fn after_markup_comments(mut text: &[u8]) -> &[u8] {
    while let Some(comment) = text.strip_prefix(b"<!--") {
        let Some(end) = comment.windows(3).position(|window| window == b"-->") else {
            break;
        };
        text = comment[end + 3..].trim_ascii_start();
    }
    text
}

/// HTML, JSON and XML MIME types.
fn is_blocklisted(essence: &str) -> bool {
    matches!(
        essence,
        "text/html" | "text/xml" | "application/xml" | "application/json" | "text/json"
    ) || essence.ends_with("+json")
        || essence.ends_with("+xml")
}

/// Types that are never anything a `no-cors` element can use.
fn is_never_sniffed(essence: &str) -> bool {
    matches!(
        essence,
        "application/dash+xml"
            | "application/gzip"
            | "application/msexcel"
            | "application/mspowerpoint"
            | "application/msword"
            | "application/msword-template"
            | "application/pdf"
            | "application/vnd.apple.mpegurl"
            | "application/vnd.ces-quickpoint"
            | "application/vnd.ces-quicksheet"
            | "application/vnd.ces-quickword"
            | "application/vnd.ms-excel"
            | "application/vnd.ms-excel.sheet.macroenabled.12"
            | "application/vnd.ms-powerpoint"
            | "application/vnd.ms-powerpoint.presentation.macroenabled.12"
            | "application/vnd.ms-word"
            | "application/vnd.ms-word.document.12"
            | "application/vnd.ms-word.document.macroenabled.12"
            | "application/vnd.msword"
            | "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            | "application/vnd.openxmlformats-officedocument.presentationml.template"
            | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            | "application/vnd.openxmlformats-officedocument.spreadsheetml.template"
            | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            | "application/vnd.openxmlformats-officedocument.wordprocessingml.template"
            | "application/vnd.presentation-openxml"
            | "application/vnd.presentation-openxmlm"
            | "application/vnd.spreadsheet-openxml"
            | "application/vnd.wordprocessing-openxml"
            | "application/x-gzip"
            | "application/x-protobuf"
            | "application/x-protobuffer"
            | "application/zip"
            | "audio/mpegurl"
            | "multipart/byteranges"
            | "multipart/signed"
            | "text/event-stream"
            | "text/csv"
            | "text/vtt"
    )
}

/// Spec: MIME Sniffing §6.2 (audio or video type pattern matching), and FLAC,
/// which this engine also plays.
fn is_audio_or_video(bytes: &[u8]) -> bool {
    let riff = |form: &[u8; 4], kind: &[u8; 4]| {
        bytes.starts_with(form) && bytes.get(8..12) == Some(kind.as_slice())
    };
    riff(b"FORM", b"AIFF")
        || riff(b"RIFF", b"AVI ")
        || riff(b"RIFF", b"WAVE")
        || [&b".snd"[..], b"ID3", b"OggS\0", b"MThd\0\0\0\x06", b"fLaC"]
            .iter()
            .any(|magic| bytes.starts_with(magic))
        || is_mp4(bytes)
        || is_webm(bytes)
        || is_mp3(bytes)
}

/// Spec: MIME Sniffing §6.2.1.
fn is_mp4(bytes: &[u8]) -> bool {
    let Some(size) = bytes.first_chunk::<4>() else {
        return false;
    };
    let size = u32::from_be_bytes(*size) as usize;
    if !size.is_multiple_of(4) || bytes.len() < size || bytes.get(4..8) != Some(b"ftyp".as_slice())
    {
        return false;
    }
    // The major brand, then the compatible brands past the minor version.
    std::iter::once(8)
        .chain((16..size).step_by(4))
        .any(|at| bytes.get(at..at + 3) == Some(b"mp4".as_slice()))
}

/// Spec: MIME Sniffing §6.2.2: an EBML header naming the `webm` document type.
fn is_webm(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
        && bytes[4..bytes.len().min(64)]
            .windows(4)
            .any(|window| window == b"webm")
}

/// Spec: MIME Sniffing §6.2.3: two MPEG audio layer III frames in a row.
fn is_mp3(bytes: &[u8]) -> bool {
    mp3_frame_length(bytes)
        .and_then(|length| bytes.get(length..))
        .is_some_and(|next| mp3_frame_length(next).is_some())
}

fn mp3_frame_length(bytes: &[u8]) -> Option<usize> {
    let [sync, id, rates, _] = *bytes.first_chunk::<4>()?;
    let version = (id >> 3) & 3;
    let bitrate = usize::from(rates >> 4).checked_sub(1)?;
    let frequency = usize::from((rates >> 2) & 3);
    // Sync word, a defined MPEG version, and layer III.
    if sync != 0xFF || id & 0xE0 != 0xE0 || version == 1 || (id >> 1) & 3 != 1 {
        return None;
    }
    let (kbps, hertz, slots): ([usize; 14], [usize; 3], usize) = match version {
        3 => (
            [
                32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
            ],
            [44_100, 48_000, 32_000],
            144,
        ),
        _ => (
            [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
            if version == 2 {
                [22_050, 24_000, 16_000]
            } else {
                [11_025, 12_000, 8_000]
            },
            72,
        ),
    };
    let padding = usize::from((rates >> 1) & 1);
    Some(slots * kbps.get(bitrate)? * 1000 / hertz.get(frequency)? + padding)
}

/// Whether `text` is one JSON value. Iterative, so depth costs no stack.
///
/// Spec: RFC 8259.
fn is_json(text: &[u8]) -> bool {
    let mut rest = text.trim_ascii_start();
    let mut open = Vec::new();
    loop {
        // A value starts here.
        match rest.first() {
            Some(b'{') => {
                rest = rest[1..].trim_ascii_start();
                if let Some(after) = rest.strip_prefix(b"}") {
                    rest = after;
                } else {
                    let Some(after) = json_member_name(rest) else {
                        return false;
                    };
                    open.push(b'}');
                    rest = after;
                    continue;
                }
            }
            Some(b'[') => {
                rest = rest[1..].trim_ascii_start();
                if let Some(after) = rest.strip_prefix(b"]") {
                    rest = after;
                } else {
                    open.push(b']');
                    continue;
                }
            }
            _ => match json_scalar(rest) {
                Some(after) => rest = after,
                None => return false,
            },
        }
        // It ended: close what it completes, up to the next element.
        loop {
            rest = rest.trim_ascii_start();
            let Some(&close) = open.last() else {
                return rest.is_empty();
            };
            match rest.first() {
                Some(&byte) if byte == close => {
                    open.pop();
                    rest = &rest[1..];
                }
                Some(b',') => {
                    rest = rest[1..].trim_ascii_start();
                    if close == b'}' {
                        let Some(after) = json_member_name(rest) else {
                            return false;
                        };
                        rest = after;
                    }
                    break;
                }
                _ => return false,
            }
        }
    }
}

/// A member name and its colon, up to the value.
fn json_member_name(text: &[u8]) -> Option<&[u8]> {
    let after = json_string(text)?.trim_ascii_start();
    Some(after.strip_prefix(b":")?.trim_ascii_start())
}

fn json_string(text: &[u8]) -> Option<&[u8]> {
    let mut rest = text.strip_prefix(b"\"")?;
    loop {
        match *rest.first()? {
            b'"' => return Some(&rest[1..]),
            b'\\' => rest = rest.get(2..)?,
            0..=0x1F => return None,
            _ => rest = &rest[1..],
        }
    }
}

fn json_scalar(text: &[u8]) -> Option<&[u8]> {
    if text.starts_with(b"\"") {
        return json_string(text);
    }
    if let Some(rest) = [&b"true"[..], b"false", b"null"]
        .iter()
        .find_map(|word| text.strip_prefix(*word))
    {
        return Some(rest);
    }
    let digits = |text: &[u8]| text.iter().take_while(|byte| byte.is_ascii_digit()).count();
    let mut rest = text.strip_prefix(b"-").unwrap_or(text);
    let whole = digits(rest);
    if whole == 0 || (whole > 1 && rest[0] == b'0') {
        return None;
    }
    rest = &rest[whole..];
    if let Some(fraction) = rest.strip_prefix(b".") {
        let count = digits(fraction);
        (count > 0).then_some(())?;
        rest = &fraction[count..];
    }
    if let Some(exponent) = rest.strip_prefix(b"e").or_else(|| rest.strip_prefix(b"E")) {
        let exponent = exponent
            .strip_prefix(b"+")
            .or_else(|| exponent.strip_prefix(b"-"))
            .unwrap_or(exponent);
        let count = digits(exponent);
        (count > 0).then_some(())?;
        rest = &exponent[count..];
    }
    Some(rest)
}

#[cfg(test)]
mod tests {
    use super::{HeadVerdict, OpaqueResponse, StartVerdict, is_json};
    use crate::headers::{HeaderError, Headers};

    fn response(status: u16, headers: &[(&str, &str)]) -> Result<OpaqueResponse, HeaderError> {
        let mut map = Headers::new();
        for (name, value) in headers {
            map.append_str(name, value)?;
        }
        Ok(OpaqueResponse::new(status, &map))
    }

    fn typed(mime: &str) -> Result<OpaqueResponse, HeaderError> {
        response(200, &[("content-type", mime)])
    }

    #[test]
    fn style_sheets_scripts_and_svg_pass_on_their_type() -> Result<(), HeaderError> {
        for mime in [
            "text/css",
            "text/javascript; charset=utf-8",
            "application/javascript",
            "image/svg+xml",
        ] {
            assert_eq!(typed(mime)?.on_head(), HeadVerdict::Allow, "{mime}");
        }
        Ok(())
    }

    #[test]
    fn documents_archives_and_streams_are_never_read() -> Result<(), HeaderError> {
        for mime in [
            "application/pdf",
            "application/zip",
            "text/csv",
            "text/event-stream",
        ] {
            assert_eq!(typed(mime)?.on_head(), HeadVerdict::Block, "{mime}");
        }
        let nosniff = ("x-content-type-options", "nosniff");
        for mime in [
            "text/html",
            "application/json",
            "application/ld+json",
            "text/plain",
        ] {
            let strict = response(200, &[("content-type", mime), nosniff])?;
            assert_eq!(strict.on_head(), HeadVerdict::Block, "{mime}");
            let partial = response(206, &[("content-type", mime)])?;
            if mime != "text/plain" {
                assert_eq!(partial.on_head(), HeadVerdict::Block, "{mime}");
            }
        }
        Ok(())
    }

    #[test]
    fn media_and_images_pass_on_their_bytes_whatever_they_are_called() -> Result<(), HeaderError> {
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
        let mp4 = b"\0\0\0\x18ftypisom\0\0\0\0isommp41";
        let mut mp3 = vec![0xFF, 0xFB, 0x90, 0x00];
        mp3.resize(417, 0);
        mp3.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        for mime in ["image/png", "application/octet-stream", "text/html"] {
            assert_eq!(
                typed(mime)?.on_start(png, false, false),
                StartVerdict::Allow
            );
            for media in [&mp4[..], b"OggS\0rest", b"RIFF\0\0\0\0WAVEfmt ", &mp3] {
                assert_eq!(
                    typed(mime)?.on_start(media, false, false),
                    StartVerdict::Media
                );
            }
        }
        // Called an image and not recognised as one.
        assert_eq!(
            typed("image/png")?.on_start(b"secret", false, false),
            StartVerdict::Block
        );
        Ok(())
    }

    #[test]
    fn ranges_pass_only_from_the_start_or_as_known_media() -> Result<(), HeaderError> {
        let middle = response(206, &[("content-range", "bytes 100-200/300")])?;
        assert_eq!(
            middle.on_start(b"OggS\0", false, false),
            StartVerdict::Block
        );
        assert_eq!(
            middle.on_start(b"anything", false, true),
            StartVerdict::Media
        );
        let first = response(206, &[("content-range", "bytes 0-200/300")])?;
        assert_eq!(first.on_start(b"OggS\0", false, false), StartVerdict::Media);
        assert_eq!(first.on_start(b"secret", false, false), StartVerdict::Block);
        Ok(())
    }

    #[test]
    fn what_is_left_passes_unless_its_start_shows_a_document() -> Result<(), HeaderError> {
        let text = typed("text/plain")?;
        let failed = response(404, &[("content-type", "text/plain")])?;
        assert_eq!(
            failed.on_start(b"var a = 1;", true, false),
            StartVerdict::Block
        );
        for script in [
            &b"var a = 1;"[..],
            b"\xEF\xBB\xBFcallback({\"a\": 1});",
            b"{ a: 1 }",
            b"<!--\nvar a;\n//-->",
            b"<!-- old --> var a;",
            b"",
        ] {
            assert_eq!(
                text.on_start(script, true, false),
                StartVerdict::Allow,
                "{}",
                String::from_utf8_lossy(script)
            );
        }
        // These show themselves whether or not the rest is there.
        for start in [
            &b"<!doctype html><p>secret</p>"[..],
            b" <!-- a --> <html>",
            b"<?xml version=\"1.0\"?>",
            b"{\"secret\": [1, -2.5e3, true, null, \"x\\\"\"]}",
            b"\xEF\xBB\xBF { \"secret\" :",
            b")]}'\n[1]",
            b"for(;;);{}",
        ] {
            for complete in [false, true] {
                assert_eq!(
                    text.on_start(start, complete, false),
                    StartVerdict::Block,
                    "{}",
                    String::from_utf8_lossy(start)
                );
            }
        }
        // These are data only if nothing follows them.
        for value in [&b" [1, 2, []] "[..], b"\"secret\""] {
            assert_eq!(text.on_start(value, true, false), StartVerdict::Block);
            assert_eq!(text.on_start(value, false, false), StartVerdict::Allow);
        }
        assert!(!is_json(b"[1,]"));
        assert!(!is_json(b"01"));
        let deep = [vec![b'['; 100_000], vec![b']'; 100_000]].concat();
        assert!(is_json(&deep));
        Ok(())
    }
}
