//! Document loads: the browser fetches, and never parses, what it navigates to.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ae_base::StoragePartitionId;
use ae_encoding::{decode_with_bom_sniffing, determine_character_encoding};
use ae_net::headers::Headers;
use ae_net::mime::MimeType;
use ae_net::partition::NetworkPartitionKey;
use ae_net::service::{LoadEvent, LoadId, NetworkService, RequestDescriptor, ResponseHead};
use ae_url::Url;

use crate::contract::{EmbedError, NavigationRequest};

/// Longest wait for the next event of a document load.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(30);
/// How often a waiting load looks at its [`Cancel`] flag.
const CANCEL_CHECK: Duration = Duration::from_millis(50);

/// One storage partition as its views and loaders share it.
#[derive(Debug)]
pub(crate) struct Partition {
    pub(crate) storage_id: StoragePartitionId,
    /// Network state this partition has created, for `clear_data`.
    keys: Mutex<Vec<NetworkPartitionKey>>,
}

impl Partition {
    pub(crate) const fn new(storage_id: StoragePartitionId) -> Self {
        Self {
            storage_id,
            keys: Mutex::new(Vec::new()),
        }
    }

    /// Network key of a top-level document at `url`.
    pub(crate) fn key_for(&self, url: &Url) -> Option<NetworkPartitionKey> {
        let key = NetworkPartitionKey::from_urls(self.storage_id, url, url)?;
        let mut keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        if !keys.contains(&key) {
            keys.push(key.clone());
        }
        Some(key)
    }

