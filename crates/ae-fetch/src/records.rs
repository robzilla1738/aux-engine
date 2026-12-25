//! The request and response records a fetch passes to its transport.
//!
//! Spec: WHATWG Fetch §2.2.5 (`request`) and §2.2.6 (`response`).

/// Ordered `(name, value)` header pairs.
pub type HeaderList = Vec<(String, String)>;

/// Request record passed from JavaScript `fetch()` to the embedder's transport.
///
/// Spec: WHATWG Fetch §2.2.5 (`request`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFetchRequest {
    /// Resolved absolute URL.
    pub url: String,
    /// Normalized HTTP method token.
    pub method: String,
    /// Ordered `(lowercase_name, value)` header pairs.
    pub headers: HeaderList,
    /// Raw request body bytes.
    pub body: Vec<u8>,
    /// Request mode (`"cors"`, `"no-cors"`, `"same-origin"`, `"navigate"`).
    pub mode: String,
    /// Request credentials mode (`"same-origin"`, `"include"`, `"omit"`).
    pub credentials: String,
    /// Request redirect mode (`"follow"`, `"error"`, `"manual"`).
    pub redirect: String,
}

/// How much of a response a document may see.
///
/// Spec: WHATWG Fetch §2.2.6 (filtered responses).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseType {
    /// The document's own origin.
    Basic,
    /// Another origin that offered it.
    Cors,
    /// Another origin that did not: nothing of it may be read.
    Opaque,
    /// A redirect the request asked not to have followed.
    OpaqueRedirect,
}

/// Response record returned by the embedder's transport.
///
/// Spec: WHATWG Fetch §2.2.6 (`response`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFetchResponse {
    /// Final URL after any redirects.
    pub url: String,
    /// HTTP status code (`200..=599`, or `0` for filtered opaque responses).
    pub status: u16,
    /// HTTP status reason phrase.
    pub status_text: String,
    /// Ordered `(name, value)` response header pairs.
    pub headers: HeaderList,
    /// Decoded response body bytes.
    pub body: Vec<u8>,
    /// Whether the fetch traversed one or more redirects.
    pub redirected: bool,
    /// What a transport that runs the Fetch protocol says it handed over;
    /// `None` from one that leaves that to the caller.
    pub response_type: Option<ResponseType>,
}

/// Response status line and headers delivered before body chunks on an async fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFetchHead {
    /// Final URL for this response hop.
    pub url: String,
    /// HTTP status code.
    pub status: u16,
    /// HTTP status reason phrase.
    pub status_text: String,
    /// Ordered `(name, value)` response header pairs.
    pub headers: HeaderList,
    /// Whether this response already traversed redirects inside the host.
    pub redirected: bool,
    /// As [`HostFetchResponse::response_type`].
    pub response_type: Option<ResponseType>,
}
