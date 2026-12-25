//! What of a response goes to the renderer: the head it gets, by how much of the
//! response the document may see.

use ae_fetch::HeaderList;
use ae_ipc_schema::generated::loader as wire;
use ae_net::mime::MimeType;
use ae_net::service::ResponseHead;

/// Headers an opaque response keeps: what decoding and type checks read.
const OPAQUE_HEADERS: [&str; 4] = [
    "content-type",
    "content-length",
    "content-range",
    "x-content-type-options",
];

/// A response the CORS protocol let through, with the headers it left.
pub(super) fn readable(
    head: ResponseHead,
    response_type: &str,
    headers: HeaderList,
) -> wire::ResponseHead {
    let response_type = if response_type == "cors" {
        wire::ResponseType::Cors
    } else {
        wire::ResponseType::Basic
    };
    head_to_wire(head, response_type, headers)
}

/// Spec: WHATWG Fetch §2.2.6 (opaque-redirect filtered response).
pub(super) fn opaque_redirect(url: String) -> wire::ResponseHead {
    empty(0, wire::ResponseType::OpaqueRedirect, url)
}

/// An opaque response with nothing of the original in it but where it came
/// from: not its status, headers, length or body.
pub(super) fn empty_opaque(url: String) -> wire::ResponseHead {
    empty(200, wire::ResponseType::Opaque, url)
}

fn empty(status: u16, response_type: wire::ResponseType, url: String) -> wire::ResponseHead {
    wire::ResponseHead {
        status,
        status_text: String::new(),
        response_type,
        headers: Vec::new(),
        final_url: url,
        mime_type: String::new(),
        content_length: None,
        from_cache: false,
        cors_exposed: false,
    }
}

/// Spec: WHATWG Fetch §2.2.6 (opaque filtered response), with what an element
/// needs to decode it.
pub(super) fn opaque(head: &ResponseHead, told: String) -> wire::ResponseHead {
    let headers = head
        .headers
        .iter()
        .filter(|(name, _)| OPAQUE_HEADERS.contains(&name.as_str()))
        .map(|(name, value)| {
            let value = value.as_bytes().iter().copied().map(char::from).collect();
            (name.as_str().to_owned(), value)
        })
        .collect();
    let head = ResponseHead {
        url: told,
        ..head.clone()
    };
    head_to_wire(head, wire::ResponseType::Opaque, headers)
}

fn head_to_wire(
    head: ResponseHead,
    response_type: wire::ResponseType,
    visible: HeaderList,
) -> wire::ResponseHead {
    let mut mime_type = String::new();
    let mut content_length = None;
    let mut headers = Vec::new();
    for (name, value) in visible {
        match name.as_str() {
            "content-type" => {
                mime_type = MimeType::parse(&value)
                    .map(|mime| mime.essence())
                    .unwrap_or_default();
            }
            "content-length" => content_length = value.trim().parse().ok(),
            _ => {}
        }
        // A cookie belongs to the jar in this process, never to a script.
        // Spec: WHATWG Fetch §2.2.2 (forbidden response-header name).
        let cookie = matches!(name.as_str(), "set-cookie" | "set-cookie2");
        if !cookie
            && headers.len() < wire::MAX_HEADERS
            && value.len() <= wire::MAX_HEADER_VALUE_BYTES
        {
            headers.push(wire::Header { name, value });
        }
    }
    wire::ResponseHead {
        status: head.status,
        status_text: head.status_text.chars().take(64).collect(),
        response_type,
        headers,
        final_url: head.url,
        mime_type,
        content_length,
        from_cache: head.from_cache,
        cors_exposed: response_type == wire::ResponseType::Cors,
    }
}
