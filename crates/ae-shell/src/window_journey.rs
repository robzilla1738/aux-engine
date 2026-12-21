//! Line-oriented native input journey script parser for `ae-shell window --script`.
//!
//! Every interaction step translates directly into genuine `ae_appkit::RichEvent`
//! values dispatched through the same `handle_rich_event` path used by live
//! `AppKit` input — never synthetic shortcuts or direct URL/scroll bypasses.

use std::path::{Path, PathBuf};

use ae_appkit::{
    KeyCode, MODIFIER_FLAG_COMMAND, MODIFIER_FLAG_CONTROL, MODIFIER_FLAG_OPTION,
    MODIFIER_FLAG_SHIFT, Modifiers,
};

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
    RightClickLink(String),
    HoverLink(String),
    ClickSameOriginLink(Vec<String>),
    FocusTextInput,
    ImePreedit(String),
    ImeCommit(String),
    ImeCancel,
    WaitIdle {
        timeout_ms: u64,
    },
    WaitLoading {
        timeout_ms: u64,
    },
    WaitMs(u64),
    SaveScroll,
    SaveUrl,
    AssertUrl(String),
    AssertUrlChanged,
    AssertOriginAllowed(Vec<String>),
    AssertTitle(String),
    AssertText(String),
    AssertVisibleWordsGte(usize),
    AssertFocusedValueContains(String),
    AssertFocusedId(String),
    AssertSelectionContains(String),
    AssertClipboardEquals(String),
    AssertTabCount(usize),
    AssertScrollGt(i32),
    AssertScrollOrFocusChanged(i32),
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
    /// Opens `url` in a new tab through the address-bar load path.
    OpenTab(String),
    /// Closes the active tab.
    CloseTab,
    CrashChild,
    AssertCrashed,
    /// Resizes the window to the given point size through the resize handler.
    Resize(u32, u32),
    /// Suspends and re-attaches the active surface `n` times.
    AttachCycles(u32),
    /// Asserts no surface layer, frame, or lease was leaked.
    AssertHostClean,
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
            "right_click_link" => JourneyStep::RightClickLink(rest.to_owned()),
            "hover_link" => require_arg(line_no, cmd, rest, JourneyStep::HoverLink)?,
            "click_same_origin_link" => JourneyStep::ClickSameOriginLink(parse_csv_list(rest)),
            "focus_text_input" => JourneyStep::FocusTextInput,
            "ime_preedit" => require_arg(line_no, cmd, rest, JourneyStep::ImePreedit)?,
            "ime_commit" => require_arg(line_no, cmd, rest, JourneyStep::ImeCommit)?,
            "ime_cancel" => JourneyStep::ImeCancel,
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
            "save_url" => JourneyStep::SaveUrl,
            "screenshot" => {
                if rest.is_empty() {
                    return Err(format!("line {line_no}: `screenshot` requires output path"));
                }
                JourneyStep::Screenshot(PathBuf::from(rest))
            }
            "close" => JourneyStep::Close,
            "open_tab" => {
                if rest.is_empty() {
                    return Err(format!("line {line_no}: `open_tab` requires a url"));
                }
                JourneyStep::OpenTab(rest.to_owned())
            }
            "close_tab" => JourneyStep::CloseTab,
            "crash_child" => JourneyStep::CrashChild,
            "assert_crashed" => JourneyStep::AssertCrashed,
            "resize" => {
                let mut parts = rest.split_whitespace();
                let width = parts
                    .next()
                    .ok_or_else(|| format!("line {line_no}: `resize` requires <w> <h>"))?;
                let height = parts
                    .next()
                    .ok_or_else(|| format!("line {line_no}: `resize` requires <w> <h>"))?;
                JourneyStep::Resize(
                    parse_u32(line_no, cmd, width)?,
                    parse_u32(line_no, cmd, height)?,
                )
            }
            "attach_cycles" => JourneyStep::AttachCycles(parse_u32(line_no, cmd, rest)?),
            "assert_host_clean" => JourneyStep::AssertHostClean,
            other => parse_assert_command(line_no, other, rest)?,
        };
        steps.push(step);
    }
    Ok(steps)
}

