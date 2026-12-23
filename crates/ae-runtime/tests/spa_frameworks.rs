#![forbid(unsafe_code)]

//! Modern Web Application (SPA) compatibility verification suite.
//!
//! Verifies initialization, SSR hydration (preserving pre-rendered DOM node
//! identity), reactive state updates, microtask batching, synthetic & native
//! event handling, client-side `History`/`Location` routing, async `fetch()`
//! data loading, and layout/viewport observers across self-contained clean-room
//! harnesses modeling React, Next.js, Vue, and Svelte execution patterns.

use std::error::Error;

use ae_runtime::{EventLoop, HostFetchRequest, HostFetchResponse};

type TestResult = Result<(), Box<dyn Error>>;

const REACT_HYDRATION: &str = r#"
(function () {
  var root = document.getElementById('root');
  var ssrSection = root.querySelector('section.panel');
  var ssrHeading = root.querySelector('h1');
  var ssrButton = document.getElementById('inc');
  var ssrFirstItem = root.querySelector('li[data-key="a"]');

  // Minimal React-style fiber/hooks runtime + delegated root click listener
  var stateSlots = [];
  var hookCursor = 0;
  var dirty = false;
  var renderPasses = 0;

  function scheduleCommit() {
    if (dirty) return;
    dirty = true;
    queueMicrotask(function () {
      dirty = false;
      commitRoot();
    });
  }

  function useState(initial) {
    var idx = hookCursor++;
    if (stateSlots.length <= idx) stateSlots.push(initial);
    function setState(updater) {
      var next = typeof updater === 'function' ? updater(stateSlots[idx]) : updater;
      if (!Object.is(next, stateSlots[idx])) {
        stateSlots[idx] = next;
        scheduleCommit();
      }
    }
    return [stateSlots[idx], setState];
  }

  var handlers = new WeakMap();
  root.onclick = function (event) {
    var node = event.target;
    while (node && node !== root) {
      var fn = handlers.get(node);
      if (typeof fn === 'function') {
        fn(event);
        break;
      }
      node = node.parentNode;
    }
  };

  function commitRoot() {
    hookCursor = 0;
    renderPasses += 1;
    var countPair = useState(0);
    var itemsPair = useState([
      { key: 'a', label: 'Alpha' },
    ]);
    var count = countPair[0];
    var setCount = countPair[1];
    var items = itemsPair[0];
    var setItems = itemsPair[1];

    // Hydrate / reconcile in place without replacing existing SSR nodes
    var h1 = root.querySelector('h1');
    var expectedText = 'Count: ' + count;
    if (h1.textContent !== expectedText) {
      h1.textContent = expectedText;
    }
    var btn = document.getElementById('inc');
    handlers.set(btn, function () {
      // Batched updates inside one synthetic click handler
      setCount(function (c) { return c + 1; });
      setCount(function (c) { return c + 1; });
      setItems(function (list) {
        return list.concat([{ key: 'b', label: 'Beta-' + (count + 2) }]);
      });
    });

    var ul = document.getElementById('items');
    var existingByKey = new Map();
    var children = ul.querySelectorAll('li');
    for (var i = 0; i < children.length; i++) {
      existingByKey.set(children[i].getAttribute('data-key'), children[i]);
    }
    for (var j = 0; j < items.length; j++) {
      var item = items[j];
      var li = existingByKey.get(item.key);
      if (!li) {
        li = document.createElement('li');
        li.setAttribute('data-key', item.key);
        ul.appendChild(li);
      }
      if (li.textContent !== item.label) {
        li.textContent = item.label;
      }
    }
  }

  // Hydrate pass
  commitRoot();
  // Dispatch native bubbling click on hydrated button
  ssrButton.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));

  return Promise.resolve().then(function () {
    var sameIdentity =
      root.querySelector('section.panel') === ssrSection &&
      root.querySelector('h1') === ssrHeading &&
      document.getElementById('inc') === ssrButton &&
      root.querySelector('li[data-key="a"]') === ssrFirstItem;
    var lis = root.querySelectorAll('#items li');
    window.__reactResult = [
      sameIdentity,
      renderPasses,
      ssrHeading.textContent,
      lis.length,
      lis[1] ? lis[1].textContent : 'missing'
    ].join('|');
  });
})()
"#;

#[test]
fn react_vdom_hydration_preserves_dom_identity_and_batches_synthetic_events() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    let window = event_loop.window();
    window.install_dom()?;
    window.set_url_base("https://app.example.test/dashboard")?;
    window.set_document_html(
        "<!doctype html><html><body>\
         <div id=\"root\"><section class=\"panel\"><h1>Count: 0</h1>\
         <button id=\"inc\">Increment</button><ul id=\"items\"><li data-key=\"a\">Alpha</li></ul>\
         </section></div></body></html>",
    )?;

    window.eval(REACT_HYDRATION)?;
    assert_eq!(
        window.eval("window.__reactResult")?.value,
        "true|2|Count: 2|2|Beta-2"
    );
    Ok(())
}

