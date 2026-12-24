//! `HOST-12`: how the kernel treats a decoder child that does not behave.

use std::os::unix::fs::PermissionsExt as _;
use std::time::{Duration, Instant};

use ae_kernel::decoder::{DecoderError, DecoderPool, DecoderService};

#[test]
fn a_child_with_a_malformed_handshake_is_reaped() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("ae-decoder-handshake-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let pid_file = dir.join("pid");
    let program = dir.join("decoder");
    // One frame of one meaningless byte on the IPC descriptor, then it stays.
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nprintf '\\001\\000\\000\\000\\377' >&3\nexec /bin/sleep 30\n",
            pid_file.display()
        ),
    )?;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700))?;

    let mut service = DecoderService::new(program);
    let outcome = service.warm();
    let pid = std::fs::read_to_string(&pid_file)?.trim().to_owned();
    // Signal 0 reaches a running child and one that exited but was not reaped.
    let still_there = std::process::Command::new("kill")
        .args(["-0", &pid])
        .stderr(std::process::Stdio::null())
        .status()?
        .success();
    if still_there {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid])
            .status();
    }
    std::fs::remove_dir_all(&dir)?;
    assert!(outcome.is_err(), "{outcome:?}");
    assert!(!still_there, "the decoder child {pid} was left behind");
    Ok(())
}

/// Spec: Aux Engine SPEC §4 — a decoder is spawned per site.
#[test]
fn each_site_has_a_decoder_of_its_own() -> Result<(), Box<dyn std::error::Error>> {
    let pool = DecoderPool::new(env!("CARGO_BIN_EXE_ae-decoder").into());
    let pid = |site: &str| {
        let service = pool.for_site(site);
        let mut service = service.lock().map_err(|_| "poisoned")?;
        Ok::<_, Box<dyn std::error::Error>>(service.warm()?)
    };
    let first = pid("https://one.example")?;
    let second = pid("https://two.example")?;
    assert_ne!(first, second, "two sites shared a decoder");
    assert_eq!(
        pid("https://one.example")?,
        first,
        "a site kept its decoder"
    );
    Ok(())
}

#[test]
fn a_decoder_that_never_becomes_ready_is_reaped_and_backs_off()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("ae-decoder-mute-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let starts = dir.join("starts");
    let pid_file = dir.join("pid");
    let program = dir.join("decoder");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\necho $$ >> '{}'\necho $$ > '{}'\nexec /bin/sleep 30\n",
            starts.display(),
            pid_file.display()
        ),
    )?;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700))?;

    let mut service = DecoderService::new(program).with_timeout(Duration::from_millis(150));
    let first_started = Instant::now();
    let outcome = service.warm();
    let first_wait = first_started.elapsed();
    let pid = std::fs::read_to_string(&pid_file)?.trim().to_owned();
    let still_there = std::process::Command::new("kill")
        .args(["-0", &pid])
        .stderr(std::process::Stdio::null())
        .status()?
        .success();
    if still_there {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid])
            .status();
    }
    let after_first = std::fs::read_to_string(&starts)?.lines().count();
    let second_started = Instant::now();
    let again = service.warm();
    let second_wait = second_started.elapsed();
    let after_second = std::fs::read_to_string(&starts)?.lines().count();
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        matches!(outcome, Err(DecoderError::Crashed { .. })),
        "{outcome:?}"
    );
    assert!(
        matches!(again, Err(DecoderError::Crashed { .. })),
        "{again:?}"
    );
    assert!(
        !still_there,
        "the silent decoder child {pid} was left behind"
    );
    assert!(
        first_wait < Duration::from_secs(2),
        "startup waited {first_wait:?}"
    );
    assert!(
        second_wait < Duration::from_secs(1),
        "backoff waited {second_wait:?}"
    );
    assert_eq!(after_first, 1, "the first startup ran once");
    assert_eq!(after_second, 1, "the backoff started another decoder child");
    Ok(())
}

fn make_bmp_1x1(r: u8, g: u8, b: u8) -> Vec<u8> {
    let mut out = vec![0_u8; 58];
    out[0..2].copy_from_slice(b"BM");
    out[2..6].copy_from_slice(&58_u32.to_le_bytes());
    out[10..14].copy_from_slice(&54_u32.to_le_bytes());
    out[14..18].copy_from_slice(&40_u32.to_le_bytes());
    out[18..22].copy_from_slice(&1_i32.to_le_bytes());
    out[22..26].copy_from_slice(&1_i32.to_le_bytes());
    out[26..28].copy_from_slice(&1_u16.to_le_bytes());
    out[28..30].copy_from_slice(&24_u16.to_le_bytes());
    out[34..38].copy_from_slice(&4_u32.to_le_bytes());
    out[54] = b;
    out[55] = g;
    out[56] = r;
    out
}

#[test]
fn an_exited_decoder_is_reported_and_replaced() -> Result<(), Box<dyn std::error::Error>> {
    let mut service = DecoderService::new(env!("CARGO_BIN_EXE_ae-decoder").into());
    let first_pid = service.warm()?;
    let bmp = make_bmp_1x1(0x12, 0x34, 0x56);
    let killed = std::process::Command::new("kill")
        .args(["-9", &first_pid.to_string()])
        .status()?;
    assert!(killed.success());
    let started = Instant::now();
    loop {
        match service.decode_image(&bmp) {
            Ok(image) => assert_eq!(image.pixels, [0x12, 0x34, 0x56, 0xFF]),
            Err(DecoderError::Crashed { .. }) => break,
            Err(other) => return Err(other.into()),
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "an exited decoder must be reported as crashed"
        );
    }
    let recovered = service.decode_image(&bmp)?;
    assert_eq!(recovered.pixels, [0x12, 0x34, 0x56, 0xFF]);
    let second_pid = service.child_pid().ok_or("no replacement decoder pid")?;
    assert_ne!(second_pid, first_pid, "the exited decoder was reused");
    assert!(service.stats().crashes >= 1, "the exit was not counted");
    service.shutdown()?;
    Ok(())
}
