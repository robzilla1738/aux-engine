#![forbid(unsafe_code)]
#![cfg(target_os = "macos")]

//! Live macOS Seatbelt enforcement tests for all six role profiles and the font broker.

use std::fs;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ae_sandbox::macos::font_broker::{FontBroker, FontBrokerError};
use ae_sandbox::{
    SandboxProfile, SandboxScope, apply_current_process_sandbox_with_scope,
    run_sandbox_self_test_for,
};

fn parse_role(name: &str) -> Option<SandboxProfile> {
    match name {
        "renderer" => Some(SandboxProfile::Renderer),
        "decoder" => Some(SandboxProfile::Decoder),
        "network" => Some(SandboxProfile::Network),
        "storage" => Some(SandboxProfile::Storage),
        "gpu" => Some(SandboxProfile::Gpu),
        "extension-host" => Some(SandboxProfile::ExtensionHost),
        _ => None,
    }
}

fn temp_dir(label: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let dir =
        std::env::temp_dir().join(format!("ae-sb-role-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(fs::canonicalize(dir)?)
}

fn run_role_child(
    role: &str,
    scope_dir: Option<&PathBuf>,
    connect_port: Option<u16>,
) -> Result<(), Box<dyn std::error::Error>> {
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.args(["--exact", "role_probe_child", "--nocapture"])
        .env("AE_SB_ROLE_PROBE", role);
    if let Some(dir) = scope_dir {
        cmd.env("AE_SB_SCOPE_DIR", dir);
    }
    if let Some(port) = connect_port {
        cmd.env("AE_SB_CONNECT_PORT", port.to_string());
    }
    let output = cmd.output()?;
    if !output.status.success() {
        return Err(format!(
            "role {role} probe failed (status={}): stdout={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}

#[test]
fn role_probe_child() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(role_name) = std::env::var("AE_SB_ROLE_PROBE") else {
        return Ok(());
    };
    let profile = parse_role(&role_name).ok_or("unknown AE_SB_ROLE_PROBE")?;
    let scope = SandboxScope {
        allowed_rw_dir: std::env::var_os("AE_SB_SCOPE_DIR").map(PathBuf::from),
    };

    apply_current_process_sandbox_with_scope(profile, &scope)?;

    let report = run_sandbox_self_test_for(profile, &scope);
    assert!(
        report.is_enforced(),
        "role {role_name} left checks unenforced: {:?}",
        report.failed_checks
    );

    if let Some(dir) = &scope.allowed_rw_dir {
        let marker = dir.join("allowed.txt");
        fs::write(&marker, b"ok")?;
        assert_eq!(fs::read(&marker)?, b"ok");
    }

    if let Ok(port_str) = std::env::var("AE_SB_CONNECT_PORT") {
        let port: u16 = port_str.parse()?;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
        drop(stream);
    }
    Ok(())
}

#[test]
fn all_six_macos_roles_enforce_least_privilege() -> Result<(), Box<dyn std::error::Error>> {
    for role in ["renderer", "decoder", "gpu", "extension-host"] {
        run_role_child(role, None, None)?;
    }

    let storage_dir = temp_dir("storage")?;
    let storage_res = run_role_child("storage", Some(&storage_dir), None);
    let _ = fs::remove_dir_all(&storage_dir);
    storage_res?;

    // Unscoped storage must still deny all filesystem access.
    run_role_child("storage", None, None)?;

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let cache_dir = temp_dir("network-cache")?;
    let net_res = run_role_child("network", Some(&cache_dir), Some(port));
    let _ = fs::remove_dir_all(&cache_dir);
    net_res?;
    Ok(())
}

#[test]
fn system_font_broker_serves_real_fonts_and_rejects_non_fonts()
-> Result<(), Box<dyn std::error::Error>> {
    let broker = FontBroker::system_default();
    let fonts = broker.list_fonts();
    assert!(!fonts.is_empty(), "expected macOS system fonts");
    let first = &fonts[0];
    let bytes = broker.open_font(first)?;
    assert_ne!(bytes, []);
    assert!(matches!(
        broker.open_font(std::path::Path::new("/etc/hosts")),
        Err(FontBrokerError::Denied(_))
    ));
    Ok(())
}
