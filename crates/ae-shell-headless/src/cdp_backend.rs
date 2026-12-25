//! Real Aux Engine `CdpTargetBackend` backed by `ae_embed::Embed` and
//! `ae_page` (`fetch_document`, `fetch_script`, `render_html`), running each
//! target on a dedicated 8 MiB worker thread.
//!
//! Spec: Chrome `DevTools` Protocol 1.3 (`--remote-debugging-port` and
//! `--remote-debugging-pipe`).

use std::ffi::OsString;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use ae_devtools::cdp::pipe::serve_inherited_pipe;
use ae_devtools::cdp::server::serve_blocking;
use ae_devtools::cdp::transport::{
    CdpHistoryEntry, CdpKeyEvent, CdpMouseEvent, CdpServerState, CdpTargetBackend,
};
use ae_devtools::webdriver::{CookieRecord, WindowRect};
use ae_embed::Embed;
use ae_page::load::net_loader::{fetch_document, fetch_script};
use ae_page::render::{RenderOptions, render_html};

use crate::webdriver_backend::{js_str_literal, percent_decode};

const DEFAULT_CDP_WIDTH: u32 = 1024;
const DEFAULT_CDP_HEIGHT: u32 = 768;

enum Cmd {
    Navigate(String, Sender<Result<(), String>>),
    Reload(Sender<Result<(), String>>),
    CurrentUrl(Sender<String>),
    Title(Sender<String>),
    History(Sender<(usize, Vec<CdpHistoryEntry>)>),
    AddPreload(String, Sender<String>),
    RemovePreload(String, Sender<bool>),
    WindowRect(Sender<WindowRect>),
    SetWindowRect(WindowRect, Sender<Result<WindowRect, String>>),
    MouseEvent(CdpMouseEvent, Sender<Result<(), String>>),
    KeyEvent(CdpKeyEvent, Sender<Result<(), String>>),
    InsertText(String, Sender<Result<(), String>>),
    Screenshot(Sender<Result<Vec<u8>, String>>),
    Cookies(Sender<Vec<CookieRecord>>),
    SetCookie(CookieRecord, Sender<Result<(), String>>),
    DeleteCookie(String, Sender<Result<(), String>>),
    ClearCookies(Sender<()>),
    ForwardCdp(String, Sender<(String, Vec<String>)>),
    DrainEvents(Sender<Vec<String>>),
    NavigationMeta(Sender<Option<(u16, String, u64)>>),
    SetFrameId(String, Sender<()>),
    Close,
}

/// Thread-safe handle forwarding [`CdpTargetBackend`] operations to an 8 MiB `Embed` thread.
pub struct HeadlessCdpBackend {
    tx: Sender<Cmd>,
    join: Option<JoinHandle<()>>,
    last_url: String,
    last_rect: WindowRect,
}

impl std::fmt::Debug for HeadlessCdpBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessCdpBackend")
            .field("url", &self.last_url)
            .field("rect", &self.last_rect)
            .finish_non_exhaustive()
    }
}

impl HeadlessCdpBackend {
    /// Spawns a fresh headless Aux Engine CDP target backed by `ae_embed::Embed`.
    ///
    /// # Errors
    /// Returns a diagnostic message when the worker thread or `Embed` fails to start.
    pub fn spawn(initial_rect: WindowRect) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel::<Cmd>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let join = thread::Builder::new()
            .name("ae-cdp-target".to_owned())
            .stack_size(ae_base::stack::PAGE_THREAD_BYTES)
            .spawn(move || match CdpWorker::new(initial_rect) {
                Ok(mut worker) => {
                    let _ = ready_tx.send(Ok(()));
                    worker.run(rx);
                }
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                }
            })
            .map_err(|e| format!("spawn CDP target thread: {e}"))?;
        ready_rx
            .recv()
            .map_err(|_| "CDP target thread exited early".to_owned())??;
        Ok(Self {
            tx,
            join: Some(join),
            last_url: "about:blank".to_owned(),
            last_rect: initial_rect,
        })
    }

    fn call<T>(&self, build: impl FnOnce(Sender<T>) -> Cmd) -> Result<T, String> {
        let (rtx, rrx) = mpsc::channel();
        self.tx
            .send(build(rtx))
            .map_err(|_| "CDP target closed".to_owned())?;
        rrx.recv().map_err(|_| "CDP target stopped".to_owned())
    }
}