#[test]
fn nextjs_ssr_data_hydration_client_link_navigation_fetch_and_popstate() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    let window = event_loop.window();
    window.install_dom()?;
    window.set_url_base("https://docs.example.test/guides/intro")?;
    window.set_fetch_handler(|req: &HostFetchRequest| {
        if req.url == "https://docs.example.test/_next/data/build-1/guides/routing.json" {
            Ok(HostFetchResponse {
                status: 200,
                status_text: "OK".to_owned(),
                url: req.url.clone(),
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body: br#"{"pageProps":{"title":"Client Routing","slug":"routing"}}"#.to_vec(),
                redirected: false,
                response_type: None,
            })
        } else {
            Ok(HostFetchResponse {
                status: 404,
                status_text: "Not Found".to_owned(),
                url: req.url.clone(),
                headers: Vec::new(),
                body: b"{}".to_vec(),
                redirected: false,
                response_type: None,
            })
        }
    });
    window.set_document_html(
        r#"<!doctype html><html><body>
        <div id="__next"><main><h1 id="title">Introduction</h1>
        <a id="nav-link" href="/guides/routing">Routing</a></main></div>
        <script id="__NEXT_DATA__" type="application/json">{"buildId":"build-1","page":"/guides/[slug]","props":{"pageProps":{"title":"Introduction","slug":"intro"}}}</script>
        </body></html>"#,
    )?;

    window.eval(
        r"
        (function () {
          var nextData = JSON.parse(document.getElementById('__NEXT_DATA__').textContent);
          var titleEl = document.getElementById('title');
          var linkEl = document.getElementById('nav-link');
          var routeLog = [];

          // Seed initial history state on hydration
          history.replaceState({ pageProps: nextData.props.pageProps }, '', location.pathname);

          function renderPage(props) {
            titleEl.textContent = props.title;
            routeLog.push(location.pathname + ':' + props.slug);
          }

          window.onpopstate = function (ev) {
            if (ev.state && ev.state.pageProps) {
              renderPage(ev.state.pageProps);
            }
          };

          linkEl.onclick = function (ev) {
            var href = linkEl.getAttribute('href');
            var dataUrl = '/_next/data/' + nextData.buildId + href + '.json';
            fetch(dataUrl, { headers: { Accept: 'application/json' } })
              .then(function (res) { return res.json(); })
              .then(function (payload) {
                history.pushState({ pageProps: payload.pageProps }, '', href);
                renderPage(payload.pageProps);
                history.back();
              });
            return false;
          };

          var clickEv = new MouseEvent('click', { bubbles: true, cancelable: true });
          var notCancelled = linkEl.dispatchEvent(clickEv);
          window.__clickPrevented = !notCancelled && clickEv.defaultPrevented;
          window.__routeLog = routeLog;
        })()
        ",
    )?;

    assert_eq!(window.eval("window.__clickPrevented")?.value, "true");
    assert_eq!(
        window.eval("window.__routeLog.join(' -> ')")?.value,
        "/guides/routing:routing -> /guides/intro:intro"
    );
    assert_eq!(
        window
            .eval("document.getElementById('title').textContent")?
            .value,
        "Introduction"
    );
    assert_eq!(
        window.eval("window.location.pathname")?.value,
        "/guides/intro"
    );
    Ok(())
}

