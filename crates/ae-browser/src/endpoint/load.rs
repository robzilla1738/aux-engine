//! The request a renderer asked for, vetted against what a page may ask.

use ae_fetch::{
    FetchHopState, HeaderList, HostFetchHead, HostFetchRequest, is_cors_safelisted_method,
    is_cors_safelisted_request_header, is_forbidden_request_header,
    is_no_cors_safelisted_request_header, is_valid_header_name,
};
use ae_ipc_schema::generated::loader as wire;
use ae_ipc_schema::generated::types::LoadId as WireLoadId;
use ae_net::client::ClientError;
use ae_net::service::{LoadError, ResponseHead};
use ae_url::Url;

/// Why a load ends without a response.
pub(super) struct Stop {
    code: wire::LoadErrorCode,
    detail: String,
}

impl Stop {
    pub(super) fn new(code: wire::LoadErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }

    /// A request this document may not make.
    pub(super) fn refused(detail: impl Into<String>) -> Self {
        Self::new(wire::LoadErrorCode::BlockedByPolicy, detail)
    }

    pub(super) fn cors(detail: impl Into<String>) -> Self {
        Self::new(wire::LoadErrorCode::BlockedByCors, detail)
    }

    pub(super) fn network(error: &LoadError) -> Self {
        use wire::LoadErrorCode as Code;
        let code = match error {
            LoadError::Cancelled => Code::Cancelled,
            LoadError::Client(error) => match error {
                ClientError::InvalidUrl(_) | ClientError::UnsupportedScheme(_) => Code::InvalidUrl,
                ClientError::BlockedByReputation
                | ClientError::RedirectBlocked
                | ClientError::AddressSpaceBlocked(_) => Code::BlockedByPolicy,
                ClientError::RedirectLimit => Code::RedirectLimit,
                ClientError::Timeout(_) => Code::Timeout,
                ClientError::Tls(_) => Code::TlsError,
                ClientError::Transport(_) => Code::ConnectError,
                ClientError::Http1(_) | ClientError::Http2(_) | ClientError::ContentDecoding(_) => {
                    Code::ProtocolError
                }
            },
        };
        Self::new(code, error.to_string())
    }

    pub(super) fn message(&self, load_id: WireLoadId) -> wire::NetworkToClient {
        wire::NetworkToClient::Failed {
            load_id,
            code: self.code,
            detail: self.detail.chars().take(256).collect(),
        }
    }
}

/// What a renderer asked for, once it is known to be something a page may ask.
pub(super) struct Asked {
    pub(super) request: AskedRequest,
    pub(super) body: Vec<u8>,
    pub(super) priority: wire::RequestPriority,
    /// A script's `fetch()` or XHR, not an element or the document loader.
    pub(super) from_script: bool,
}

/// The parts of a wire request the protocol reads.
pub(super) struct AskedRequest {
    url: String,
    method: &'static str,
    mode: &'static str,
    credentials: &'static str,
    redirect: &'static str,
    headers: HeaderList,
}

impl Asked {
    /// Reads a wire request. The headers a page may not set are refused here,
    /// whatever the renderer's own guard did.
    pub(super) fn vet(request: &wire::RequestDescriptor) -> Result<Self, Stop> {
        let url = Url::parse(&request.url)
            .map_err(|err| Stop::new(wire::LoadErrorCode::InvalidUrl, err.to_string()))?;
        let mut headers = HeaderList::new();
        for header in &request.headers {
            let name = header.name.to_ascii_lowercase();
            if !is_valid_header_name(&name)
                || header.value.contains(['\r', '\n', '\0'])
                || is_forbidden_request_header(&name, &header.value)
            {
                return Err(Stop::refused(format!(
                    "'{name}' is not a request header a page may set"
                )));
            }
            headers.push((name, header.value.clone()));
        }
        Ok(Self {
            request: AskedRequest {
                url: url.serialize(true),
                method: method_name(request.method),
                mode: match request.mode {
                    wire::RequestMode::Cors => "cors",
                    wire::RequestMode::NoCors => "no-cors",
                    wire::RequestMode::SameOrigin => "same-origin",
                    wire::RequestMode::Navigate => "navigate",
                },
                credentials: match request.credentials {
                    wire::CredentialsMode::Omit => "omit",
                    wire::CredentialsMode::SameOrigin => "same-origin",
                    wire::CredentialsMode::Include => "include",
                },
                redirect: match request.redirect {
                    wire::RedirectMode::Follow => "follow",
                    wire::RedirectMode::Error => "error",
                    wire::RedirectMode::Manual => "manual",
                },
                headers,
            },
            body: Vec::new(),
            priority: request.priority,
            from_script: request.destination == wire::RequestDestination::Fetch,
        })
    }

    /// The first hop of the chain, for a document at `origin`.
    pub(super) fn into_hop(self, origin: ae_url::Origin) -> FetchHopState {
        let request = self.request;
        FetchHopState {
            url: request.url,
            method: request.method.to_owned(),
            mode: request.mode.to_owned(),
            credentials: request.credentials.to_owned(),
            redirect: request.redirect.to_owned(),
            headers: request.headers,
            body: self.body,
            reject_url_credentials: true,
            doc_origin_serialized: origin.serialize(),
            doc_origin: Some(origin),
            redirects: 0,
            crossed_origin: false,
            wire_credentials: "omit",
            keepalive: false,
        }
    }
}

/// What a mode forbids beyond the CORS protocol: a request that needs no leave
/// from another origin may only be one an element could make, and a document is
/// loaded here only within the requester's origin.
///
/// Spec: WHATWG Fetch §2.2.5 (`no-cors` method and header guards).
pub(super) fn permit(hop: &FetchHopState, request: &HostFetchRequest) -> Result<(), Stop> {
    if hop.is_same_origin() {
        return Ok(());
    }
    match hop.mode.as_str() {
        "navigate" => Err(Stop::refused(
            "a document of another origin is not loaded for this one",
        )),
        "no-cors"
            if !is_cors_safelisted_method(&request.method)
                || !request.headers.iter().all(|(name, value)| {
                    name == "origin"
                        || is_no_cors_safelisted_request_header(name, value)
                        || (name == "range" && is_cors_safelisted_request_header(name, value))
                }) =>
        {
            Err(Stop::cors(
                "a no-cors request to another origin takes no such method or header",
            ))
        }
        _ => Ok(()),
    }
}

/// The head as the protocol reads it, header bytes and all.
pub(super) fn fetch_head(head: &ResponseHead) -> HostFetchHead {
    HostFetchHead {
        url: head.url.clone(),
        status: head.status,
        status_text: head.status_text.clone(),
        headers: head
            .headers
            .iter()
            .map(|(name, value)| {
                let value = value.as_bytes().iter().copied().map(char::from).collect();
                (name.as_str().to_owned(), value)
            })
            .collect(),
        redirected: false,
    }
}

const fn method_name(method: wire::HttpMethod) -> &'static str {
    match method {
        wire::HttpMethod::Get => "GET",
        wire::HttpMethod::Head => "HEAD",
        wire::HttpMethod::Post => "POST",
        wire::HttpMethod::Put => "PUT",
        wire::HttpMethod::Delete => "DELETE",
        wire::HttpMethod::Options => "OPTIONS",
        wire::HttpMethod::Patch => "PATCH",
    }
}
