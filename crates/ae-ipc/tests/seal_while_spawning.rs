#![forbid(unsafe_code)]
//! Sealing a read-only object while another thread starts child processes, as a
//! browser does when it sends a large message while a renderer is spawning.

use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::CommandExt as _;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use ae_ipc::shm::Ring;

#[test]
fn read_only_objects_are_created_while_children_are_forked()
-> Result<(), Box<dyn std::error::Error>> {
    let stop = AtomicBool::new(false);
    let payload = vec![7_u8; 4 << 20];
    // Naming the user makes the spawn fork instead of `posix_spawn`, so the
    // child holds a copy of every mapping until it executes.
    let uid = std::fs::metadata(std::env::current_exe()?)?.uid();
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let _ = Command::new("true").uid(uid).status();
                }
            });
        }
        let result =
            (0..300).try_for_each(|_| Ring::create_readonly("seal-test", &payload).map(drop));
        stop.store(true, Ordering::Relaxed);
        result
    })?;
    Ok(())
}
