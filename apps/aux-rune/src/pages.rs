//! The development documents the window hosts.
//!
//! These stand in for a network fetch, which the host contract does not provide yet: a URL is
//! mapped to deterministic HTML. One page is deliberately busy (a running animation frame) so the
//! address field can be typed into while a page has work in flight; one is static so an idle
//! window is reachable; one is a failure page used to show a recoverable navigation error.

#![forbid(unsafe_code)]

/// A busy page: an animation frame runs for ever and counts its own beats.
pub const BUSY_URL: &str = "https://alpha.aux.example/busy";
/// A static page with a marker script and a heading.
pub const STATIC_URL: &str = "https://beta.aux.example/static";
/// A second busy page, used for the second tab.
pub const SECOND_URL: &str = "https://gamma.aux.example/second";

const BUSY: &str = r#"<!doctype html><html><head><title>Alpha (busy)</title>
<style>
  html,body{margin:0;height:100%;background:#101418;color:#e8eef5;font:15px/1.5 system-ui}
  h1{font-size:20px;margin:18px 20px 4px}
  p{margin:0 20px;color:#9fb0c3}
  #dot{position:absolute;top:52%;left:0;width:56px;height:56px;border-radius:14px;
       background:linear-gradient(135deg,#5ad1ff,#8f7bff)}
  #count{position:absolute;bottom:14px;left:20px;color:#7f8ea0;font:12px/1 ui-monospace}
</style></head><body>
<h1>Alpha — page one</h1>
<p>This page runs an animation frame, so it is never idle.</p>
<nav><a href="https://beta.aux.example/static">Beta</a> · <a href="https://gamma.aux.example/second">Gamma</a></nav>
<button id="go">Press me</button>
<ul><li>first item</li><li>second item</li><li>third item</li></ul>
<div id="dot"></div><div id="count">0</div>
<script>
  window.beats = 0;
  const dot = document.getElementById('dot'), count = document.getElementById('count');
  let t = 0;
  function step() {
    t = (t + 0.004) % 1;
    window.beats += 1;
    dot.style.transform = `translateX(${t * Math.max(0, innerWidth - 56)}px)`;
    count.textContent = String(window.beats);
    requestAnimationFrame(step);
  }
  requestAnimationFrame(step);
</script></body></html>"#;

const SECOND: &str = r#"<!doctype html><html><head><title>Gamma (busy)</title>
<style>
  html,body{margin:0;height:100%;background:#141018;color:#f2e9f7;font:15px/1.5 system-ui}
  h1{font-size:20px;margin:18px 20px 4px}
  p{margin:0 20px;color:#b4a3c1}
  #bar{position:absolute;bottom:40px;left:20px;height:10px;width:80px;border-radius:5px;
       background:linear-gradient(90deg,#ff9ad5,#ffd76e)}
</style></head><body>
<h1>Gamma — page two</h1>
<p>Second tab, independent view identity.</p>
<button id="cta">Second tab button</button>
<ol><li>alpha</li><li>beta</li></ol>
<div id="bar"></div>
<script>
  window.marker = 7 * 6;
  const bar = document.getElementById('bar');
  let w = 80;
  function step() { w = 80 + 40 * Math.sin(Date.now() / 400); bar.style.width = `${w}px`; requestAnimationFrame(step); }
  requestAnimationFrame(step);
</script></body></html>"#;

const STATIC: &str = r#"<!doctype html><html><head><title>Beta (static)</title>
<style>
  html,body{margin:0;height:100%;background:#0e1410;color:#e6f2e9;font:15px/1.5 system-ui}
  h1{font-size:20px;margin:18px 20px 4px}
  p{margin:0 20px;color:#9db3a6}
  input{margin:10px 20px;font:14px system-ui}
</style></head><body>
<h1>Beta — page three</h1>
<p>No animation frame: this page settles and the window may rest.</p>
<p>A second paragraph, so the painted blocks are recognisably a document.</p>
<input id="q" aria-label="q" placeholder="type here">
<button id="ok">Fine</button>
<ul><li>settled</li><li>static</li></ul>
<script>window.marker = 21 * 2;</script></body></html>"#;

/// Whether the page for `url` runs an animation frame (so it is never idle).
#[must_use]
pub fn animated(url: &str) -> bool {
    matches!(url, BUSY_URL | SECOND_URL)
}

/// The document for `url`, when this build knows one.
#[must_use]
pub fn lookup(url: &str) -> Option<&'static str> {
    match url {
        BUSY_URL => Some(BUSY),
        SECOND_URL => Some(SECOND),
        STATIC_URL => Some(STATIC),
        _ => None,
    }
}