impl Drop for HeadlessCdpBackend {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Close);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl CdpTargetBackend for HeadlessCdpBackend {
    fn navigate(&mut self, url: &str) -> Result<(), String> {
        self.call(|r| Cmd::Navigate(url.to_owned(), r))??;
        self.last_url = self.call(Cmd::CurrentUrl)?;
        Ok(())
    }
    fn reload(&mut self) -> Result<(), String> {
        self.call(Cmd::Reload)?
    }
    fn current_url(&self) -> String {
        self.call(Cmd::CurrentUrl)
            .unwrap_or_else(|_| self.last_url.clone())
    }
    fn title(&self) -> String {
        self.call(Cmd::Title).unwrap_or_default()
    }
    fn navigation_history(&self) -> (usize, Vec<CdpHistoryEntry>) {
        self.call(Cmd::History).unwrap_or_default()
    }
    fn add_preload_script(&mut self, source: &str) -> String {
        self.call(|r| Cmd::AddPreload(source.to_owned(), r))
            .unwrap_or_default()
    }
    fn remove_preload_script(&mut self, identifier: &str) -> bool {
        self.call(|r| Cmd::RemovePreload(identifier.to_owned(), r))
            .unwrap_or(false)
    }
    fn window_rect(&self) -> WindowRect {
        self.call(Cmd::WindowRect).unwrap_or(self.last_rect)
    }
    fn set_window_rect(&mut self, rect: WindowRect) -> Result<WindowRect, String> {
        let updated = self.call(|r| Cmd::SetWindowRect(rect, r))??;
        self.last_rect = updated;
        Ok(updated)
    }
    fn dispatch_mouse_event(&mut self, event: &CdpMouseEvent) -> Result<(), String> {
        self.call(|r| Cmd::MouseEvent(event.clone(), r))?
    }
    fn dispatch_key_event(&mut self, event: &CdpKeyEvent) -> Result<(), String> {
        self.call(|r| Cmd::KeyEvent(event.clone(), r))?
    }
    fn insert_text(&mut self, text: &str) -> Result<(), String> {
        self.call(|r| Cmd::InsertText(text.to_owned(), r))?
    }
    fn capture_screenshot_png(&mut self) -> Result<Vec<u8>, String> {
        self.call(Cmd::Screenshot)?
    }
    fn cookies(&mut self) -> Vec<CookieRecord> {
        self.call(Cmd::Cookies).unwrap_or_default()
    }
    fn set_cookie(&mut self, cookie: CookieRecord) -> Result<(), String> {
        self.call(|r| Cmd::SetCookie(cookie, r))?
    }
    fn delete_cookie(&mut self, name: &str) -> Result<(), String> {
        self.call(|r| Cmd::DeleteCookie(name.to_owned(), r))?
    }
    fn clear_cookies(&mut self) {
        let _ = self.call(Cmd::ClearCookies);
    }
    fn drain_session_events(&mut self) -> Vec<String> {
        self.call(Cmd::DrainEvents).unwrap_or_default()
    }
    fn set_main_frame_id(&mut self, frame_id: &str) {
        let _ = self.call(|r| Cmd::SetFrameId(frame_id.to_owned(), r));
    }
    fn navigation_response_meta(&self) -> Option<(u16, String, u64)> {
        // `call` needs `&mut`; this read goes through its own channel probe.
        let (tx, rx) = mpsc::channel();
        if self.tx.send(Cmd::NavigationMeta(tx)).is_err() {
            return None;
        }
        rx.recv().ok().flatten()
    }
    fn forward_session_cdp(&mut self, message: &str) -> (String, Vec<String>) {
        self.call(|r| Cmd::ForwardCdp(message.to_owned(), r))
            .unwrap_or_else(|err| {
                (
                    format!(
                        "{{\"id\":null,\"error\":{{\"code\":-32000,\"message\":{}}}}}",
                        js_str_literal(&err)
                    ),
                    Vec::new(),
                )
            })
    }
    fn close(&mut self) {
        let _ = self.tx.send(Cmd::Close);
    }
}

