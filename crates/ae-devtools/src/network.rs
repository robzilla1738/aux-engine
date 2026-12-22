use super::{
    HostFetchRequest, HostFetchResponse, Json, SERVER_ERROR, Session, missing_param, rpc_error,
    rpc_ok,
};

impl Session {
    pub(super) fn cdp_network_response_body(&self, request: &Json, id: Json) -> Json {
        let Some(request_id) = request.params_field("requestId").and_then(Json::as_str) else {
            return missing_param(id, "Network.getResponseBody", "requestId");
        };
        let Some(body) = self.network_bodies.borrow().get(request_id).cloned() else {
            return rpc_error(
                id,
                SERVER_ERROR,
                "Network.getResponseBody: no resource with given identifier",
            );
        };
        rpc_ok(
            id,
            Json::object([
                ("body", Json::string(&String::from_utf8_lossy(&body))),
                ("base64Encoded", Json::Bool(false)),
            ]),
        )
    }
}

fn headers_json(headers: &[(String, String)]) -> Json {
    Json::Object(
        headers
            .iter()
            .map(|(name, value)| (name.clone(), Json::String(value.clone())))
            .collect(),
    )
}

pub(super) fn network_request_event(
    request_id: &str,
    request: &HostFetchRequest,
    ordinal: u64,
) -> Json {
    let initiator = Json::object([("type", Json::string("other"))]);
    let mut request_fields = vec![
        ("url".to_owned(), Json::string(&request.url)),
        ("method".to_owned(), Json::string(&request.method)),
        ("headers".to_owned(), headers_json(&request.headers)),
        ("initialPriority".to_owned(), Json::string("High")),
        (
            "referrerPolicy".to_owned(),
            Json::string("strict-origin-when-cross-origin"),
        ),
    ];
    if !request.body.is_empty() {
        request_fields.push((
            "postData".to_owned(),
            Json::string(&String::from_utf8_lossy(&request.body)),
        ));
        request_fields.push(("hasPostData".to_owned(), Json::Bool(true)));
    }
    let _ = ordinal;
    Json::object([
        ("method", Json::string("Network.requestWillBeSent")),
        (
            "params",
            Json::object([
                ("requestId", Json::string(request_id)),
                ("loaderId", Json::string("aux-loader-1")),
                ("documentURL", Json::string(&request.url)),
                ("request", Json::Object(request_fields)),
                ("timestamp", Json::number(&0)),
                ("wallTime", Json::number(&0)),
                ("initiator", initiator),
                ("redirectHasExtraInfo", Json::Bool(false)),
                ("type", Json::string("Fetch")),
                ("frameId", Json::string("aux-frame-1")),
                ("hasUserGesture", Json::Bool(false)),
            ]),
        ),
    ])
}

pub(super) fn network_response_event(
    request_id: &str,
    response: &HostFetchResponse,
    size: usize,
) -> Json {
    Json::object([
        ("method", Json::string("Network.responseReceived")),
        (
            "params",
            Json::object([
                ("requestId", Json::string(request_id)),
                ("loaderId", Json::string("aux-loader-1")),
                ("timestamp", Json::number(&0)),
                ("type", Json::string("Fetch")),
                (
                    "response",
                    Json::object([
                        ("url", Json::string(&response.url)),
                        ("status", Json::number(&response.status)),
                        ("statusText", Json::string(&response.status_text)),
                        ("headers", headers_json(&response.headers)),
                        ("mimeType", Json::string("application/octet-stream")),
                        ("connectionReused", Json::Bool(false)),
                        ("connectionId", Json::number(&0)),
                        ("encodedDataLength", Json::number(&size)),
                        ("securityState", Json::string("unknown")),
                    ]),
                ),
                ("hasExtraInfo", Json::Bool(false)),
                ("frameId", Json::string("aux-frame-1")),
            ]),
        ),
    ])
}
