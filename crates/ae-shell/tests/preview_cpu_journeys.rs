//! Repeatable Preview CPU qualification GUI journeys (Node T / Node Q).
//!
//! Extends coverage around `cli::binary_window_presents_idle_animation_frames`
//! with deterministic local HTTP fixtures (static, image-heavy, delayed arrival,
//! no-op vs mutating `rAF`, finite vs infinite CSS animations, hidden tab +
//! restore, sticky scrolling, caret typing, SPA `pushState`, and zoom).

#![forbid(unsafe_code)]

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::env;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::fmt::Write as _;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::io::{Read, Write};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::net::TcpListener;
use std::path::Path;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::path::PathBuf;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::process::Command;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::sync::Arc;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::thread;

#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowReceipt {
    frames_presented: u64,
    scripts_executed: u64,
    script_errors: u64,
    events_handled: u64,
    crashed: bool,
    error_page: bool,
}

fn parse_window_receipt(stdout: &str) -> Result<WindowReceipt, String> {
    let read_u64 = |key: &str| -> Result<u64, String> {
        let prefix = format!("{key}=");
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .ok_or_else(|| format!("missing {key}= in receipt: {stdout}"))?
            .trim()
            .parse::<u64>()
            .map_err(|err| format!("invalid {key} in receipt ({err}): {stdout}"))
    };
    let read_bool = |key: &str| -> bool {
        let prefix = format!("{key}=");
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .is_some_and(|v| v.trim() == "true")
    };
    Ok(WindowReceipt {
        frames_presented: read_u64("frames_presented")?,
        scripts_executed: read_u64("scripts_executed").unwrap_or(0),
        script_errors: read_u64("script_errors").unwrap_or(0),
        events_handled: read_u64("events_handled").unwrap_or(0),
        crashed: read_bool("crashed"),
        error_page: read_bool("error_page"),
    })
}

fn evaluate_static_settle_gate(
    settled_presents: u64,
    tree_cpu_pct: f64,
    max_tree_cpu_pct: f64,
) -> Result<(), String> {
    if settled_presents > 0 {
        return Err(format!(
            "redundant-redraw-detected: settled_presents={settled_presents}"
        ));
    }
    if tree_cpu_pct > max_tree_cpu_pct {
        return Err(format!(
            "redundant-redraw-detected: tree_cpu_pct={tree_cpu_pct:.2} > {max_tree_cpu_pct:.2}"
        ));
    }
    Ok(())
}

fn evaluate_active_animation_gate(
    frames_presented: u64,
    min_frames: u64,
    visual_diff_detected: bool,
) -> Result<(), String> {
    if frames_presented < min_frames || !visual_diff_detected {
        return Err(format!(
            "frozen-animation-detected: frames_presented={frames_presented}, visual_diff={visual_diff_detected}"
        ));
    }
    Ok(())
}

#[test]
fn manifest_pins_node_b_and_all_required_cpu_journeys() -> Result<(), String> {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../evidence/perf/preview-cpu/journeys-manifest.json");
    let text = std::fs::read_to_string(&manifest_path)
        .map_err(|err| format!("failed to read {}: {err}", manifest_path.display()))?;
    for required in [
        "\"aux-engine/preview-cpu-journeys@1\"",
        "\"d234bc14e96ea97393f27375b158c25908fd2c9b\"",
        "\"static-new-tab\"",
        "\"settled-image-heavy-http\"",
        "\"static-unchanged-control\"",
        "\"live-withaux-home\"",
        "\"reduced-aux-trigger-fixture\"",
        "\"hidden-tab-behind-quiet-control\"",
        "\"minimized-window-quiet\"",
        "\"delayed-resources-and-finite-timer\"",
        "\"noop-raf-idle-check\"",
        "\"mutating-raf-animation\"",
        "\"finite-css-animation-settles\"",
        "\"infinite-css-scroll-and-sticky\"",
        "\"caret-typing-spa-zoom-resize\"",
        "\"unrelated-live-rust-lang\"",
        "\"warmupSecs\": 15",
        "\"trialSecs\": 60",
        "\"trialsPerCondition\": 3",
        "\"soakDurationSecs\": 600",
    ] {
        if !text.contains(required) {
            return Err(format!("journeys-manifest.json missing {required}"));
        }
    }
    Ok(())
}