struct CdpWorker {
    embed: Embed,
    url: String,
    html: String,
    history: Vec<CdpHistoryEntry>,
    hist_idx: usize,
    rect: WindowRect,
    preload_scripts: Vec<(String, String)>,
    next_preload_id: u64,
    cookies: Vec<CookieRecord>,
    /// Real `(status, mime type, decoded bytes)` of the last network-backed
    /// navigation; `None` for `about:blank`, `data:` and `file:` loads.
    last_response: Option<(u16, String, u64)>,
    /// Main frame id this target reports (equals the owning target id).
    frame_id: String,
}

impl CdpWorker {
    fn new(rect: WindowRect) -> Result<Self, String> {
        let embed = Embed::empty().map_err(|e| e.to_string())?;
        Ok(Self {
            embed,
            url: "about:blank".to_owned(),
            html: String::new(),
            history: vec![CdpHistoryEntry {
                url: "about:blank".to_owned(),
                title: String::new(),
            }],
            hist_idx: 0,
            rect,
            preload_scripts: Vec::new(),
            next_preload_id: 0,
            cookies: Vec::new(),
            last_response: None,
            frame_id: "aux-frame-1".to_owned(),
        })
    }

    #[allow(clippy::too_many_lines)]
    fn run(&mut self, rx: Receiver<Cmd>) {
        for cmd in rx {
            match cmd {
                Cmd::Navigate(url, r) => {
                    let _ = r.send(self.load_url(&url, true));
                }
                Cmd::Reload(r) => {
                    let url = self.url.clone();
                    let _ = r.send(self.load_url(&url, false));
                }
                Cmd::CurrentUrl(r) => {
                    let _ = r.send(self.url.clone());
                }
                Cmd::Title(r) => {
                    let _ = r.send(self.title());
                }
                Cmd::History(r) => {
                    let _ = r.send((self.hist_idx, self.history.clone()));
                }
                Cmd::AddPreload(source, r) => {
                    self.next_preload_id = self.next_preload_id.saturating_add(1);
                    let id = format!("script-{}", self.next_preload_id);
                    self.preload_scripts.push((id.clone(), source));
                    let _ = r.send(id);
                }
                Cmd::RemovePreload(id, r) => {
                    let before = self.preload_scripts.len();
                    self.preload_scripts.retain(|(k, _)| k != &id);
                    let _ = r.send(self.preload_scripts.len() != before);
                }
                Cmd::WindowRect(r) => {
                    let _ = r.send(self.rect);
                }
                Cmd::SetWindowRect(rect, r) => {
                    self.rect = rect;
                    let _ = r.send(Ok(self.rect));
                }
                Cmd::MouseEvent(ev, r) => {
                    let _ = r.send(self.dispatch_mouse(&ev));
                }
                Cmd::KeyEvent(ev, r) => {
                    let _ = r.send(self.dispatch_key(&ev));
                }
                Cmd::InsertText(text, r) => {
                    let _ = r.send(self.insert_text(&text));
                }
                Cmd::Screenshot(r) => {
                    let _ = r.send(self.capture_screenshot());
                }
                Cmd::Cookies(r) => {
                    let _ = r.send(self.sync_cookies());
                }
                Cmd::SetCookie(cookie, r) => {
                    let res = self.set_cookie_with_attributes(&cookie);
                    if res.is_ok() {
                        self.cookies.retain(|c| c.name != cookie.name);
                        if cookie_should_persist(&cookie) {
                            self.cookies.push(cookie);
                        }
                    }
                    let _ = r.send(res);
                }
                Cmd::DeleteCookie(name, r) => {
                    let pair = format!("{name}=; path=/; max-age=0");
                    let res = self
                        .embed
                        .eval_js(&format!("document.cookie = {}", js_str_literal(&pair)))
                        .map(|_| ())
                        .map_err(|e| e.to_string());
                    if res.is_ok() {
                        self.cookies.retain(|c| c.name != name);
                    }
                    let _ = r.send(res);
                }
                Cmd::ClearCookies(r) => {
                    let names: Vec<String> =
                        self.sync_cookies().into_iter().map(|c| c.name).collect();
                    for name in names {
                        let pair = format!("{name}=; path=/; max-age=0");
                        let _ = self
                            .embed
                            .eval_js(&format!("document.cookie = {}", js_str_literal(&pair)));
                    }
                    self.cookies.clear();
                    let _ = r.send(());
                }
                Cmd::ForwardCdp(msg, r) => {
                    let reply = self.embed.cdp(&msg);
                    let events = self.embed.take_cdp_events();
                    let _ = r.send((reply, events));
                }
                Cmd::DrainEvents(r) => {
                    let _ = r.send(self.embed.take_cdp_events());
                }
                Cmd::NavigationMeta(r) => {
                    let _ = r.send(self.last_response.clone());
                }
                Cmd::SetFrameId(frame_id, r) => {
                    self.frame_id = frame_id;
                    self.embed.set_cdp_main_frame_id(&self.frame_id);
                    let _ = r.send(());
                }
                Cmd::Close => break,
            }
        }
    }

