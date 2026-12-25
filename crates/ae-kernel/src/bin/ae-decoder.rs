#![forbid(unsafe_code)]

//! Sandboxed media/document decoder child process (`HOST-12`).
//!
//! Applies [`SandboxProfile::Decoder`] and runs the negative self-test before
//! adopting the inherited IPC channel or reading a single byte of untrusted
//! input. All untrusted payloads and decoded outputs cross the boundary in
//! kernel-allocated shared-memory [`Ring`] objects passed over `SCM_RIGHTS`
//! so this child never invokes `shm_open` or `memfd_create`.

use std::io::{self, Write};
use std::process::ExitCode;

use ae_ipc::RendererChannel;
use ae_ipc::shm::Ring;
use ae_kernel::{
    DecoderErrorCode, DecoderRequest, DecoderResponse, DecoderRole, MAX_DECODER_INPUT_BYTES,
    MAX_DECODER_OUTPUT_BYTES, decode_request, encode_ready, encode_response, inspect_font_bytes,
};
use ae_sandbox::{SandboxProfile, apply_current_process_sandbox, run_sandbox_self_test};

const EXIT_NOT_ISOLATED: u8 = 4;
const EXIT_IPC: u8 = 5;

struct DecodedOutput {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
}

fn handle_decode(
    role: DecoderRole,
    input: &[u8],
    param0: u32,
    param1: u32,
    param2: u32,
) -> Result<DecodedOutput, (DecoderErrorCode, String)> {
    match role {
        DecoderRole::Image => {
            let image = ae_codec::decode_image(input)
                .map_err(|err| (DecoderErrorCode::InvalidInput, err.to_string()))?;
            let mut rgba = image.rgba().to_vec();
            // Colour management parses more untrusted bytes (the embedded
            // ICC profile), so it belongs in this sandbox, not the caller.
            if let Ok(Some(profile)) = ae_codec::extract_icc_profile(input)
                && let Ok(matrix) = ae_codec::parse_icc_profile(&profile)
            {
                matrix.apply_rgba(&mut rgba);
            }
            Ok(DecodedOutput {
                bytes: rgba,
                width: image.width(),
                height: image.height(),
            })
        }
        DecoderRole::Font => {
            let info = inspect_font_bytes(input)
                .map_err(|err| (DecoderErrorCode::InvalidInput, err.to_owned()))?;
            Ok(DecodedOutput {
                bytes: info.format.into_bytes(),
                width: u32::from(info.table_count),
                height: 0,
            })
        }
        DecoderRole::Audio => Err((
            DecoderErrorCode::UnsupportedFormat,
            "audio container decoding awaits MEDIA-01".to_owned(),
        )),
        DecoderRole::Video => Err((
            DecoderErrorCode::UnsupportedFormat,
            "video container decoding awaits MEDIA-03".to_owned(),
        )),
        DecoderRole::Pdf => {
            if param1 == 0 && param2 == 0 {
                let text = ae_pdf::extract_text(input)
                    .map_err(|err| (DecoderErrorCode::InvalidInput, err.to_string()))?;
                Ok(DecodedOutput {
                    bytes: text.into_bytes(),
                    width: 0,
                    height: 0,
                })
            } else {
                let page_idx = usize::try_from(param0).map_err(|_| {
                    (
                        DecoderErrorCode::LimitExceeded,
                        "page index overflow".to_owned(),
                    )
                })?;
                let scale = f64::from(param1) / 100.0;
                let page = ae_pdf::render_page(input, page_idx, scale)
                    .map_err(|err| (DecoderErrorCode::InvalidInput, err.to_string()))?;
                Ok(DecodedOutput {
                    bytes: page.rgba().to_vec(),
                    width: page.width(),
                    height: page.height(),
                })
            }
        }
    }
}

fn install_output(
    capacity: u64,
    fd: Option<std::os::fd::OwnedFd>,
) -> Result<(Ring, Vec<u8>), (u8, String)> {
    let cap =
        usize::try_from(capacity).map_err(|_| (EXIT_IPC, "output capacity overflow".to_owned()))?;
    if cap > MAX_DECODER_OUTPUT_BYTES {
        return Err((EXIT_IPC, "output capacity exceeds 64 MiB".to_owned()));
    }
    let Some(out_fd) = fd else {
        return Err((EXIT_IPC, "missing output SHM descriptor".to_owned()));
    };
    let ring = Ring::from_fd(out_fd, cap).map_err(|err| (EXIT_IPC, err.to_string()))?;
    ring.check_magic()
        .map_err(|err| (EXIT_IPC, err.to_string()))?;
    let resp = encode_response(&DecoderResponse::Ok {
        req_id: 0,
        out_len: 0,
        width: 0,
        height: 0,
    });
    Ok((ring, resp))
}

