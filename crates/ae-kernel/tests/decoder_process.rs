//! `HOST-12`: how the kernel treats a decoder child that does not behave.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use ae_kernel::decoder::{DecoderError, DecoderPool, DecoderService};

/// Serializes these tests because a fork started by one test thread inherits
/// another thread's still-open write descriptor for a probe script, making
/// `exec` of that script fail with `ETXTBSY` on Linux. Holding this for the
/// whole test also covers the `kill` commands and decoder restarts each test
/// can launch.
static PROCESS_TEST_LOCK: Mutex<()> = Mutex::new(());

fn serial_process_test() -> MutexGuard<'static, ()> {
    PROCESS_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Creates a fresh probe directory, clearing any stale copy from a reaped run
/// that had the same process id.
fn probe_dir(name: &str) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("ae-decoder-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn read_numeric_pid(pid_file: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(pid_file).ok()?;
    let pid = raw.trim();
    if pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(pid.to_owned())
}

/// Waits a bounded time for the fake child to publish its numeric pid.
fn wait_for_pid(pid_file: &Path, limit: Duration) -> Result<String, Box<dyn std::error::Error>> {
    let started = Instant::now();
    loop {
        if let Some(pid) = read_numeric_pid(pid_file) {
            return Ok(pid);
        }
        if started.elapsed() >= limit {
            return Err(format!(
                "decoder child did not publish its pid at {}",
                pid_file.display()
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_child_with_a_malformed_handshake_is_reaped() -> Result<(), Box<dyn std::error::Error>> {
    let _guard = serial_process_test();
    let dir = probe_dir("handshake")?;
    let pid_file = dir.join("pid");
    let go_file = dir.join("go");
    let program = dir.join("decoder");
    // Publish the pid, wait for the test to release it, then write one frame of
    // one meaningless byte on the IPC descriptor and stay.
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nwhile [ ! -e '{}' ]; do /bin/sleep 0.01; done\nprintf '\\001\\000\\000\\000\\377' >&3\nexec /bin/sleep 30\n",
            pid_file.display(),
            go_file.display()
        ),
    )?;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700))?;

    let mut service = DecoderService::new(program);
    let (finished, outcome) = mpsc::channel();
    let warm = std::thread::spawn(move || {
        let _ = finished.send(service.warm());
    });
    let started = Instant::now();
    let pid = loop {
        if let Some(pid) = read_numeric_pid(&pid_file) {
            break pid;
        }
        match outcome.try_recv() {
            Ok(outcome) => {
                let _ = warm.join();
                let _ = std::fs::remove_dir_all(&dir);
                return Err(format!("decoder warm returned before its pid: {outcome:?}").into());
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                warm.join().map_err(|_| "decoder warm thread panicked")?;
                let _ = std::fs::remove_dir_all(&dir);
                return Err("decoder warm thread exited without an outcome".into());
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if started.elapsed() >= Duration::from_secs(2) {
            let _ = std::fs::write(&go_file, b"");
            let _ = outcome.recv_timeout(Duration::from_secs(2));
            let _ = warm.join();
            let _ = std::fs::remove_dir_all(&dir);
            return Err(format!(
                "decoder child did not publish its pid at {}",
                pid_file.display()
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    std::fs::write(&go_file, b"")?;
    let outcome = outcome.recv_timeout(Duration::from_secs(5))?;
    warm.join().map_err(|_| "decoder warm thread panicked")?;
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
    assert!(
        matches!(
            &outcome,
            Err(DecoderError::Crashed { reason }) if reason == "decoder frame truncated"
        ),
        "{outcome:?}"
    );
    assert!(!still_there, "the decoder child {pid} was left behind");
    Ok(())
}

/// Spec: Aux Engine SPEC §4 — a decoder is spawned per site.
#[test]
fn each_site_has_a_decoder_of_its_own() -> Result<(), Box<dyn std::error::Error>> {
    let _guard = serial_process_test();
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
    let _guard = serial_process_test();
    let dir = probe_dir("mute")?;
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

    // The timeout must still be short for the test, but long enough that a
    // loaded runner schedules the shell and it publishes its pid first.
    let mut service = DecoderService::new(program).with_timeout(Duration::from_millis(500));
    let first_started = Instant::now();
    let outcome = service.warm();
    let first_wait = first_started.elapsed();
    let pid = wait_for_pid(&pid_file, Duration::from_secs(2))?;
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
    let _guard = serial_process_test();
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