    fn load_url(&mut self, url: &str, push_history: bool) -> Result<(), String> {
        let (final_url, html) = if url == "about:blank" || url.is_empty() {
            (
                "about:blank".to_owned(),
                "<html><head></head><body></body></html>".to_owned(),
            )
        } else if let Some(rest) = url.strip_prefix("data:text/html,") {
            (url.to_owned(), percent_decode(rest))
        } else if let Some(path) = url.strip_prefix("file://") {
            let body = std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
            (url.to_owned(), body)
        } else if url.starts_with("http://") || url.starts_with("https://") {
            let fetched = fetch_document(url).map_err(|e| format!("fetch {url}: {e}"))?;
            self.last_response = Some((
                fetched.status,
                fetched.content_type.clone(),
                u64::try_from(fetched.html.len()).unwrap_or(u64::MAX),
            ));
            (fetched.final_url, fetched.html)
        } else {
            return Err(format!("unsupported URL scheme: {url}"));
        };
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            self.last_response = None;
        }

        let carry = self.embed.cdp_carry();
        self.embed = Embed::empty().map_err(|e| e.to_string())?;
        self.embed.restore_cdp_carry(carry);
        self.embed.set_cdp_main_frame_id(&self.frame_id);
        if final_url != "about:blank" && !final_url.starts_with("data:") {
            let _ = self.embed.set_url_base(&final_url);
        }
        self.embed.load_html(&html).map_err(|e| e.to_string())?;
        for (_, source) in &self.preload_scripts {
            let _ = self.embed.eval_js(source);
        }
        let _ = self
            .embed
            .run_document_scripts(&mut |src| fetch_script(src).ok());
        let _ = self.embed.sync_snapshot_from_document();
        self.embed.cdp_did_navigate(&final_url);
        let title = self.title();
        self.url.clone_from(&final_url);
        self.html = html;
        if push_history {
            self.history.truncate(self.hist_idx + 1);
            self.history.push(CdpHistoryEntry {
                url: final_url,
                title,
            });
            self.hist_idx = self.history.len() - 1;
        }
        Ok(())
    }

    fn title(&mut self) -> String {
        self.embed
            .eval_js("String(document.title || '')")
            .unwrap_or_default()
    }

    fn dispatch_mouse(&mut self, ev: &CdpMouseEvent) -> Result<(), String> {
        let button_num = match ev.button.as_str() {
            "middle" => 1,
            "right" => 2,
            "back" => 3,
            "forward" => 4,
            _ => 0,
        };
        let x = ev.x;
        let y = ev.y;
        let script = match ev.event_type.as_str() {
            "mousePressed" => format!(
                "(function(){{ var el = (document.elementFromPoint && document.elementFromPoint({x},{y})) || null; if (!el) return 'miss'; el.dispatchEvent(new MouseEvent('mousedown', {{bubbles:true,cancelable:true,clientX:{x},clientY:{y},button:{button_num}}})); return 'ok'; }})()"
            ),
            "mouseReleased" => {
                let fire_click = button_num == 0;
                format!(
                    "(function(){{ var el = (document.elementFromPoint && document.elementFromPoint({x},{y})) || null; if (!el) return 'miss'; el.dispatchEvent(new MouseEvent('mouseup', {{bubbles:true,cancelable:true,clientX:{x},clientY:{y},button:{button_num}}})); if ({fire_click}) {{ if (typeof el.click === 'function') {{ el.click(); }} else {{ el.dispatchEvent(new MouseEvent('click', {{bubbles:true,cancelable:true,clientX:{x},clientY:{y},button:{button_num}}})); }} }} return 'ok'; }})( )"
                )
            }
            "mouseMoved" => format!(
                "(function(){{ var el = (document.elementFromPoint && document.elementFromPoint({x},{y})) || null; if (!el) return 'miss'; el.dispatchEvent(new MouseEvent('mousemove', {{bubbles:true,cancelable:false,clientX:{x},clientY:{y}}})); return 'ok'; }})()"
            ),
            "mouseWheel" => format!(
                "(function(){{ var el = (document.elementFromPoint && document.elementFromPoint({x},{y})) || document.documentElement; if (!el) return 'miss'; if (typeof WheelEvent === 'function') {{ el.dispatchEvent(new WheelEvent('wheel', {{bubbles:true,cancelable:true,deltaX:{},deltaY:{}}})); }} return 'ok'; }})()",
                ev.delta_x, ev.delta_y
            ),
            other => return Err(format!("unsupported mouse event type: {other}")),
        };
        let _ = self.embed.eval_js(&script).map_err(|e| e.to_string())?;
        let _ = self.embed.sync_snapshot_from_document();
        Ok(())
    }

    fn dispatch_key(&mut self, ev: &CdpKeyEvent) -> Result<(), String> {
        let dom_type = match ev.event_type.as_str() {
            "keyDown" | "rawKeyDown" => "keydown",
            "keyUp" => "keyup",
            "char" => "keypress",
            other => return Err(format!("unsupported key event type: {other}")),
        };
        let script = format!(
            "(function(){{ var el = document.activeElement || document.body || document.documentElement; if (!el) return 'miss'; el.dispatchEvent(new KeyboardEvent({dom_type:?}, {{bubbles:true,cancelable:true,key:{},code:{}}})); return 'ok'; }})()",
            js_str_literal(&ev.key),
            js_str_literal(&ev.code),
        );
        self.embed.eval_js(&script).map_err(|e| e.to_string())?;
        if matches!(ev.event_type.as_str(), "keyDown" | "char") && !ev.text.is_empty() {
            self.insert_text(&ev.text)?;
        }
        Ok(())
    }

    fn insert_text(&mut self, text: &str) -> Result<(), String> {
        let script = format!(
            "(function(){{ var el = document.activeElement; if (!el || el.value === undefined) return 'no-editable'; el.value = String(el.value || '') + {}; el.dispatchEvent(new Event('input', {{bubbles:true}})); return 'ok'; }})( )",
            js_str_literal(text)
        );
        self.embed
            .eval_js(&script)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn capture_screenshot(&mut self) -> Result<Vec<u8>, String> {
        let mut opts = RenderOptions {
            viewport_width: f64::from(self.rect.width.max(1)),
            viewport_height: f64::from(self.rect.height.max(1)),
            ..RenderOptions::default()
        };
        if self.url.starts_with("http://") || self.url.starts_with("https://") {
            // Only network documents get a base URL; `data:` and `file:`
            // documents render from their live DOM without one, so taking
            // their screenshot works instead of failing on URL parsing.
            opts.document_url = Some(self.url.clone());
        }
        let html = self
            .embed
            .eval_js("document.documentElement ? document.documentElement.outerHTML : ''")
            .unwrap_or_else(|_| self.html.clone());
        render_html(&html, &opts)
            .map(|p| p.png)
            .map_err(|e| e.to_string())
    }

    /// Sets a cookie through `document.cookie` carrying every attribute the
    /// record names, then verifies the document's live cookie state matches
    /// what was asked, so success is never reported for a dropped cookie.
    fn set_cookie_with_attributes(&mut self, cookie: &CookieRecord) -> Result<(), String> {
        if cookie.http_only {
            return Err(
                "HttpOnly cookies cannot be set through this session's document.cookie path"
                    .to_owned(),
            );
        }
        let mut parts = vec![format!("{}={}", cookie.name, cookie.value)];
        let path = if cookie.path.is_empty() {
            "/"
        } else {
            cookie.path.as_str()
        };
        parts.push(format!("path={path}"));
        if !cookie.domain.is_empty() {
            parts.push(format!("domain={}", cookie.domain));
        }
        if let Some(expiry) = cookie.expiry {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let max_age =
                i64::try_from(expiry).unwrap_or(i64::MAX) - i64::try_from(now).unwrap_or(0);
            parts.push(format!("max-age={max_age}"));
        }
        if !cookie.same_site.is_empty() {
            parts.push(format!("SameSite={}", cookie.same_site));
        }
        if cookie.secure {
            parts.push("Secure".to_owned());
        }
        let pair = parts.join("; ");
        self.embed
            .eval_js(&format!("document.cookie = {}", js_str_literal(&pair)))
            .map_err(|e| e.to_string())?;
        let probe = format!(
            "document.cookie.split('; ').some(function(c) {{ return c.indexOf({} + '=') === 0; }}) ? 'present' : 'absent'",
            js_str_literal(&cookie.name)
        );
        let state = self.embed.eval_js(&probe).map_err(|e| e.to_string())?;
        let expected = if cookie_should_persist(cookie) {
            "present"
        } else {
            "absent"
        };
        if state == expected {
            Ok(())
        } else if expected == "present" {
            Err("the document rejected this cookie".to_owned())
        } else {
            Err("an expired cookie was not removed".to_owned())
        }
    }

    fn sync_cookies(&mut self) -> Vec<CookieRecord> {
        let raw = self
            .embed
            .eval_js("String(document.cookie || '')")
            .unwrap_or_default();
        let mut out = self.cookies.clone();
        for part in raw.split(';') {
            let trimmed = part.trim();
            if let Some((k, v)) = trimmed.split_once('=') {
                let name = k.trim();
                let value = v.trim();
                if let Some(existing) = out.iter_mut().find(|c| c.name == name) {
                    value.clone_into(&mut existing.value);
                } else if !name.is_empty() {
                    out.push(CookieRecord {
                        name: name.to_owned(),
                        value: value.to_owned(),
                        path: "/".to_owned(),
                        domain: String::new(),
                        secure: false,
                        http_only: false,
                        same_site: "Lax".to_owned(),
                        expiry: None,
                    });
                }
            }
        }
        out
    }
}

