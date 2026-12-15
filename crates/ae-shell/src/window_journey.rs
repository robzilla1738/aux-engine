//! Line-oriented native input journey script parser for `ae-shell window --script`.
//!
//! Every interaction step translates directly into genuine `ae_appkit::RichEvent`
//! values dispatched through the same `handle_rich_event` path used by live
//! `AppKit` input — never synthetic shortcuts or direct URL/scroll bypasses.

use std::path::{Path, PathBuf};

use ae_appkit::{KeyCode, MODIFIER_FLAG_COMMAND, MODIFIER_FLAG_SHIFT, Modifiers};

/// One scripted native-input or verification step.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum JourneyStep {
    ClickOmnibox,
    ClickBack,
    ClickForward,
    ClickReloadOrStop,
    TypeText(String),
    PressKey {
        text: String,
        unmodified: String,
        key_code: KeyCode,
        modifiers: Modifiers,
    },
    ScrollDown(f64),
    ScrollUp(f64),
    ClickLink(String),
    WaitIdle {
        timeout_ms: u64,
    },
    WaitLoading {
        timeout_ms: u64,
    },
    WaitMs(u64),
    SaveScroll,
    AssertUrl(String),
    AssertTitle(String),
    AssertText(String),
    AssertScrollGt(i32),
    AssertScrollNear {
        target: i32,
        tolerance: i32,
    },
    AssertScrollRestored {
        tolerance: i32,
    },
    AssertFindMatchesGt(usize),
    AssertStopped,
    AssertErrorPage,
    AssertNoErrorPage,
    Screenshot(PathBuf),
    Close,
}

/// Loads and parses a journey script file from disk.
///
/// # Errors
/// Returns a descriptive message on I/O failure or malformed directives.
pub(crate) fn load_script(path: &Path) -> Result<Vec<JourneyStep>, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read journey script {}: {error}", path.display()))?;
    parse_script(&raw)
}

/// Parses a line-oriented journey script.
///
/// # Errors
/// Returns the 1-based line number and parse error on invalid syntax.
pub(crate) fn parse_script(input: &str) -> Result<Vec<JourneyStep>, String> {
    let mut steps = Vec::new();
    for (idx, raw_line) in input.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (cmd, rest) = line
            .split_once(char::is_whitespace)
            .map_or((line, ""), |(c, r)| (c, r.trim()));
        let step = match cmd {
            "click_omnibox" => JourneyStep::ClickOmnibox,
            "click_back" => JourneyStep::ClickBack,
            "click_forward" => JourneyStep::ClickForward,
            "click_reload_or_stop" => JourneyStep::ClickReloadOrStop,
            "type" => {
                if rest.is_empty() {
                    return Err(format!("line {line_no}: `type` requires text"));
                }
                JourneyStep::TypeText(rest.to_owned())
            }
            "key" => parse_key_spec(rest).map_err(|err| format!("line {line_no}: {err}"))?,
            "scroll_down" => JourneyStep::ScrollDown(parse_positive_f64(line_no, cmd, rest)?),
            "scroll_up" => JourneyStep::ScrollUp(parse_positive_f64(line_no, cmd, rest)?),
            "click_link" => JourneyStep::ClickLink(rest.to_owned()),
            "wait_idle" => JourneyStep::WaitIdle {
                timeout_ms: if rest.is_empty() {
                    30_000
                } else {
                    parse_u64(line_no, cmd, rest)?
                },
            },
            "wait_loading" => JourneyStep::WaitLoading {
                timeout_ms: if rest.is_empty() {
                    5_000
                } else {
                    parse_u64(line_no, cmd, rest)?
                },
            },
            "wait_ms" => JourneyStep::WaitMs(parse_u64(line_no, cmd, rest)?),
            "save_scroll" => JourneyStep::SaveScroll,
            "assert_url" => require_arg(line_no, cmd, rest, JourneyStep::AssertUrl)?,
            "assert_title" => require_arg(line_no, cmd, rest, JourneyStep::AssertTitle)?,
            "assert_text" => require_arg(line_no, cmd, rest, JourneyStep::AssertText)?,
            "assert_scroll_gt" => JourneyStep::AssertScrollGt(parse_i32(line_no, cmd, rest)?),
            "assert_scroll_near" => {
                let mut parts = rest.split_whitespace();
                let target = parts
                    .next()
                    .ok_or_else(|| format!("line {line_no}: `{cmd}` requires <target> <tol>"))?;
                let tol = parts
                    .next()
                    .ok_or_else(|| format!("line {line_no}: `{cmd}` requires <target> <tol>"))?;
                JourneyStep::AssertScrollNear {
                    target: parse_i32(line_no, cmd, target)?,
                    tolerance: parse_i32(line_no, cmd, tol)?.abs(),
                }
            }
            "assert_scroll_restored" => JourneyStep::AssertScrollRestored {
                tolerance: if rest.is_empty() {
                    40
                } else {
                    parse_i32(line_no, cmd, rest)?.abs()
                },
            },
            "assert_find_matches_gt" => {
                let count = rest.parse::<usize>().map_err(|_| {
                    format!("line {line_no}: `{cmd}` expects integer, got {rest:?}")
                })?;
                JourneyStep::AssertFindMatchesGt(count)
            }
            "assert_stopped" => JourneyStep::AssertStopped,
            "assert_error_page" => JourneyStep::AssertErrorPage,
            "assert_no_error_page" => JourneyStep::AssertNoErrorPage,
            "screenshot" => {
                if rest.is_empty() {
                    return Err(format!("line {line_no}: `screenshot` requires output path"));
                }
                JourneyStep::Screenshot(PathBuf::from(rest))
            }
            "close" => JourneyStep::Close,
            other => return Err(format!("line {line_no}: unknown journey command {other:?}")),
        };
        steps.push(step);
    }
    Ok(steps)
}

