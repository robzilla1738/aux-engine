#![forbid(unsafe_code)]

//! Headless entry point.
//!
//! Without a subcommand, one JavaScript expression is evaluated through
//! [`ae_embed::Embed`]. `render <file.html|http-url> <out.png>` runs the render pipeline
//! and writes a PNG. `serve` runs a line-delimited JSON-RPC evaluation server
//! on stdin/stdout for CI, WPT/Test262 runners, and agent fleets: each input
//! line `{"id":<n>,"expression":"..."}` answers one output line
//! `{"id":<n>,"result":"..."}` or `{"id":<n>,"error":"..."}`.
//! Embed and render errors exit non-zero.

use std::ffi::OsString;
use std::io::{self, BufRead as _, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use ae_embed::Embed;
use ae_page::render::{InteractionProbe, RenderOptions, RenderedPage, render_html, render_url};
use ae_runtime::ScriptTier;
use ae_url::Url;

const USAGE: &str = "usage: ae-shell-headless <expression> | \
                     ae-shell-headless render <file.html|http-url> <out.png> [--width <css-px>] [--height <css-px>] [--report <path.json>] [--trace <path.json>] [--js-tier <0..3|label>] [--builtin-fonts] [--probe-interactions] | \
                     ae-shell-headless serve | \
                     ae-shell-headless webdriver [--host <ip>] [--port <n>] [--profile-dir <dir>] | \
                     ae-shell-headless (--remote-debugging-port=<n> | --remote-debugging-pipe) [--remote-debugging-host=<ip>] [--width=<px>] [--height=<px>] [<url>]";

fn main() -> ExitCode {
    ae_base::stack::declare_main_thread();
    // HOST-12: parse raster images in the OS-sandboxed `ae-decoder` child
    // when its binary is built alongside this shell.
    let sandboxed = std::env::current_exe()
        .is_ok_and(|exe| ae_shell_headless::install_sandboxed_image_decoding_near(&exe));
    if !sandboxed {
        let _ = write_stderr(
            "warning: ae-decoder is missing, so images are decoded in this process without its sandbox",
        );
    }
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
    let collected: Vec<OsString> = args.into_iter().collect();
    if ae_shell_headless::cdp_backend::has_remote_debugging_flag(&collected) {
        return ae_shell_headless::cdp_backend::run_cdp_cli(collected);
    }
    let mut args = collected.into_iter();
    let Some(raw) = args.next() else {
        return Err(USAGE.to_owned());
    };
    let first = raw
        .into_string()
        .map_err(|_| "argument is not utf-8".to_owned())?;
    if first == "render" {
        return render_command(args);
    }
    if first == "serve" {
        return serve_command(args);
    }
    if first == "webdriver" {
        return ae_shell_headless::webdriver_backend::run_webdriver_cli(args, "aux");
    }
    let expression = one_expression(std::iter::once(OsString::from(first)).chain(args))?;
    let mut embed = Embed::empty().map_err(|error| error.to_string())?;
    embed
        .eval_js(&expression)
        .map_err(|error| error.to_string())
}

/// `render <file.html|http-url> <out.png> [--width <css-px>] [--height <css-px>] [--report <path.json>] [--builtin-fonts]`.
///
/// An `http` or `https` input is fetched. Anything else is a filesystem path.
/// Exits non-zero with the typed pipeline error when any stage rejects the document.
#[allow(clippy::too_many_lines)]
fn render_command(args: impl IntoIterator<Item = OsString>) -> Result<String, String> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut width = None;
    let mut height = None;
    let mut report = None;
    let mut trace = None;
    let mut script_tier = None;
    let mut system_fonts = true;
    let mut probe_interactions = false;
    let mut args = args.into_iter();
    while let Some(raw) = args.next() {
        let text = raw
            .into_string()
            .map_err(|_| "argument is not utf-8".to_owned())?;
        let (flag, inline) = text
            .split_once('=')
            .map_or((text.as_str(), None), |(flag, value)| (flag, Some(value)));
        if matches!(
            flag,
            "--width" | "--height" | "--report" | "--trace" | "--js-tier"
        ) {
            let value = inline
                .map(OsString::from)
                .or_else(|| args.next())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
            if flag == "--report" {
                report = Some(PathBuf::from(value));
                continue;
            }
            if flag == "--trace" {
                trace = Some(PathBuf::from(value));
                continue;
            }
            let value = value
                .into_string()
                .map_err(|_| "argument is not utf-8".to_owned())?;
            if flag == "--js-tier" {
                script_tier = Some(
                    ScriptTier::parse(&value)
                        .ok_or_else(|| format!("invalid --js-tier value {value}\n{USAGE}"))?,
                );
                continue;
            }
            let size = parse_size(flag, &value)?;
            if flag == "--width" {
                width = Some(size);
            } else {
                height = Some(size);
            }
        } else if text == "--builtin-fonts" {
            system_fonts = false;
        } else if text == "--probe-interactions" {
            probe_interactions = true;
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
    // A CLI snapshot must stay bounded even when the page's rAF callbacks are
    // expensive; conformance renders keep the deterministic full pump.
    let mut options = RenderOptions {
        animation_pump_budget: Some(std::time::Duration::from_secs(2)),
        // Golden comparisons opt into host-independent generic font faces.
        system_fonts,
        probe_interactions,
        ..RenderOptions::default()
    };
    if let Some(width) = width {
        options.viewport_width = width;
    }
    if let Some(tier) = script_tier {
        options.script_tier = tier;
    }
    // An explicit height requests a viewport screenshot, including blank space
    // below short documents and clipping content below the fold.
    if let Some(height) = height {
        options.viewport_height = height;
        options.scroll = Some((0, 0));
    }
    if report
        .as_ref()
        .is_some_and(|path| path == &input || path == &output)
    {
        return Err("report path must differ from input and output".to_owned());
    }
    if trace
        .as_ref()
        .is_some_and(|path| path == &input || path == &output)
    {
        return Err("trace path must differ from input and output".to_owned());
    }
    let started = std::time::Instant::now();
    let result = render_input(&input, &mut options);
    if let Some(path) = report {
        let data = render_report(result.as_ref(), started.elapsed().as_micros());
        std::fs::write(&path, data)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    }
    if let Some(path) = trace {
        let data = match &result {
            Ok(page) => page.phase_trace.to_json(),
            Err(error) => format!(
                "{{\"schema\":\"aux-engine/phase-trace@1\",\"error\":{}}}\n",
                json_string(error)
            ),
        };
        std::fs::write(&path, data)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    }
    let page = result?;
    std::fs::write(&output, &page.png)
        .map_err(|error| format!("cannot write {}: {error}", output.display()))?;
    let mut message = format!(
        "rendered {} ({}x{}, {} bytes)",
        output.display(),
        page.width,
        page.height,
        page.png.len()
    );
    if page.diagnostics.resource_timeouts > 0 {
        use std::fmt::Write as _;
        let _ = write!(
            message,
            ", {} resource deadlines",
            page.diagnostics.resource_timeouts
        );
    }
    if page.diagnostics.script_cutoffs > 0 {
        use std::fmt::Write as _;
        let _ = write!(
            message,
            ", INCOMPLETE: {} scripts cut off at the evaluation deadline",
            page.diagnostics.script_cutoffs
        );
    }
    Ok(message)
}

fn render_input(
    input: &std::path::Path,
    options: &mut RenderOptions,
) -> Result<RenderedPage, String> {
    if let Some(url) = http_url(input) {
        return render_url(&url, options).map_err(|error| error.to_string());
    }
    let html = std::fs::read_to_string(input)
        .map_err(|error| format!("cannot read {}: {error}", input.display()))?;
    options.document_dir = input.parent().map(std::path::Path::to_path_buf);
    render_html(&html, options).map_err(|error| error.to_string())
}

fn render_report(result: Result<&RenderedPage, &String>, elapsed_us: u128) -> String {
    let page = match result {
        Ok(page) => page,
        Err(error) => {
            return format!(
                r#"{{"schema":1,"elapsed_us":{elapsed_us},"error":{}}}"#,
                json_string(error)
            );
        }
    };
    let d = &page.diagnostics;
    let script_error_messages = json_string_array(&page.script_error_messages);
    let script_cutoff_messages = json_string_array(&page.script_cutoff_messages);
    let console_messages = json_string_array(&page.console_messages);
    let resource_error_messages: Vec<String> = page
        .resource_errors
        .iter()
        .map(|failure| format!("{}: {:?}", failure.reference, failure.reason))
        .collect();
    let resource_error_messages = json_string_array(&resource_error_messages);
    let interaction_probe = page
        .interaction_probe
        .as_ref()
        .map_or_else(|| "null".to_owned(), format_interaction_probe);
    let phase_trace = page.phase_trace.to_json().trim_end().to_owned();
    let script_tier = match &page.phase_trace.script_tier {
        Some(tier) => json_string(tier),
        None => "null".to_owned(),
    };
    let script_native_pct_hundredths = page.phase_trace.script_native_pct_hundredths();
    let script_native_pct_whole = script_native_pct_hundredths / 100;
    let script_native_pct_frac = script_native_pct_hundredths % 100;
    let script_native_ns = page.phase_trace.script_native_ns;
    let script_interp_ns = page.phase_trace.script_interp_ns;
    let script_native_calls = page.phase_trace.script_native_calls;
    let script_interpreted_steps = page.phase_trace.script_interpreted_steps;
    format!(
        r#"{{
  "schema":1,"elapsed_us":{elapsed_us},"script_tier":{script_tier},"script_native_pct":{script_native_pct_whole}.{script_native_pct_frac:02},"script_native_ns":{script_native_ns},"script_interp_ns":{script_interp_ns},"script_native_calls":{script_native_calls},"script_interpreted_steps":{script_interpreted_steps},
  "width":{},"height":{},"png_bytes":{},
  "scripts_executed":{},"script_errors":{},"script_error_messages":{script_error_messages},"script_cutoffs":{},"script_cutoff_messages":{script_cutoff_messages},"post_load_budget_reached":{},"console_messages":{console_messages},"reftest_wait":{},
  "resource_failures":{},"resource_timeouts":{},"resource_error_messages":{resource_error_messages},
  "stylesheets":{},"inert_stylesheets":{},"resolved_elements":{},
  "fragments":{},"dropped_out_of_flow":{},"missing_element_styles":{},
  "display_items":{},"glyph_runs":{},"scene_commands":{},"unsupported_svg_elements":{},
  "interaction_probe":{interaction_probe},"phase_trace":{phase_trace}
}}"#,
        page.width,
        page.height,
        page.png.len(),
        d.scripts_executed,
        d.script_errors,
        d.script_cutoffs,
        d.post_load_budget_reached,
        d.reftest_wait,
        d.resource_failures,
        d.resource_timeouts,
        d.stylesheets,
        d.inert_stylesheets,
        d.resolved_elements,
        d.fragments,
        d.dropped_out_of_flow,
        d.missing_element_styles,
        d.display_items,
        d.glyph_runs,
        d.scene_commands,
        d.unsupported_svg_elements
    )
}