#[test]
fn vue_proxy_reactivity_v_model_input_and_microtask_scheduler() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    let window = event_loop.window();
    window.install_dom()?;
    window.set_document_html(
        "<!doctype html><html><body>\
         <div id=\"app\"><input id=\"search\" value=\"\" />\
         <p id=\"summary\"></p><ul id=\"results\"></ul></div></body></html>",
    )?;

    window.eval(
        r#"
        (function () {
          var activeEffect = null;
          var targetMap = new WeakMap();
          var jobQueue = new Set();
          var flushing = false;

          function flushJobs() {
            if (flushing) return;
            flushing = true;
            queueMicrotask(function () {
              jobQueue.forEach(function (job) { job(); });
              jobQueue.clear();
              flushing = false;
            });
          }

          function track(target, key) {
            if (!activeEffect) return;
            var depsMap = targetMap.get(target);
            if (!depsMap) { depsMap = new Map(); targetMap.set(target, depsMap); }
            var dep = depsMap.get(key);
            if (!dep) { dep = new Set(); depsMap.set(key, dep); }
            dep.add(activeEffect);
          }

          function trigger(target, key) {
            var depsMap = targetMap.get(target);
            if (!depsMap) return;
            var dep = depsMap.get(key);
            if (!dep) return;
            dep.forEach(function (ef) { jobQueue.add(ef); });
            flushJobs();
          }

          function reactive(obj) {
            return new Proxy(obj, {
              get: function (t, k, r) { track(t, k); return Reflect.get(t, k, r); },
              set: function (t, k, v, r) {
                var old = t[k];
                var ok = Reflect.set(t, k, v, r);
                if (!Object.is(old, v)) trigger(t, k);
                return ok;
              }
            });
          }

          function watchEffect(fn) {
            var runner = function () {
              activeEffect = runner;
              try { fn(); } finally { activeEffect = null; }
            };
            runner();
          }

          var state = reactive({
            query: '',
            catalog: ['Aux Core', 'Aux Raster', 'Aux Style', 'Chromium Legacy']
          });

          var input = document.getElementById('search');
          var summary = document.getElementById('summary');
          var results = document.getElementById('results');
          var commits = 0;

          // v-model two-way binding via IDL oninput handler
          input.oninput = function (e) {
            state.query = e.target.value;
          };

          watchEffect(function () {
            commits += 1;
            var q = state.query.toLowerCase();
            var filtered = state.catalog.filter(function (item) {
              return item.toLowerCase().indexOf(q) !== -1;
            });
            summary.textContent = filtered.length + ' matches for "' + state.query + '"';
            results.innerHTML = filtered.map(function (name) {
              return '<li>' + name + '</li>';
            }).join('');
          });

          // Simulate rapid user typing in one task — Vue batches DOM patch to one microtask
          input.value = 'Au';
          input.dispatchEvent(new Event('input', { bubbles: true }));
          input.value = 'Aux';
          input.dispatchEvent(new Event('input', { bubbles: true }));

          Promise.resolve().then(function () {
            window.__vueResult = [
              commits,
              summary.textContent,
              results.querySelectorAll('li').length
            ].join('|');
          });
        })()
        "#,
    )?;

    assert_eq!(
        window.eval("window.__vueResult")?.value,
        "2|3 matches for \"Aux\"|3"
    );
    Ok(())
}

#[test]
fn svelte_compiled_signals_custom_elements_and_layout_observers() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    let window = event_loop.window();
    window.install_dom()?;
    window
        .set_document_html("<!doctype html><html><body><div id=\"mount\"></div></body></html>")?;

    window.eval(
        r"
        (function () {
          var log = [];

          class SvelteCard extends HTMLElement {
            constructor() {
              super();
              this._count = 0;
            }
            connectedCallback() {
              var shadow = this.attachShadow({ mode: 'open' });
              var label = document.createElement('span');
              label.id = 'label';
              label.textContent = 'Clicks: 0';
              var btn = document.createElement('button');
              btn.textContent = '+';
              var self = this;
              // Compiled Svelte fine-grained reaction directly updates text node
              btn.onclick = function () {
                self._count += 1;
                label.textContent = 'Clicks: ' + self._count;
              };
              shadow.appendChild(label);
              shadow.appendChild(btn);
              log.push('connected');
            }
          }
          customElements.define('svelte-card', SvelteCard);

          var mount = document.getElementById('mount');
          var card = document.createElement('svelte-card');
          mount.appendChild(card);

          var resizeHits = 0;
          var intersectHits = 0;
          var ro = new ResizeObserver(function (entries) {
            resizeHits += entries.length;
            log.push('ro:' + (entries[0].contentRect instanceof DOMRectReadOnly));
          });
          ro.observe(card);

          var io = new IntersectionObserver(function (entries) {
            intersectHits += entries.length;
            log.push('io:' + entries[0].isIntersecting);
          }, { rootMargin: '10px 20px', threshold: [0, 0.5, 1] });
          io.observe(card);

          var innerBtn = card.shadowRoot.querySelector('button');
          innerBtn.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));

          Promise.resolve().then(function () {
            window.__svelteResult = [
              card.shadowRoot.getElementById('label').textContent,
              resizeHits,
              intersectHits,
              io.rootMargin,
              io.thresholds.join(','),
              log.join(';')
            ].join('|');
          });
        })()
        ",
    )?;

    assert_eq!(
        window.eval("window.__svelteResult")?.value,
        "Clicks: 1|1|1|10px 20px 10px 20px|0,0.5,1|connected;ro:true;io:true"
    );
    Ok(())
}

