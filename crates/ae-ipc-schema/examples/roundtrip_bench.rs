#![forbid(unsafe_code)]

//! Measures 64-byte round-trip latency of an `.aeidl`-generated `Input` message
//! over `UnixStream::pair()` against a raw 64-byte `UnixStream::pair()` ping-pong.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::Instant;

use ae_ipc_schema::generated::input::{
    self, EventId, HostToRenderer, InputEvent, KeyAction, KeyEvent,
};
use ae_ipc_schema::generated::types::{NavId, ViewId};

const MSG_LEN: usize = 64;
const WARMUP: usize = 2_000;
const ROUNDS: usize = 5;
const ITERS_PER_ROUND: usize = 4_000;

fn sample_64_byte_message() -> Result<HostToRenderer, &'static str> {
    let view = ViewId::new(7).ok_or("view id")?;
    let event_id = EventId::new(11).ok_or("event id")?;
    Ok(HostToRenderer::Dispatch {
        view,
        nav: NavId::new(3),
        event_id,
        event: InputEvent::Key(KeyEvent {
            action: KeyAction::Down,
            key: "a".to_owned(),
            code: "KeyA".to_owned(),
            text: "abcde".to_owned(),
            modifiers: 0,
            repeat: false,
            is_composing: false,
            timestamp_us: 123_456,
        }),
    })
}

fn percentile_ns(sorted: &[u64], num: usize, den: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (sorted.len().saturating_sub(1) * num) / den;
    sorted[idx]
}

fn bench_raw_round() -> Result<Vec<u64>, String> {
    let (mut client, mut server) = UnixStream::pair().map_err(|e| e.to_string())?;
    let srv = thread::spawn(move || -> Result<(), String> {
        let mut buf = [0_u8; MSG_LEN];
        for _ in 0..(WARMUP + ITERS_PER_ROUND) {
            server.read_exact(&mut buf).map_err(|e| e.to_string())?;
            server.write_all(&buf).map_err(|e| e.to_string())?;
        }
        Ok(())
    });

    let tx = [0x42_u8; MSG_LEN];
    let mut rx = [0_u8; MSG_LEN];
    for _ in 0..WARMUP {
        client.write_all(&tx).map_err(|e| e.to_string())?;
        client.read_exact(&mut rx).map_err(|e| e.to_string())?;
    }
    let mut samples = Vec::with_capacity(ITERS_PER_ROUND);
    for _ in 0..ITERS_PER_ROUND {
        let start = Instant::now();
        client.write_all(&tx).map_err(|e| e.to_string())?;
        client.read_exact(&mut rx).map_err(|e| e.to_string())?;
        samples.push(u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX));
    }
    srv.join().map_err(|_| "raw server panicked".to_owned())??;
    Ok(samples)
}

fn bench_idl_round(msg: &HostToRenderer) -> Result<Vec<u64>, String> {
    let (mut client, mut server) = UnixStream::pair().map_err(|e| e.to_string())?;
    let srv = thread::spawn(move || -> Result<(), String> {
        let mut rx = [0_u8; MSG_LEN];
        let mut tx = Vec::with_capacity(MSG_LEN);
        let mut handles = Vec::new();
        for _ in 0..(WARMUP + ITERS_PER_ROUND) {
            server.read_exact(&mut rx).map_err(|e| e.to_string())?;
            let decoded = input::decode_host_to_renderer(&rx, &[]).map_err(|e| e.to_string())?;
            tx.clear();
            handles.clear();
            input::encode_host_to_renderer_into(&decoded, &mut tx, &mut handles)
                .map_err(|e| e.to_string())?;
            server.write_all(&tx).map_err(|e| e.to_string())?;
        }
        Ok(())
    });

    let mut tx = Vec::with_capacity(MSG_LEN);
    let mut handles = Vec::new();
    let mut rx = [0_u8; MSG_LEN];
    for _ in 0..WARMUP {
        tx.clear();
        handles.clear();
        input::encode_host_to_renderer_into(msg, &mut tx, &mut handles)
            .map_err(|e| e.to_string())?;
        client.write_all(&tx).map_err(|e| e.to_string())?;
        client.read_exact(&mut rx).map_err(|e| e.to_string())?;
        let _ = input::decode_host_to_renderer(&rx, &[]).map_err(|e| e.to_string())?;
    }
    let mut samples = Vec::with_capacity(ITERS_PER_ROUND);
    for _ in 0..ITERS_PER_ROUND {
        let start = Instant::now();
        tx.clear();
        handles.clear();
        input::encode_host_to_renderer_into(msg, &mut tx, &mut handles)
            .map_err(|e| e.to_string())?;
        client.write_all(&tx).map_err(|e| e.to_string())?;
        client.read_exact(&mut rx).map_err(|e| e.to_string())?;
        let _ = input::decode_host_to_renderer(&rx, &[]).map_err(|e| e.to_string())?;
        samples.push(u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX));
    }
    srv.join().map_err(|_| "idl server panicked".to_owned())??;
    Ok(samples)
}

