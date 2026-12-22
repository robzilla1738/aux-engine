#![no_main]
#![forbid(unsafe_code)]

//! Totality target for `ae-agent` cold store snapshots, session recordings, and `NodeRef` syntax.

use ae_agent::{NodeRef, SessionRecording, restore_store_cold};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = restore_store_cold(data);
    if let Ok(recording) = SessionRecording::from_bytes(data) {
        let _ = recording.to_bytes();
    }
    let text = String::from_utf8_lossy(data);
    let _ = NodeRef::parse(&text);
});
