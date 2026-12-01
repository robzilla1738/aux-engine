#![forbid(unsafe_code)]

//! Embedding surface over an accessibility snapshot and a devtools session.
//!
//! Spec: Aux Engine SPEC §21. [`Embed::eval_js`] sends CDP `Runtime.evaluate`
//! through [`ae_devtools::Session`]. Names come from
//! [`ae_a11y::accessibility_tree`] on the same snapshot.
//!
//! Absent: a headed window, Swift bindings, and Kotlin bindings.

mod json;

use std::fmt;

use ae_a11y::{AccessibleNode, Snapshot, SnapshotError, accessibility_tree};
use ae_devtools::{Session, SessionError};

use json::Json;

/// C ABI version implemented by this crate and `libaux_engine`.
pub const ABI_VERSION: u32 = 1;

/// One embedder session. JavaScript state survives across [`Embed::eval_js`].
#[derive(Debug)]
#[must_use]
pub struct Embed {
    snapshot: Snapshot,
    session: Session,
}

/// A snapshot, session, protocol, or evaluation failure.
#[derive(Debug)]
pub enum EmbedError {
    /// The devtools realm could not be created.
    Session(SessionError),
    /// The snapshot was not a valid accessibility tree input.
    Snapshot(SnapshotError),
    /// CDP returned a protocol error. The value is the error message.
    Protocol(String),
    /// The expression threw or was rejected by the virtual machine.
    Exception(String),
    /// The CDP response was not a successful evaluation.
    Response(String),
}

impl fmt::Display for EmbedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(error) => write!(formatter, "embed session: {error}"),
            Self::Snapshot(error) => write!(formatter, "embed snapshot: {error}"),
            Self::Protocol(message) => write!(formatter, "embed protocol error: {message}"),
            Self::Exception(message) => write!(formatter, "embed exception: {message}"),
            Self::Response(message) => write!(formatter, "embed response: {message}"),
        }
    }
}

impl std::error::Error for EmbedError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Session(error) => Some(error),
            Self::Snapshot(error) => Some(error),
            Self::Protocol(_) | Self::Exception(_) | Self::Response(_) => None,
        }
    }
}

impl Embed {
    /// Open a devtools session on `snapshot`.
    ///
    /// # Errors
    /// The JavaScript realm could not be constructed.
    pub fn new(snapshot: Snapshot) -> Result<Self, EmbedError> {
        let session = Session::new(snapshot.clone()).map_err(EmbedError::Session)?;
        Ok(Self { snapshot, session })
    }

    /// Session over an empty snapshot. Useful for expression evaluation.
    ///
    /// # Errors
    /// The empty snapshot or the JavaScript realm was rejected.
    pub fn empty() -> Result<Self, EmbedError> {
        let snapshot = Snapshot::new(Vec::new()).map_err(EmbedError::Snapshot)?;
        Self::new(snapshot)
    }

    /// Evaluate `expression` with CDP `Runtime.evaluate`.
    ///
    /// Returns the remote object's description when CDP provides one, otherwise
    /// the value string. Protocol errors and exceptions are [`Err`].
    ///
    /// # Errors
    /// The request was rejected, the expression threw, or the response was not
    /// a successful evaluation.
    pub fn eval_js(&mut self, expression: &str) -> Result<String, EmbedError> {
        let message = runtime_evaluate_request(expression);
        let response = self.session.cdp(&message);
        evaluated_value(&response)
    }

    /// Accessible names from [`accessibility_tree`], in tree order.
    #[must_use]
    pub fn accessible_names(&self) -> Vec<String> {
        let mut pending = accessibility_tree(&self.snapshot);
        pending.reverse();
        let mut names = Vec::new();
        while let Some(node) = pending.pop() {
            let AccessibleNode { name, children, .. } = node;
            names.push(name);
            for child in children.into_iter().rev() {
                pending.push(child);
            }
        }
        names
    }
}

fn runtime_evaluate_request(expression: &str) -> String {
    let mut message =
        String::from("{\"id\":1,\"method\":\"Runtime.evaluate\",\"params\":{\"expression\":");
    json::push_json_string(&mut message, expression);
    message.push_str("}}");
    message
}

fn evaluated_value(response: &str) -> Result<String, EmbedError> {
    let value = json::parse(response).map_err(|error| EmbedError::Response(error.to_string()))?;
    interpret(&value)
}

