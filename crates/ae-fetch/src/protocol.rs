//! The CORS protocol and redirect handling of one fetch, without its I/O: a
//! caller asks what to send, sends it, and asks what the answer means.
//!
//! Spec: WHATWG Fetch §4 and §4.8 to §4.10.

use ae_url::Url;

use crate::headers::{is_bad_port, is_cors_safelisted_method, is_cors_safelisted_request_header};
use crate::records::{HeaderList, HostFetchHead, HostFetchRequest, ResponseType};

/// One hop of a fetch: the request as it stands after the redirects so far.
///
/// The caller fills in what the request asked for and who asked; the rest is
/// [`prepare_fetch_hop`]'s.
#[derive(Debug, Clone)]
pub struct FetchHopState {
    pub url: String,
    pub method: String,
    pub mode: String,
    pub credentials: String,
    pub redirect: String,
    pub headers: HeaderList,
    pub body: Vec<u8>,
    pub reject_url_credentials: bool,
    pub doc_origin: Option<ae_url::Origin>,
    pub doc_origin_serialized: String,
    pub redirects: u8,
    pub crossed_origin: bool,
    pub wire_credentials: &'static str,
    pub keepalive: bool,
}

impl FetchHopState {
    /// Whether this hop and every one before it went to the document's origin.
    /// Meaningful once [`prepare_fetch_hop`] has planned the hop.
    #[must_use]
    pub const fn is_same_origin(&self) -> bool {
        !self.crossed_origin
    }

    /// Whether a cross-origin response has to allow credentials explicitly.
    #[must_use]
    pub fn with_cors_credentials(&self) -> bool {
        self.credentials == "include"
    }
}

/// What a hop puts on the wire.
#[derive(Debug)]
pub enum HopPlan {
    Send {
        hop: FetchHopState,
        host_req: HostFetchRequest,
    },
    Preflight {
        hop: FetchHopState,
        pre_req: HostFetchRequest,
        host_req: HostFetchRequest,
        unsafe_headers: Vec<String>,
    },
    Error(String),
}

/// What the response to a hop means.
#[derive(Debug)]
pub enum HeadDecision {
    Redirect {
        next_hop: FetchHopState,
    },
    OpaqueRedirect {
        url: String,
    },
    Opaque,
    Response {
        resp_type: &'static str,
        final_url: String,
        redirected: bool,
        status: u16,
        status_text: String,
        headers: HeaderList,
        suppress_body: bool,
    },
    Error(String),
}

/// Refuses a hop that may not be sent at all, and records where it goes.
fn admit_hop(hop: &mut FetchHopState) -> Result<(), String> {
    let target = Url::parse(&hop.url).map_err(|_| "Invalid fetch URL".to_owned())?;
    if !matches!(target.scheme(), "http" | "https") {
        return Err(format!(
            "Fetch scheme '{}' is not supported",
            target.scheme()
        ));
    }
    if hop.reject_url_credentials
        && (!target.username().is_empty() || !target.password().is_empty())
    {
        return Err("Fetch URL cannot include credentials".to_owned());
    }
    if let Some(port) = target.port()
        && is_bad_port(port)
    {
        return Err(format!("Fetch blocked bad port {port}"));
    }
    hop.crossed_origin |= hop.doc_origin.as_ref() != Some(&target.origin());
    if !hop.is_same_origin() && hop.mode == "same-origin" {
        return Err("Fetch blocked by 'same-origin' mode".to_owned());
    }
    Ok(())
}

/// [`prepare_fetch_hop`] for a transport that runs the protocol itself: the
/// request goes as asked, with no `Origin`, preflight or redirect handling.
#[must_use]
pub fn prepare_delegated_hop(mut hop: FetchHopState) -> HopPlan {
    if let Err(refusal) = admit_hop(&mut hop) {
        return HopPlan::Error(refusal);
    }
    let host_req = HostFetchRequest {
        url: hop.url.clone(),
        method: hop.method.clone(),
        headers: hop.headers.clone(),
        body: hop.body.clone(),
        mode: hop.mode.clone(),
        credentials: hop.credentials.clone(),
        redirect: hop.redirect.clone(),
    };
    HopPlan::Send { hop, host_req }
}

