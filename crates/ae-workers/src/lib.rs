#![forbid(unsafe_code)]

//! In-process worker mailboxes.
//!
//! Spec: HTML §10 dedicated workers, shared workers, and service workers, plus
//! a worklet message port, and HTML §9.5 structured clone transfer. These
//! types are queues and a frame clock. They are not OS threads, a JavaScript
//! realm, or a display.
//!
//! A service worker claims only clients that already exist, and only after
//! activation. `intercept` returns a recorded response for a claimed client
//! whose URL is inside the registration scope. An unclaimed client or a
//! missing route is `Ok(None)`.
//!
//! The worklet port uses the integer deadline `origin + (n * 1_000_000_000) / hz`.
//! A late wake counts skipped frames as scheduler accounting. It does not
//! claim that a display presented those frames.

mod dedicated;
mod error;
mod message;
mod service;
mod shared;
mod worklet;

pub use dedicated::DedicatedChannel;
pub use error::WorkerError;
pub use service::{RecordedResponse, ServiceState, ServiceWorker};
pub use shared::SharedWorker;
pub use worklet::{WorkletFrame, WorkletPort};
