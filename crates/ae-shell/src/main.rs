#![forbid(unsafe_code)]

//! Reference shell entry point.
//!
//! Prints the embed ABI version and the accessible names of a built-in
//! button named by `aria-label`. A headed `AppKit` window is not implemented.

use std::io::{self, Write as _};
use std::process::ExitCode;

use ae_a11y::{Attribute, Snapshot, SnapshotNode};
use ae_embed::{ABI_VERSION, Embed};

fn main() -> ExitCode {
    match report() {
        Ok(text) => {
            if write_stdout(&text).is_err() {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(message) => {
            let _ = write_stderr(&message);
            ExitCode::FAILURE
        }
    }
}

fn report() -> Result<String, String> {
    let snapshot = builtin_snapshot()?;
    let embed = Embed::new(snapshot).map_err(|error| error.to_string())?;
    let names = embed.accessible_names();
    let mut lines = Vec::with_capacity(1 + names.len());
    lines.push(ABI_VERSION.to_string());
    lines.extend(names);
    Ok(lines.join("\n"))
}

fn builtin_snapshot() -> Result<Snapshot, String> {
    Snapshot::new(vec![
        SnapshotNode {
            id: 1,
            parent: None,
            local_name: "button".to_owned(),
            attributes: vec![Attribute {
                name: "aria-label".to_owned(),
                value: "Save".to_owned(),
            }],
            text: String::new(),
        },
        SnapshotNode {
            id: 2,
            parent: Some(1),
            local_name: "#text".to_owned(),
            attributes: Vec::new(),
            text: "Click".to_owned(),
        },
    ])
    .map_err(|error| error.to_string())
}

fn write_stdout(text: &str) -> Result<(), io::Error> {
    writeln!(io::stdout().lock(), "{text}")
}

fn write_stderr(text: &str) -> Result<(), io::Error> {
    writeln!(io::stderr().lock(), "{text}")
}

#[cfg(test)]
mod tests {
    use super::report;

    #[test]
    fn prints_abi_version_and_aria_label() -> Result<(), String> {
        let text = report()?;
        assert_eq!(text, "1\nSave");
        Ok(())
    }
}