/// [`evaluate_fetch_head`] for a transport that runs the protocol itself: what
/// it hands over is already checked, followed and filtered, and it says what
/// kind of response that is. Nothing here second-guesses it: the URL alone no
/// longer tells where a redirected request has been.
#[must_use]
pub fn evaluate_delegated_head(hop: &FetchHopState, head: &HostFetchHead) -> HeadDecision {
    let resp_type = match head.response_type {
        Some(ResponseType::Basic) => "basic",
        Some(ResponseType::Cors) => "cors",
        Some(ResponseType::Opaque) => return HeadDecision::Opaque,
        Some(ResponseType::OpaqueRedirect) => {
            return HeadDecision::OpaqueRedirect {
                url: hop.url.clone(),
            };
        }
        None => {
            return HeadDecision::Error("the loader did not say what it handed over".to_owned());
        }
    };
    HeadDecision::Response {
        resp_type,
        redirected: head.redirected,
        final_url: if head.url.is_empty() {
            hop.url.clone()
        } else {
            head.url.clone()
        },
        status: head.status,
        status_text: head.status_text.clone(),
        headers: filter_response_headers(&head.headers, false, false),
        suppress_body: hop.method == "HEAD" || matches!(head.status, 101 | 204 | 205 | 304),
    }
}

/// Plans the next hop: whether it may be sent at all, what headers it carries
/// and whether a preflight comes first.
///
/// Spec: WHATWG Fetch §4.3 to §4.8.
#[must_use]
pub fn prepare_fetch_hop(mut hop: FetchHopState) -> HopPlan {
    if let Err(refusal) = admit_hop(&mut hop) {
        return HopPlan::Error(refusal);
    }
    let is_same_origin = hop.is_same_origin();

    if (!is_same_origin || !matches!(hop.method.as_str(), "GET" | "HEAD"))
        && !hop.headers.iter().any(|(k, _)| k == "origin")
    {
        hop.headers
            .push(("origin".to_owned(), hop.doc_origin_serialized.clone()));
    }

    hop.wire_credentials = match hop.credentials.as_str() {
        "include" => "include",
        "same-origin" if is_same_origin => "same-origin",
        _ => "omit",
    };

    let host_req = HostFetchRequest {
        url: hop.url.clone(),
        method: hop.method.clone(),
        headers: hop.headers.clone(),
        body: hop.body.clone(),
        mode: hop.mode.clone(),
        credentials: hop.wire_credentials.to_owned(),
        redirect: "manual".to_owned(),
    };

    if !is_same_origin && hop.mode == "cors" {
        let mut unsafe_headers: Vec<String> = hop
            .headers
            .iter()
            .filter(|(k, v)| k != "origin" && !is_cors_safelisted_request_header(k, v))
            .map(|(k, _)| k.clone())
            .collect();
        unsafe_headers.sort();
        unsafe_headers.dedup();
        let needs_preflight = !is_cors_safelisted_method(&hop.method) || !unsafe_headers.is_empty();
        if needs_preflight {
            let mut pre_headers = vec![
                ("origin".to_owned(), hop.doc_origin_serialized.clone()),
                (
                    "access-control-request-method".to_owned(),
                    hop.method.clone(),
                ),
            ];
            if !unsafe_headers.is_empty() {
                pre_headers.push((
                    "access-control-request-headers".to_owned(),
                    unsafe_headers.join(","),
                ));
            }
            let pre_req = HostFetchRequest {
                url: hop.url.clone(),
                method: "OPTIONS".to_owned(),
                headers: pre_headers,
                body: Vec::new(),
                mode: "cors".to_owned(),
                credentials: "omit".to_owned(),
                redirect: "error".to_owned(),
            };
            return HopPlan::Preflight {
                hop,
                pre_req,
                host_req,
                unsafe_headers,
            };
        }
    }
    HopPlan::Send { hop, host_req }
}