fn format_interaction_probe(p: &InteractionProbe) -> String {
    let errors = json_string_array(&p.probe_error_messages);
    format!(
        r#"{{"scroll_start_y":{},"scroll_after_y":{},"focusable_count":{},"focused_count":{},"clickable_count":{},"clicked_count":{},"link_count":{},"valid_link_hrefs":{},"form_controls_probed":{},"form_controls_updated":{},"post_interaction_errors":{},"probe_error_messages":{errors}}}"#,
        p.scroll_start_y,
        p.scroll_after_y,
        p.focusable_count,
        p.focused_count,
        p.clickable_count,
        p.clicked_count,
        p.link_count,
        p.valid_link_hrefs,
        p.form_controls_probed,
        p.form_controls_updated,
        p.post_interaction_errors,
    )
}

/// Returns the URL when `input` is an `http` or `https` document address.
fn http_url(input: &std::path::Path) -> Option<String> {
    let text = input.to_str()?;
    let url = Url::parse(text).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| text.to_owned())
}

/// Parses a positive, finite viewport size in CSS pixels.
fn parse_size(flag: &str, value: &str) -> Result<f64, String> {
    let width = value
        .parse::<f64>()
        .map_err(|_| format!("invalid {flag} value {value}"))?;
    if !width.is_finite() || width <= 0.0 {
        return Err(format!("{flag} must be positive and finite, got {value}"));
    }
    Ok(width)
}

