//! The journey runner's channel: one JSON command per line on a local socket,
//! one JSON answer per line. It exists only when asked for with
//! `--automation`, and the socket is readable by this user alone.
//!
//! Commands go the way a person's do: through the model, and input through the
//! same events the window sends the page. The UI thread never waits for a
//! page; an answer that needs one is finished on the socket's own thread.

#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use ae_embed::async_sdk::{InputReply, JsValue, PendingResult, PointerPhase, ViewInput};
use rune::rune_json::Value;
use rune::{Key, KeyEvent, Mods, Tx};

use crate::app::{Core, Window};
use crate::engine::Mailbox;
use crate::input::{Command, key_input, pointer_input, wheel_input};
use crate::shell::{Extent, Tab};

enum Answer {
    Now(Value),
    Later(Box<dyn FnOnce() -> Value + Send>),
}

type Asked = (Value, Sender<Answer>);

/// The listening end.
pub struct Automation {
    requests: Receiver<Asked>,
}

impl std::fmt::Debug for Automation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Automation").finish_non_exhaustive()
    }
}

fn object<const N: usize>(members: [(&str, Value); N]) -> Value {
    Value::Object(
        members
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
    )
}

fn ok() -> Value {
    object([("ok", Value::Bool(true))])
}

fn refused(why: impl Into<String>) -> Value {
    object([
        ("ok", Value::Bool(false)),
        ("error", Value::String(why.into())),
    ])
}

impl Automation {
    /// Listens on `path`, which must not exist yet.
    ///
    /// # Errors
    /// Returns why the socket could not be made.
    #[cfg(unix)]
    pub fn listen(path: &Path, mail: Arc<Mailbox>) -> Result<Self, String> {
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::net::UnixListener;

        let said = |error: std::io::Error| format!("automation socket {}: {error}", path.display());
        let listener = UnixListener::bind(path).map_err(said)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(said)?;
        let (sender, requests) = channel();
        std::thread::Builder::new()
            .name("aux-rune-automation".to_owned())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    if converse(&stream, &stream, &sender, &mail).is_err() {
                        continue;
                    }
                }
            })
            .map_err(said)?;
        Ok(Self { requests })
    }

    /// Not available without local sockets.
    ///
    /// # Errors
    /// Always.
    #[cfg(not(unix))]
    pub fn listen(_path: &Path, _mail: Arc<Mailbox>) -> Result<Self, String> {
        Err("--automation needs a Unix system".to_owned())
    }
}

/// Answers one client until it hangs up.
#[cfg(unix)]
fn converse(
    input: impl std::io::Read,
    mut output: impl std::io::Write,
    sender: &Sender<Asked>,
    mail: &Mailbox,
) -> std::io::Result<()> {
    use std::io::BufRead as _;

    for line in std::io::BufReader::new(input).lines() {
        let line = line?;
        let answer = match rune::rune_json::parse_owned(&line) {
            Err(error) => refused(format!("not JSON: {error}")),
            Ok(request) => {
                let (reply, answered) = channel();
                if sender.send((request, reply)).is_err() {
                    break;
                }
                mail.wake();
                match answered.recv() {
                    Ok(Answer::Now(value)) => value,
                    Ok(Answer::Later(finish)) => finish(),
                    Err(_) => break,
                }
            }
        };
        let text = rune::rune_json::to_string(&answer)
            .unwrap_or_else(|_| r#"{"ok":false,"error":"unprintable answer"}"#.to_owned());
        writeln!(output, "{text}")?;
    }
    Ok(())
}

/// Carries out the commands that have arrived. Returns whether any did.
pub fn serve(window: &mut Window, tx: &mut Tx) -> bool {
    let mut served = false;
    loop {
        let asked = window
            .core
            .borrow()
            .automation
            .as_ref()
            .and_then(|automation| automation.requests.try_recv().ok());
        let Some((request, reply)) = asked else {
            return served;
        };
        served = true;
        let answer = carry_out(window, tx, &request);
        let _ = reply.send(answer);
    }
}

fn text<'a>(request: &'a Value, name: &str) -> Option<&'a str> {
    request.get(name).and_then(Value::as_str)
}