/// Decides what a response head means: follow, fail, filter or hand over.
///
/// Spec: WHATWG Fetch §4.4 (redirects), §4.10 (CORS check) and §2.2.6 (filtered
/// responses).
#[must_use]
pub fn evaluate_fetch_head(
    hop: &FetchHopState,
    host_req: &HostFetchRequest,
    head: &HostFetchHead,
) -> HeadDecision {
    let final_url = if head.url.is_empty() {
        hop.url.clone()
    } else {
        head.url.clone()
    };
    let location = head
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("location"))
        .map(|(_, v)| v);
    let is_redirect = matches!(head.status, 301 | 302 | 303 | 307 | 308);
    if is_redirect
        && !hop.is_same_origin()
        && hop.mode == "cors"
        && !verify_cors_response(
            &head.headers,
            &hop.doc_origin_serialized,
            hop.with_cors_credentials(),
        )
    {
        return HeadDecision::Error("Redirect blocked by CORS policy".to_owned());
    }
    if hop.redirect == "manual" && is_redirect && location.is_some() {
        return HeadDecision::OpaqueRedirect {
            url: hop.url.clone(),
        };
    }
    if hop.redirect == "error" && (head.redirected || (is_redirect && location.is_some())) {
        return HeadDecision::Error("Fetch redirect blocked by redirect: 'error'".to_owned());
    }
    if is_redirect && let Some(location) = location {
        return follow_redirect(hop, host_req, head.status, location);
    }

    let final_same_origin =
        Url::parse(&final_url).is_ok_and(|u| hop.doc_origin.as_ref() == Some(&u.origin()));
    let effective_cross_origin = !hop.is_same_origin() || !final_same_origin;
    if effective_cross_origin {
        if hop.mode == "same-origin" {
            return HeadDecision::Error("Cross-origin fetch redirect blocked".to_owned());
        }
        if hop.mode == "no-cors" {
            return HeadDecision::Opaque;
        }
        if !verify_cors_response(
            &head.headers,
            &hop.doc_origin_serialized,
            hop.with_cors_credentials(),
        ) {
            return HeadDecision::Error("Cross-origin response blocked by CORS policy".to_owned());
        }
    }
    let resp_type = if effective_cross_origin {
        "cors"
    } else {
        "basic"
    };
    let filtered_headers = filter_response_headers(
        &head.headers,
        effective_cross_origin,
        hop.with_cors_credentials(),
    );
    let suppress_body = hop.method == "HEAD" || matches!(head.status, 101 | 204 | 205 | 304);
    HeadDecision::Response {
        resp_type,
        final_url,
        redirected: hop.redirects > 0 || head.redirected,
        status: head.status,
        status_text: head.status_text.clone(),
        headers: filtered_headers,
        suppress_body,
    }
}

/// The hop that follows a redirect to `location`.
///
/// Spec: WHATWG Fetch §4.4 (HTTP-redirect fetch).
fn follow_redirect(
    hop: &FetchHopState,
    host_req: &HostFetchRequest,
    status: u16,
    location: &str,
) -> HeadDecision {
    let Ok(target_parsed) = Url::parse(&hop.url) else {
        return HeadDecision::Error("Invalid fetch URL".to_owned());
    };
    let Ok(next) = Url::parse_with_base(location, Some(&target_parsed)) else {
        return HeadDecision::Error("Invalid redirect URL".to_owned());
    };
    if hop.redirects == 20 {
        return HeadDecision::Error("Too many redirects".to_owned());
    }
    let mut next_hop = hop.clone();
    next_hop.redirects += 1;
    next_hop.headers.clone_from(&host_req.headers);
    next_hop.body.clone_from(&host_req.body);
    next_hop.headers.retain(|(k, _)| k != "origin");
    if next.origin() != target_parsed.origin() {
        next_hop.headers.retain(|(k, _)| k != "authorization");
        if !hop.is_same_origin() {
            "null".clone_into(&mut next_hop.doc_origin_serialized);
        }
    }
    if (matches!(status, 301 | 302) && next_hop.method == "POST")
        || (status == 303 && !matches!(next_hop.method.as_str(), "GET" | "HEAD"))
    {
        "GET".clone_into(&mut next_hop.method);
        next_hop.body.clear();
        next_hop.headers.retain(|(k, _)| {
            !matches!(
                k.as_str(),
                "content-encoding" | "content-language" | "content-location" | "content-type"
            )
        });
    }
    next_hop.url = next.serialize(true);
    HeadDecision::Redirect { next_hop }
}