/// `serve`: a line-delimited JSON-RPC evaluation server on stdin/stdout.
///
/// Each input line must be `{"id":<number>,"expression":"..."}`. Each
/// answers one output line `{"id":<n>,"result":"..."}` or
/// `{"id":<n>,"error":"..."}`. One [`Embed`](ae_embed::Embed) session
/// serves every line, so bindings and documents survive across requests. The
/// command returns after EOF with the number of served requests.
fn serve_command(args: impl IntoIterator<Item = OsString>) -> Result<String, String> {
    if args.into_iter().next().is_some() {
        return Err(format!("serve takes no arguments\n{USAGE}"));
    }
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    let mut embed = Embed::empty().map_err(|error| error.to_string())?;
    let mut served: u64 = 0;
    for line in stdin.lock().lines() {
        let line = line.map_err(|error| format!("cannot read stdin: {error}"))?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (id, expression) = parse_request(line)?;
        match embed.eval_js(&expression) {
            Ok(value) => {
                writeln!(stdout, "{{\"id\":{id},\"result\":{}}}", json_string(&value))
            }
            Err(error) => writeln!(
                stdout,
                "{{\"id\":{id},\"error\":{}}}",
                json_string(&error.to_string()),
            ),
        }
        .map_err(|error| format!("cannot write stdout: {error}"))?;
        served = served.saturating_add(1);
    }
    Ok(format!("served {served} requests"))
}