/// Returns `true` when `args` asks to launch a CDP remote-debugging server.
#[must_use]
pub fn has_remote_debugging_flag(args: &[OsString]) -> bool {
    args.iter().any(|raw| {
        raw.to_str().is_some_and(|s| {
            s == "--remote-debugging-pipe"
                || s == "--remote-debugging-port"
                || s.starts_with("--remote-debugging-port=")
        })
    })
}

/// Parsed `--remote-debugging-*` launcher configuration.
struct CdpCliConfig {
    host: String,
    port: Option<u16>,
    use_pipe: bool,
    allowed_origins: Vec<String>,
    width: u32,
    height: u32,
    initial_url: Option<String>,
}

fn parse_cdp_cli_flags(collected: Vec<OsString>) -> Result<CdpCliConfig, String> {
    let mut host = "127.0.0.1".to_owned();
    let mut port: Option<u16> = None;
    let mut use_pipe = false;
    let mut allowed_origins: Vec<String> = Vec::new();
    let mut width = DEFAULT_CDP_WIDTH;
    let mut height = DEFAULT_CDP_HEIGHT;
    let mut initial_url: Option<String> = None;

    let mut iter = collected.into_iter();
    while let Some(raw) = iter.next() {
        let arg = raw
            .into_string()
            .map_err(|_| "argument is not utf-8".to_owned())?;
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(f, v)| (f, Some(v)));
        match flag {
            "--remote-debugging-pipe" => use_pipe = true,
            "--remote-debugging-port" => {
                let val = next_value(flag, inline, &mut iter)?;
                let parsed = val
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --remote-debugging-port {val}"))?;
                port = Some(parsed);
            }
            "--remote-debugging-host" | "--host" => {
                host = next_value(flag, inline, &mut iter)?;
            }
            "--remote-allow-origins" => {
                let val = next_value(flag, inline, &mut iter)?;
                allowed_origins.extend(val.split(',').map(|o| o.trim().to_owned()));
            }
            "--user-data-dir" => {
                // Chromium launchers (Puppeteer, Playwright) always pass a
                // profile directory. This headless CDP shell keeps no profile
                // state on disk, so a fresh directory is already the
                // behaviour; the flag only has to parse.
                let _ = next_value(flag, inline, &mut iter)?;
            }
            "--width" => {
                let val = next_value(flag, inline, &mut iter)?;
                width = val
                    .parse::<u32>()
                    .ok()
                    .filter(|&w| w > 0)
                    .ok_or_else(|| format!("invalid --width {val}"))?;
            }
            "--height" => {
                let val = next_value(flag, inline, &mut iter)?;
                height = val
                    .parse::<u32>()
                    .ok()
                    .filter(|&h| h > 0)
                    .ok_or_else(|| format!("invalid --height {val}"))?;
            }
            other if other.starts_with("--") => {
                // Chromium ignores switches it does not know, and launchers
                // (Playwright, Puppeteer) pass many of them. They are kept
                // in the recorded command line (`Browser.getBrowserCommandLine`)
                // rather than refused. A switch that takes an inline value
                // carries it in `other` already; a separated value, if any,
                // is consumed as the next positional otherwise.
                let _ = other;
            }
            url => {
                if initial_url.is_some() {
                    return Err(format!("unexpected extra CDP argument {url}"));
                }
                initial_url = Some(url.to_owned());
            }
        }
    }

    Ok(CdpCliConfig {
        host,
        port,
        use_pipe,
        allowed_origins,
        width,
        height,
        initial_url,
    })
}

