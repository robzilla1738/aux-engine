//! Real Aux Engine `WebDriverBackend` backed by `ae_embed::Embed` and
//! `ae_page` (`fetch_document`, `fetch_script`, `render_html`), running each
//! browser session on a dedicated 8 MiB worker thread so `Embed` stays
//! stack-safe and `!Send`-clean behind `WebDriverServerState`.
//!
//! Spec: W3C `WebDriver` (Classic) Level 2, W3C `WebDriver` `BiDi`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ae_devtools::webdriver::{
    CookieRecord, ElementRect, WebDriverBackend, WebDriverError, WebDriverServerState, WindowRect,
    server::serve_blocking,
};
use ae_embed::Embed;
use ae_embed::sdk::{Engine, EngineConfig, PartitionSpec, StoragePartition};
use ae_page::load::net_loader::{fetch_document, fetch_script};
use ae_page::render::{RenderOptions, render_html};

enum Cmd {
    Navigate(String, Sender<Result<(), WebDriverError>>),
    CurrentUrl(Sender<String>),
    Title(Sender<String>),
    PageSource(Sender<String>),
    Back(Sender<Result<(), WebDriverError>>),
    Forward(Sender<Result<(), WebDriverError>>),
    Refresh(Sender<Result<(), WebDriverError>>),
    ExecuteScript(String, String, Sender<Result<String, WebDriverError>>),
    ExecuteAsyncScript(
        String,
        String,
        Option<u64>,
        Sender<Result<String, WebDriverError>>,
    ),
    FindElement(
        String,
        String,
        Option<String>,
        Sender<Result<String, WebDriverError>>,
    ),
    FindElements(
        String,
        String,
        Option<String>,
        Sender<Result<Vec<String>, WebDriverError>>,
    ),
    ActiveElement(Sender<Result<String, WebDriverError>>),
    ElementText(String, Sender<Result<String, WebDriverError>>),
    ElementTagName(String, Sender<Result<String, WebDriverError>>),
    ElementAttribute(
        String,
        String,
        Sender<Result<Option<String>, WebDriverError>>,
    ),
    ElementProperty(String, String, Sender<Result<String, WebDriverError>>),
    ElementCssValue(String, String, Sender<Result<String, WebDriverError>>),
    ElementEnabled(String, Sender<Result<bool, WebDriverError>>),
    ElementSelected(String, Sender<Result<bool, WebDriverError>>),
    ElementRect(String, Sender<Result<ElementRect, WebDriverError>>),
    ElementClick(String, Sender<Result<(), WebDriverError>>),
    ElementClear(String, Sender<Result<(), WebDriverError>>),
    ElementSendKeys(String, String, Sender<Result<(), WebDriverError>>),
    WindowRect(Sender<WindowRect>),
    SetWindowRect(WindowRect, Sender<Result<WindowRect, WebDriverError>>),
    Cookies(Sender<Vec<CookieRecord>>),
    AddCookie(CookieRecord, Sender<Result<(), WebDriverError>>),
    DeleteCookie(String, Sender<Result<(), WebDriverError>>),
    DeleteAllCookies(Sender<()>),
    Screenshot(Sender<Result<Vec<u8>, WebDriverError>>),
    Close,
}

/// Thread-safe handle forwarding `WebDriverBackend` calls to an 8 MiB `Embed` thread.
pub struct HeadlessWebDriverBackend {
    tx: Sender<Cmd>,
    join: Option<JoinHandle<()>>,
    last_url: String,
    last_rect: WindowRect,
}

impl std::fmt::Debug for HeadlessWebDriverBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessWebDriverBackend")
            .field("url", &self.last_url)
            .field("rect", &self.last_rect)
            .finish_non_exhaustive()
    }
}

impl HeadlessWebDriverBackend {
    /// Spawns a fresh headless Aux Engine session backed by `ae_embed::Embed`.
    ///
    /// # Errors
    /// Returns [`WebDriverError`] when the worker thread or embedded session fails to start.
    pub fn spawn() -> Result<Self, WebDriverError> {
        Self::spawn_in(None)
    }

