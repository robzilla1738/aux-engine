//! One isolated extension realm.
//!
//! Scripts run through `ae-js-vm`. A page realm is a different [`ae_js_vm::Realm`]
//! and does not see bindings installed here.

use std::fmt;

use ae_gc::GcConfig;
use ae_gc::cage::CAGE_CHUNK_SIZE;
use ae_js_vm::Realm;

use crate::error::ExtensionError;
use crate::messaging::MessageSender;
use crate::rules::{RequestAction, ResourceKind};

const MAX_SCRIPT_BYTES: usize = 1024 * 1024;
const MAX_URL_CHARS: usize = 8192;

/// Extension id: one to 128 characters from `[A-Za-z0-9_-]`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExtensionId(String);

impl ExtensionId {
    /// Validates `id`.
    ///
    /// # Errors
    /// Returns [`ExtensionError::InvalidId`] when `id` is empty, longer than
    /// 128 bytes, or contains any other character.
    pub fn new(id: &str) -> Result<Self, ExtensionError> {
        if id.is_empty() || id.len() > 128 {
            return Err(ExtensionError::InvalidId);
        }
        if !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(ExtensionError::InvalidId);
        }
        Ok(Self(id.to_owned()))
    }

    /// The id text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ExtensionId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Extension script realm. Not a page realm.
#[derive(Debug)]
pub struct ExtensionHost {
    id: ExtensionId,
    realm: Realm,
}

impl ExtensionHost {
    /// Opens a host with a small heap cage.
    ///
    /// # Errors
    /// Returns [`ExtensionError::Vm`] when the realm cannot start.
    pub fn new(id: ExtensionId) -> Result<Self, ExtensionError> {
        Ok(Self {
            id,
            realm: Realm::with_config(host_cage()).map_err(ExtensionError::Vm)?,
        })
    }

    /// Extension id for this host.
    #[must_use]
    pub const fn id(&self) -> &ExtensionId {
        &self.id
    }

    /// Evaluates `source` in this host. Bindings persist for later evaluations.
    ///
    /// # Errors
    /// Returns [`ExtensionError::ScriptTooLarge`] or [`ExtensionError::Vm`].
    pub fn eval(&mut self, source: &str) -> Result<String, ExtensionError> {
        if source.len() > MAX_SCRIPT_BYTES {
            return Err(ExtensionError::ScriptTooLarge);
        }
        let outcome = self.realm.eval(source).map_err(ExtensionError::Vm)?;
        Ok(outcome.value)
    }

    /// Runs a blocking listener expression. `source` sees `requestUrl` and `requestType`.
    ///
    /// # Errors
    /// Returns [`ExtensionError`] when the script is too large, the URL cannot
    /// be embedded, the realm fails, or the completion is not a decision.
    pub fn decide(
        &mut self,
        source: &str,
        url: &str,
        kind: ResourceKind,
    ) -> Result<RequestAction, ExtensionError> {
        if source.len() > MAX_SCRIPT_BYTES {
            return Err(ExtensionError::ScriptTooLarge);
        }
        if url.len() > MAX_URL_CHARS {
            return Err(ExtensionError::UrlTooLarge);
        }
        let script = listener_script(source, url, kind.as_str())?;
        let outcome = self.realm.eval(&script).map_err(ExtensionError::Vm)?;
        parse_action(&outcome.value)
    }

    /// Runs a `chrome.runtime.onMessage` handler expression. `source` sees
    /// `message` (the payload string) and `sender` (the engine-stamped sender
    /// object). Returns `None` when the handler yields `undefined`.
    ///
    /// Spec: Chrome Extensions "Message passing".
    ///
    /// # Errors
    /// Returns [`ExtensionError`] when the script is too large, the realm fails,
    /// or the result is not representable as a string or `undefined`.
    pub fn on_message(
        &mut self,
        source: &str,
        sender: &MessageSender,
        payload: &str,
    ) -> Result<Option<String>, ExtensionError> {
        if source.len() > MAX_SCRIPT_BYTES {
            return Err(ExtensionError::ScriptTooLarge);
        }
        let message_literal = js_string(payload)?;
        let id_literal = js_string(sender.extension.as_str())?;
        let context_literal = js_string(sender.context.as_str())?;
        let url_literal = js_string(&sender.url)?;
        let script = format!(
            "(function(message, sender) {{ return ({source}); }})({message_literal}, {{\"id\":{id_literal},\"context\":{context_literal},\"url\":{url_literal},\"frameId\":{},\"isTopFrame\":{}}})",
            sender.frame_id, sender.is_top_frame
        );
        let outcome = self.realm.eval(&script).map_err(ExtensionError::Vm)?;
        if outcome.value == "undefined" {
            return Ok(None);
        }
        Ok(Some(outcome.value))
    }
}

