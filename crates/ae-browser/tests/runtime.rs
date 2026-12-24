#![forbid(unsafe_code)]
//! HOST-11b: what an embedder can rely on from the multi-process runtime, with
//! real sandboxed renderers and real loopback servers.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ae_browser::contract::{
    AgentAction, AsyncViewDelegate, AsyncWebView, AuthChallenge, AuthDecision, ContextMenuRequest,
    CrashInfo, DataKinds, DownloadDecision, DownloadRequest, HostSurface, LoadEvent,
    NavigationDecision, NavigationId, NavigationRequest, PartitionSpec, PointerPhase, ReadOptions,
    ScriptWorld, Timestamp, ViewInput,
};
use support::{Fixture, Response, Server, TestResult, evaluate, headless, navigate, pixel, within};

#[test]
fn requests_made_of_a_shut_down_engine_settle() -> TestResult {
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, "data:text/html,<title>x</title>")?;
    fixture.engine.shutdown()?;
    let late = view.clone();
    let answered = within(Duration::from_secs(20), move || {
        late.evaluate(ScriptWorld::Main, "1").wait().is_err()
    })?;
    assert!(answered, "a view of a shut down engine cannot evaluate");
    within(Duration::from_secs(20), move || {
        let _ = view.navigate(NavigationRequest::get("about:blank")).wait();
        let _ = view.close();
    })?;
    Ok(())
}

/// Calls back into its view, waiting for the answers.
#[derive(Debug)]
struct Reentrant {
    view: std::sync::OnceLock<AsyncWebView>,
    seen: std::sync::Mutex<mpsc::Sender<&'static str>>,
}

impl Reentrant {
    fn use_view(&self, from: &'static str) {
        let Some(view) = self.view.get() else {
            return;
        };
        let _ = view.resize(200, 120, 1.0);
        let _ = view.renderer_os_pid();
        if view.evaluate(ScriptWorld::Main, "1").wait().is_ok()
            && let Ok(seen) = self.seen.lock()
        {
            let _ = seen.send(from);
        }
    }
}

impl AsyncViewDelegate for Reentrant {
    fn on_navigation(&self, url: &str) -> NavigationDecision {
        if url.contains("second") {
            self.use_view("on_navigation");
        }
        NavigationDecision::Allow
    }

    fn on_load(&self, _navigation: NavigationId, event: &LoadEvent) {
        if matches!(event, LoadEvent::Committed { url, .. } if url.contains("second")) {
            self.use_view("on_load");
        }
    }
}

#[test]
fn a_delegate_may_call_back_into_its_view() -> TestResult {
    let fixture = Fixture::new()?;
    let (sender, seen) = mpsc::channel();
    let delegate = Arc::new(Reentrant {
        view: std::sync::OnceLock::new(),
        seen: std::sync::Mutex::new(sender),
    });
    let (view, _) = fixture.view_with(headless(), delegate.clone())?;
    delegate.view.set(view.clone()).map_err(|_| "set twice")?;
    navigate(&view, "data:text/html,<title>first</title>")?;
    navigate(&view, "data:text/html,<title>second</title>")?;
    for expected in ["on_navigation", "on_load"] {
        let from = seen
            .recv_timeout(Duration::from_secs(20))
            .map_err(|_| format!("{expected} never got its answer"))?;
        assert_eq!(from, expected);
    }
    Ok(())
}