/// The CORS check.
///
/// Spec: WHATWG Fetch §4.10.
#[must_use]
pub fn verify_cors_response(
    headers: &[(String, String)],
    origin: &str,
    with_credentials: bool,
) -> bool {
    let acao: Vec<&str> = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("access-control-allow-origin"))
        .map(|(_, v)| v.trim())
        .collect();
    if acao.len() != 1 {
        return false;
    }
    let allowed = acao[0];
    if allowed.is_empty() || allowed.contains(',') {
        return false;
    }
    if allowed == "*" && !with_credentials {
        return true;
    }
    if allowed != origin {
        return false;
    }
    if with_credentials {
        let granted: Vec<&str> = headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("access-control-allow-credentials"))
            .map(|(_, v)| v.trim())
            .collect();
        return granted.len() == 1 && granted[0] == "true";
    }
    true
}

/// Whether a preflight response allows the request.
///
/// Spec: WHATWG Fetch §4.9.
#[must_use]
pub fn verify_cors_preflight(
    status: u16,
    redirected: bool,
    headers: &[(String, String)],
    origin: &str,
    with_credentials: bool,
    method: &str,
    unsafe_headers: &[String],
) -> bool {
    if !(200..=299).contains(&status) || redirected {
        return false;
    }
    if !verify_cors_response(headers, origin, with_credentials) {
        return false;
    }
    let allowed_methods: Vec<String> = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("access-control-allow-methods"))
        .flat_map(|(_, v)| v.split(','))
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())
        .collect();
    let method_ok = is_cors_safelisted_method(method)
        || (!with_credentials && allowed_methods.iter().any(|m| m == "*"))
        || allowed_methods.iter().any(|m| m == method);
    if !method_ok {
        return false;
    }
    if !unsafe_headers.is_empty() {
        let allowed_headers: Vec<String> = headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("access-control-allow-headers"))
            .flat_map(|(_, v)| v.split(','))
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        let wildcard = !with_credentials && allowed_headers.iter().any(|h| h == "*");
        for needed in unsafe_headers {
            if needed == "authorization" {
                if !allowed_headers.iter().any(|h| h == "authorization") {
                    return false;
                }
            } else if !wildcard && !allowed_headers.iter().any(|h| h == needed) {
                return false;
            }
        }
    }
    true
}

fn filter_response_headers(
    headers: &[(String, String)],
    is_cors_filtered: bool,
    with_credentials: bool,
) -> HeaderList {
    let mut exposed: Vec<String> = Vec::new();
    let mut expose_all = false;
    if is_cors_filtered {
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("access-control-expose-headers") {
                for token in v.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                    if token == "*" && !with_credentials {
                        expose_all = true;
                    } else {
                        exposed.push(token.to_ascii_lowercase());
                    }
                }
            }
        }
    }
    headers
        .iter()
        .filter(|(k, _)| {
            let lower = k.to_ascii_lowercase();
            if matches!(lower.as_str(), "set-cookie" | "set-cookie2") {
                return false;
            }
            if !is_cors_filtered || expose_all {
                return true;
            }
            matches!(
                lower.as_str(),
                "cache-control"
                    | "content-language"
                    | "content-length"
                    | "content-type"
                    | "expires"
                    | "last-modified"
                    | "pragma"
            ) || exposed.contains(&lower)
        })
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::verify_cors_preflight;

    fn preflight(allow_methods: &str) -> Vec<(String, String)> {
        vec![
            ("access-control-allow-origin".to_owned(), "*".to_owned()),
            (
                "access-control-allow-methods".to_owned(),
                allow_methods.to_owned(),
            ),
        ]
    }

    #[test]
    fn preflight_methods_match_by_exact_case() {
        for (method, lower) in [("DELETE", "delete"), ("PUT", "put")] {
            assert!(
                !verify_cors_preflight(
                    200,
                    false,
                    &preflight(lower),
                    "https://a.test",
                    false,
                    method,
                    &[],
                ),
                "{method} must not match lower-case {lower}"
            );
            assert!(
                verify_cors_preflight(
                    200,
                    false,
                    &preflight(method),
                    "https://a.test",
                    false,
                    method,
                    &[],
                ),
                "{method} matches its own spelling"
            );
        }
        assert!(!verify_cors_preflight(
            200,
            false,
            &preflight("propfind"),
            "https://a.test",
            false,
            "PROPFIND",
            &[],
        ));
        assert!(verify_cors_preflight(
            200,
            false,
            &preflight("*"),
            "https://a.test",
            false,
            "PROPFIND",
            &[],
        ));
        assert!(!verify_cors_preflight(
            200,
            false,
            &preflight("*"),
            "https://a.test",
            true,
            "PROPFIND",
            &[],
        ));
    }
}
