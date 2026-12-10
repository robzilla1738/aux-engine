#![forbid(unsafe_code)]

//! Headless entry point.
//!
//! Without a subcommand, one JavaScript expression is evaluated through
//! [`ae_embed::Embed`]. `render <file.html> <out.png>` runs the offline render pipeline
//! and writes a PNG. Embed and render errors exit non-zero. An RPC server is not
//! implemented.

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use ae_embed::Embed;
use ae_shell_headless::render::{RenderOptions, render_html};

const USAGE: &str = "usage: ae-shell-headless <expression> | \
                     ae-shell-headless render <file.html> <out.png> [--width <css-px>]";

fn main() -> ExitCode {
    match run(std::env::args_os().skip(1)) {
        Ok(value) => {
            if write_stdout(&value).is_err() {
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

fn run(args: impl IntoIterator<Item = OsString>) -> Result<String, String> {
    let mut args = args.into_iter();
    let Some(raw) = args.next() else {
        return Err(USAGE.to_owned());
    };
    let first = raw
        .into_string()
        .map_err(|_| "argument is not utf-8".to_owned())?;
    if first == "render" {
        return render_command(args);
    }
    let expression = one_expression(std::iter::once(OsString::from(first)).chain(args))?;
    let mut embed = Embed::empty().map_err(|error| error.to_string())?;
    embed
        .eval_js(&expression)
        .map_err(|error| error.to_string())
}

/// `render <file.html> <out.png> [--width <css-px>]`.
///
/// Exits non-zero with the typed pipeline error when any stage rejects the document.
fn render_command(args: impl IntoIterator<Item = OsString>) -> Result<String, String> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut width: Option<f64> = None;
    let mut args = args.into_iter();
    while let Some(raw) = args.next() {
        let text = raw
            .into_string()
            .map_err(|_| "argument is not utf-8".to_owned())?;
        if text == "--width" {
            let value = args
                .next()
                .ok_or_else(|| format!("--width needs a value\n{USAGE}"))?;
            let value = value
                .into_string()
                .map_err(|_| "argument is not utf-8".to_owned())?;
            width = Some(parse_width(&value)?);
        } else if let Some(value) = text.strip_prefix("--width=") {
            width = Some(parse_width(value)?);
        } else if text.starts_with("--") {
            return Err(format!("unknown render option {text}\n{USAGE}"));
        } else if input.is_none() {
            input = Some(PathBuf::from(text));
        } else if output.is_none() {
            output = Some(PathBuf::from(text));
        } else {
            return Err(format!("unexpected render argument {text}\n{USAGE}"));
        }
    }

    let input = input.ok_or_else(|| USAGE.to_owned())?;
    let output = output.ok_or_else(|| USAGE.to_owned())?;
    let html = std::fs::read_to_string(&input)
        .map_err(|error| format!("cannot read {}: {error}", input.display()))?;
    let mut options = RenderOptions::default();
    if let Some(width) = width {
        options.viewport_width = width;
    }
    let page = render_html(&html, options).map_err(|error| error.to_string())?;
    std::fs::write(&output, &page.png)
        .map_err(|error| format!("cannot write {}: {error}", output.display()))?;
    Ok(format!(
        "rendered {} ({}x{}, {} bytes)",
        output.display(),
        page.width,
        page.height,
        page.png.len()
    ))
}

/// Parses a positive, finite viewport width in CSS pixels.
fn parse_width(value: &str) -> Result<f64, String> {
    let width = value
        .parse::<f64>()
        .map_err(|_| format!("invalid --width value {value}"))?;
    if !width.is_finite() || width <= 0.0 {
        return Err(format!("--width must be positive and finite, got {value}"));
    }
    Ok(width)
}

fn one_expression(args: impl IntoIterator<Item = OsString>) -> Result<String, String> {
    let mut args = args.into_iter();
    let Some(raw) = args.next() else {
        return Err(USAGE.to_owned());
    };
    if args.next().is_some() {
        return Err(USAGE.to_owned());
    }
    raw.into_string()
        .map_err(|_| "expression is not utf-8".to_owned())
}

fn write_stdout(text: &str) -> Result<(), io::Error> {
    writeln!(io::stdout().lock(), "{text}")
}

fn write_stderr(text: &str) -> Result<(), io::Error> {
    writeln!(io::stderr().lock(), "{text}")
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::run;

    fn temp_path(extension: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "ae-shell-headless-{}-{id}.{extension}",
            std::process::id()
        ))
    }

    #[test]
    fn evaluates_one_expression() -> Result<(), String> {
        let value = run([OsString::from("1+2")])?;
        assert_eq!(value, "3");
        Ok(())
    }

    #[test]
    fn rejects_a_missing_expression_and_a_thrown_one() {
        let missing = run(Vec::<OsString>::new());
        assert!(missing.is_err(), "missing expression should fail");
        let thrown = run([OsString::from("nope")]);
        assert!(thrown.is_err(), "exception should fail");
    }

    #[test]
    fn render_subcommand_writes_a_png() -> Result<(), Box<dyn std::error::Error>> {
        let input = temp_path("html");
        let output = temp_path("png");
        std::fs::write(
            &input,
            "<!doctype html><html><head><style>html, body { margin: 0 }\
             div { width: 24px; height: 12px; background-color: #112233 }\
             </style></head><body><div></div></body></html>",
        )?;

        let message = run([
            OsString::from("render"),
            input.clone().into_os_string(),
            output.clone().into_os_string(),
            OsString::from("--width"),
            OsString::from("200"),
        ])?;
        let png = std::fs::read(&output)?;
        let _ = std::fs::remove_file(&input);
        let _ = std::fs::remove_file(&output);

        assert!(message.starts_with("rendered "), "{message}");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "not a PNG");
        assert_ne!(png.len(), 0);
        Ok(())
    }

    #[test]
    fn render_subcommand_reports_a_typed_stage_error() -> Result<(), Box<dyn std::error::Error>> {
        let input = temp_path("html");
        let output = temp_path("png");
        // `<br>` has no layout implementation at this revision: the command must fail
        // with the typed unsupported-input message and must not write a partial PNG.
        std::fs::write(&input, "<!doctype html><html><body>a<br>b</body></html>")?;

        let result = run([
            OsString::from("render"),
            input.clone().into_os_string(),
            output.clone().into_os_string(),
        ]);
        let _ = std::fs::remove_file(&input);
        let wrote_output = output.exists();
        let _ = std::fs::remove_file(&output);

        let message = result.err().ok_or("render should have failed")?;
        assert!(message.contains("layout failed"), "{message}");
        assert!(!wrote_output, "a failed render must not write a PNG");
        Ok(())
    }
}