    /// Spawns a session whose storage persists under `profile_dir`; `None`
    /// keeps it in memory for the life of the session.
    ///
    /// # Errors
    /// Returns [`WebDriverError`] when the worker thread, the storage
    /// partition, or the embedded session fails to start.
    pub fn spawn_in(profile_dir: Option<PathBuf>) -> Result<Self, WebDriverError> {
        let (tx, rx) = mpsc::channel::<Cmd>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), WebDriverError>>();
        let join = thread::Builder::new()
            .name("ae-wd-browser".to_owned())
            .stack_size(ae_base::stack::PAGE_THREAD_BYTES)
            .spawn(move || {
                ae_base::stack::declare_thread(ae_base::stack::PAGE_THREAD_BYTES);
                match SessionWorker::new(profile_dir) {
                    Ok(mut worker) => {
                        let _ = ready_tx.send(Ok(()));
                        worker.run(rx);
                    }
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                    }
                }
            })
            .map_err(|e| {
                WebDriverError::session_not_created(format!("spawn browser thread: {e}"))
            })?;
        ready_rx
            .recv()
            .map_err(|_| WebDriverError::session_not_created("browser thread exited early"))??;
        Ok(Self {
            tx,
            join: Some(join),
            last_url: "about:blank".to_owned(),
            last_rect: WindowRect::default(),
        })
    }

    fn call<T>(&self, build: impl FnOnce(Sender<T>) -> Cmd) -> Result<T, WebDriverError> {
        let (rtx, rrx) = mpsc::channel();
        self.tx
            .send(build(rtx))
            .map_err(|_| WebDriverError::invalid_session_id("browser session closed"))?;
        rrx.recv()
            .map_err(|_| WebDriverError::invalid_session_id("browser session stopped"))
    }
}