/// Parses one `{"id":<number>,"expression":"..."}` request line.
fn parse_request(line: &str) -> Result<(String, String), String> {
    let id = parse_id(line)?;
    let expression = parse_expression(line)?;
    Ok((id, expression))
}

/// Reads the raw `<number>` token after the `"id"` key.
fn parse_id(line: &str) -> Result<String, String> {
    let key = line
        .find("\"id\"")
        .ok_or_else(|| format!("request is missing its id: {line}"))?;
    let mut rest = line.get(key + 4..).unwrap_or("").trim_start();
    rest = rest
        .strip_prefix(':')
        .ok_or_else(|| format!("request id has no value: {line}"))?
        .trim_start();
    let end = rest
        .find(|character: char| !character.is_ascii_digit() && character != '-')
        .unwrap_or(rest.len());
    let (token, _) = rest.split_at(end);
    if token.is_empty() || token == "-" {
        return Err(format!("request id is not a number: {line}"));
    }
    Ok(token.to_owned())
}

/// Reads the string after the `"expression"` key with JSON escapes.
fn parse_expression(line: &str) -> Result<String, String> {
    let key = line
        .find("\"expression\"")
        .ok_or_else(|| format!("request is missing its expression: {line}"))?;
    let mut chars = line.get(key + 12..).unwrap_or("").chars();
    for character in chars.by_ref() {
        if character == ':' {
            break;
        }
        if !character.is_whitespace() {
            return Err(format!("request expression has no value: {line}"));
        }
    }
    for character in chars.by_ref() {
        if character == '"' {
            break;
        }
        if !character.is_whitespace() {
            return Err(format!("request expression is not a string: {line}"));
        }
    }
    let mut out = String::new();
    let mut chars = chars.peekable();
    loop {
        let Some(character) = chars.next() else {
            return Err(format!("request expression is unterminated: {line}"));
        };
        match character {
            '"' => return Ok(out),
            '\\' => {
                let Some(escape) = chars.next() else {
                    return Err(format!("request expression has a trailing escape: {line}"));
                };
                match escape {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000C}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let Some(decoded) = parse_hex_char(&mut chars) else {
                            return Err(format!("request expression has a bad escape: {line}"));
                        };
                        out.push(decoded);
                    }
                    _ => return Err(format!("request expression has a bad escape: {line}")),
                }
            }
            character if character.is_control() => {
                return Err(format!("request expression has a raw control: {line}"));
            }
            character => out.push(character),
        }
    }
}

