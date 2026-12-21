#![forbid(unsafe_code)]

//! Manifest V3 declarative request rules and Manifest V2 blocking `webRequest`.
//!
//! Extension script runs in an isolated [`ExtensionHost`] backed by `ae-js-vm`.
//! That realm is not a page realm. Native messaging is a length-prefixed frame.
//! There is no declarative-rule count cap.
//!
//! This crate does not claim that uBlock Origin, 1Password, React `DevTools`,
//! or Vimium load or pass.

mod content_script;
mod error;
mod gate;
mod host;
mod manifest;
mod match_pattern;
mod messaging;
mod native;
mod rules;
mod storage;

pub use content_script::{
    ContentScript, ContentScriptRegistry, InjectedScript, MAX_CONTENT_SCRIPT_BYTES, RunAt,
};
pub use error::ExtensionError;
pub use gate::{Blocker, Decision, FilterEngine, RequestContext};
pub use host::{ExtensionHost, ExtensionId};
pub use manifest::{Manifest, parse_manifest};
pub use match_pattern::{HostPattern, MatchPattern, PatternScheme};
pub use messaging::{
    MAX_RUNTIME_MESSAGE_BYTES, MessageError, MessageSender, SenderContext, send_runtime_message,
};
pub use native::{
    MAX_BROWSER_TO_HOST_MESSAGE_BYTES, MAX_NATIVE_MESSAGE_BYTES, NativeMessageError, decode_frame,
    decode_json_message, encode_json_message, read_frame, write_frame,
};
pub use rules::{
    DeclarativeRule, RedirectUrl, RequestAction, ResourceKind, RuleAction, RuleCondition,
};
pub use storage::{ExtensionStorage, StorageArea, StorageError};
