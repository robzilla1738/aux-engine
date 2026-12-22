use super::{INVALID_PARAMS, Json};

pub(super) struct ScriptValue {
    pub(super) type_name: String,
    pub(super) value: Option<Json>,
    pub(super) description: String,
    pub(super) unserializable: Option<String>,
}

pub(super) fn expression(request: &Json) -> Option<&str> {
    string_param(request, "expression")
}

pub(super) fn string_param<'request>(request: &'request Json, key: &str) -> Option<&'request str> {
    request
        .field("params")
        .and_then(|params| params.field(key))
        .and_then(Json::as_str)
}

pub(super) fn missing_param(id: Json, method: &str, parameter: &str) -> Json {
    rpc_error(
        id,
        INVALID_PARAMS,
        &format!("{method} requires params.{parameter}"),
    )
}

pub(super) fn request_id(request: &Json) -> Json {
    request.field("id").cloned().unwrap_or(Json::Null)
}

pub(super) fn request_method(request: &Json) -> Option<&str> {
    request.field("method").and_then(Json::as_str)
}

pub(super) fn rpc_ok(id: Json, result: Json) -> Json {
    Json::object([("id", id), ("result", result)])
}

pub(super) fn rpc_error(id: Json, code: i64, message: &str) -> Json {
    Json::object([
        ("id", id),
        (
            "error",
            Json::object([
                ("code", Json::number(&code)),
                ("message", Json::string(message)),
            ]),
        ),
    ])
}