impl Drop for HeadlessWebDriverBackend {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Close);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl WebDriverBackend for HeadlessWebDriverBackend {
    fn navigate(&mut self, url: &str) -> Result<(), WebDriverError> {
        self.call(|r| Cmd::Navigate(url.to_owned(), r))??;
        self.last_url = self.call(Cmd::CurrentUrl)?;
        Ok(())
    }
    fn current_url(&self) -> String {
        self.call(Cmd::CurrentUrl)
            .unwrap_or_else(|_| self.last_url.clone())
    }
    fn title(&self) -> String {
        self.call(Cmd::Title).unwrap_or_default()
    }
    fn page_source(&self) -> String {
        self.call(Cmd::PageSource).unwrap_or_default()
    }
    fn back(&mut self) -> Result<(), WebDriverError> {
        self.call(Cmd::Back)??;
        self.last_url = self.call(Cmd::CurrentUrl)?;
        Ok(())
    }
    fn forward(&mut self) -> Result<(), WebDriverError> {
        self.call(Cmd::Forward)??;
        self.last_url = self.call(Cmd::CurrentUrl)?;
        Ok(())
    }
    fn refresh(&mut self) -> Result<(), WebDriverError> {
        self.call(Cmd::Refresh)?
    }
    fn execute_script(&mut self, script: &str, args_json: &str) -> Result<String, WebDriverError> {
        self.call(|r| Cmd::ExecuteScript(script.to_owned(), args_json.to_owned(), r))?
    }
    fn execute_async_script(
        &mut self,
        script: &str,
        args_json: &str,
        timeout_ms: Option<u64>,
    ) -> Result<String, WebDriverError> {
        self.call(|r| {
            Cmd::ExecuteAsyncScript(script.to_owned(), args_json.to_owned(), timeout_ms, r)
        })?
    }
    fn find_element(
        &mut self,
        using: &str,
        value: &str,
        root: Option<&str>,
    ) -> Result<String, WebDriverError> {
        self.call(|r| {
            Cmd::FindElement(
                using.to_owned(),
                value.to_owned(),
                root.map(str::to_owned),
                r,
            )
        })?
    }
    fn find_elements(
        &mut self,
        using: &str,
        value: &str,
        root: Option<&str>,
    ) -> Result<Vec<String>, WebDriverError> {
        self.call(|r| {
            Cmd::FindElements(
                using.to_owned(),
                value.to_owned(),
                root.map(str::to_owned),
                r,
            )
        })?
    }
    fn active_element(&mut self) -> Result<String, WebDriverError> {
        self.call(Cmd::ActiveElement)?
    }
    fn element_text(&mut self, id: &str) -> Result<String, WebDriverError> {
        self.call(|r| Cmd::ElementText(id.to_owned(), r))?
    }
    fn element_tag_name(&mut self, id: &str) -> Result<String, WebDriverError> {
        self.call(|r| Cmd::ElementTagName(id.to_owned(), r))?
    }
    fn element_attribute(
        &mut self,
        id: &str,
        name: &str,
    ) -> Result<Option<String>, WebDriverError> {
        self.call(|r| Cmd::ElementAttribute(id.to_owned(), name.to_owned(), r))?
    }
    fn element_property(&mut self, id: &str, name: &str) -> Result<String, WebDriverError> {
        self.call(|r| Cmd::ElementProperty(id.to_owned(), name.to_owned(), r))?
    }
    fn element_css_value(&mut self, id: &str, name: &str) -> Result<String, WebDriverError> {
        self.call(|r| Cmd::ElementCssValue(id.to_owned(), name.to_owned(), r))?
    }
    fn element_enabled(&mut self, id: &str) -> Result<bool, WebDriverError> {
        self.call(|r| Cmd::ElementEnabled(id.to_owned(), r))?
    }
    fn element_selected(&mut self, id: &str) -> Result<bool, WebDriverError> {
        self.call(|r| Cmd::ElementSelected(id.to_owned(), r))?
    }
    fn element_rect(&mut self, id: &str) -> Result<ElementRect, WebDriverError> {
        self.call(|r| Cmd::ElementRect(id.to_owned(), r))?
    }
    fn element_click(&mut self, id: &str) -> Result<(), WebDriverError> {
        self.call(|r| Cmd::ElementClick(id.to_owned(), r))?
    }
    fn element_clear(&mut self, id: &str) -> Result<(), WebDriverError> {
        self.call(|r| Cmd::ElementClear(id.to_owned(), r))?
    }
    fn element_send_keys(&mut self, id: &str, text: &str) -> Result<(), WebDriverError> {
        self.call(|r| Cmd::ElementSendKeys(id.to_owned(), text.to_owned(), r))?
    }
    fn window_rect(&self) -> WindowRect {
        self.call(Cmd::WindowRect).unwrap_or(self.last_rect)
    }
    fn set_window_rect(&mut self, rect: WindowRect) -> Result<WindowRect, WebDriverError> {
        let updated = self.call(|r| Cmd::SetWindowRect(rect, r))??;
        self.last_rect = updated;
        Ok(updated)
    }
    fn cookies(&mut self) -> Vec<CookieRecord> {
        self.call(Cmd::Cookies).unwrap_or_default()
    }
    fn add_cookie(&mut self, cookie: CookieRecord) -> Result<(), WebDriverError> {
        self.call(|r| Cmd::AddCookie(cookie, r))?
    }
    fn delete_cookie(&mut self, name: &str) -> Result<(), WebDriverError> {
        self.call(|r| Cmd::DeleteCookie(name.to_owned(), r))?
    }
    fn delete_all_cookies(&mut self) {
        let _ = self.call(Cmd::DeleteAllCookies);
    }
    fn take_screenshot_png(&mut self) -> Result<Vec<u8>, WebDriverError> {
        self.call(Cmd::Screenshot)?
    }
    fn close(&mut self) {
        let _ = self.tx.send(Cmd::Close);
    }
}

struct SessionWorker {
    embed: Embed,
    /// The session's storage, shared by every document it loads.
    partition: StoragePartition,
    started_at: Instant,
    next_async_id: u64,
    url: String,
    html: String,
    history: Vec<String>,
    hist_idx: usize,
    rect: WindowRect,
    elements: BTreeMap<String, Vec<usize>>,
    next_el: u64,
    cookies: Vec<CookieRecord>,
}

impl SessionWorker {
    fn new(profile_dir: Option<PathBuf>) -> Result<Self, WebDriverError> {
        let spec = match profile_dir {
            Some(dir) => PartitionSpec::persistent_at("webdriver", dir),
            None => PartitionSpec::ephemeral("webdriver"),
        };
        let partition = Engine::new(EngineConfig::default())
            .and_then(|mut engine| engine.open_partition(spec))
            .map_err(|e| WebDriverError::session_not_created(e.to_string()))?;
        let embed = new_document(&partition)?;
        Ok(Self {
            embed,
            partition,
            started_at: Instant::now(),
            next_async_id: 1,
            url: "about:blank".to_owned(),
            html: String::new(),
            history: vec!["about:blank".to_owned()],
            hist_idx: 0,
            rect: WindowRect::default(),
            elements: BTreeMap::new(),
            next_el: 1,
            cookies: Vec::new(),
        })
    }