/// Parses four hex digits (plus a low surrogate) into one character.
fn parse_hex_char(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<char> {
    let mut unit: u32 = 0;
    for _ in 0..4 {
        let digit = chars.next()?;
        unit = unit.checked_mul(16)?.checked_add(digit.to_digit(16)?)?;
    }
    let mut value = char::from_u32(unit)?;
    if (0xD800..0xDC00).contains(&unit) && chars.peek() == Some(&'\\') {
        let mut clone = chars.clone();
        clone.next();
        if clone.next() == Some('u') {
            let mut low: u32 = 0;
            for _ in 0..4 {
                low = low
                    .checked_mul(16)?
                    .checked_add(clone.next()?.to_digit(16)?)?;
            }
            if (0xDC00..0xE000).contains(&low) {
                value = char::from_u32(0x1_0000 + ((unit - 0xD800) << 10) + (low - 0xDC00))?;
                *chars = clone;
            }
        }
    }
    Some(value)
}

/// Encodes `text` as a JSON string literal.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character if character.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", u32::from(character));
            }
            character => out.push(character),
        }
    }
    out.push('"');
    out
}

/// Encodes a slice of strings as a JSON array.
fn json_string_array(items: &[String]) -> String {
    let mut out = String::from("[");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&json_string(item));
    }
    out.push(']');
    out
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

    use super::{json_string, run};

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
             div { width: min-content; height: 12px; background-color: #112233 }\
             </style></head><body><div>a</div></body></html>",
        )?;

        let report = temp_path("json");
        let message = run([
            OsString::from("render"),
            input.clone().into_os_string(),
            output.clone().into_os_string(),
            OsString::from("--width"),
            OsString::from("200"),
            OsString::from("--height=100"),
            OsString::from("--report"),
            report.clone().into_os_string(),
        ])?;
        let png = std::fs::read(&output)?;
        let data = std::fs::read_to_string(&report)?;
        std::fs::remove_file(report)?;
        assert!(data.contains(r#""width":200,"height":100"#), "{data}");
        assert!(data.contains(&format!(r#""png_bytes":{}"#, png.len())));
        let _ = std::fs::remove_file(&input);
        let _ = std::fs::remove_file(&output);

        assert!(message.starts_with("rendered "), "{message}");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "not a PNG");
        assert_ne!(png.len(), 0);
        Ok(())
    }

    #[test]
    fn serve_rejects_extra_arguments() {
        let extra = run([OsString::from("serve"), OsString::from("--port")]);
        assert!(extra.is_err(), "serve takes no arguments");
    }

    #[test]
    fn request_parsing_reads_ids_and_escapes() -> Result<(), String> {
        let (id, expression) = super::parse_request(r#"{"id":7,"expression":"1+2"}"#)?;
        assert_eq!(id, "7");
        assert_eq!(expression, "1+2");
        let (quoted_id, quoted) = super::parse_request(r#"{"expression": "a\"b\n", "id": 42}"#)?;
        assert_eq!(quoted_id, "42");
        assert_eq!(quoted, "a\"b\n");
        assert!(super::parse_request(r#"{"id":1}"#).is_err());
        assert!(super::parse_request(r#"{"expression":"x"}"#).is_err());
        assert!(super::parse_request(r#"{"id":"x","expression":"y"}"#).is_err());
        Ok(())
    }

    #[test]
    fn json_strings_escape_controls() {
        assert_eq!(json_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
        assert_eq!(json_string("ok"), "\"ok\"");
    }

    #[test]
    fn render_subcommand_reports_a_typed_stage_error() -> Result<(), Box<dyn std::error::Error>> {
        let input = temp_path("html");
        let output = temp_path("png");
        // Exceed the canvas edge limit before rasterization, independent of CSS support.
        let width = u64::from(u32::MAX) + 1;
        std::fs::write(
            &input,
            format!(r#"<!doctype html><html style="width:{width}px"><body></body></html>"#),
        )?;

        let report = temp_path("json");
        let result = run([
            OsString::from("render"),
            OsString::from("--report"),
            report.clone().into_os_string(),
            input.clone().into_os_string(),
            output.clone().into_os_string(),
        ]);
        let _ = std::fs::remove_file(&input);
        let wrote_output = output.exists();
        let _ = std::fs::remove_file(&output);

        let message = result.err().ok_or("render should have failed")?;
        let data = std::fs::read_to_string(&report)?;
        std::fs::remove_file(report)?;
        assert!(data.contains(&json_string(&message)), "{data}");
        assert!(message.contains("png encoding failed"), "{message}");
        assert!(message.contains("exceeds the device limit"), "{message}");
        assert!(!wrote_output, "a failed render must not write a PNG");
        Ok(())
    }
}