#[test]
fn a_page_loads_its_stylesheet_script_and_image() -> TestResult {
    let server = Server::start(|path| match path {
        "/page" => Response::html(
            "<!doctype html><title>sub</title><link rel=stylesheet href=/sheet.css>\
             <body style=margin:0><img src=/dot.png width=40 height=40>\
             <script src=/code.js></script>",
        ),
        "/sheet.css" => Response::new("text/css", "body{background:rgb(0,128,0)}"),
        "/code.js" => Response::new("text/javascript", "globalThis.EXTERNAL = 1"),
        "/dot.png" => Response::png([0, 0, 255, 255]),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, sink) = fixture.view()?;
    navigate(&view, &server.url("/page"))?;
    assert_eq!(evaluate(&view, "String(globalThis.EXTERNAL)")?, "1");
    let frame = sink.last()?;
    assert_eq!(pixel(&frame, 10, 10)?, [0, 0, 255], "the image");
    assert_eq!(pixel(&frame, 100, 100)?, [0, 128, 0], "the stylesheet");
    Ok(())
}

#[test]
fn a_policy_that_names_no_script_source_runs_no_script() -> TestResult {
    let server = Server::start(|path| match path {
        "/page" => Response::html(
            "<!doctype html><title>csp</title>\
             <script>document.title = 'inline ran'</script>\
             <script src=/code.js></script>\
             <body onload=\"document.title = 'handler ran'\">",
        )
        .header("Content-Security-Policy", "script-src 'none'"),
        "/code.js" => Response::new("text/javascript", "document.title = 'external ran'"),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &server.url("/page"))?;
    assert_eq!(evaluate(&view, "document.title")?, "csp");
    assert!(
        !server.saw("/code.js"),
        "a blocked script must not be requested"
    );
    Ok(())
}

#[test]
fn a_policy_allows_what_it_names_and_nothing_else() -> TestResult {
    let other = Server::start(|_| Response::png([255, 0, 0, 255]))?;
    let elsewhere = other.url("/tracker.png");
    let server = Server::start(move |path| {
        match path {
        "/page" => Response::html(&format!(
            "<!doctype html><title>csp</title>\
             <script>globalThis.PLAIN = 1</script>\
             <script nonce=n0>globalThis.NAMED = 1;\
               try {{ eval('globalThis.EVAL = 1') }} catch (error) {{ globalThis.BLOCKED = error.name }}\
               try {{ new Function('globalThis.FN = 1')() }} catch (error) {{}}\
               setTimeout('globalThis.TIMER = 1', 0);</script>\
             <img src=\"{elsewhere}\"><img src=/own.png>"
        ))
        .header(
            "Content-Security-Policy",
            "default-src 'self'; script-src 'nonce-n0'",
        ),
        "/own.png" => Response::png([0, 0, 255, 255]),
        _ => Response::missing(),
    }
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &server.url("/page"))?;
    let report = "[globalThis.PLAIN, globalThis.NAMED, globalThis.EVAL, globalThis.BLOCKED, \
                   globalThis.FN, globalThis.TIMER].join(' ')";
    assert_eq!(evaluate(&view, report)?, " 1  EvalError  ");
    assert!(server.saw("/own.png"));
    assert!(!other.saw("/tracker.png"), "another origin is not allowed");
    Ok(())
}

#[test]
fn a_script_the_policy_blocks_is_never_requested() -> TestResult {
    const PAGE: &str = "<!doctype html><title>csp</title>\
         <link rel=preload as=script href=/preload.js>\
         <link rel=modulepreload href=/modulepreload.mjs>\
         <script src=/classic.js></script>\
         <script type=module src=/module.mjs></script>\
         <script type=module>import '/imported.mjs'</script>\
         <script nonce=wrong src=/misnamed.js></script>\
         <script nonce=n0 src=/named.js></script>\
         <script nonce=n0 type=module src=/named.mjs></script>";
    let server = Server::start(|path| match path {
        "/nonce" => Response::html(PAGE).header("Content-Security-Policy", "script-src 'nonce-n0'"),
        "/dynamic" => Response::html(PAGE).header(
            "Content-Security-Policy",
            "script-src 'nonce-n0' 'strict-dynamic' 'self'",
        ),
        "/named.js" => Response::new("text/javascript", "globalThis.CLASSIC = 1"),
        "/named.mjs" => Response::new("text/javascript", "import './dependency.mjs'"),
        "/dependency.mjs" => Response::new("text/javascript", "globalThis.DEPENDENCY = 1"),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    for page in ["/nonce", "/dynamic"] {
        let (view, _) = fixture.view()?;
        navigate(&view, &server.url(page))?;
        assert!(view.perform(AgentAction::WaitIdle).wait()?.ok);
        assert_eq!(
            evaluate(&view, "[globalThis.CLASSIC, globalThis.DEPENDENCY].join()")?,
            "1,1",
            "{page}: a named script and what it imports run"
        );
        for blocked in [
            "/preload.js",
            "/modulepreload.mjs",
            "/classic.js",
            "/module.mjs",
            "/imported.mjs",
            "/misnamed.js",
        ] {
            assert!(!server.saw(blocked), "{page} asked for {blocked}");
        }
    }
    Ok(())
}

#[test]
fn script_sees_the_response_type_the_browser_decided() -> TestResult {
    // Out to another origin and back again, with and without permission.
    let other = Server::start(|path| {
        let (route, back) = path.split_once("?back=").unwrap_or((path, ""));
        let reply = Response::redirect(back);
        match route {
            "/open" => reply.header("Access-Control-Allow-Origin", "*"),
            _ => reply,
        }
    })?;
    let out = other.url("");
    let own = Server::start(move |path| match path {
        "/page" => Response::html("<!doctype html><title>types</title>"),
        "/kept" => Response::new("text/plain", "kept"),
        "/landed" => {
            Response::new("text/plain", "landed").header("Access-Control-Allow-Origin", "*")
        }
        _ => match path.split_once("?via=") {
            Some(("/out", via)) => Response::redirect(via),
            _ => Response::missing(),
        },
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &own.url("/page"))?;
    let blind = format!("/out?via={out}/shut?back={}", own.url("/kept"));
    let seen = format!("/out?via={out}/open?back={}", own.url("/landed"));
    evaluate(
        &view,
        &format!(
            "const read = r => r.text().then(t => r.type + ':' + r.status + ':' + t);\
             Promise.all([\
               fetch('{blind}', {{ mode: 'no-cors' }}).then(read),\
               fetch('{seen}').then(read)])\
             .then(all => globalThis.SEEN = all.join(), e => globalThis.SEEN = String(e));"
        ),
    )?;
    assert!(view.perform(AgentAction::WaitIdle).wait()?.ok);
    assert_eq!(
        evaluate(&view, "globalThis.SEEN")?,
        "opaque:0:,cors:200:landed"
    );
    Ok(())
}

#[test]
fn a_redirect_the_policy_blocks_is_never_followed() -> TestResult {
    let other = Server::start(|_| Response::png([255, 0, 0, 255]))?;
    let away = other.url("");
    let own = Server::start(move |path| match path {
        "/page" => Response::html(
            "<!doctype html><title>csp</title>\
             <link rel=stylesheet href=/sheet><script src=/script></script>\
             <img src=/image>",
        )
        .header(
            "Content-Security-Policy",
            "default-src 'self'; script-src 'self' 'unsafe-inline'",
        ),
        "/sheet" | "/script" | "/image" | "/data" => Response::redirect(&format!("{away}{path}")),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &own.url("/page"))?;
    evaluate(
        &view,
        "fetch('/data', { mode: 'no-cors' })\
           .then(() => globalThis.SEEN = 'fetched', () => globalThis.SEEN = 'refused');",
    )?;
    assert!(view.perform(AgentAction::WaitIdle).wait()?.ok);
    assert_eq!(evaluate(&view, "globalThis.SEEN")?, "refused");
    for path in ["/sheet", "/script", "/image", "/data"] {
        assert!(own.saw(path), "{path} was not asked for");
        assert!(
            !other.saw(path),
            "{path} was followed to where it may not go"
        );
    }
    Ok(())
}

#[test]
fn a_download_is_not_rendered_as_a_page() -> TestResult {
    let server = Server::start(|path| match path {
        "/page" => Response::html("<!doctype html><title>page</title>"),
        "/file" => Response::new(
            "application/octet-stream",
            "<script>document.title='ran'</script>",
        )
        .header("Content-Disposition", "attachment; filename=x.bin"),
        "/saved.html" => Response::html("<script>document.title='ran'</script>")
            .header("Content-Disposition", "attachment"),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &server.url("/page"))?;
    for path in ["/file", "/saved.html"] {
        assert!(navigate(&view, &server.url(path)).is_err(), "{path}");
        assert_eq!(evaluate(&view, "document.title")?, "page", "{path}");
    }
    Ok(())
}

#[test]
fn a_data_url_is_percent_decoded() -> TestResult {
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(
        &view,
        "data:text/html,%3Ctitle%3Edecoded%3C/title%3E%3Cp%3Ea%20b",
    )?;
    assert_eq!(
        evaluate(&view, "document.title + '|' + document.body.textContent")?,
        "decoded|a b"
    );
    Ok(())
}

#[derive(Debug)]
struct Crashes(std::sync::Mutex<mpsc::Sender<String>>);

impl AsyncViewDelegate for Crashes {
    fn on_crash(&self, info: &CrashInfo) {
        if let Ok(sender) = self.0.lock() {
            let _ = sender.send(info.url.clone());
        }
    }
}

#[test]
fn a_crashed_page_is_reported_and_can_be_loaded_again() -> TestResult {
    let server = Server::start(|_| Response::html("<!doctype html><title>alive</title>"))?;
    let fixture = Fixture::new()?;
    let (sender, crashes) = mpsc::channel();
    let delegate = Arc::new(Crashes(std::sync::Mutex::new(sender)));
    let (view, _) = fixture.view_with(headless(), delegate)?;
    let url = server.url("/page");
    navigate(&view, &url)?;
    let pid = view.renderer_os_pid().ok_or("no renderer")?;
    let killed = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()?;
    assert!(killed.success());
    let reported = crashes
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "on_crash was never called")?;
    assert_eq!(reported, url);
    within(Duration::from_secs(30), move || {
        navigate(&view, &url).map_err(|e| e.to_string())?;
        let title = evaluate(&view, "document.title").map_err(|e| e.to_string())?;
        assert_eq!(title, "alive");
        Ok::<_, String>(())
    })??;
    Ok(())
}

#[test]
fn a_slow_server_holds_only_its_own_view() -> TestResult {
    let server = Server::start(|_| {
        std::thread::sleep(Duration::from_secs(15));
        Response::html("<title>slow</title>")
    })?;
    let fixture = Fixture::new()?;
    let (slow, _) = fixture.view()?;
    let (quick, _) = fixture.view()?;
    navigate(&quick, "data:text/html,<title>quick</title>")?;
    let pending = slow.navigate(NavigationRequest::get(server.url("/")));
    let started = Instant::now();
    assert_eq!(evaluate(&quick, "document.title")?, "quick");
    navigate(&quick, "data:text/html,<title>again</title>")?;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    within(Duration::from_secs(10), move || {
        let _ = slow.close();
        drop(pending);
    })?;
    Ok(())
}

#[test]
fn a_looping_page_holds_only_its_own_view() -> TestResult {
    let fixture = Fixture::new()?;
    let (stuck, _) = fixture.view()?;
    let (quick, _) = fixture.view()?;
    navigate(&stuck, "data:text/html,<title>stuck</title>")?;
    navigate(&quick, "data:text/html,<title>quick</title>")?;
    let spinning = stuck.evaluate(ScriptWorld::Main, "while (true) {}");
    std::thread::sleep(Duration::from_millis(200));
    let started = Instant::now();
    assert_eq!(evaluate(&quick, "document.title")?, "quick");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    // Closing it interrupts the script rather than waiting for the process.
    within(Duration::from_secs(5), move || {
        let _ = stuck.close();
        drop(spinning);
    })?;
    Ok(())
}

#[test]
fn resize_delivers_a_frame_of_the_new_size() -> TestResult {
    let fixture = Fixture::new()?;
    let (view, sink) = fixture.view()?;
    navigate(&view, "data:text/html,<body style=margin:0>x")?;
    view.resize(400, 300, 1.0)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while {
        let frame = sink.last()?;
        (frame.width, frame.height) != (400, 300)
    } {
        assert!(Instant::now() < deadline, "no frame of the new size");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(evaluate(&view, "String(innerWidth)")?, "400");
    Ok(())
}

#[test]
fn waiting_for_idle_waits_for_work_the_page_has_scheduled() -> TestResult {
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, "data:text/html,<title>first</title>")?;
    evaluate(&view, "setTimeout(() => { document.title = 'later' }, 300)")?;
    let result = view.perform(AgentAction::WaitIdle).wait()?;
    assert!(result.ok);
    assert_eq!(evaluate(&view, "document.title")?, "later");
    Ok(())
}

#[test]
fn what_is_not_built_yet_says_so() -> TestResult {
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    let partition = &fixture.partition;
    assert!(
        partition
            .clear_data(DataKinds::STORAGE, Timestamp::epoch())
            .is_err(),
        "page storage cannot be cleared yet"
    );
    assert!(
        partition
            .clear_data(DataKinds::COOKIES, Timestamp::from_unix_ms(1))
            .is_err(),
        "clearing a time range is not built"
    );
    partition.clear_data(DataKinds::COOKIES, Timestamp::epoch())?;
    assert!(
        fixture
            .engine
            .partition(PartitionSpec::persistent("profile"))
            .is_err(),
        "nothing is written to disk yet"
    );
    for surface in [
        HostSurface::Wayland {
            display: None,
            surface_id: 1,
        },
        HostSurface::OffscreenGpu {
            width: 64,
            height: 64,
        },
    ] {
        assert!(
            fixture
                .view_with(
                    surface,
                    Arc::new(ae_browser::contract::DefaultAsyncDelegate)
                )
                .is_err(),
            "only CPU frames are delivered"
        );
    }
    assert!(
        view.attach_audio_tap(Arc::new(support::Silence)).is_err(),
        "there is no audio output"
    );
    assert!(
        fixture
            .engine
            .extensions()
            .install(support::extension())
            .is_err(),
        "extensions are not run"
    );
    Ok(())
}

#[test]
fn forks_and_snapshots_say_they_are_not_built() -> TestResult {
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(
        &view,
        "data:text/html,<script>globalThis.RUNS=(globalThis.RUNS||0)+1</script><title>t</title>",
    )?;
    let serialize = within(Duration::from_secs(10), {
        let view = view.clone();
        move || view.serialize_state().wait().map(|_| ())
    })?;
    let message = serialize.err().ok_or("serialize succeeded")?.to_string();
    assert!(message.contains("AGENT-02"), "{message}");
    let fork = within(Duration::from_secs(10), {
        let view = view.clone();
        move || view.fork_ephemeral().wait().map(|_| ())
    })?;
    let message = fork.err().ok_or("fork succeeded")?.to_string();
    assert!(message.contains("AGENT-02"), "{message}");
    let blob =
        ae_browser::contract::PageSnapshotBlob::encode("https://example.test/", "<p>snapshot</p>")?;
    let restore = within(Duration::from_secs(10), {
        let view = view.clone();
        move || view.restore_state(blob).wait()
    })?;
    let message = restore.err().ok_or("restore succeeded")?.to_string();
    assert!(message.contains("AGENT-02"), "{message}");
    assert_eq!(evaluate(&view, "String(globalThis.RUNS)")?, "1");
    Ok(())
}

#[test]
#[allow(clippy::items_after_statements)]
fn downloads_ask_the_delegate_then_report_not_built() -> TestResult {
    let server = Server::start(|path| match path {
        "/file" => Response::new("application/octet-stream", "bytes")
            .header("Content-Disposition", "attachment; filename=file.bin"),
        "/other" => Response::new("application/octet-stream", "bytes")
            .header("Content-Disposition", "attachment"),
        _ => Response::missing(),
    })?;

    #[derive(Debug)]
    struct Downloads {
        requests: std::sync::Mutex<Vec<DownloadRequest>>,
        decision: DownloadDecision,
    }
    impl AsyncViewDelegate for Downloads {
        fn on_download(&self, req: &DownloadRequest) -> DownloadDecision {
            if let Ok(mut requests) = self.requests.lock() {
                requests.push(req.clone());
            }
            self.decision
        }
    }

    let fixture = Fixture::new()?;
    let accept = Arc::new(Downloads {
        requests: std::sync::Mutex::new(Vec::new()),
        decision: DownloadDecision::Accept,
    });
    let (view, _) = fixture.view_with(headless(), accept.clone())?;
    let url = server.url("/file");
    let pending = view.navigate(NavigationRequest::get(&url));
    let result = within(Duration::from_secs(30), move || pending.wait())?;
    let message = result.err().ok_or("download loaded")?.to_string();
    assert!(message.contains("NET-18"), "{message}");
    let requests = accept.requests.lock().map_err(|_| "requests poisoned")?;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, url);
    assert_eq!(requests[0].suggested_name.as_deref(), Some("file.bin"));
    drop(requests);

    let discard = Arc::new(Downloads {
        requests: std::sync::Mutex::new(Vec::new()),
        decision: DownloadDecision::Discard,
    });
    let (view, _) = fixture.view_with(headless(), discard.clone())?;
    let pending = view.navigate(NavigationRequest::get(server.url("/other")));
    let result = within(Duration::from_secs(30), move || pending.wait())?;
    assert!(result.is_err(), "a discarded download is not a document");
    assert_eq!(
        discard
            .requests
            .lock()
            .map_err(|_| "requests poisoned")?
            .len(),
        1
    );
    Ok(())
}

#[test]
#[allow(clippy::items_after_statements)]
fn authentication_challenges_ask_the_delegate() -> TestResult {
    let server = Server::start(|path| match path {
        "/secret" => Response::new("text/plain", "")
            .status("401 Unauthorized")
            .header("WWW-Authenticate", "Basic realm=\"members\""),
        "/plain" => Response::new("text/plain", "").status("401 Unauthorized"),
        _ => Response::missing(),
    })?;

    #[derive(Debug)]
    struct Auth {
        challenges: std::sync::Mutex<Vec<AuthChallenge>>,
        decision: AuthDecision,
    }
    impl AsyncViewDelegate for Auth {
        fn on_auth_challenge(&self, req: &AuthChallenge) -> AuthDecision {
            if let Ok(mut challenges) = self.challenges.lock() {
                challenges.push(req.clone());
            }
            self.decision.clone()
        }
    }

    let fixture = Fixture::new()?;
    let provide = Arc::new(Auth {
        challenges: std::sync::Mutex::new(Vec::new()),
        decision: AuthDecision::Provide {
            username: "user".to_owned(),
            password: "secret".to_owned(),
        },
    });
    let (view, _) = fixture.view_with(headless(), provide.clone())?;
    let url = server.url("/secret");
    let pending = view.navigate(NavigationRequest::get(&url));
    let result = within(Duration::from_secs(30), move || pending.wait())?;
    let message = result.err().ok_or("challenge loaded")?.to_string();
    assert!(message.contains("NET-13"), "{message}");
    let challenges = provide
        .challenges
        .lock()
        .map_err(|_| "challenges poisoned")?;
    assert_eq!(challenges.len(), 1);
    assert_eq!(challenges[0].realm, "members");
    assert_eq!(challenges[0].origin, server.url("").trim_end_matches('/'));
    drop(challenges);

    let cancel = Arc::new(Auth {
        challenges: std::sync::Mutex::new(Vec::new()),
        decision: AuthDecision::Cancel,
    });
    let (view, _) = fixture.view_with(headless(), cancel.clone())?;
    let pending = view.navigate(NavigationRequest::get(server.url("/secret")));
    let result = within(Duration::from_secs(30), move || pending.wait())?;
    assert!(result.is_err(), "a cancelled challenge loads nothing");
    assert_eq!(
        cancel
            .challenges
            .lock()
            .map_err(|_| "challenges poisoned")?
            .len(),
        1
    );
    let pending = view.navigate(NavigationRequest::get(server.url("/plain")));
    let result = within(Duration::from_secs(30), move || pending.wait())?;
    assert!(result.is_err(), "an unchallenged 401 is an error");
    assert_eq!(
        cancel
            .challenges
            .lock()
            .map_err(|_| "challenges poisoned")?
            .len(),
        1,
        "a 401 without WWW-Authenticate is not an authentication challenge"
    );
    Ok(())
}

#[test]
fn context_menu_reaches_the_delegate_with_the_hit_element() -> TestResult {
    #[derive(Debug)]
    struct Menus {
        requests: mpsc::Sender<ContextMenuRequest>,
    }
    impl AsyncViewDelegate for Menus {
        fn on_context_menu(&self, req: &ContextMenuRequest) {
            let _ = self.requests.send(req.clone());
        }
    }
    let fixture = Fixture::new()?;
    let (sender, received) = mpsc::channel();
    let (view, _) = fixture.view_with(headless(), Arc::new(Menus { requests: sender }))?;
    navigate(
        &view,
        "data:text/html,<body style=\"margin:0\"><div id=menu style=\"width:120px;height:80px;background:rgb(204,204,204)\">menu</div><script>document.addEventListener('contextmenu', e => { globalThis.MENU = e.target.id + ':' + e.button; });</script>",
    )?;
    view.send_input(ViewInput::Pointer {
        phase: PointerPhase::Down,
        x: 12.0,
        y: 10.0,
        dx: 0.0,
        dy: 0.0,
        button: 2,
        clicks: 1,
        modifiers: 0,
    })
    .wait()?;
    let request = received
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "on_context_menu was never called")?;
    assert_eq!(request.target, "div#menu");
    assert_eq!((request.x, request.y), (12, 10));
    assert_eq!(evaluate(&view, "globalThis.MENU")?, "menu:2");
    Ok(())
}

#[test]
fn read_page_hides_hidden_text_and_refuses_the_unsupported_option() -> TestResult {
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(
        &view,
        "data:text/html,<style>.gone{display:none}.invis{visibility:hidden}.shown{visibility:visible}</style>\
         <body><p>visible words</p><p class=gone>display hidden</p>\
         <p class=invis>visibility hidden <span class=shown>shown again</span></p>\
         <p hidden>attr hidden</p><p aria-hidden=true>aria hidden</p>\
         <script>globalThis.SECRET = 1</script></body>",
    )?;
    let page = within(Duration::from_secs(30), {
        let view = view.clone();
        move || view.read_page(ReadOptions::default()).wait()
    })??;
    assert!(page.text.contains("visible words"), "{:?}", page.text);
    assert!(page.text.contains("shown again"), "{:?}", page.text);
    for hidden in [
        "display hidden",
        "visibility hidden",
        "attr hidden",
        "aria hidden",
        "SECRET",
    ] {
        assert!(!page.text.contains(hidden), "{hidden:?} in {:?}", page.text);
    }
    let refused = within(Duration::from_secs(10), {
        let view = view.clone();
        move || {
            view.read_page(ReadOptions {
                exclude_hidden_provenance: false,
                ..ReadOptions::default()
            })
            .wait()
        }
    })?;
    let message = refused
        .err()
        .ok_or("unsupported option succeeded")?
        .to_string();
    assert!(message.contains("AGENT-01"), "{message}");
    Ok(())
}

#[test]
fn a_hidden_view_delivers_no_frames_until_it_is_shown() -> TestResult {
    let fixture = Fixture::new()?;
    let (view, sink) = fixture.view()?;
    view.set_visible(false);
    navigate(
        &view,
        "data:text/html,<body style=\"margin:0;background:rgb(0,128,0)\">hidden</body>",
    )?;
    assert!(evaluate(&view, "document.title + 'x'")?.contains('x'));
    assert!(sink.last().is_err(), "a hidden view delivered a frame");
    view.set_visible(true);
    within(Duration::from_secs(10), move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(frame) = sink.last() {
                return Ok::<_, String>(frame);
            }
            if Instant::now() >= deadline {
                return Err("no frame after being shown".to_owned());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    })??;
    Ok(())
}

/// The renderer is reused for the next document of a site, with a loader of its
/// own.
#[test]
fn each_document_of_a_reused_renderer_loads_its_own_resources() -> TestResult {
    let server = Server::start(|path| match path {
        "/one" => Response::html("<!doctype html><script src=/one.js></script>"),
        "/two" => Response::html("<!doctype html><script src=/two.js></script>"),
        "/one.js" => Response::new("text/javascript", "document.title = 'one'"),
        "/two.js" => Response::new("text/javascript", "document.title = 'two'"),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    let mut processes = Vec::new();
    for path in ["one", "two", "one"] {
        navigate(&view, &server.url(&format!("/{path}")))?;
        assert_eq!(evaluate(&view, "document.title")?, path);
        processes.push(view.renderer_os_pid().ok_or("no renderer")?);
    }
    assert!(
        processes.windows(2).all(|pair| pair[0] == pair[1]),
        "{processes:?}"
    );
    Ok(())
}

#[test]
fn a_page_script_can_post_a_body_and_read_a_large_response() -> TestResult {
    let server = Server::start(|path| match path {
        "/page" => Response::html("<!doctype html><title>post</title>"),
        "/large" => Response::new("text/plain", &"x".repeat(2 * 1024 * 1024)),
        "/echo" => Response::new("text/plain", "received"),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &server.url("/page"))?;
    evaluate(
        &view,
        "fetch('/echo', { method: 'POST', body: 'y'.repeat(1 << 20) })\
           .then(r => r.text()).then(t => globalThis.ECHO = t, e => globalThis.ECHO = String(e));\
         fetch('/large').then(r => r.text())\
           .then(t => globalThis.LARGE = t.length, e => globalThis.LARGE = String(e));",
    )?;
    assert!(view.perform(AgentAction::WaitIdle).wait()?.ok);
    assert_eq!(
        evaluate(&view, "globalThis.ECHO + ' ' + globalThis.LARGE")?,
        "received 2097152"
    );
    assert!(server.saw("/echo"));
    Ok(())
}

#[test]
fn stop_ends_a_load_that_waits_for_a_subresource() -> TestResult {
    let server = Server::start(|path| match path {
        "/page" => Response::html("<!doctype html><script src=/never.js></script>"),
        "/never.js" => {
            std::thread::sleep(Duration::from_secs(60));
            Response::new("text/javascript", "")
        }
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, "data:text/html,<title>before</title>")?;
    let pending = view.navigate(NavigationRequest::get(server.url("/page")));
    let deadline = Instant::now() + Duration::from_secs(20);
    while !server.saw("/never.js") {
        assert!(Instant::now() < deadline, "the script was never requested");
        std::thread::sleep(Duration::from_millis(10));
    }
    view.stop();
    let outcome = within(Duration::from_secs(10), move || pending.wait())?;
    assert!(outcome.is_err(), "{outcome:?}");
    navigate(&view, "data:text/html,<title>after</title>")?;
    assert_eq!(evaluate(&view, "document.title")?, "after");
    Ok(())
}

#[test]
fn clearing_cookies_removes_them() -> TestResult {
    let server = Server::start(|path| match path {
        "/set" => Response::html("<!doctype html>").header("Set-Cookie", "who=me; Path=/"),
        _ => Response::html("<!doctype html><title>page</title>"),
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &server.url("/set"))?;
    navigate(&view, &server.url("/before"))?;
    assert!(server.sent_cookie("/before"), "the cookie was not kept");
    fixture
        .partition
        .clear_data(DataKinds::COOKIES, Timestamp::epoch())?;
    navigate(&view, &server.url("/after"))?;
    assert!(!server.sent_cookie("/after"), "the cookie was still sent");
    Ok(())
}

/// A `data:` module is a source like any other: it loads only if the policy
/// names it.
#[test]
fn a_policy_covers_modules_imported_from_data_urls() -> TestResult {
    let server = Server::start(|path| {
        let page = Response::html(
            "<!doctype html><script>\
             import('data:text/javascript,globalThis.DATA = 1')\
               .catch(() => { globalThis.REFUSED = 1 })</script>",
        );
        match path {
            "/open" => page,
            "/closed" => page.header(
                "Content-Security-Policy",
                "script-src 'self' 'unsafe-inline'",
            ),
            _ => Response::missing(),
        }
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    let outcome = "[globalThis.DATA, globalThis.REFUSED].join(' ')";
    for (path, expected) in [("/open", "1 "), ("/closed", " 1")] {
        navigate(&view, &server.url(path))?;
        assert!(view.perform(AgentAction::WaitIdle).wait()?.ok);
        assert_eq!(evaluate(&view, outcome)?, expected, "{path}");
    }
    Ok(())
}

/// Spec: WHATWG HTML §7.5.3 — a text document shows its text and runs nothing.
#[test]
fn a_text_response_is_shown_and_not_parsed() -> TestResult {
    let server = Server::start(|_| {
        Response::new(
            "text/plain; charset=utf-8",
            "<script>document.title='ran'</script>",
        )
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &server.url("/notes.txt"))?;
    assert_eq!(
        evaluate(
            &view,
            "document.title + '|' + document.body.textContent.trim()"
        )?,
        "|<script>document.title='ran'</script>"
    );
    Ok(())
}

#[test]
fn another_origin_gives_a_page_only_what_it_offers() -> TestResult {
    let other = Server::start(|path| match path {
        "/sheet.css" => Response::new("text/css", "body{background:rgb(0,128,0)}"),
        "/code.js" => Response::new("text/javascript", "globalThis.CLASSIC = 1"),
        "/dot.png" => Response::png([0, 0, 255, 255]),
        "/closed.mjs" => Response::new("text/javascript", "globalThis.CLOSED = 1"),
        "/open.mjs" => Response::new("text/javascript", "globalThis.OPEN = 1")
            .header("Access-Control-Allow-Origin", "*"),
        "/closed" => Response::new("application/json", "1"),
        "/open" => Response::new("application/json", "2")
            .header("Access-Control-Allow-Origin", "*")
            .header("Access-Control-Allow-Headers", "x-custom"),
        _ => Response::missing(),
    })?;
    let base = other.url("");
    let page = format!(
        "<!doctype html><title>cross</title><link rel=stylesheet href={base}/sheet.css>\
         <body style=margin:0><img src={base}/dot.png width=40 height=40>\
         <script src={base}/code.js></script>\
         <script type=module src={base}/closed.mjs></script>\
         <script type=module src={base}/open.mjs></script>"
    );
    let own = Server::start(move |path| match path {
        "/page" => Response::html(&page),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, sink) = fixture.view()?;
    navigate(&view, &own.url("/page"))?;
    assert_eq!(
        evaluate(
            &view,
            "[globalThis.CLASSIC, globalThis.OPEN, globalThis.CLOSED].join()"
        )?,
        "1,1,"
    );
    let frame = sink.last()?;
    assert_eq!(pixel(&frame, 10, 10)?, [0, 0, 255], "the image");
    assert_eq!(pixel(&frame, 100, 100)?, [0, 128, 0], "the stylesheet");

    evaluate(
        &view,
        &format!(
            "const get = (path, init) => fetch('{base}' + path, init)\
               .then(r => r.text().then(t => r.type + ':' + t), () => 'refused');\
             const blind = path => fetch('{base}' + path, {{ mode: 'no-cors' }})\
               .then(r => [r.type, r.status, r.ok, [...r.headers].length, r.body].join('/'));\
             Promise.all([get('/closed'), get('/open'),\
               get('/open', {{ headers: {{ 'x-custom': '1' }} }}),\
               get('/closed', {{ mode: 'no-cors' }}),\
               get('/code.js', {{ mode: 'no-cors' }})])\
             .then(all => Promise.all([blind('/closed'), blind('/code.js')])\
               .then(([blocked, allowed]) => globalThis.SEEN =\
                 all.join() + ' ' + (blocked === allowed) + ' ' + blocked));"
        ),
    )?;
    assert!(view.perform(AgentAction::WaitIdle).wait()?.ok);
    assert_eq!(
        evaluate(&view, "globalThis.SEEN")?,
        // JSON a page may not read looks to it like any other opaque response.
        "refused,cors:2,cors:2,opaque:,opaque: true opaque/0/false/0/"
    );
    Ok(())
}

#[test]
fn what_a_person_scrolls_is_what_the_page_reads_and_the_other_way() -> TestResult {
    let server = Server::start(|path| match path {
        "/page" => Response::html(
            "<!doctype html><title>scroll</title><body style=margin:0>\
             <div style='height:300px;background:rgb(255,0,0)'></div>\
             <div style='height:3000px;background:rgb(0,0,255)'></div>\
             <script>globalThis.SEEN = [];\
             addEventListener('scroll', () => SEEN.push(scrollY));\
             addEventListener('wheel', e => { if (globalThis.HOLD) e.preventDefault(); },\
               { passive: false });</script>",
        ),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, sink) = fixture.view()?;
    navigate(&view, &server.url("/page"))?;
    let wheel = |dy: f32| -> TestResult {
        let input = ViewInput::Pointer {
            phase: PointerPhase::Wheel,
            x: 10.0,
            y: 10.0,
            dx: 0.0,
            dy,
            button: 0,
            clicks: 0,
            modifiers: 0,
        };
        view.send_input(input).wait()?;
        Ok(())
    };
    wheel(400.0)?;
    assert_eq!(evaluate(&view, "scrollY + ' ' + SEEN.join()")?, "400 400");
    assert_eq!(pixel(&sink.last()?, 100, 10)?, [0, 0, 255], "painted there");
    evaluate(&view, "globalThis.HOLD = true")?;
    wheel(100.0)?;
    assert_eq!(evaluate(&view, "String(scrollY)")?, "400", "cancelled");
    evaluate(&view, "scrollTo(0, 0)")?;
    assert!(view.perform(AgentAction::WaitIdle).wait()?.ok);
    assert_eq!(
        pixel(&sink.last()?, 100, 10)?,
        [255, 0, 0],
        "script scrolls"
    );
    Ok(())
}

#[test]
fn a_delegate_may_navigate_and_wait_inside_on_navigation() -> TestResult {
    #[derive(Debug)]
    struct Nested {
        view: std::sync::OnceLock<AsyncWebView>,
        results: mpsc::Sender<Result<(), String>>,
    }
    impl AsyncViewDelegate for Nested {
        fn on_navigation(&self, url: &str) -> NavigationDecision {
            if url.contains("outer")
                && let Some(view) = self.view.get()
            {
                let result = view
                    .navigate(NavigationRequest::get(
                        "data:text/html,<title>nested</title>",
                    ))
                    .wait()
                    .map(|_| ())
                    .map_err(|error| error.to_string());
                let _ = self.results.send(result);
            }
            NavigationDecision::Allow
        }
    }
    let fixture = Fixture::new()?;
    let (sender, received) = mpsc::channel();
    let delegate = Arc::new(Nested {
        view: std::sync::OnceLock::new(),
        results: sender,
    });
    let (view, _) = fixture.view_with(headless(), delegate.clone())?;
    delegate.view.set(view.clone()).map_err(|_| "set twice")?;
    let pending = view.navigate(NavigationRequest::get(
        "data:text/html,<title>outer</title>",
    ));
    let outer = within(Duration::from_secs(30), move || pending.wait())?;
    assert!(
        outer.is_err(),
        "the nested navigation replaces the outer one: {outer:?}"
    );
    let nested = received
        .recv_timeout(Duration::from_secs(20))
        .map_err(|_| "the nested navigation never returned")?;
    nested.map_err(|error| format!("nested navigation failed: {error}"))?;
    assert_eq!(evaluate(&view, "document.title")?, "nested");
    Ok(())
}

#[test]
#[allow(clippy::panic, clippy::manual_assert)]
fn a_panicking_delegate_does_not_stop_later_callbacks() -> TestResult {
    #[derive(Debug)]
    struct Fragile {
        seen: std::sync::Mutex<Vec<String>>,
        events: std::sync::Mutex<Vec<String>>,
    }
    impl AsyncViewDelegate for Fragile {
        fn on_navigation(&self, url: &str) -> NavigationDecision {
            if url.contains("navpanic") {
                panic!("delegate navigation panic");
            }
            if let Ok(mut seen) = self.seen.lock() {
                seen.push(url.to_owned());
            }
            NavigationDecision::Allow
        }
        fn on_load(&self, _navigation: NavigationId, event: &LoadEvent) {
            if let LoadEvent::Started { url } = event
                && url.contains("loadpanic")
            {
                panic!("delegate notice panic");
            }
            if let Ok(mut events) = self.events.lock() {
                events.push(format!("{event:?}"));
            }
        }
    }
    let fixture = Fixture::new()?;
    let delegate = Arc::new(Fragile {
        seen: std::sync::Mutex::new(Vec::new()),
        events: std::sync::Mutex::new(Vec::new()),
    });
    let (view, _) = fixture.view_with(headless(), delegate.clone())?;
    let pending = view.navigate(NavigationRequest::get(
        "data:text/html,<title>navpanic</title>",
    ));
    let failed = within(Duration::from_secs(30), move || pending.wait())?;
    assert!(failed.is_err(), "the panicking question is refused");

    navigate(&view, "data:text/html,<title>safe</title>")?;
    assert_eq!(evaluate(&view, "document.title")?, "safe");
    assert!(
        delegate
            .seen
            .lock()
            .map_err(|_| "seen poisoned")?
            .iter()
            .any(|url| url.contains("safe")),
        "later navigation reached the delegate"
    );

    navigate(&view, "data:text/html,<title>loadpanic</title>")?;
    assert_eq!(evaluate(&view, "document.title")?, "loadpanic");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if delegate
            .events
            .lock()
            .map_err(|_| "events poisoned")?
            .iter()
            .any(|event| event.contains("loadpanic") && event.contains("Committed"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "notices stopped after the panicking callback"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    navigate(&view, "data:text/html,<title>after</title>")?;
    assert_eq!(evaluate(&view, "document.title")?, "after");
    assert!(
        delegate
            .events
            .lock()
            .map_err(|_| "events poisoned")?
            .iter()
            .any(|event| event.contains("Finished")),
        "notices continued after the panicking callback"
    );
    Ok(())
}

fn wait_for(limit: Duration, what: &str, condition: impl Fn() -> bool) -> TestResult {
    let deadline = Instant::now() + limit;
    while !condition() {
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {what}").into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[test]
fn leaving_a_document_revokes_its_loader_endpoint() -> TestResult {
    let first_gone = Arc::new(AtomicUsize::new(0));
    let second_gone = Arc::new(AtomicUsize::new(0));
    let (fg, sg) = (Arc::clone(&first_gone), Arc::clone(&second_gone));
    let server = Server::start(move |path| match path {
        "/first" => Response::html(
            "<!doctype html><title>first</title><body><script>\
             setTimeout(() => { const i = document.createElement('img'); \
             i.src = '/held'; document.body.appendChild(i); }, 0);</script></body>",
        ),
        "/held" => Response::new("text/plain", "").held(Arc::clone(&fg)),
        "/second" => Response::html(
            "<!doctype html><title>second</title><body><script>\
             setTimeout(() => { const i = document.createElement('img'); \
             i.src = '/held2'; document.body.appendChild(i); }, 0);</script></body>",
        ),
        "/held2" => Response::new("text/plain", "").held(Arc::clone(&sg)),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &server.url("/first"))?;
    wait_for(Duration::from_secs(10), "/held request", || {
        server.saw("/held")
    })?;

    navigate(&view, "data:text/html,<title>replaced</title>")?;
    wait_for(
        Duration::from_secs(10),
        "the replaced document's endpoint",
        || first_gone.load(Ordering::Relaxed) > 0,
    )?;

    navigate(&view, &server.url("/second"))?;
    wait_for(Duration::from_secs(10), "/held2 request", || {
        server.saw("/held2")
    })?;
    within(Duration::from_secs(10), move || {
        let _ = view.close();
    })?;
    wait_for(
        Duration::from_secs(10),
        "the closed view's endpoint",
        || second_gone.load(Ordering::Relaxed) > 0,
    )?;
    Ok(())
}

fn wait_for_pixel_change(
    sink: &support::Sink,
    x: usize,
    y: usize,
    initial: [u8; 3],
) -> Result<[u8; 3], Box<dyn std::error::Error>> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let frame = sink.last()?;
        let pixel = pixel(&frame, x, y)?;
        if pixel != initial {
            return Ok(pixel);
        }
        if Instant::now() >= deadline {
            return Err(format!("pixel at ({x}, {y}) stayed {initial:?} for 10s").into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn css_keyframe_animations_advance_without_callbacks() -> TestResult {
    let fixture = Fixture::new()?;
    let (view, sink) = fixture.view()?;
    navigate(
        &view,
        "data:text/html,<style>@keyframes fade{from{opacity:1}to{opacity:0}}\
         body{margin:0;background:rgb(255,255,255)}\
         div{width:100px;height:100px;background:rgb(255,0,0);\
         animation:fade 2000ms linear infinite alternate}</style><body><div></div></body>",
    )?;
    let initial = {
        let frame = sink.last()?;
        pixel(&frame, 10, 10)?
    };
    assert!(
        initial[0] == 255 && initial[1] < 128 && initial[2] < 128,
        "the red box is painted before the animation finishes: {initial:?}"
    );
    let changed = wait_for_pixel_change(&sink, 10, 10, initial)?;
    assert_ne!(changed, initial, "a CSS animation advances the frame");
    Ok(())
}

#[test]
fn css_transitions_repaint_as_the_timeline_advances() -> TestResult {
    let fixture = Fixture::new()?;
    let (view, sink) = fixture.view()?;
    navigate(
        &view,
        "data:text/html,<body style=\"margin:0;background:rgb(255,255,255)\">\
         <div id=box style=\"width:100px;height:100px;background:rgb(255,0,0);\
         transition:opacity 2000ms linear\"></div></body>",
    )?;
    let initial = [255, 0, 0];
    let frame = sink.last()?;
    assert_eq!(pixel(&frame, 10, 10)?, initial);
    evaluate(&view, "document.getElementById('box').style.opacity = '0'")?;
    let changed = wait_for_pixel_change(&sink, 10, 10, initial)?;
    assert_ne!(changed, initial, "a CSS transition repaints while it runs");
    Ok(())
}

#[test]
fn custom_http_methods_reach_the_server() -> TestResult {
    let server = Server::start(|path| match path {
        "/page" => Response::html("<!doctype html><title>methods</title>"),
        "/method" => Response::new("text/plain", "custom ok"),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &server.url("/page"))?;
    evaluate(
        &view,
        "fetch('/method', { method: 'PROPFIND' })\
           .then(r => r.text())\
           .then(t => globalThis.METHOD = t, e => globalThis.METHOD = 'error:' + e);",
    )?;
    assert!(view.perform(AgentAction::WaitIdle).wait()?.ok);
    assert_eq!(evaluate(&view, "globalThis.METHOD")?, "custom ok");
    assert!(
        server.saw_method("PROPFIND", "/method"),
        "the custom method reached the server"
    );
    Ok(())
}

fn history_server() -> Result<Server, Box<dyn std::error::Error>> {
    Server::start(|path| match path {
        "/one" => Response::html(
            "<!doctype html><title>one</title><body><script>globalThis.DOC = 'one';</script></body>",
        ),
        "/two" => Response::html(
            "<!doctype html><title>two</title><body><script>globalThis.DOC = 'two';\
             globalThis.POPS = []; addEventListener('popstate', () => POPS.push(location.pathname));\
             </script></body>",
        ),
        _ => Response::missing(),
    })
}

#[test]
fn back_after_push_state_traverses_the_same_document_first() -> TestResult {
    let server = history_server()?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &server.url("/one"))?;
    assert_eq!(evaluate(&view, "globalThis.DOC")?, "one");
    navigate(&view, &server.url("/two"))?;
    assert_eq!(evaluate(&view, "globalThis.DOC")?, "two");
    evaluate(&view, "history.pushState({ route: 'a' }, '', '/two/a')")?;
    assert_eq!(evaluate(&view, "location.pathname")?, "/two/a");

    let back = view.go_back();
    within(Duration::from_secs(30), move || back.wait())??;
    assert_eq!(evaluate(&view, "location.pathname")?, "/two");
    assert_eq!(evaluate(&view, "globalThis.DOC")?, "two");
    assert_eq!(evaluate(&view, "globalThis.POPS.join()")?, "/two");

    let forward = view.go_forward();
    within(Duration::from_secs(30), move || forward.wait())??;
    assert_eq!(evaluate(&view, "location.pathname")?, "/two/a");
    assert_eq!(evaluate(&view, "globalThis.DOC")?, "two");

    let back = view.go_back();
    within(Duration::from_secs(30), move || back.wait())??;
    let back = view.go_back();
    within(Duration::from_secs(30), move || back.wait())??;
    assert_eq!(evaluate(&view, "location.pathname")?, "/one");
    assert_eq!(evaluate(&view, "globalThis.DOC")?, "one");
    assert_eq!(evaluate(&view, "document.title")?, "one");
    Ok(())
}

#[test]
fn page_history_back_moves_through_same_document_and_document_entries() -> TestResult {
    let server = history_server()?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &server.url("/one"))?;
    navigate(&view, &server.url("/two"))?;
    evaluate(&view, "history.back()")?;
    assert!(view.perform(AgentAction::WaitIdle).wait()?.ok);
    assert_eq!(evaluate(&view, "location.pathname")?, "/one");
    assert_eq!(evaluate(&view, "globalThis.DOC")?, "one");

    navigate(&view, &server.url("/two"))?;
    evaluate(&view, "history.pushState({}, '', '/two/a')")?;
    evaluate(&view, "history.back()")?;
    assert_eq!(evaluate(&view, "location.pathname")?, "/two");
    assert_eq!(evaluate(&view, "globalThis.DOC")?, "two");
    assert_eq!(evaluate(&view, "globalThis.POPS.join()")?, "/two");
    Ok(())
}

#[test]
fn images_and_stylesheets_fire_load_and_error_events() -> TestResult {
    let server = Server::start(|path| match path {
        "/page" => Response::html(
            "<!doctype html><head><script>globalThis.EVENTS = [];</script>\
             <link id=oklink rel=stylesheet href=/sheet.css \
               onload=\"EVENTS.push('link-load')\" onerror=\"EVENTS.push('link-bad')\">\
             <link id=badlink rel=stylesheet href=/missing.css \
               onload=\"EVENTS.push('link-wrong')\" onerror=\"EVENTS.push('link-error')\">\
             </head><body style=margin:0>\
             <img id=okimg src=/dot.png onload=\"EVENTS.push('img-load')\" onerror=\"EVENTS.push('img-bad')\">\
             <img id=badimg src=/missing.png onload=\"EVENTS.push('img-wrong')\" onerror=\"EVENTS.push('img-error')\">\
             </body>",
        ),
        "/sheet.css" => Response::new("text/css", "body{color:rgb(0,0,0)}"),
        "/dot.png" => Response::png([0, 0, 255, 255]),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &server.url("/page"))?;
    evaluate(
        &view,
        "var d = document.createElement('img');\
         d.src = '/dot.png';\
         d.onload = () => EVENTS.push('dyn-img-load');\
         d.onerror = () => EVENTS.push('dyn-img-bad');\
         document.body.appendChild(d);\
         var l = document.createElement('link');\
         l.rel = 'stylesheet';\
         l.href = '/missing.css';\
         l.onload = () => EVENTS.push('dyn-link-wrong');\
         l.onerror = () => EVENTS.push('dyn-link-error');\
         document.head.appendChild(l);",
    )?;
    assert!(view.perform(AgentAction::WaitIdle).wait()?.ok);
    let events = evaluate(&view, "EVENTS.join(',')")?;
    for expected in [
        "img-load",
        "img-error",
        "link-load",
        "link-error",
        "dyn-img-load",
        "dyn-link-error",
    ] {
        assert!(events.contains(expected), "missing {expected}: {events}");
    }
    for wrong in [
        "img-bad",
        "img-wrong",
        "link-bad",
        "link-wrong",
        "dyn-img-bad",
        "dyn-link-wrong",
    ] {
        assert!(!events.contains(wrong), "unexpected {wrong}: {events}");
    }
    Ok(())
}

#[test]
fn image_and_stylesheet_handlers_repaint_the_delivered_frame() -> TestResult {
    let server = Server::start(|path| match path {
        "/load" => Response::html(
            "<!doctype html><body style=\"margin:0;background:rgb(255,255,255)\">\
             <img src=/dot.png width=20 height=20 \
             onload=\"document.body.style.background='rgb(255,0,0)'\"></body>",
        ),
        "/error" => Response::html(
            "<!doctype html><body style=\"margin:0;background:rgb(255,255,255)\">\
             <img src=/missing.png width=20 height=20 \
             onerror=\"document.body.style.background='rgb(0,0,255)'\"></body>",
        ),
        "/link" => Response::html(
            "<!doctype html><link rel=stylesheet href=/sheet.css \
             onload=\"document.body.style.background='rgb(0,255,0)'\">\
             <body style=\"margin:0\">link</body>",
        ),
        "/link-error" => Response::html(
            "<!doctype html><link rel=stylesheet href=/missing.css \
             onerror=\"document.body.style.background='rgb(255,0,255)'\">\
             <body style=\"margin:0\">link</body>",
        ),
        "/sheet.css" => Response::new("text/css", "body{margin:0;background:rgb(255,255,255)}"),
        "/dot.png" => Response::png([0, 0, 255, 255]),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, sink) = fixture.view()?;
    navigate(&view, &server.url("/load"))?;
    assert_eq!(
        pixel(&sink.last()?, 100, 100)?,
        [255, 0, 0],
        "image load handler style mutation is in the delivered frame"
    );
    navigate(&view, &server.url("/error"))?;
    assert_eq!(
        pixel(&sink.last()?, 100, 100)?,
        [0, 0, 255],
        "image error handler style mutation is in the delivered frame"
    );
    navigate(&view, &server.url("/link"))?;
    assert_eq!(
        pixel(&sink.last()?, 100, 100)?,
        [0, 255, 0],
        "stylesheet load handler style mutation is in the delivered frame"
    );
    navigate(&view, &server.url("/link-error"))?;
    assert_eq!(
        pixel(&sink.last()?, 100, 100)?,
        [255, 0, 255],
        "stylesheet error handler style mutation is in the delivered frame"
    );
    Ok(())
}

#[test]
fn a_script_inserted_stylesheet_fires_one_load_event() -> TestResult {
    let server = Server::start(|path| match path {
        "/page" => Response::html(
            "<!doctype html><head><script>\
             globalThis.LINK_EVENTS = [];\
             var l = document.createElement('link');\
             l.rel = 'stylesheet';\
             l.href = '/sheet.css';\
             l.onload = function () { LINK_EVENTS.push('load'); };\
             l.onerror = function () { LINK_EVENTS.push('error'); };\
             document.head.appendChild(l);\
             </script></head><body>link</body>",
        ),
        "/sheet.css" => Response::new("text/css", "body{margin:0}"),
        _ => Response::missing(),
    })?;
    let fixture = Fixture::new()?;
    let (view, _) = fixture.view()?;
    navigate(&view, &server.url("/page"))?;
    assert!(view.perform(AgentAction::WaitIdle).wait()?.ok);
    assert_eq!(
        evaluate(&view, "LINK_EVENTS.join(',')")?,
        "load",
        "the script-inserted stylesheet receives one load event"
    );
    Ok(())
}