fn bench_codec_only(msg: &HostToRenderer) -> Result<u64, String> {
    let mut tx = Vec::with_capacity(MSG_LEN);
    let mut handles = Vec::new();
    for _ in 0..WARMUP {
        tx.clear();
        handles.clear();
        input::encode_host_to_renderer_into(msg, &mut tx, &mut handles)
            .map_err(|e| e.to_string())?;
        let _ = input::decode_host_to_renderer(&tx, &[]).map_err(|e| e.to_string())?;
    }
    let start = Instant::now();
    for _ in 0..100_000 {
        tx.clear();
        handles.clear();
        input::encode_host_to_renderer_into(msg, &mut tx, &mut handles)
            .map_err(|e| e.to_string())?;
        let decoded = std::hint::black_box(
            input::decode_host_to_renderer(std::hint::black_box(&tx), &[])
                .map_err(|e| e.to_string())?,
        );
        std::hint::black_box(decoded);
    }
    let total_ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    Ok(total_ns / 100_000)
}

#[allow(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::cast_precision_loss
)]
fn main() {
    let msg = match sample_64_byte_message() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };
    let encoded = match input::encode_host_to_renderer(&msg) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("encode error: {e}");
            std::process::exit(1);
        }
    };
    if encoded.bytes.len() != MSG_LEN {
        eprintln!(
            "expected {MSG_LEN}-byte message, got {}",
            encoded.bytes.len()
        );
        std::process::exit(1);
    }

    let mut raw = Vec::with_capacity(ROUNDS * ITERS_PER_ROUND);
    let mut idl = Vec::with_capacity(ROUNDS * ITERS_PER_ROUND);
    for round in 0..ROUNDS {
        let res = if round % 2 == 0 {
            bench_raw_round().and_then(|r| Ok((r, bench_idl_round(&msg)?)))
        } else {
            bench_idl_round(&msg).and_then(|i| Ok((bench_raw_round()?, i)))
        };
        match res {
            Ok((r, i)) => {
                raw.extend(r);
                idl.extend(i);
            }
            Err(e) => {
                eprintln!("bench error: {e}");
                std::process::exit(1);
            }
        }
    }
    raw.sort_unstable();
    idl.sort_unstable();
    let codec_ns = match bench_codec_only(&msg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("bench error: {e}");
            std::process::exit(1);
        }
    };

    let raw_p50 = percentile_ns(&raw, 50, 100);
    let raw_p95 = percentile_ns(&raw, 95, 100);
    let raw_p99 = percentile_ns(&raw, 99, 100);
    let idl_p50 = percentile_ns(&idl, 50, 100);
    let idl_p95 = percentile_ns(&idl, 95, 100);
    let idl_p99 = percentile_ns(&idl, 99, 100);
    let ratio = idl_p50 as f64 / raw_p50.max(1) as f64;
    let total_iters = ROUNDS * ITERS_PER_ROUND;

    println!(
        "{{\n  \"messageBytes\": {MSG_LEN},\n  \"warmupPerRound\": {WARMUP},\n  \"rounds\": {ROUNDS},\n  \"iterations\": {total_iters},\n  \"os\": \"{}\",\n  \"arch\": \"{}\",\n  \"codecEncodeDecodeNs\": {codec_ns},\n  \"rawSocketNs\": {{\"p50\": {raw_p50}, \"p95\": {raw_p95}, \"p99\": {raw_p99}}},\n  \"idlSocketNs\": {{\"p50\": {idl_p50}, \"p95\": {idl_p95}, \"p99\": {idl_p99}}},\n  \"p50Ratio\": {ratio:.4},\n  \"gateLimitRatio\": 2.0,\n  \"passes\": {}\n}}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        ratio <= 2.0
    );
    if ratio > 2.0 {
        std::process::exit(1);
    }
}