fn parse_assert_command(line_no: usize, cmd: &str, rest: &str) -> Result<JourneyStep, String> {
    match cmd {
        "assert_url" => require_arg(line_no, cmd, rest, JourneyStep::AssertUrl),
        "assert_url_changed" => Ok(JourneyStep::AssertUrlChanged),
        "assert_origin_allowed" => {
            let origins = parse_csv_list(rest);
            if origins.is_empty() {
                return Err(format!(
                    "line {line_no}: `{cmd}` requires comma-separated origins"
                ));
            }
            Ok(JourneyStep::AssertOriginAllowed(origins))
        }
        "assert_title" => require_arg(line_no, cmd, rest, JourneyStep::AssertTitle),
        "assert_text" => require_arg(line_no, cmd, rest, JourneyStep::AssertText),
        "assert_visible_words_gte" => Ok(JourneyStep::AssertVisibleWordsGte(parse_usize(
            line_no, cmd, rest,
        )?)),
        "assert_focused_value_contains" => {
            require_arg(line_no, cmd, rest, JourneyStep::AssertFocusedValueContains)
        }
        "assert_focused_id" => require_arg(line_no, cmd, rest, JourneyStep::AssertFocusedId),
        "assert_selection_contains" => {
            require_arg(line_no, cmd, rest, JourneyStep::AssertSelectionContains)
        }
        "assert_clipboard_equals" => {
            require_arg(line_no, cmd, rest, JourneyStep::AssertClipboardEquals)
        }
        "assert_tab_count" => Ok(JourneyStep::AssertTabCount(parse_usize(
            line_no, cmd, rest,
        )?)),
        "assert_scroll_gt" => Ok(JourneyStep::AssertScrollGt(parse_i32(line_no, cmd, rest)?)),
        "assert_scroll_or_focus_changed" => Ok(JourneyStep::AssertScrollOrFocusChanged(parse_i32(
            line_no, cmd, rest,
        )?)),
        "assert_scroll_near" => {
            let mut parts = rest.split_whitespace();
            let target = parts
                .next()
                .ok_or_else(|| format!("line {line_no}: `{cmd}` requires <target> <tol>"))?;
            let tol = parts
                .next()
                .ok_or_else(|| format!("line {line_no}: `{cmd}` requires <target> <tol>"))?;
            Ok(JourneyStep::AssertScrollNear {
                target: parse_i32(line_no, cmd, target)?,
                tolerance: parse_i32(line_no, cmd, tol)?.abs(),
            })
        }
        "assert_scroll_restored" => Ok(JourneyStep::AssertScrollRestored {
            tolerance: if rest.is_empty() {
                40
            } else {
                parse_i32(line_no, cmd, rest)?.abs()
            },
        }),
        "assert_find_matches_gt" => Ok(JourneyStep::AssertFindMatchesGt(parse_usize(
            line_no, cmd, rest,
        )?)),
        "assert_stopped" => Ok(JourneyStep::AssertStopped),
        "assert_error_page" => Ok(JourneyStep::AssertErrorPage),
        "assert_no_error_page" => Ok(JourneyStep::AssertNoErrorPage),
        other => Err(format!("line {line_no}: unknown journey command {other:?}")),
    }
}

fn parse_usize(line_no: usize, cmd: &str, value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|_| format!("line {line_no}: `{cmd}` expects integer, got {value:?}"))
}

fn parse_csv_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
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

fn parse_u32(line_no: usize, cmd: &str, value: &str) -> Result<u32, String> {
    value
        .parse::<u32>()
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
        } else if part.eq_ignore_ascii_case("ctrl") || part.eq_ignore_ascii_case("control") {
            flags |= MODIFIER_FLAG_CONTROL;
        } else if part.eq_ignore_ascii_case("opt")
            || part.eq_ignore_ascii_case("option")
            || part.eq_ignore_ascii_case("alt")
        {
            flags |= MODIFIER_FLAG_OPTION;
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
    fn parses_journeys_100_compatible_directives() -> Result<(), String> {
        let steps = parse_script(
            "save_url\n\
             click_same_origin_link https://withaux.com, https://www.withaux.com\n\
             assert_url_changed\n\
             assert_origin_allowed https://withaux.com, https://www.withaux.com\n\
             assert_visible_words_gte 10\n\
             focus_text_input\n\
             type aux engine\n\
             assert_focused_value_contains aux engine\n\
             assert_scroll_or_focus_changed 80\n",
        )?;
        assert_eq!(steps.len(), 9);
        assert_eq!(
            steps[1],
            JourneyStep::ClickSameOriginLink(vec![
                "https://withaux.com".to_owned(),
                "https://www.withaux.com".to_owned(),
            ])
        );
        assert_eq!(steps[4], JourneyStep::AssertVisibleWordsGte(10));
        assert_eq!(steps[5], JourneyStep::FocusTextInput);
        assert_eq!(
            steps[7],
            JourneyStep::AssertFocusedValueContains("aux engine".to_owned())
        );
        assert_eq!(steps[8], JourneyStep::AssertScrollOrFocusChanged(80));
        Ok(())
    }

    #[test]
    fn rejects_invalid_journey_directives() {
        assert!(parse_script("bogus_cmd").is_err());
        assert!(parse_script("scroll_down -10").is_err());
        assert!(parse_script("type").is_err());
    }
}