    #[allow(clippy::too_many_lines)]
    fn run(&mut self, rx: Receiver<Cmd>) {
        for cmd in rx {
            match cmd {
                Cmd::Navigate(url, r) => {
                    let _ = r.send(self.load_url(&url, true));
                }
                Cmd::CurrentUrl(r) => {
                    let _ = r.send(self.url.clone());
                }
                Cmd::Title(r) => {
                    let _ = r.send(
                        self.eval_str("String(document.title || '')")
                            .unwrap_or_default(),
                    );
                }
                Cmd::PageSource(r) => {
                    let _ = r.send(
                        self.eval_str(
                            "document.documentElement ? document.documentElement.outerHTML : ''",
                        )
                        .unwrap_or_else(|_| self.html.clone()),
                    );
                }
                Cmd::Back(r) => {
                    let res = if self.hist_idx > 0 {
                        self.hist_idx -= 1;
                        let target = self.history[self.hist_idx].clone();
                        self.load_url(&target, false)
                    } else {
                        Ok(())
                    };
                    let _ = r.send(res);
                }
                Cmd::Forward(r) => {
                    let res = if self.hist_idx + 1 < self.history.len() {
                        self.hist_idx += 1;
                        let target = self.history[self.hist_idx].clone();
                        self.load_url(&target, false)
                    } else {
                        Ok(())
                    };
                    let _ = r.send(res);
                }
                Cmd::Refresh(r) => {
                    let cur = self.url.clone();
                    let _ = r.send(self.load_url(&cur, false));
                }
                Cmd::ExecuteScript(script, args_json, r) => {
                    let _ = r.send(self.execute_script(&script, &args_json));
                }
                Cmd::ExecuteAsyncScript(script, args_json, timeout_ms, r) => {
                    let _ = r.send(self.execute_async_script(&script, &args_json, timeout_ms));
                }
                Cmd::FindElement(using, value, root, r) => {
                    let _ = r.send(
                        self.find_elements(&using, &value, root.as_deref())
                            .and_then(|list| {
                                list.into_iter().next().ok_or_else(|| {
                                    WebDriverError::no_such_element(format!(
                                        "unable to locate element: {using}={value}"
                                    ))
                                })
                            }),
                    );
                }
                Cmd::FindElements(using, value, root, r) => {
                    let _ = r.send(self.find_elements(&using, &value, root.as_deref()));
                }
                Cmd::ActiveElement(r) => {
                    let _ = r.send(self.active_element());
                }
                Cmd::ElementText(id, r) => {
                    let _ = r.send(self.eval_el_str(&id, "String(el.textContent || '')"));
                }
                Cmd::ElementTagName(id, r) => {
                    let _ = r.send(self.eval_el_str(&id, "String(el.tagName || '').toLowerCase()"));
                }
                Cmd::ElementAttribute(id, name, r) => {
                    let expr =
                        format!("JSON.stringify(el.getAttribute({}))", js_str_literal(&name));
                    let res = self.eval_el_raw(&id, &expr).map(|raw| {
                        let t = raw.trim();
                        if t == "null" || t == "undefined" || t.is_empty() {
                            None
                        } else {
                            unquote_json_string(t).or_else(|| Some(t.to_owned()))
                        }
                    });
                    let _ = r.send(res);
                }
                Cmd::ElementProperty(id, name, r) => {
                    let expr = format!(
                        "(function(v){{ return v === undefined ? 'null' : JSON.stringify(v); }})(el[{}])",
                        js_str_literal(&name)
                    );
                    let _ = r.send(self.eval_el_raw(&id, &expr));
                }
                Cmd::ElementCssValue(id, name, r) => {
                    let expr = format!(
                        "String((window.getComputedStyle && window.getComputedStyle(el)[{}]) || '')",
                        js_str_literal(&name)
                    );
                    let _ = r.send(self.eval_el_str(&id, &expr));
                }
                Cmd::ElementEnabled(id, r) => {
                    let _ = r.send(
                        self.eval_el_raw(&id, "!Boolean(el.disabled)")
                            .map(|s| s.trim() == "true"),
                    );
                }
                Cmd::ElementSelected(id, r) => {
                    let _ = r.send(
                        self.eval_el_raw(&id, "Boolean(el.checked || el.selected)")
                            .map(|s| s.trim() == "true"),
                    );
                }
                Cmd::ElementRect(id, r) => {
                    let res = self
                        .eval_el_raw(
                            &id,
                            "(function(b){ return [b.x||0,b.y||0,b.width||0,b.height||0].join(','); })(el.getBoundingClientRect ? el.getBoundingClientRect() : {})",
                        )
                        .map(|raw| {
                            let nums: Vec<f64> = raw
                                .split(',')
                                .filter_map(|p| p.trim().parse::<f64>().ok())
                                .collect();
                            ElementRect {
                                x: nums.first().copied().unwrap_or(0.0),
                                y: nums.get(1).copied().unwrap_or(0.0),
                                width: nums.get(2).copied().unwrap_or(0.0),
                                height: nums.get(3).copied().unwrap_or(0.0),
                            }
                        });
                    let _ = r.send(res);
                }
                Cmd::ElementClick(id, r) => {
                    let res = self
                        .eval_el_stmt(
                            &id,
                            "if (typeof el.click === 'function') { el.click(); } else { el.dispatchEvent(new MouseEvent('click', {bubbles:true, cancelable:true})); } return 'ok';",
                        )
                        .map(|_| ());
                    let _ = r.send(res);
                }
                Cmd::ElementClear(id, r) => {
                    let res = self
                        .eval_el_stmt(&id, "el.value = ''; return 'ok';")
                        .map(|_| ());
                    let _ = r.send(res);
                }
                Cmd::ElementSendKeys(id, text, r) => {
                    let expr = format!(
                        "el.value = String(el.value || '') + {}; el.dispatchEvent(new Event('input', {{bubbles:true}})); return 'ok';",
                        js_str_literal(&text)
                    );
                    let _ = r.send(self.eval_el_stmt(&id, &expr).map(|_| ()));
                }
                Cmd::WindowRect(r) => {
                    let _ = r.send(self.rect);
                }
                Cmd::SetWindowRect(rect, r) => {
                    self.rect = rect;
                    let _ = r.send(Ok(self.rect));
                }
                Cmd::Cookies(r) => {
                    let _ = r.send(self.sync_cookies());
                }
                Cmd::AddCookie(cookie, r) => {
                    let pair = format!("{}={}; path={}", cookie.name, cookie.value, cookie.path);
                    let _ = self
                        .embed
                        .eval_js(&format!("document.cookie = {}", js_str_literal(&pair)));
                    self.cookies.retain(|c| c.name != cookie.name);
                    self.cookies.push(cookie);
                    let _ = r.send(Ok(()));
                }
                Cmd::DeleteCookie(name, r) => {
                    let pair = format!("{name}=; path=/; max-age=0");
                    let _ = self
                        .embed
                        .eval_js(&format!("document.cookie = {}", js_str_literal(&pair)));
                    self.cookies.retain(|c| c.name != name);
                    let _ = r.send(Ok(()));
                }
                Cmd::DeleteAllCookies(r) => {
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
                Cmd::Screenshot(r) => {
                    let mut opts = RenderOptions {
                        viewport_width: f64::from(self.rect.width.max(1)),
                        viewport_height: f64::from(self.rect.height.max(1)),
                        ..RenderOptions::default()
                    };
                    if !self.url.is_empty() && self.url != "about:blank" {
                        opts.document_url = Some(self.url.clone());
                    }
                    let html = self
                        .eval_str(
                            "document.documentElement ? document.documentElement.outerHTML : ''",
                        )
                        .unwrap_or_else(|_| self.html.clone());
                    let res = render_html(&html, &opts)
                        .map(|p| p.png)
                        .map_err(|e| WebDriverError::unknown_error(e.to_string()));
                    let _ = r.send(res);
                }
                Cmd::Close => break,
            }
        }
    }

    fn load_url(&mut self, url: &str, push_history: bool) -> Result<(), WebDriverError> {
        let (final_url, html) = if url == "about:blank" || url.is_empty() {
            (
                "about:blank".to_owned(),
                "<html><head></head><body></body></html>".to_owned(),
            )
        } else if let Some(rest) = url.strip_prefix("data:text/html,") {
            (url.to_owned(), percent_decode(rest))
        } else if let Some(path) = url.strip_prefix("file://") {
            let body = std::fs::read_to_string(path)
                .map_err(|e| WebDriverError::unknown_error(format!("read {path}: {e}")))?;
            (url.to_owned(), body)
        } else if url.starts_with("http://") || url.starts_with("https://") {
            let fetched = fetch_document(url)
                .map_err(|e| WebDriverError::unknown_error(format!("fetch {url}: {e}")))?;
            (fetched.final_url, fetched.html)
        } else {
            return Err(WebDriverError::invalid_argument(format!(
                "unsupported URL scheme: {url}"
            )));
        };

        // The old document goes first: its connections close before the new
        // one opens.
        self.embed = new_document(&self.partition)?;
        self.elements.clear();
        self.started_at = Instant::now();
        if final_url != "about:blank" && !final_url.starts_with("data:") {
            let _ = self.embed.set_url_base(&final_url);
        }
        self.embed
            .load_html(&html)
            .map_err(|e| WebDriverError::unknown_error(e.to_string()))?;
        let _ = self
            .embed
            .run_document_scripts(&mut |src| fetch_script(src).ok());
        self.url.clone_from(&final_url);
        self.html = html;
        if push_history {
            self.history.truncate(self.hist_idx + 1);
            self.history.push(final_url);
            self.hist_idx = self.history.len() - 1;
        }
        Ok(())
    }

    fn execute_script(&mut self, script: &str, args_json: &str) -> Result<String, WebDriverError> {
        let wrapped = format!(
            "(function(){{ var __r = (function(){{ {script}\n }}).apply(null, {args_json}); return __r === undefined ? 'null' : JSON.stringify(__r); }})()"
        );
        self.embed
            .eval_js(&wrapped)
            .map_err(|e| WebDriverError::javascript_error(e.to_string()))
    }

    fn elapsed_ms(&self) -> i64 {
        i64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(i64::MAX)
    }

    fn execute_async_script(
        &mut self,
        script: &str,
        args_json: &str,
        timeout_ms: Option<u64>,
    ) -> Result<String, WebDriverError> {
        // Bring timer queue clock up to real elapsed time before script schedules timers.
        let _ = self.embed.tick_detailed(self.elapsed_ms());
        let slot = format!("__aux_wd_async_{}", self.next_async_id);
        self.next_async_id = self.next_async_id.saturating_add(1);
        let slot_lit = js_str_literal(&slot);
        let setup = format!(
            "(function(){{ var __st = {{ done: false, value: undefined }}; globalThis[{slot_lit}] = __st; var __cb = function(v){{ if (!__st.done) {{ __st.done = true; __st.value = v; }} }}; var __args = ({args_json}).slice(); __args.push(__cb); (function(){{ {script}\n }}).apply(null, __args); return 'ok'; }})()"
        );
        if let Err(err) = self.embed.eval_js(&setup) {
            let _ = self
                .embed
                .eval_js(&format!("delete globalThis[{slot_lit}];"));
            return Err(WebDriverError::javascript_error(err.to_string()));
        }
        let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
        let check_done =
            format!("(function(s){{ return s && s.done ? '1' : '0'; }})(globalThis[{slot_lit}])");
        let take_value = format!(
            "(function(s){{ delete globalThis[{slot_lit}]; return (!s || s.value === undefined) ? 'null' : JSON.stringify(s.value); }})(globalThis[{slot_lit}])"
        );
        loop {
            match self.eval_str(&check_done) {
                Ok(flag) if flag.trim() == "1" => return self.eval_str(&take_value),
                Ok(_) => {}
                Err(err) => {
                    let _ = self
                        .embed
                        .eval_js(&format!("delete globalThis[{slot_lit}];"));
                    return Err(err);
                }
            }
            if let Some(end) = deadline
                && Instant::now() >= end
            {
                let _ = self
                    .embed
                    .eval_js(&format!("delete globalThis[{slot_lit}];"));
                return Err(WebDriverError::new(
                    500,
                    "script timeout",
                    format!("async script timed out after {}ms", timeout_ms.unwrap_or(0)),
                ));
            }
            let report = match self.embed.tick_detailed(self.elapsed_ms()) {
                Ok(report) => report,
                Err(err) => {
                    let _ = self
                        .embed
                        .eval_js(&format!("delete globalThis[{slot_lit}];"));
                    return Err(WebDriverError::javascript_error(err.to_string()));
                }
            };
            if report.ran_callbacks {
                continue;
            }
            let sleep_for = deadline.map_or(Duration::from_millis(5), |end| {
                end.saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(5))
            });
            if !sleep_for.is_zero() {
                thread::sleep(sleep_for);
            }
        }
    }