fn read_input_and_decode(
    role: DecoderRole,
    input_len: u64,
    fd: Option<std::os::fd::OwnedFd>,
    param0: u32,
    param1: u32,
    param2: u32,
) -> Result<DecodedOutput, (DecoderErrorCode, String)> {
    let len = usize::try_from(input_len).map_err(|_| {
        (
            DecoderErrorCode::LimitExceeded,
            "input length overflow".to_owned(),
        )
    })?;
    if len > MAX_DECODER_INPUT_BYTES {
        return Err((
            DecoderErrorCode::LimitExceeded,
            "input payload exceeds 64 MiB".to_owned(),
        ));
    }
    let Some(in_fd) = fd else {
        return Err((
            DecoderErrorCode::InvalidInput,
            "missing input SHM descriptor".to_owned(),
        ));
    };
    let ring = Ring::from_fd(in_fd, len)
        .map_err(|err| (DecoderErrorCode::InvalidInput, err.to_string()))?;
    ring.check_magic()
        .map_err(|err| (DecoderErrorCode::InvalidInput, err.to_string()))?;
    if len > ring.slot_bytes() {
        return Err((
            DecoderErrorCode::LimitExceeded,
            "input length exceeds SHM slot".to_owned(),
        ));
    }
    let input = ring.slot()[..len].to_vec();
    drop(ring);
    let output = handle_decode(role, &input, param0, param1, param2)?;
    if output.bytes.len() > MAX_DECODER_OUTPUT_BYTES {
        return Err((
            DecoderErrorCode::LimitExceeded,
            "decoded output exceeds 64 MiB".to_owned(),
        ));
    }
    Ok(output)
}

fn write_decode_response(
    req_id: u64,
    out_ring: Option<&mut Ring>,
    result: Result<DecodedOutput, (DecoderErrorCode, String)>,
) -> Result<Vec<u8>, (u8, String)> {
    match result {
        Ok(output) => {
            let Some(ring) = out_ring else {
                return Err((EXIT_IPC, "missing output SHM ring".to_owned()));
            };
            let out_len = output.bytes.len();
            if out_len > ring.slot_bytes() {
                return Ok(encode_response(&DecoderResponse::NeedBuffer {
                    req_id,
                    required_bytes: u64::try_from(out_len).unwrap_or(u64::MAX),
                }));
            }
            ring.check_magic()
                .map_err(|err| (EXIT_IPC, err.to_string()))?;
            ring.slot_mut().map_err(|err| (EXIT_IPC, err.to_string()))?[..out_len]
                .copy_from_slice(&output.bytes);
            Ok(encode_response(&DecoderResponse::Ok {
                req_id,
                out_len: u64::try_from(out_len).unwrap_or(u64::MAX),
                width: output.width,
                height: output.height,
            }))
        }
        Err((code, detail)) => Ok(encode_response(&DecoderResponse::Error {
            req_id,
            code,
            detail,
        })),
    }
}

fn run() -> Result<(), (u8, String)> {
    apply_current_process_sandbox(SandboxProfile::Decoder)
        .map_err(|err| (EXIT_NOT_ISOLATED, format!("sandbox apply failed: {err}")))?;
    let report = run_sandbox_self_test();
    if !report.is_enforced() {
        return Err((
            EXIT_NOT_ISOLATED,
            format!(
                "decoder sandbox not enforced: {}",
                report.failed_checks.join(", ")
            ),
        ));
    }

    let mut channel = RendererChannel::from_inherited_env()
        .map_err(|err| (EXIT_IPC, format!("inherited IPC fd failed: {err}")))?;
    channel
        .send_raw(&encode_ready(true, std::process::id()))
        .map_err(|err| (EXIT_IPC, format!("handshake send failed: {err}")))?;

    let mut out_ring: Option<Ring> = None;

    loop {
        let raw = channel
            .recv_raw()
            .map_err(|err| (EXIT_IPC, format!("request recv failed: {err}")))?;
        let req = decode_request(&raw).map_err(|err| (EXIT_IPC, err.to_owned()))?;
        let fd = channel.take_fd();

        let resp = match req {
            DecoderRequest::Shutdown => return Ok(()),
            DecoderRequest::SetOutput { capacity } => {
                let (ring, resp) = install_output(capacity, fd)?;
                out_ring = Some(ring);
                resp
            }
            DecoderRequest::Decode {
                req_id,
                role,
                input_len,
                param0,
                param1,
                param2,
            } => {
                let result = read_input_and_decode(role, input_len, fd, param0, param1, param2);
                write_decode_response(req_id, out_ring.as_mut(), result)?
            }
        };
        channel
            .send_raw(&resp)
            .map_err(|err| (EXIT_IPC, err.to_string()))?;
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err((code, msg)) => {
            let _ = writeln!(io::stderr().lock(), "ae-decoder: {msg}");
            ExitCode::from(code)
        }
    }
}