fn number(request: &Value, name: &str) -> Option<f64> {
    let value = request.get(name)?;
    match value {
        Value::Float(float) => Some(*float),
        #[allow(clippy::cast_precision_loss)]
        _ => value.as_i64().map(|integer| integer as f64),
    }
}

#[allow(clippy::cast_possible_truncation)]
fn point(request: &Value) -> (f32, f32) {
    (
        number(request, "x").unwrap_or_default() as f32,
        number(request, "y").unwrap_or_default() as f32,
    )
}

/// The model's state as the runner reads it.
fn state(core: &Core) -> Value {
    let describe = |tab: &Tab| {
        object([
            ("url", tab.url.as_str().into()),
            ("requested", tab.requested.as_str().into()),
            ("title", tab.title.as_str().into()),
            ("phase", tab.phase.label().into()),
            (
                "detail",
                match &tab.phase {
                    crate::shell::Phase::Failed(why) | crate::shell::Phase::Crashed(why) => {
                        why.as_str().into()
                    }
                    _ => Value::Null,
                },
            ),
            ("window", Value::Uint(tab.window as u64)),
            ("commits", Value::Uint(tab.commits)),
            ("canGoBack", Value::Bool(tab.history.can_go_back)),
            ("canGoForward", Value::Bool(tab.history.can_go_forward)),
        ])
    };
    let active = core.shell.active(0);
    let frames = active
        .and_then(|tab| core.engine.output(tab.view))
        .and_then(|output| output.last())
        .map_or(0, |frame| frame.count);
    object([
        ("ok", Value::Bool(true)),
        ("tab", active.map_or(Value::Null, describe)),
        (
            "tabs",
            Value::Array(core.shell.tabs().iter().map(describe).collect()),
        ),
        (
            "rendererPid",
            active
                .and_then(|tab| core.engine.renderer_pid(tab.view))
                .map_or(Value::Null, |pid| Value::Uint(u64::from(pid))),
        ),
        ("frames", Value::Uint(frames)),
        ("staleNotices", Value::Uint(core.shell.stale())),
    ])
}

/// Sends `inputs` to the page and answers once it has taken them all.
fn inputs(window: &Window, inputs: Vec<ViewInput>) -> Answer {
    let core = window.core.borrow();
    let Some(tab) = core.shell.active(window.index) else {
        return Answer::Now(refused("no tab"));
    };
    let pending: Vec<PendingResult<InputReply>> = inputs
        .into_iter()
        .filter_map(|input| core.engine.send_input(tab.view, input))
        .collect();
    Answer::Later(Box::new(move || {
        let mut changed = false;
        for reply in pending {
            match reply.wait() {
                Ok(reply) => changed |= reply.changed,
                Err(error) => return refused(error.to_string()),
            }
        }
        object([("ok", Value::Bool(true)), ("changed", Value::Bool(changed))])
    }))
}

fn keystroke(key: Key) -> Vec<ViewInput> {
    let event = KeyEvent {
        key,
        mods: Mods::NONE,
    };
    [true, false]
        .into_iter()
        .filter_map(|down| key_input(&event, down))
        .collect()
}

fn named_key(name: &str) -> Option<Key> {
    Some(match name {
        "Enter" => Key::Enter,
        "Tab" => Key::Tab,
        "Escape" => Key::Escape,
        "Backspace" => Key::Backspace,
        "Delete" => Key::Delete,
        "Home" => Key::Home,
        "End" => Key::End,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,
        "ArrowLeft" => Key::Left,
        "ArrowRight" => Key::Right,
        "ArrowUp" => Key::Up,
        "ArrowDown" => Key::Down,
        _ => return None,
    })
}

fn evaluate(window: &Window, source: &str) -> Answer {
    let core = window.core.borrow();
    let pending = core
        .shell
        .active(window.index)
        .and_then(|tab| core.engine.evaluate(tab.view, source));
    let Some(pending) = pending else {
        return Answer::Now(refused("no tab"));
    };
    Answer::Later(Box::new(move || match pending.wait() {
        Ok(value) => object([
            ("ok", Value::Bool(true)),
            ("value", JsValue::as_display_string(&value).into()),
        ]),
        Err(error) => refused(error.to_string()),
    }))
}