pub(crate) fn host_cage() -> GcConfig {
    GcConfig {
        reserved_bytes: 64 * CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}

fn listener_script(source: &str, url: &str, kind: &str) -> Result<String, ExtensionError> {
    let url_literal = js_string(url)?;
    let kind_literal = js_string(kind)?;
    Ok(format!(
        "(function(requestUrl, requestType) {{ return ({source}); }})({url_literal}, {kind_literal})"
    ))
}

fn parse_action(value: &str) -> Result<RequestAction, ExtensionError> {
    match value {
        "cancel" => Ok(RequestAction::Cancel),
        "continue" => Ok(RequestAction::Continue),
        other => {
            let Some(target) = other.strip_prefix("redirect:") else {
                return Err(ExtensionError::UnknownDecision);
            };
            Ok(RequestAction::Redirect(crate::rules::RedirectUrl::parse(
                target,
            )?))
        }
    }
}

pub(crate) fn js_string(value: &str) -> Result<String, ExtensionError> {
    if value.len() > MAX_URL_CHARS {
        return Err(ExtensionError::UrlTooLarge);
    }
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            control if control.is_control() => push_hex(&mut out, u32::from(control)),
            other => out.push(other),
        }
    }
    out.push('"');
    Ok(out)
}

fn push_hex(out: &mut String, code: u32) {
    out.push_str("\\u");
    for shift in [12, 8, 4, 0] {
        let nibble = (code >> shift) & 0xF;
        let Ok(byte) = u8::try_from(nibble) else {
            return;
        };
        let hex = match byte {
            0..=9 => b'0' + byte,
            _ => b'a' + (byte - 10),
        };
        out.push(char::from(hex));
    }
}

#[cfg(test)]
mod tests {
    use super::{ExtensionHost, ExtensionId, host_cage};
    use crate::rules::{RedirectUrl, RequestAction, ResourceKind};
    use ae_js_vm::Realm;

    fn host(id: &str) -> Result<ExtensionHost, crate::ExtensionError> {
        ExtensionHost::new(ExtensionId::new(id)?)
    }

    #[test]
    fn ids_reject_punctuation_and_empty() {
        assert!(ExtensionId::new("").is_err());
        assert!(ExtensionId::new("has.dot").is_err());
        assert!(ExtensionId::new("has space").is_err());
        assert!(ExtensionId::new(&"a".repeat(129)).is_err());
        let id = ExtensionId::new("Ext_1-ok").ok();
        assert_eq!(id.as_ref().map(ExtensionId::as_str), Some("Ext_1-ok"));
    }

    #[test]
    fn hosts_do_not_share_bindings_with_each_other_or_a_page_realm()
    -> Result<(), crate::ExtensionError> {
        let mut first = host("ext_a")?;
        first.eval("var secret = 42")?;
        assert_eq!(first.eval("secret")?, "42");
        let mut second = host("ext_b")?;
        assert_eq!(second.eval("typeof secret")?, "undefined");
        let mut page = Realm::with_config(host_cage()).map_err(crate::ExtensionError::Vm)?;
        let seen = page
            .eval("typeof secret")
            .map_err(crate::ExtensionError::Vm)?;
        assert_eq!(seen.value, "undefined");
        Ok(())
    }

    #[test]
    fn listener_reads_the_request_and_rejects_bad_decisions() -> Result<(), crate::ExtensionError> {
        let mut extension = host("blocker")?;
        let cancel = extension.decide(
            "requestUrl.includes(\"tracker\") ? \"cancel\" : \"continue\"",
            "https://cdn.test/tracker.js",
            ResourceKind::Script,
        )?;
        assert_eq!(cancel, RequestAction::Cancel);
        let keep = extension.decide(
            "requestUrl.includes(\"tracker\") ? \"cancel\" : \"continue\"",
            "https://cdn.test/app.js",
            ResourceKind::Script,
        )?;
        assert_eq!(keep, RequestAction::Continue);
        let redirected = extension.decide(
            "\"redirect:https://example.com/safe\"",
            "https://cdn.test/app.js",
            ResourceKind::Image,
        )?;
        assert_eq!(
            redirected,
            RequestAction::Redirect(RedirectUrl::parse("https://example.com/safe")?)
        );
        let quoted = extension.decide(
            "requestUrl.includes('a\\\\b') ? \"cancel\" : \"continue\"",
            "https://example.com/?q=\"a\\b\"",
            ResourceKind::Other,
        )?;
        assert_eq!(quoted, RequestAction::Cancel);
        assert!(
            extension
                .decide(
                    "\"redirect:javascript:alert(1)\"",
                    "https://example.com/",
                    ResourceKind::MainFrame,
                )
                .is_err()
        );
        assert!(
            extension
                .decide("\"nope\"", "https://example.com/", ResourceKind::MainFrame)
                .is_err()
        );
        Ok(())
    }
}
