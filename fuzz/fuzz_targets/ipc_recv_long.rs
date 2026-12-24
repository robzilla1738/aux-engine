#![no_main]
#![forbid(unsafe_code)]

//! Totality and round-trip target for framed long messages sent with
//! `send_long` and read with `recv_long`, plus malformed multi-frame streams.

use std::time::Duration;

use ae_ipc::{PROBE_DEADLINE, channel_pair};
use libfuzzer_sys::fuzz_target;

const MAX_BYTES: usize = 512;

fuzz_target!(|data: &[u8]| {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    let body = rest.get(..rest.len().min(MAX_BYTES)).unwrap_or(rest);
    let limit = match mode % 3 {
        0 => body.len(),
        1 => usize::from(mode) % (MAX_BYTES + 1),
        _ => usize::MAX,
    };

    // A well-formed send_long must come back whole from recv_long when it fits.
    if let Ok((mut kernel, mut renderer)) = channel_pair()
        && kernel.send_long(body, limit).is_ok()
        && let Ok(got) = renderer.recv_long(limit, Some(PROBE_DEADLINE))
    {
        assert_eq!(got, body);
    }

    // Arbitrary frame sequences reach the announced-length and framing checks.
    if let Ok((mut kernel, mut renderer)) = channel_pair() {
        let mut offset = 0usize;
        for _ in 0..3 {
            if offset >= body.len() {
                break;
            }
            let take = (body.len() - offset).min(64);
            let frame = &body[offset..offset + take];
            if kernel.send_raw(frame).is_err() {
                break;
            }
            offset += take;
        }
        let _ = renderer.recv_long(limit.min(MAX_BYTES), Some(Duration::from_micros(1)));
    }
});
