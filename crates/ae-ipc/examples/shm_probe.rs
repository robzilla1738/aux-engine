//! Manual cross-process probe for the shared-memory ring: one process creates,
//! another opens the same name. Not a test because it needs a real child.
#![allow(clippy::print_stdout, clippy::unwrap_used, clippy::expect_used)]

use std::io::BufRead;

fn main() {
    if std::env::args().nth(1).as_deref() == Some("child") {
        let ring = ae_ipc::shm::Ring::create("ae-xproc", 64).expect("create");
        println!("NAME {}", ring.name());
        // Keep the object alive until the parent is done.
        std::thread::sleep(std::time::Duration::from_secs(5));
        return;
    }
    let exe = std::env::current_exe().expect("exe");
    let mut child = std::process::Command::new(exe)
        .arg("child")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn");
    let stdout = child.stdout.take().expect("stdout");
    let mut name = String::new();
    for line in std::io::BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        if let Some(rest) = line.strip_prefix("NAME ") {
            rest.clone_into(&mut name);
            break;
        }
    }
    match ae_ipc::shm::Ring::open(&name, 64) {
        Ok(ring) => println!("cross-process open ok {}", ring.len()),
        Err(err) => println!("cross-process open failed: {err}"),
    }
    let _ = child.kill();
    let _ = child.wait();
}
