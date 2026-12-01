#![forbid(unsafe_code)]

//! Headless evaluation entry point.
//!
//! One JavaScript expression is evaluated through [`ae_embed::Embed`].
//! Embed errors exit non-zero. An RPC server is not implemented.

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::process::ExitCode;

use ae_embed::Embed;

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
    let expression = one_expression(args)?;
    let mut embed = Embed::empty().map_err(|error| error.to_string())?;
    embed
        .eval_js(&expression)
        .map_err(|error| error.to_string())
}

fn one_expression(args: impl IntoIterator<Item = OsString>) -> Result<String, String> {
    let mut args = args.into_iter();
    let Some(raw) = args.next() else {
        return Err("usage: ae-shell-headless <expression>".to_owned());
    };
    if args.next().is_some() {
        return Err("usage: ae-shell-headless <expression>".to_owned());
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

    use super::run;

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
}