/// Writes the newest frame's pixels, tightly packed RGBA rows, to `path`.
fn capture(window: &Window, path: &str) -> Value {
    let core = window.core.borrow();
    let frame = core
        .shell
        .active(window.index)
        .and_then(|tab| core.engine.output(tab.view))
        .and_then(|output| output.last());
    let Some(frame) = frame else {
        return refused("no frame yet");
    };
    let row = frame.width as usize * 4;
    let mut pixels = Vec::with_capacity(row * frame.height as usize);
    for line in 0..frame.height as usize {
        let at = line * frame.stride;
        let Some(bytes) = frame.bytes.get(at..at + row) else {
            return refused("short frame");
        };
        pixels.extend_from_slice(bytes);
    }
    if let Err(error) = std::fs::write(path, pixels) {
        return refused(error.to_string());
    }
    object([
        ("ok", Value::Bool(true)),
        ("width", Value::Uint(u64::from(frame.width))),
        ("height", Value::Uint(u64::from(frame.height))),
        ("frames", Value::Uint(frame.count)),
    ])
}

fn command_named(name: &str) -> Option<Command> {
    Some(match name {
        "new_tab" => Command::NewTab,
        "close_tab" => Command::CloseTab,
        "back" => Command::Back,
        "forward" => Command::Forward,
        "reload" => Command::Reload,
        "stop" => Command::Stop,
        "move_tab" => Command::MoveTab,
        _ => return None,
    })
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn carry_out(window: &mut Window, tx: &mut Tx, request: &Value) -> Answer {
    let Some(name) = text(request, "cmd") else {
        return Answer::Now(refused("no cmd"));
    };
    if let Some(command) = command_named(name) {
        window.run(command, tx);
        return Answer::Now(ok());
    }
    match name {
        "state" => Answer::Now(state(&window.core.borrow())),
        "navigate" => {
            let Some(url) = text(request, "url") else {
                return Answer::Now(refused("no url"));
            };
            let mut core = window.core.borrow_mut();
            let Core { shell, engine, .. } = &mut *core;
            shell.submit(engine, window.index, url);
            Answer::Now(ok())
        }
        "viewport" => {
            let extent = Extent {
                width: number(request, "width").unwrap_or(1024.0) as u32,
                height: number(request, "height").unwrap_or(640.0) as u32,
                scale: number(request, "scale").unwrap_or(1.0),
            };
            let mut core = window.core.borrow_mut();
            core.fixed_extent = Some(extent);
            let Core { shell, engine, .. } = &mut *core;
            shell.resize(engine, window.index, extent);
            Answer::Now(ok())
        }
        "click" => {
            let at = point(request);
            let events = [PointerPhase::Move, PointerPhase::Down, PointerPhase::Up]
                .into_iter()
                .map(|phase| {
                    let clicks = u8::from(phase != PointerPhase::Move);
                    pointer_input(phase, at, 0, clicks, Mods::NONE)
                })
                .collect();
            inputs(window, events)
        }
        "type" => {
            let typed = text(request, "text").unwrap_or_default();
            let events = typed
                .chars()
                .flat_map(|character| keystroke(Key::Text(character.to_string())))
                .collect();
            inputs(window, events)
        }
        "key" => match text(request, "key").and_then(named_key) {
            Some(key) => inputs(window, keystroke(key)),
            None => Answer::Now(refused("unknown key")),
        },
        "scroll" => {
            let by = number(request, "dy").unwrap_or_default() as f32;
            inputs(
                window,
                vec![wheel_input(point(request), (0.0, -by), Mods::NONE)],
            )
        }
        "evaluate" => evaluate(window, text(request, "source").unwrap_or_default()),
        "screenshot" => Answer::Now(match text(request, "path") {
            Some(path) => capture(window, path),
            None => refused("no path"),
        }),
        "quit" => {
            window.closed();
            tx.quit();
            Answer::Now(ok())
        }
        _ => Answer::Now(refused(format!("unknown cmd {name}"))),
    }
}
