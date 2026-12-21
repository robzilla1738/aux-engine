//! Extension message passing (`chrome.runtime.sendMessage` / `onMessage`).
//!
//! Spec: Chrome Extensions "Message passing"
//! (<https://developer.chrome.com/docs/extensions/develop/concepts/messaging>).
//! A message carries a sender identity (extension id, context, frame id, URL)
//! and an opaque payload. A content script can message only its own extension;
//! the extension's background host evaluates its `onMessage` handler expression
//! and returns an optional reply. The maximum single message is 64 MB.

use std::fmt;

use crate::error::ExtensionError;
use crate::host::{ExtensionHost, ExtensionId};

/// Largest runtime message payload accepted.
pub const MAX_RUNTIME_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// Where a message came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SenderContext {
    /// An extension page or service worker.
    ExtensionPage,
    /// A content script injected into a page.
    ContentScript,
    /// The web page itself (externally connectable), if permitted.
    WebPage,
}

impl SenderContext {
    /// Stable wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExtensionPage => "extension_page",
            Self::ContentScript => "content_script",
            Self::WebPage => "web_page",
        }
    }
}

/// Provenance of one runtime message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSender {
    /// Extension the sender belongs to.
    pub extension: ExtensionId,
    /// Sender context kind.
    pub context: SenderContext,
    /// Document URL of the sender.
    pub url: String,
    /// Frame id (`0` for the top frame).
    pub frame_id: u64,
    /// Whether the sender frame is the top-level frame.
    pub is_top_frame: bool,
}

/// Failure delivering or evaluating a runtime message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageError {
    /// A sender attempted to message a different extension.
    MismatchedExtension {
        /// Sender's extension.
        sender: ExtensionId,
        /// Target host's extension.
        host: ExtensionId,
    },
    /// Payload exceeded [`MAX_RUNTIME_MESSAGE_BYTES`].
    TooLarge {
        /// Payload length.
        bytes: usize,
        /// Limit.
        limit: usize,
    },
    /// The extension handler failed.
    Handler(ExtensionError),
}

impl fmt::Display for MessageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MismatchedExtension { sender, host } => write!(
                formatter,
                "extension {sender} cannot message extension {host}"
            ),
            Self::TooLarge { bytes, limit } => {
                write!(
                    formatter,
                    "runtime message is {bytes} bytes (limit {limit})"
                )
            }
            Self::Handler(error) => write!(formatter, "runtime message handler: {error}"),
        }
    }
}

impl std::error::Error for MessageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Handler(error) => Some(error),
            Self::MismatchedExtension { .. } | Self::TooLarge { .. } => None,
        }
    }
}

/// Evaluates `handler` in `host` for one runtime message, returning the reply
/// when the handler expression produces one other than `undefined`.
///
/// `handler` sees `message` (the payload string) and `sender` (an object with
/// `id`, `context`, `url`, `frameId`, and `isTopFrame`).
///
/// # Errors
/// Returns [`MessageError::MismatchedExtension`], [`MessageError::TooLarge`],
/// or [`MessageError::Handler`] when the script is rejected or fails.
pub fn send_runtime_message(
    host: &mut ExtensionHost,
    handler: &str,
    sender: &MessageSender,
    payload: &str,
) -> Result<Option<String>, MessageError> {
    if sender.extension != *host.id() {
        return Err(MessageError::MismatchedExtension {
            sender: sender.extension.clone(),
            host: host.id().clone(),
        });
    }
    if payload.len() > MAX_RUNTIME_MESSAGE_BYTES {
        return Err(MessageError::TooLarge {
            bytes: payload.len(),
            limit: MAX_RUNTIME_MESSAGE_BYTES,
        });
    }
    host.on_message(handler, sender, payload)
        .map_err(MessageError::Handler)
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_RUNTIME_MESSAGE_BYTES, MessageError, MessageSender, SenderContext, send_runtime_message,
    };
    use crate::{ExtensionHost, ExtensionId};

    fn id(text: &str) -> Result<ExtensionId, String> {
        ExtensionId::new(text).map_err(|e| e.to_string())
    }

    #[test]
    fn content_script_messages_its_extension_and_sender_is_forged_by_engine() -> Result<(), String>
    {
        let ext = id("ext_msg")?;
        let mut host = ExtensionHost::new(ext.clone()).map_err(|e| e.to_string())?;
        let sender = MessageSender {
            extension: ext.clone(),
            context: SenderContext::ContentScript,
            url: "https://site.example/page".to_owned(),
            frame_id: 2,
            is_top_frame: false,
        };
        let reply = send_runtime_message(
            &mut host,
            "sender.context === 'content_script' && sender.frameId === 2 && message === 'ping' ? 'pong' : undefined",
            &sender,
            "ping",
        )
        .map_err(|e| e.to_string())?;
        assert_eq!(reply.as_deref(), Some("pong"));
        let none = send_runtime_message(&mut host, "undefined", &sender, "ping")
            .map_err(|e| e.to_string())?;
        assert_eq!(none, None);

        let other = id("ext_other")?;
        let mut other_host = ExtensionHost::new(other.clone()).map_err(|e| e.to_string())?;
        let mismatch = send_runtime_message(&mut other_host, "'x'", &sender, "ping");
        assert!(matches!(
            mismatch,
            Err(MessageError::MismatchedExtension { .. })
        ));

        // Bindings persist in the extension host realm across messages.
        send_runtime_message(
            &mut host,
            "(globalThis.secret = 'a', undefined)",
            &sender,
            "x",
        )
        .map_err(|e| e.to_string())?;
        let persisted = send_runtime_message(&mut host, "globalThis.secret", &sender, "x")
            .map_err(|e| e.to_string())?;
        assert_eq!(persisted.as_deref(), Some("a"));

        let oversized = "x".repeat(MAX_RUNTIME_MESSAGE_BYTES + 1);
        let too_large = send_runtime_message(&mut host, "'ok'", &sender, &oversized);
        assert!(matches!(too_large, Err(MessageError::TooLarge { .. })));
        Ok(())
    }
}