fn require_arg(
    line_no: usize,
    cmd: &str,
    rest: &str,
    build: fn(String) -> JourneyStep,
) -> Result<JourneyStep, String> {
    if rest.is_empty() {
        return Err(format!("line {line_no}: `{cmd}` requires an argument"));
    }
    Ok(build(rest.to_owned()))
}

fn parse_positive_f64(line_no: usize, cmd: &str, value: &str) -> Result<f64, String> {
    value
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| format!("line {line_no}: `{cmd}` expects positive number, got {value:?}"))
}

fn parse_u64(line_no: usize, cmd: &str, value: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .map_err(|_| format!("line {line_no}: `{cmd}` expects integer, got {value:?}"))
}

fn parse_i32(line_no: usize, cmd: &str, value: &str) -> Result<i32, String> {
    value
        .parse::<i32>()
        .map_err(|_| format!("line {line_no}: `{cmd}` expects integer, got {value:?}"))
}

fn parse_key_spec(spec: &str) -> Result<JourneyStep, String> {
    let mut flags = 0_usize;
    let mut main = "";
    for token in spec.split('+') {
        let part = token.trim();
        if part.eq_ignore_ascii_case("cmd") || part.eq_ignore_ascii_case("command") {
            flags |= MODIFIER_FLAG_COMMAND;
        } else if part.eq_ignore_ascii_case("shift") {
            flags |= MODIFIER_FLAG_SHIFT;
        } else {
            main = part;
        }
    }
    if main.is_empty() {
        return Err(format!("invalid key spec {spec:?}"));
    }
    let modifiers = Modifiers::from_flags(flags);
    let (text, unmodified, key_code) = match main.to_ascii_lowercase().as_str() {
        "enter" | "return" => ("\r".to_owned(), "\r".to_owned(), KeyCode::Enter),
        "escape" | "esc" => ("\u{1b}".to_owned(), "\u{1b}".to_owned(), KeyCode::Escape),
        "backspace" | "delete" => ("\u{7f}".to_owned(), "\u{7f}".to_owned(), KeyCode::Backspace),
        "tab" => ("\t".to_owned(), "\t".to_owned(), KeyCode::Tab),
        "space" => (" ".to_owned(), " ".to_owned(), KeyCode::Space),
        "left" => ("\u{F702}".to_owned(), "\u{F702}".to_owned(), KeyCode::Left),
        "right" => ("\u{F703}".to_owned(), "\u{F703}".to_owned(), KeyCode::Right),
        "up" => ("\u{F700}".to_owned(), "\u{F700}".to_owned(), KeyCode::Up),
        "down" => ("\u{F701}".to_owned(), "\u{F701}".to_owned(), KeyCode::Down),
        "home" => ("\u{F729}".to_owned(), "\u{F729}".to_owned(), KeyCode::Home),
        "end" => ("\u{F72B}".to_owned(), "\u{F72B}".to_owned(), KeyCode::End),
        "pageup" => (
            "\u{F72C}".to_owned(),
            "\u{F72C}".to_owned(),
            KeyCode::PageUp,
        ),
        "pagedown" => (
            "\u{F72D}".to_owned(),
            "\u{F72D}".to_owned(),
            KeyCode::PageDown,
        ),
        _ => {
            let mut chars = main.chars();
            let Some(ch) = chars.next() else {
                return Err(format!("invalid key spec {spec:?}"));
            };
            if chars.next().is_some() {
                return Err(format!("unknown key {main:?}"));
            }
            let s = ch.to_string();
            (s.clone(), s, KeyCode::Character(ch))
        }
    };
    Ok(JourneyStep::PressKey {
        text,
        unmodified,
        key_code,
        modifiers,
    })
}

#[cfg(test)]
mod tests {
    use super::{JourneyStep, parse_script};
    use ae_appkit::KeyCode;

    #[test]
    fn parses_native_journey_steps_and_shortcuts() -> Result<(), String> {
        let steps = parse_script(
            "# comment\n\
             click_omnibox\n\
             type https://withaux.com\n\
             key Enter\n\
             wait_idle 15000\n\
             scroll_down 420\n\
             save_scroll\n\
             click_link Privacy\n\
             key Cmd+F\n\
             type HTML\n\
             assert_find_matches_gt 0\n\
             assert_no_error_page\n\
             click_back\n\
             assert_scroll_restored 30\n\
             close\n",
        )?;
        assert_eq!(steps.len(), 14);
        assert_eq!(steps[0], JourneyStep::ClickOmnibox);
        assert_eq!(
            steps[1],
            JourneyStep::TypeText("https://withaux.com".to_owned())
        );
        assert!(matches!(
            steps[7],
            JourneyStep::PressKey {
                key_code: KeyCode::Character('F'),
                modifiers,
                ..
            } if modifiers.command()
        ));
        assert_eq!(steps[10], JourneyStep::AssertNoErrorPage);
        assert_eq!(
            steps[12],
            JourneyStep::AssertScrollRestored { tolerance: 30 }
        );
        Ok(())
    }

    #[test]
    fn rejects_invalid_journey_directives() {
        assert!(parse_script("bogus_cmd").is_err());
        assert!(parse_script("scroll_down -10").is_err());
        assert!(parse_script("type").is_err());
    }
}