    fn find_elements(
        &mut self,
        using: &str,
        value: &str,
        root: Option<&str>,
    ) -> Result<Vec<String>, WebDriverError> {
        let root_js = match root {
            Some(id) => {
                let path = self
                    .elements
                    .get(id)
                    .ok_or_else(|| WebDriverError::no_such_element(id))?;
                path_resolver_js(path)
            }
            None => "document".to_owned(),
        };
        let selector = match using {
            "css selector" | "tag name" => value.to_owned(),
            "link text" => {
                let expr = format!(
                    "(function(r){{ var out=[]; var as=r.querySelectorAll('a'); for(var i=0;i<as.length;i++){{ if((as[i].textContent||'').trim()==={}){{ out.push(nodePath(as[i])); }} }} return out.join(';'); }})({})",
                    js_str_literal(value),
                    root_js
                );
                return self.register_paths(&expr);
            }
            "partial link text" => {
                let expr = format!(
                    "(function(r){{ var out=[]; var as=r.querySelectorAll('a'); for(var i=0;i<as.length;i++){{ if((as[i].textContent||'').indexOf({})>=0){{ out.push(nodePath(as[i])); }} }} return out.join(';'); }})({})",
                    js_str_literal(value),
                    root_js
                );
                return self.register_paths(&expr);
            }
            _ => {
                return Err(WebDriverError::invalid_argument(format!(
                    "unsupported locator strategy: {using}"
                )));
            }
        };
        let expr = format!(
            "(function(r){{ var list = r.querySelectorAll({}); var out=[]; for(var i=0;i<list.length;i++){{ out.push(nodePath(list[i])); }} return out.join(';'); }})({})",
            js_str_literal(&selector),
            root_js
        );
        self.register_paths(&expr)
    }