#[test]
fn navigation_and_fetch_keep_the_document_origin() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    let window = event_loop.window();
    window.install_dom()?;
    window.set_url_base("https://app.example.test/start")?;
    window.set_fetch_handler(|request| {
        if request.url == "https://other.example.test/cors-allowed" {
            return Ok(HostFetchResponse {
                status: 200,
                status_text: "OK".to_owned(),
                url: request.url.clone(),
                headers: vec![
                    (
                        "access-control-allow-origin".to_owned(),
                        "https://app.example.test".to_owned(),
                    ),
                    ("content-type".to_owned(), "text/plain".to_owned()),
                ],
                body: b"allowed-cors".to_vec(),
                redirected: false,
                response_type: None,
            });
        }
        let target_url = if request.url == "https://app.example.test/redirect" {
            "https://other.example.test/end"
        } else {
            request.url.as_str()
        };
        Ok(HostFetchResponse {
            status: 200,
            status_text: "OK".to_owned(),
            url: target_url.to_owned(),
            headers: Vec::new(),
            body: b"private".to_vec(),
            redirected: request.url == "https://app.example.test/redirect",
            response_type: None,
        })
    });
    window.eval(
        r#"
        var denied = [];
        var outcomes = [];
        var foreign = "https://other.example.test/";
        try { location.assign(foreign); } catch (e) { denied.push(e.name); }
        try { history.pushState({}, "", foreign); } catch (e) { denied.push(e.name); }
        function rejected(e) { denied.push(e.name); }
        fetch(foreign, { mode: "same-origin" }).catch(rejected);
        fetch(foreign).catch(rejected);
        fetch("/redirect").catch(rejected);
        fetch(foreign, { mode: "no-cors" }).then(function (r) {
            return r.text().then(function (t) {
                outcomes.push(r.type + ":" + r.status + ":" + t.length);
            });
        });
        fetch("https://other.example.test/cors-allowed").then(function (r) {
            return r.text().then(function (t) {
                outcomes.push(r.type + ":" + r.status + ":" + t);
            });
        });
        "#,
    )?;
    assert_eq!(
        window.eval("denied.join(',')")?.value,
        "SecurityError,SecurityError,TypeError,TypeError,TypeError"
    );
    assert_eq!(
        window.eval("outcomes.join('|')")?.value,
        "opaque:0:0|cors:200:allowed-cors"
    );
    assert_eq!(
        window.eval("location.href")?.value,
        "https://app.example.test/start"
    );
    Ok(())
}

#[test]
fn cross_origin_redirect_rechecks_credentials_and_preflight() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    let window = event_loop.window();
    window.install_dom()?;
    window.set_url_base("https://app.example.test/")?;
    window.set_fetch_handler(|req| {
        assert_eq!(
            req.redirect,
            if req.method == "OPTIONS" {
                "error"
            } else {
                "manual"
            }
        );
        let mut response = HostFetchResponse {
            status: 200,
            status_text: String::new(),
            url: req.url.clone(),
            headers: Vec::new(),
            body: Vec::new(),
            redirected: false,
            response_type: None,
        };
        if req.url == "https://app.example.test/start" {
            response.status = 307;
            response
                .headers
                .push(("location".into(), "https://api.example.test/end".into()));
        } else {
            assert_eq!(req.url, "https://api.example.test/end");
            assert_eq!(req.credentials, "omit");
            assert!(!req.headers.iter().any(|(k, _)| k == "authorization"));
            response.headers.push((
                "access-control-allow-origin".into(),
                "https://app.example.test".into(),
            ));
            if req.method == "OPTIONS" {
                response
                    .headers
                    .push(("access-control-allow-methods".into(), "PUT".into()));
            } else {
                assert_eq!(req.method, "PUT");
                assert_eq!(req.body, b"data");
            }
        }
        Ok(response)
    });
    window.eval(
        r"fetch('/start', {method:'PUT', headers:{Authorization:'test'}, body:'data'})
        .then(r => { window.result = r.type + ':' + r.redirected; })",
    )?;
    assert_eq!(window.eval("window.result")?.value, "cors:true");
    Ok(())
}

/// Spec: Resize Observer 1 §3.4 — all active observations are gathered from
/// one shared layout snapshot before any observer callback is broadcast, so a
/// style mutation inside the first callback does not invalidate layout for
/// subsequent observers in the same delivery cycle.
#[test]
fn resize_observer_gathers_all_observers_before_broadcasting() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    let window = event_loop.window();
    window.install_dom()?;
    window.set_document_html(
        "<!doctype html><html><head><style>\
         #a, #b { width: 100px; height: 40px; }\
         </style></head><body><div id=\"a\"></div><div id=\"b\"></div></body></html>",
    )?;
    window.eval(
        "(() => {
          var a = document.getElementById('a');
          var b = document.getElementById('b');
          var seen = [];
          var ro1 = new ResizeObserver(function (entries) {
            seen.push('ro1:' + entries[0].contentRect.width);
            b.style.width = '250px';
          });
          var ro2 = new ResizeObserver(function (entries) {
            seen.push('ro2:' + entries[0].contentRect.width);
          });
          ro1.observe(a);
          ro2.observe(b);
          window.__seen = seen;
        })()",
    )?;
    assert_eq!(
        window.eval("window.__seen.join(',')")?.value,
        "ro1:100,ro2:100"
    );
    Ok(())
}