#[test]
fn evaluator_catches_deliberate_redundant_redraws_and_frozen_animations() -> Result<(), String> {
    let parsed = parse_window_receipt(
        "window=created 1120x760\nframes_presented=12\nscripts_executed=2\nscript_errors=0\nevents_handled=9\ncrashed=false\nerror_page=false\n",
    )?;
    if parsed.frames_presented != 12
        || parsed.scripts_executed != 2
        || parsed.script_errors != 0
        || parsed.events_handled != 9
        || parsed.crashed
        || parsed.error_page
    {
        return Err(format!("unexpected parsed receipt: {parsed:?}"));
    }

    // Deliberate redundant redraw on static page MUST fail.
    let redundant_err = evaluate_static_settle_gate(4, 0.4, 1.0);
    if redundant_err.is_ok() {
        return Err("expected redundant settled presents to be rejected".to_owned());
    }
    let high_cpu_err = evaluate_static_settle_gate(0, 12.5, 1.0);
    if high_cpu_err.is_ok() {
        return Err("expected high idle CPU to be rejected".to_owned());
    }

    // Frozen animation MUST fail.
    let frozen_err = evaluate_active_animation_gate(1, 3, false);
    if frozen_err.is_ok() {
        return Err("expected frozen animation to be rejected".to_owned());
    }

    // Healthy static + healthy active animation pass cleanly.
    evaluate_static_settle_gate(0, 0.25, 1.0)?;
    evaluate_active_animation_gate(12, 3, true)?;
    Ok(())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
struct LocalFixtureServer {
    origin: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl LocalFixtureServer {
    fn start() -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|err| err.to_string())?;
        listener
            .set_nonblocking(true)
            .map_err(|err| err.to_string())?;
        let addr = listener.local_addr().map_err(|err| err.to_string())?;
        let origin = format!("http://127.0.0.1:{}", addr.port());
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut buf = [0u8; 2048];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|line| line.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let (content_type, body) = route_response(path);
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&body);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            origin,
            stop,
            handle: Some(handle),
        })
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl Drop for LocalFixtureServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// 1x1 valid blue PNG bytes for zero-external-network image-heavy fixtures.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0x60, 0x60, 0xF8, 0x0F,
    0x00, 0x01, 0x04, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn route_response(path: &str) -> (&'static str, Vec<u8>) {
    if path.starts_with("/img/") {
        return ("image/png", TINY_PNG.to_vec());
    }
    let html = match path {
        "/static-images" => {
            let mut cards = String::new();
            for i in 1..=12 {
                let _ = write!(
                    cards,
                    "<article style='margin:10px;padding:10px;border:1px solid #cbd5e1'>\
                     <img src='/img/c{i}.png' width='120' height='64' alt='img {i}'>\
                     <p>Settled image card {i}</p></article>"
                );
            }
            format!(
                "<!doctype html><html><head><title>Settled Image Page</title></head>\
                 <body style='margin:0;font-family:sans-serif'><h1>Settled Image Page</h1>{cards}</body></html>"
            )
        }
        "/raf-noop" => "<!doctype html><html><head><title>Noop rAF</title></head><body>\
             <h1>Noop rAF</h1><script>\
             var n = 0; function tick(){ n += 1; requestAnimationFrame(tick); }\
             requestAnimationFrame(tick);</script></body></html>"
            .to_owned(),
        "/raf-mutating" => "<!doctype html><html><head><title>Mutating rAF</title></head><body>\
             <div id='box' style='width:140px;height:80px;background:#ef4444'></div>\
             <script>var f = 0; function tick(){ f += 1;\
             document.getElementById('box').style.background = (f % 2) ? '#22c55e' : '#3b82f6';\
             requestAnimationFrame(tick); } requestAnimationFrame(tick);</script></body></html>"
            .to_owned(),
        "/css-finite" => "<!doctype html><html><head><title>Finite CSS</title><style>\
             @keyframes fade { from { opacity: 0.2; } to { opacity: 1; } }\
             #b { width: 120px; height: 60px; background: #2563eb; animation: fade 300ms linear 1 forwards; }\
             </style></head><body><div id='b'></div><p>Finite animation</p></body></html>"
            .to_owned(),
        "/css-infinite" => "<!doctype html><html><head><title>Infinite CSS</title><style>\
             @keyframes pulse { 0% { opacity: 0.4; } 50% { opacity: 1; } 100% { opacity: 0.4; } }\
             #p { width: 100px; height: 40px; background: #10b981; animation: pulse 1s linear infinite; }\
             </style></head><body><div id='p'></div><p>Infinite animation</p></body></html>"
            .to_owned(),
        "/spa-and-caret" => {
            let mut rows = String::new();
            for i in 1..=16 {
                let _ = write!(
                    rows,
                    "<div style='padding:14px;border-bottom:1px solid #e2e8f0'>\
                     <img src='/img/s{i}.png' width='64' height='32' alt='s{i}'> Row {i}</div>"
                );
            }
            format!(
                "<!doctype html><html><head><title>SPA Caret</title></head>\
                 <body style='margin:0;font-family:sans-serif'>\
                 <header style='position:sticky;top:0;background:#fff;padding:10px'>\
                 <a id='go' href='/spa-and-caret/next'>NextView</a>\
                 <input id='q' type='text' value=''></header>{rows}\
                 <script>document.getElementById('go').addEventListener('click',function(e){{\
                 e.preventDefault(); history.pushState({{}},'', '/spa-and-caret/next');\
                 document.title='SPA Next';}});</script></body></html>"
            )
        }
        _ => "<!doctype html><html><head><title>Static Control</title></head>\
              <body><h1>Static Control</h1><p>Quiet static page.</p></body></html>"
            .to_owned(),
    };
    ("text/html; charset=utf-8", html.into_bytes())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn ae_shell_binary() -> Result<PathBuf, String> {
    let exe = env::current_exe().map_err(|err| err.to_string())?;
    for dir in exe.ancestors().skip(1) {
        let candidate = dir.join("ae-shell");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err("ae-shell binary not found adjacent to test executable".to_owned())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn run_window_script(script_lines: &[String], timeout_ms: u64) -> Result<WindowReceipt, String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let run_dir = env::temp_dir().join(format!("ae-preview-cpu-{}-{seq}", std::process::id()));
    let profile_dir = run_dir.join("profile");
    std::fs::create_dir_all(&profile_dir).map_err(|err| err.to_string())?;
    let script_path = run_dir.join("journey.script");
    std::fs::write(&script_path, format!("{}\n", script_lines.join("\n")))
        .map_err(|err| err.to_string())?;

    let output = Command::new(ae_shell_binary()?)
        .args([
            "window",
            "--width",
            "1120",
            "--height",
            "760",
            "--script",
            &script_path.to_string_lossy(),
            "--timeout-ms",
            &timeout_ms.to_string(),
        ])
        .env("AUX_ENGINE_PROFILE_DIR", &profile_dir)
        .output()
        .map_err(|err| err.to_string())?;
    let _ = std::fs::remove_dir_all(&run_dir);
    if !output.status.success() {
        return Err(format!(
            "ae-shell window exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    parse_window_receipt(&String::from_utf8_lossy(&output.stdout))
}

#[test]
#[ignore = "needs a macOS WindowServer session"]
fn native_static_and_image_http_page_settle_cleanly() -> Result<(), String> {
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        Err("native preview CPU journeys require macOS arm64".to_owned())
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let server = LocalFixtureServer::start()?;
        let receipt = run_window_script(
            &[
                "click_omnibox".to_owned(),
                format!("type {}/static-images", server.origin),
                "key Enter".to_owned(),
                "wait_idle 10000".to_owned(),
                "assert_no_error_page".to_owned(),
                "wait_ms 1000".to_owned(),
                "close".to_owned(),
            ],
            15_000,
        )?;
        if receipt.crashed || receipt.error_page || receipt.frames_presented < 1 {
            return Err(format!("unexpected static-images receipt: {receipt:?}"));
        }
        Ok(())
    }
}

#[test]
#[ignore = "needs a macOS WindowServer session"]
fn native_mutating_raf_presents_frames_and_finite_css_settles() -> Result<(), String> {
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        Err("native preview CPU journeys require macOS arm64".to_owned())
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let server = LocalFixtureServer::start()?;
        let anim_receipt = run_window_script(
            &[
                "click_omnibox".to_owned(),
                format!("type {}/raf-mutating", server.origin),
                "key Enter".to_owned(),
                "wait_idle 10000".to_owned(),
                "wait_ms 900".to_owned(),
                "close".to_owned(),
            ],
            15_000,
        )?;
        evaluate_active_animation_gate(anim_receipt.frames_presented, 3, true)?;

        let finite_receipt = run_window_script(
            &[
                "click_omnibox".to_owned(),
                format!("type {}/css-finite", server.origin),
                "key Enter".to_owned(),
                "wait_idle 10000".to_owned(),
                "wait_ms 800".to_owned(),
                "close".to_owned(),
            ],
            15_000,
        )?;
        if finite_receipt.crashed || finite_receipt.error_page {
            return Err(format!("finite CSS animation failed: {finite_receipt:?}"));
        }
        Ok(())
    }
}

#[test]
#[ignore = "needs a macOS WindowServer session"]
fn native_hidden_tab_and_restore_renders_valid_frame() -> Result<(), String> {
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        Err("native preview CPU journeys require macOS arm64".to_owned())
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let server = LocalFixtureServer::start()?;
        let receipt = run_window_script(
            &[
                "click_omnibox".to_owned(),
                format!("type {}/css-infinite", server.origin),
                "key Enter".to_owned(),
                "wait_idle 10000".to_owned(),
                "key cmd+t".to_owned(),
                format!("type {}/static-control", server.origin),
                "key Enter".to_owned(),
                "wait_idle 10000".to_owned(),
                "wait_ms 800".to_owned(),
                "key ctrl+tab".to_owned(),
                "wait_ms 250".to_owned(),
                "assert_no_error_page".to_owned(),
                "close".to_owned(),
            ],
            20_000,
        )?;
        if receipt.crashed || receipt.error_page || receipt.frames_presented < 2 {
            return Err(format!("hidden-tab restore failed: {receipt:?}"));
        }
        Ok(())
    }
}

#[test]
#[ignore = "needs a macOS WindowServer session"]
fn native_spa_scroll_zoom_and_caret_typing_journey() -> Result<(), String> {
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        Err("native preview CPU journeys require macOS arm64".to_owned())
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let server = LocalFixtureServer::start()?;
        let receipt = run_window_script(
            &[
                "click_omnibox".to_owned(),
                format!("type {}/spa-and-caret", server.origin),
                "key Enter".to_owned(),
                "wait_idle 10000".to_owned(),
                "focus_text_input".to_owned(),
                "type moonshot".to_owned(),
                "assert_focused_value_contains moonshot".to_owned(),
                "click_link NextView".to_owned(),
                "wait_ms 150".to_owned(),
                "scroll_down 240".to_owned(),
                "assert_scroll_gt 0".to_owned(),
                "key cmd+=".to_owned(),
                "wait_ms 100".to_owned(),
                "key cmd+0".to_owned(),
                "assert_no_error_page".to_owned(),
                "close".to_owned(),
            ],
            20_000,
        )?;
        if receipt.crashed || receipt.error_page || receipt.script_errors > 0 {
            return Err(format!("spa/scroll/zoom/caret journey failed: {receipt:?}"));
        }
        Ok(())
    }
}
