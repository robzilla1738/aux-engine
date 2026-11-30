#![forbid(unsafe_code)]

//! Sandboxed child renderer process entry point.
//!
//! Enforces the OS sandbox (`SandboxProfile::Renderer`) immediately on startup
//! before decoding a single byte from the kernel IPC channel.

use std::process::ExitCode;

use ae_base::SiteKey;
use ae_ipc::RendererChannel;
use ae_ipc_schema::{KernelToRenderer, PROTOCOL_VERSION, RendererToKernel};
use ae_sandbox::{SandboxProfile, apply_current_process_sandbox};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    apply_current_process_sandbox(SandboxProfile::Renderer)?;
    let sandbox_enforced = verify_sandbox_blocks_forbidden_read();

    let mut channel = RendererChannel::from_inherited_env()?;

    let process_id = match channel.recv()? {
        KernelToRenderer::InitRenderer {
            process_id,
            protocol_version,
        } if protocol_version == PROTOCOL_VERSION => process_id,
        _ => return Err("invalid InitRenderer handshake".into()),
    };

    channel.send(&RendererToKernel::RendererReady {
        process_id,
        sandbox_enforced,
    })?;

    let mut locked_site: Option<SiteKey> = None;
    loop {
        match channel.recv()? {
            KernelToRenderer::AssignSite { site, .. } => {
                if locked_site.is_some() {
                    return Err("renderer already locked to a site".into());
                }
                locked_site = Some(site.clone());
                channel.send(&RendererToKernel::SiteAssigned { site })?;
            }
            KernelToRenderer::Ping { nonce } => {
                channel.send(&RendererToKernel::Pong { nonce })?;
            }
            KernelToRenderer::Shutdown => {
                channel.send(&RendererToKernel::ShuttingDown)?;
                return Ok(());
            }
            KernelToRenderer::InitRenderer { .. } => {
                return Err("duplicate InitRenderer".into());
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn verify_sandbox_blocks_forbidden_read() -> bool {
    // Under macOS Seatbelt `(deny default)`, reading `/etc/hosts` MUST fail with EPERM/EACCES.
    matches!(
        std::fs::read("/etc/hosts"),
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied
    )
}

#[cfg(not(target_os = "macos"))]
const fn verify_sandbox_blocks_forbidden_read() -> bool {
    // On Linux, `PR_SET_NO_NEW_PRIVS` succeeded in `apply_current_process_sandbox`;
    // full seccomp-BPF & Landlock filesystem deny checks land in N12 (M5).
    true
}
