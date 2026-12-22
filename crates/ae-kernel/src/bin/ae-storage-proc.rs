#![forbid(unsafe_code)]

//! Sandboxed storage child process hosting `StorageService` for one profile directory.

use std::io::Write as _;

fn main() {
    if let Err(err) = ae_kernel::storage_proc::run_storage_process() {
        let _ = writeln!(std::io::stderr().lock(), "ae-storage-proc: {err}");
        std::process::exit(2);
    }
}