    fn active_element(&mut self) -> Result<String, WebDriverError> {
        let expr = "document.activeElement ? nodePath(document.activeElement) : ''";
        let mut ids = self.register_paths(expr)?;
        ids.pop()
            .ok_or_else(|| WebDriverError::no_such_element("no active element"))
    }

    fn register_paths(&mut self, body_expr: &str) -> Result<Vec<String>, WebDriverError> {
        let wrapped = format!(
            "(function(){{ function nodePath(n){{ var p=[]; while(n && n!==document && n.parentNode){{ var cs=n.parentNode.childNodes; var idx=-1; for(var j=0;j<cs.length;j++){{ if(cs[j]===n){{ idx=j; break; }} }} if(idx<0) return ''; p.unshift(idx); n=n.parentNode; }} return p.join(','); }} return {body_expr}; }})()"
        );
        let raw = self
            .embed
            .eval_js(&wrapped)
            .map_err(|e| WebDriverError::invalid_selector(e.to_string()))?;
        let mut ids = Vec::new();
        for entry in raw.split(';') {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                continue;
            }
            let path: Vec<usize> = trimmed
                .split(',')
                .filter_map(|p| p.trim().parse::<usize>().ok())
                .collect();
            let id = format!("aux-el-{}", self.next_el);
            self.next_el = self.next_el.saturating_add(1);
            self.elements.insert(id.clone(), path);
            ids.push(id);
        }
        Ok(ids)
    }

    fn eval_el_stmt(&mut self, id: &str, body: &str) -> Result<String, WebDriverError> {
        let path = self
            .elements
            .get(id)
            .ok_or_else(|| WebDriverError::no_such_element(format!("unknown element {id}")))?
            .clone();
        let wrapped = format!(
            "(function(){{ var el = {}; if(!el) throw new Error('missing element'); return (function(){{ {body} }})(); }})()",
            path_resolver_js(&path)
        );
        self.embed
            .eval_js(&wrapped)
            .map_err(|e| WebDriverError::no_such_element(e.to_string()))
    }

    fn eval_el_raw(&mut self, id: &str, expr: &str) -> Result<String, WebDriverError> {
        let path = self
            .elements
            .get(id)
            .ok_or_else(|| WebDriverError::no_such_element(format!("unknown element {id}")))?
            .clone();
        let wrapped = format!(
            "(function(){{ var el = {}; if(!el) throw new Error('missing element'); return (function(){{ return ({expr}); }})(); }})()",
            path_resolver_js(&path)
        );
        self.embed
            .eval_js(&wrapped)
            .map_err(|e| WebDriverError::no_such_element(e.to_string()))
    }

    fn eval_el_str(&mut self, id: &str, expr: &str) -> Result<String, WebDriverError> {
        self.eval_el_raw(id, expr)
    }

    fn eval_str(&mut self, expr: &str) -> Result<String, WebDriverError> {
        self.embed
            .eval_js(expr)
            .map_err(|e| WebDriverError::javascript_error(e.to_string()))
    }

    fn sync_cookies(&mut self) -> Vec<CookieRecord> {
        let raw = self
            .eval_str("String(document.cookie || '')")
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

fn new_document(partition: &StoragePartition) -> Result<Embed, WebDriverError> {
    let mut embed =
        Embed::empty().map_err(|e| WebDriverError::session_not_created(e.to_string()))?;
    embed.set_storage_runtime(partition.storage_runtime().clone());
    Ok(embed)
}

fn path_resolver_js(path: &[usize]) -> String {
    let items = path
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "(function(){{ var n = document; var p = [{items}]; for(var i=0;i<p.length;i++){{ if(!n || !n.childNodes) return null; n = n.childNodes[p[i]]; }} return n; }})()"
    )
}

