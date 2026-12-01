#![forbid(unsafe_code)]

//! Manifest V3 declarative request rules and Manifest V2 blocking `webRequest`.
//!
//! Extension script runs in an isolated [`ExtensionHost`] backed by `ae-js-vm`.
//! That realm is not a page realm. Native messaging is a length-prefixed frame.
//! There is no declarative-rule count cap.
//!
//! This crate does not claim that uBlock Origin, 1Password, React `DevTools`,
//! or Vimium load or pass.

mod error;
mod gate;
mod host;
mod native;
mod rules;

pub use error::ExtensionError;
pub use gate::{Blocker, Decision, FilterEngine};
pub use host::{ExtensionHost, ExtensionId};
pub use native::{
    MAX_NATIVE_MESSAGE_BYTES, NativeMessageError, decode_frame, read_frame, write_frame,
};
pub use rules::{DeclarativeRule, RedirectUrl, RequestAction, ResourceKind, RuleAction};
