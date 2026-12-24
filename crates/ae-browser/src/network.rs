//! Document loads. The browser fetches, and never parses, what it navigates to,
//! through the same fetch the shells use ([`ae_page`]).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, PoisonError};

use ae_net::address::AddressSpace;
use ae_net::navigation::NavigationFailure;
use ae_page::load::net_loader::{
    DocumentRequest, NetworkPolicy, NetworkProfile, fetch_navigation, plain_text_document,
};
use ae_url::{Origin, Url};

use crate::callbacks::Callbacks;
use crate::contract::{
    AuthChallenge, AuthDecision, DownloadDecision, DownloadRequest, EmbedError, NavigationRequest,
};

/// A document to give to a renderer.
#[derive(Debug)]
pub(crate) struct FetchedDocument {
    pub(crate) url: String,
    pub(crate) html: String,
    /// `Content-Security-Policy` header values joined with commas.
    pub(crate) policy: String,
    /// Where the server that sent it is; `None` when no server was asked.
    pub(crate) address_space: Option<AddressSpace>,
}

fn failed(message: impl Into<String>) -> EmbedError {
    EmbedError::Response(message.into())
}

/// Fetches the document `req` names.
///
/// # Errors
/// Returns [`EmbedError`] when the URL, the network or the response rules the
/// document out, and when `cancel` is set.
pub(crate) fn fetch_document(
    profile: &NetworkProfile,
    req: &NavigationRequest,
    cancel: &AtomicBool,
    callbacks: &Callbacks,
) -> Result<FetchedDocument, EmbedError> {
    let inline = |html: String| {
        Ok(FetchedDocument {
            url: req.url.clone(),
            html,
            policy: String::new(),
            address_space: None,
        })
    };
    if let Some(html) = &req.html_override {
        return inline(html.clone());
    }
    let parsed =
        Url::parse(&req.url).map_err(|err| failed(format!("invalid URL '{}': {err}", req.url)))?;
    match parsed.scheme() {
        "about" => inline("<!doctype html><html><head></head><body></body></html>".to_owned()),
        "data" => inline(data_document(&req.url)?),
        "http" | "https" => fetch_http(profile, req, cancel, callbacks),
        other => Err(failed(format!("unsupported URL scheme '{other}'"))),
    }
}

fn fetch_http(
    profile: &NetworkProfile,
    req: &NavigationRequest,
    cancel: &AtomicBool,
    callbacks: &Callbacks,
) -> Result<FetchedDocument, EmbedError> {
    let mut headers = req.headers.clone();
    if let Some(referrer) = &req.referrer {
        headers.push(("referer".to_owned(), referrer.clone()));
    }
    let request = DocumentRequest {
        url: &req.url,
        method: &req.method,
        headers: &headers,
        body: req.body.as_deref().unwrap_or_default(),
        budget: NetworkPolicy::default().document_timeout,
        cancel: Some(cancel),
        max_bytes: ae_ipc_schema::MAX_HTML_SHM_BYTES,
        show_error_pages: true,
        show_text: true,
    };
    let document = match fetch_navigation(profile, &request) {
        Ok(document) => document,
        Err(NavigationFailure::HttpErrorStatus {
            url,
            status: 401,
            auth_realm: Some(realm),
            ..
        }) => {
            let origin = Url::parse(&url)
                .map_or_else(|_| req.url.clone(), |parsed| parsed.origin().serialize());
            let challenge = AuthChallenge { origin, realm };
            return Err(match callbacks.auth(challenge) {
                AuthDecision::Cancel => {
                    failed(format!("HTTP authentication was cancelled for {url}"))
                }
                AuthDecision::Provide { .. } => failed(
                    "sending HTTP authentication credentials is not implemented yet (NET-13)",
                ),
            });
        }
        Err(NavigationFailure::Download {
            url,
            suggested_name,
        }) => {
            let decision = callbacks.download(DownloadRequest {
                url: url.clone(),
                suggested_name,
            });
            return Err(match decision {
                DownloadDecision::Accept => {
                    failed(format!("saving {url} is not implemented yet (NET-18)"))
                }
                DownloadDecision::Discard => {
                    failed(format!("download of {url} was discarded (NET-18)"))
                }
            });
        }
        Err(failure) => {
            return Err(failed(format!(
                "{}: {}",
                failure.user_heading(),
                failure.detail_message()
            )));
        }
    };
    Ok(FetchedDocument {
        url: document.final_url,
        html: document.html,
        policy: document.content_security_policy,
        address_space: document.address_space,
    })
}

/// The markup of a `data:` document.
///
/// Spec: RFC 2397 and WHATWG HTML §7.5 (loading a document, by type).
fn data_document(url: &str) -> Result<String, EmbedError> {
    let (content_type, bytes) = ae_url::data::parse_data_url_bytes(url).map_err(failed)?;
    let mime = ae_net::mime::MimeType::parse(&content_type);
    let charset = mime
        .as_ref()
        .and_then(ae_net::mime::MimeType::charset_encoding);
    let decision = ae_encoding::determine_character_encoding(&bytes, charset, None);
    let text = ae_encoding::decode_with_bom_sniffing(&bytes, decision.encoding).text;
    match mime.map(|mime| mime.essence()).as_deref() {
        Some("text/html" | "application/xhtml+xml") => Ok(text),
        Some("text/plain") => Ok(plain_text_document(&text)),
        _ => Err(failed(format!("cannot show {content_type} content"))),
    }
}

/// Where on the network each origin's documents were last served from.
#[derive(Debug, Default)]
pub(crate) struct AddressSpaces(Mutex<HashMap<Origin, AddressSpace>>);

impl AddressSpaces {
    /// The space of a document of `origin` at `url`: that of the server that
    /// just sent it, or of the one that last did. A document no server sent, as
    /// one the embedder supplies, is where its URL says, and on the public
    /// internet if the URL does not say.
    pub(crate) fn of_document(
        &self,
        origin: &Origin,
        url: &str,
        seen: Option<AddressSpace>,
    ) -> AddressSpace {
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(space) = seen {
            known.insert(origin.clone(), space);
            return space;
        }
        known
            .get(origin)
            .copied()
            .or_else(|| named_space(url))
            .unwrap_or(AddressSpace::Public)
    }
}

/// The space a URL's host names by itself: an address literal or `localhost`.
fn named_space(url: &str) -> Option<AddressSpace> {
    let host = Url::parse(url).ok()?.hostname();
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare == "localhost" || bare.ends_with(".localhost") {
        return Some(AddressSpace::Loopback);
    }
    bare.parse::<IpAddr>().ok().map(AddressSpace::of)
}

#[cfg(test)]
mod tests {
    use super::data_document;

    #[test]
    fn data_documents_are_decoded_by_their_type() -> Result<(), String> {
        let html = data_document("data:text/html;charset=utf-8,%3Cp%3E%C3%A9")
            .map_err(|err| err.to_string())?;
        assert_eq!(html, "<p>\u{e9}");
        let text = data_document("data:,a%3Cb").map_err(|err| err.to_string())?;
        assert!(text.contains("a&lt;b"), "{text}");
        assert!(data_document("data:application/zip,x").is_err());
        Ok(())
    }
}