/// Launches the CDP WebSocket (`--remote-debugging-port[=N]`) or fd 3/4 pipe
/// (`--remote-debugging-pipe`) server against real headless Aux Engine targets.
///
/// Prints `DevTools listening on ws://<addr>/devtools/browser/<id>` to `stderr`
/// when WebSocket mode is active (matching Chromium/Playwright/Puppeteer).
///
/// # Errors
/// Returns a diagnostic message on invalid flags, bind error, or transport failure.
pub fn run_cdp_cli(args: impl IntoIterator<Item = OsString>) -> Result<String, String> {
    use std::io::Write as _;

    let collected: Vec<OsString> = args.into_iter().collect();
    let command_line: Vec<String> = collected
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let CdpCliConfig {
        host,
        port,
        use_pipe,
        allowed_origins,
        width,
        height,
        initial_url,
    } = parse_cdp_cli_flags(collected)?;

    if use_pipe && port.is_some() {
        return Err("choose either --remote-debugging-pipe or --remote-debugging-port".to_owned());
    }
    if !use_pipe && port.is_none() {
        return Err("missing --remote-debugging-pipe or --remote-debugging-port".to_owned());
    }

    let initial_rect = WindowRect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let browser_id = format!("aux-{}", std::process::id());
    let mut state = CdpServerState::new(
        Box::new(move || {
            let backend = HeadlessCdpBackend::spawn(initial_rect)?;
            Ok(Box::new(backend))
        }),
        browser_id,
        format!("{host}:{}", port.unwrap_or(0)),
        command_line,
    )?;
    state.set_allowed_origins(allowed_origins);
    if let Some(url) = initial_url {
        state.navigate_initial(&url)?;
    }

    let stop = Arc::new(AtomicBool::new(false));
    if use_pipe {
        serve_inherited_pipe(&mut state, &stop)
            .map_err(|e| format!("CDP pipe server failed: {e}"))?;
        return Ok(String::new());
    }

    let bind: SocketAddr = format!("{host}:{}", port.unwrap_or(0))
        .parse()
        .map_err(|e| format!("invalid CDP bind address {host}: {e}"))?;
    serve_blocking(bind, state, &stop, |_addr, ws_url| {
        let mut err = std::io::stderr().lock();
        let _ = writeln!(err, "DevTools listening on {ws_url}");
        let _ = err.flush();
    })
    .map_err(|e| format!("CDP WebSocket server failed: {e}"))?;
    Ok(String::new())
}

fn next_value(
    flag: &str,
    inline: Option<&str>,
    iter: &mut impl Iterator<Item = OsString>,
) -> Result<String, String> {
    if let Some(v) = inline {
        if v.is_empty() {
            return Err(format!("{flag} needs a value"));
        }
        return Ok(v.to_owned());
    }
    iter.next()
        .ok_or_else(|| format!("{flag} needs a value"))?
        .into_string()
        .map_err(|_| format!("{flag} value is not utf-8"))
}

/// Whether a `Network.setCookie` record should still exist after setting:
/// an expiry in the past asks for deletion.
fn cookie_should_persist(cookie: &CookieRecord) -> bool {
    match cookie.expiry {
        None => true,
        Some(expiry) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            expiry > now
        }
    }
}
