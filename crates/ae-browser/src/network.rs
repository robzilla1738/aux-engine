//! Document loads. The browser fetches, and never parses, what it navigates to,
//! through the same fetch the shells use ([`ae_page`]).

use std::sync::atomic::AtomicBool;

use ae_page::load::net_loader::{
    DocumentRequest, NetworkPolicy, NetworkProfile, fetch_navigation, plain_text_document,
};
use ae_url::Url;

use crate::contract::{EmbedError, NavigationRequest};

/// A document to give to a renderer.
#[derive(Debug)]
pub(crate) struct FetchedDocument {
    pub(crate) url: String,
    pub(crate) html: String,
    /// `Content-Security-Policy` header values joined with commas.
    pub(crate) policy: String,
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
) -> Result<FetchedDocument, EmbedError> {
    let inline = |html: String| {
        Ok(FetchedDocument {
            url: req.url.clone(),
            html,
            policy: String::new(),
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
        "http" | "https" => fetch_http(profile, req, cancel),
        other => Err(failed(format!("unsupported URL scheme '{other}'"))),
    }
}

fn fetch_http(
    profile: &NetworkProfile,
    req: &NavigationRequest,
    cancel: &AtomicBool,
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
    let document = fetch_navigation(profile, &request).map_err(|failure| {
        failed(format!(
            "{}: {}",
            failure.user_heading(),
            failure.detail_message()
        ))
    })?;
    Ok(FetchedDocument {
        url: document.final_url,
        html: document.html,
        policy: document.content_security_policy,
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