    /// Forgets the recorded keys and returns them.
    pub(crate) fn take_keys(&self) -> Vec<NetworkPartitionKey> {
        std::mem::take(&mut *self.keys.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Lets the view stop a load that runs on another thread.
#[derive(Debug, Default)]
pub(crate) struct Cancel(AtomicBool);

impl Cancel {
    pub(crate) fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// A document the network delivered.
#[derive(Debug)]
pub(crate) struct FetchedDocument {
    pub(crate) url: String,
    pub(crate) html: String,
}

fn failed(message: impl Into<String>) -> EmbedError {
    EmbedError::Response(message.into())
}

/// Fetches the document `req` names.
///
/// # Errors
/// Returns [`EmbedError`] when the URL, the network or the content type rules the
/// document out, and when `cancel` fires.
pub(crate) fn fetch_document(
    network: &NetworkService,
    partition: &Partition,
    req: &NavigationRequest,
    cancel: &Arc<Cancel>,
) -> Result<FetchedDocument, EmbedError> {
    if let Some(html) = &req.html_override {
        return Ok(FetchedDocument {
            url: req.url.clone(),
            html: html.clone(),
        });
    }
    let parsed = Url::parse(&req.url)
        .map_err(|err| failed(format!("invalid URL '{}': {err}", req.url)))?;
    match parsed.scheme() {
        "about" => Ok(FetchedDocument {
            url: req.url.clone(),
            html: "<!doctype html><html><head></head><body></body></html>".to_owned(),
        }),
        "data" => {
            let (content_type, bytes) =
                ae_url::data::parse_data_url_bytes(&req.url).map_err(failed)?;
            Ok(FetchedDocument {
                url: req.url.clone(),
                html: document_text(&bytes, &content_type, &req.url)?,
            })
        }
        "http" | "https" => fetch_http(network, partition, &parsed, req, cancel),
        other => Err(failed(format!("unsupported URL scheme '{other}'"))),
    }
}

fn fetch_http(
    network: &NetworkService,
    partition: &Partition,
    url: &Url,
    req: &NavigationRequest,
    cancel: &Arc<Cancel>,
) -> Result<FetchedDocument, EmbedError> {
    let key = partition
        .key_for(url)
        .ok_or_else(|| failed("URL lacks a tuple origin"))?;
    let mut desc = RequestDescriptor::get(&url.serialize(true), key);
    desc.headers = request_headers(req)?;
    desc.method.clone_from(&req.method);
    if let Some(body) = &req.body {
        desc.body.clone_from(body);
    }
    desc.is_top_level_navigation = true;
    let (id, events) = network
        .start(desc)
        .map_err(|err| failed(format!("network start: {err}")))?;
    let (head, body) = receive(network, id, &events, cancel)?;
    let content_type = head
        .headers
        .iter()
        .find(|(name, _)| name.as_str() == "content-type")
        .and_then(|(_, value)| value.as_str())
        .unwrap_or_default();
    let html = document_text(&body, content_type, &head.url)?;
    Ok(FetchedDocument {
        url: head.url,
        html,
    })
}

fn request_headers(req: &NavigationRequest) -> Result<Headers, EmbedError> {
    let mut headers = Headers::new();
    for (name, value) in &req.headers {
        headers
            .append_str(name, value)
            .map_err(|err| failed(format!("invalid header: {err}")))?;
    }
    if let Some(referrer) = &req.referrer {
        headers
            .append_str("referer", referrer)
            .map_err(|err| failed(format!("invalid referrer: {err}")))?;
    }
    Ok(headers)
}

fn receive(
    network: &NetworkService,
    id: LoadId,
    events: &std::sync::mpsc::Receiver<LoadEvent>,
    cancel: &Cancel,
) -> Result<(ResponseHead, Vec<u8>), EmbedError> {
    let mut response = None;
    let mut body = Vec::new();
    let mut last_event = Instant::now();
    loop {
        if cancel.is_cancelled() {
            let _ = network.cancel(id);
            return Err(failed("navigation stopped"));
        }
        let event = match events.recv_timeout(CANCEL_CHECK) {
            Ok(event) => event,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if last_event.elapsed() < NETWORK_TIMEOUT {
                    continue;
                }
                let _ = network.cancel(id);
                return Err(failed("the server took too long to respond"));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(failed("the network service stopped"));
            }
        };
        last_event = Instant::now();
        match event {
            LoadEvent::Redirect { .. } => {}
            LoadEvent::Head { head, .. } => response = Some(head),
            LoadEvent::Data { chunk, .. } => {
                if body.len().saturating_add(chunk.len()) > ae_ipc_schema::MAX_HTML_SHM_BYTES {
                    let _ = network.cancel(id);
                    return Err(failed("the document is larger than 32 MiB"));
                }
                body.extend_from_slice(&chunk);
                let _ = network.credit(id, chunk.len());
            }
            LoadEvent::End { .. } => {
                return response
                    .map(|head| (head, body))
                    .ok_or_else(|| failed("the response had no headers"));
            }
            LoadEvent::Failed { error, .. } => return Err(failed(error.to_string())),
        }
    }
}

/// Decodes `body` as the markup of a page.
///
/// Spec: WHATWG HTML §7.5.1 (loading a document, by type) and §13.2.3.2
/// (determining the character encoding).
fn document_text(body: &[u8], content_type: &str, url: &str) -> Result<String, EmbedError> {
    let mime = MimeType::parse(content_type);
    let essence = mime.as_ref().map(MimeType::essence).unwrap_or_default();
    let transport = mime.as_ref().and_then(MimeType::charset_encoding);
    let decision = determine_character_encoding(body, transport, None);
    let text = decode_with_bom_sniffing(body, decision.encoding).text;
    match essence.as_str() {
        // A response without a type is almost always a page.
        "text/html" | "application/xhtml+xml" | "" => Ok(text),
        "text/plain" => {
            let escaped = text.replace('&', "&amp;").replace('<', "&lt;");
            Ok(format!(
                "<!doctype html><html><head></head><body>\
                 <pre style=\"word-wrap:break-word;white-space:pre-wrap\">\n{escaped}</pre></body></html>"
            ))
        }
        other => Err(failed(format!("cannot show {other} content at {url}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::document_text;

    #[test]
    fn plain_text_is_shown_and_not_parsed() -> Result<(), String> {
        let shown = document_text(b"a < b & c", "text/plain", "https://a.test/x")
            .map_err(|err| err.to_string())?;
        assert!(shown.contains("a &lt; b &amp; c"), "{shown}");
        Ok(())
    }

    #[test]
    fn the_transport_charset_decodes_the_document() -> Result<(), String> {
        let text = document_text(b"caf\xe9", "text/html; charset=windows-1252", "https://a.test/")
            .map_err(|err| err.to_string())?;
        assert_eq!(text, "caf\u{e9}");
        assert!(document_text(b"\x00", "application/zip", "https://a.test/z").is_err());
        Ok(())
    }
}