fn interpret(value: &Json) -> Result<String, EmbedError> {
    if let Some(error) = value.field("error") {
        let message = error
            .field("message")
            .and_then(Json::as_str)
            .unwrap_or("protocol error");
        return Err(EmbedError::Protocol(message.to_owned()));
    }
    let Some(result) = value.field("result") else {
        return Err(EmbedError::Response(
            "cdp response is missing result".to_owned(),
        ));
    };
    if let Some(details) = result.field("exceptionDetails") {
        return Err(EmbedError::Exception(exception_text(details)));
    }
    let Some(remote) = result.field("result") else {
        return Err(EmbedError::Response(
            "cdp response is missing remote object".to_owned(),
        ));
    };
    if remote.field("subtype").and_then(Json::as_str) == Some("error") {
        return Err(EmbedError::Exception(description_text(remote)));
    }
    if let Some(description) = remote.field("description").and_then(Json::as_str) {
        return Ok(description.to_owned());
    }
    if let Some(token) = remote.field("unserializableValue").and_then(Json::as_str) {
        return Ok(token.to_owned());
    }
    match remote.field("value") {
        Some(Json::String(text) | Json::Number(text)) => Ok(text.clone()),
        Some(Json::Bool(true)) => Ok("true".to_owned()),
        Some(Json::Bool(false)) => Ok("false".to_owned()),
        Some(Json::Null) => Ok("null".to_owned()),
        Some(Json::Array(_) | Json::Object(_)) | None => Err(EmbedError::Response(
            "cdp remote object has no description or value".to_owned(),
        )),
    }
}

fn exception_text(details: &Json) -> String {
    details
        .field("text")
        .and_then(Json::as_str)
        .unwrap_or("evaluation exception")
        .to_owned()
}

fn description_text(remote: &Json) -> String {
    remote
        .field("description")
        .and_then(Json::as_str)
        .unwrap_or("evaluation exception")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::{ABI_VERSION, Embed, EmbedError, evaluated_value};
    use ae_a11y::{Attribute, Snapshot, SnapshotNode};

    fn button_snapshot(label: &str) -> Result<Embed, EmbedError> {
        let nodes = vec![
            SnapshotNode {
                id: 1,
                parent: None,
                local_name: "button".to_owned(),
                attributes: vec![Attribute {
                    name: "aria-label".to_owned(),
                    value: label.to_owned(),
                }],
                text: String::new(),
            },
            SnapshotNode {
                id: 2,
                parent: Some(1),
                local_name: "#text".to_owned(),
                attributes: Vec::new(),
                text: "Click".to_owned(),
            },
        ];
        let snapshot = Snapshot::new(nodes).map_err(EmbedError::Snapshot)?;
        Embed::new(snapshot)
    }

    #[test]
    fn abi_version_is_one() {
        assert_eq!(ABI_VERSION, 1);
    }

    #[test]
    fn eval_js_returns_integer_results_and_keeps_bindings() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|error| error.to_string())?;
        let sum = embed.eval_js("1+2").map_err(|error| error.to_string())?;
        assert_eq!(sum, "3");
        let product = embed.eval_js("1+2*3").map_err(|error| error.to_string())?;
        assert_eq!(product, "7");
        embed
            .eval_js("let answer = 40")
            .map_err(|error| error.to_string())?;
        let later = embed
            .eval_js("answer + 2")
            .map_err(|error| error.to_string())?;
        assert_eq!(later, "42");
        let quoted = embed.eval_js("\"a\"").map_err(|error| error.to_string())?;
        assert_eq!(quoted, "a");
        Ok(())
    }

    #[test]
    fn eval_js_rejects_exceptions_and_protocol_errors() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|error| error.to_string())?;
        match embed.eval_js("nope") {
            Err(EmbedError::Exception(message)) => {
                assert!(message.contains("ReferenceError"), "{message}");
            }
            Err(error) => return Err(error.to_string()),
            Ok(value) => return Err(format!("invented success {value}")),
        }
        let protocol = evaluated_value(
            r#"{"id":1,"error":{"code":-32602,"message":"Runtime.evaluate requires params.expression"}}"#,
        );
        match protocol {
            Err(EmbedError::Protocol(message)) => {
                assert!(message.contains("params.expression"), "{message}");
            }
            Err(error) => return Err(error.to_string()),
            Ok(value) => return Err(format!("invented success {value}")),
        }
        let thrown = evaluated_value(
            r#"{"id":1,"result":{"result":{"type":"object","subtype":"error","description":"ReferenceError"},"exceptionDetails":{"text":"ReferenceError: nope"}}}"#,
        );
        match thrown {
            Err(EmbedError::Exception(message)) => {
                assert!(message.contains("ReferenceError"), "{message}");
            }
            Err(error) => return Err(error.to_string()),
            Ok(value) => return Err(format!("invented success {value}")),
        }
        Ok(())
    }

    #[test]
    fn accessible_names_use_aria_label() -> Result<(), String> {
        let embed = button_snapshot("Save").map_err(|error| error.to_string())?;
        assert_eq!(embed.accessible_names(), vec!["Save".to_owned()]);
        Ok(())
    }
}
