#![forbid(unsafe_code)]

//! `SandboxedChild::terminate` is what stands between a child and its
//! successor: it must not report success while anything can still answer on the
//! old child's socket.

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ae_sandbox::{SandboxProfile, spawn_sandboxed_child};

/// A child whose worker is a second process that outlives it by `linger`, as
/// the worker of a PID-namespace supervisor does for a moment.
struct Lingering {
    dir: PathBuf,
}

impl Lingering {
    fn new(tag: &str, linger: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("ae-terminate-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let at = dir.display();
        std::fs::write(
            dir.join("child"),
            format!(
                "#!/bin/sh\n( /bin/sleep {linger}; : > '{at}/worker-gone' ) &\n: > '{at}/ready'\nexec /bin/sleep 30\n"
            ),
        )?;
        std::fs::set_permissions(dir.join("child"), std::fs::Permissions::from_mode(0o700))?;
        Ok(Self { dir })
    }

    /// Spawns it, waits until the worker exists, and terminates it.
    fn terminate(&self, deadline: Duration) -> Result<bool, Box<dyn std::error::Error>> {
        let mut child = spawn_sandboxed_child(&self.dir.join("child"), SandboxProfile::Decoder)?;
        let started = Instant::now();
        while !self.dir.join("ready").exists() {
            assert!(started.elapsed() < Duration::from_secs(10), "no worker");
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(child.terminate(deadline))
    }

    fn worker_is_gone(&self) -> bool {
        self.dir.join("worker-gone").exists()
    }
}

impl Drop for Lingering {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn terminate_returns_only_after_the_worker_has_gone() -> Result<(), Box<dyn std::error::Error>> {
    let child = Lingering::new("waits", "1")?;
    assert!(child.terminate(Duration::from_secs(10))?);
    assert!(child.worker_is_gone(), "returned while the worker ran");
    Ok(())
}

#[test]
fn terminate_says_so_when_the_worker_stays() -> Result<(), Box<dyn std::error::Error>> {
    let child = Lingering::new("stays", "3")?;
    assert!(!child.terminate(Duration::from_millis(300))?);
    assert!(!child.worker_is_gone());
    Ok(())
}
