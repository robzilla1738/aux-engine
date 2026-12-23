//! `HOST-12`: how the kernel treats a decoder child that does not behave.

use std::os::unix::fs::PermissionsExt as _;

use ae_kernel::decoder::{DecoderPool, DecoderService};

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