pub(crate) fn js_str_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn unquote_json_string(raw: &str) -> Option<String> {
    let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Runs the blocking `WebDriver` Classic + `BiDi` CLI command (`[--host H] [--port P]`).
///
/// # Errors
/// Returns a diagnostic message on invalid flags, bind address, or server I/O failure.
pub fn run_webdriver_cli(
    args: impl IntoIterator<Item = OsString>,
    browser_name: &str,
) -> Result<String, String> {
    use std::io::Write as _;
    let mut host = "127.0.0.1".to_owned();
    let mut port: u16 = 4444;
    let mut profile_dir: Option<PathBuf> = None;
    let mut iter = args.into_iter();
    while let Some(raw) = iter.next() {
        let arg = raw
            .into_string()
            .map_err(|_| "argument is not utf-8".to_owned())?;
        match arg.as_str() {
            "--host" => {
                host = iter
                    .next()
                    .ok_or_else(|| "--host needs a value".to_owned())?
                    .into_string()
                    .map_err(|_| "--host is not utf-8".to_owned())?;
            }
            "--port" => {
                let raw_port = iter
                    .next()
                    .ok_or_else(|| "--port needs a value".to_owned())?
                    .into_string()
                    .map_err(|_| "--port is not utf-8".to_owned())?;
                port = raw_port
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --port {raw_port}"))?;
            }
            "--profile-dir" => {
                profile_dir = Some(PathBuf::from(
                    iter.next()
                        .ok_or_else(|| "--profile-dir needs a value".to_owned())?,
                ));
            }
            other => return Err(format!("unknown webdriver flag {other}")),
        }
    }
    let bind: SocketAddr = format!("{host}:{port}")
        .parse()
        .map_err(|e| format!("invalid bind address {host}:{port}: {e}"))?;
    let state = WebDriverServerState::new(
        Box::new(move || {
            let backend = HeadlessWebDriverBackend::spawn_in(profile_dir.clone())?;
            Ok(Box::new(backend))
        }),
        browser_name,
        env!("CARGO_PKG_VERSION"),
        bind.to_string(),
    );
    let stop = AtomicBool::new(false);
    serve_blocking(bind, state, &stop, |addr| {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "listening http://{addr}");
        let _ = out.flush();
    })
    .map_err(|e| format!("webdriver server failed: {e}"))?;
    Ok(String::new())
}
