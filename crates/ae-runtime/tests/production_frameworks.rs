//! Real pinned production framework integration tests (React 19, Next.js 15, Vue 3, Svelte 5).
//!
//! Each test loads unmodified/bundled MIT production builds from
//! `tests/fixtures/` inside a real [`EventLoop`] + [`WindowProxy`] DOM host and
//! exercises:
//! - Initial client mount and SSR hydration with DOM node identity preservation
//! - Event handlers (`click`, `input`, `submit`) and delegated container events
//! - Keyed list reconciliation (append, reorder preserving DOM identity, delete)
//! - Client-side navigation (`history.pushState`, `popstate`, `location.pathname`, Next.js `Link` + `Router` + `Head`)
//! - Async `fetch()` data loading and HTTP error recovery
//! - Framework error boundaries & recovery (React `componentDidCatch`, Vue `errorCaptured`, Svelte `<svelte:boundary>`)
//! - Clean unmount with DOM removal and effect/listener teardown

use ae_runtime::{EventLoop, HostFetchRequest, HostFetchResponse};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const REACT_PROD_JS: &str = include_str!("fixtures/react.prod.min.js");
const NEXTJS_CLIENT_JS: &str = include_str!("fixtures/nextjs_client.prod.min.js");
const VUE_PROD_JS: &str = include_str!("fixtures/vue.global.prod.js");
const SVELTE_APP_JS: &str = include_str!("fixtures/svelte_app.prod.js");
const SVELTE_SSR_HTML: &str = include_str!("fixtures/svelte_ssr.html");

const REACT_HYDRATE_JS: &str = r#"
window.__hydBefore = document.getElementById("hyd-count");
function HydrateCounter() {
  var pair = React.useState(0);
  var count = pair[0];
  var setCount = pair[1];
  return React.createElement(
    "div",
    null,
    React.createElement("span", { id: "hyd-count" }, String(count)),
    React.createElement("button", {
      id: "hyd-btn",
      type: "button",
      onClick: function () { setCount(function (c) { return c + 1; }); }
    }, "+")
  );
}
window.__reactHydRoot = ReactDOM.hydrateRoot(document.getElementById("hydrate-root"), React.createElement(HydrateCounter));
"#;

const REACT_CLIENT_JS: &str = r#"
window.__reactCleanups = 0;
window.__reactCaught = "";

class ErrorBoundary extends React.Component {
  constructor(props) {
    super(props);
    this.state = { error: null };
  }
  static getDerivedStateFromError(error) {
    return { error: error };
  }
  componentDidCatch(error) {
    window.__reactCaught = error && error.message ? error.message : String(error);
  }
  render() {
    var self = this;
    if (this.state.error) {
      return React.createElement(
        "div",
        null,
        React.createElement("span", { id: "react-fallback" }, this.state.error.message),
        React.createElement("button", {
          id: "react-recover",
          type: "button",
          onClick: function () {
            if (self.props.onReset) self.props.onReset();
            self.setState({ error: null });
          }
        }, "Recover")
      );
    }
    return this.props.children;
  }
}

function Bomb(props) {
  if (props.boom) {
    throw new Error("react-boom");
  }
  return React.createElement("span", { id: "react-safe" }, "ok");
}

function App() {
  var countState = React.useState(0);
  var count = countState[0];
  var setCount = countState[1];
  var itemsState = React.useState([{ id: 1, name: "alpha" }, { id: 2, name: "beta" }]);
  var items = itemsState[0];
  var setItems = itemsState[1];
  var statusState = React.useState("idle");
  var status = statusState[0];
  var setStatus = statusState[1];
  var fetchErrState = React.useState("");
  var fetchErr = fetchErrState[0];
  var setFetchErr = fetchErrState[1];
  var draftState = React.useState("");
  var draft = draftState[0];
  var setDraft = draftState[1];
  var submittedState = React.useState("");
  var submitted = submittedState[0];
  var setSubmitted = submittedState[1];
  var routeState = React.useState(window.location.pathname);
  var route = routeState[0];
  var setRoute = routeState[1];
  var delegatedState = React.useState("");
  var delegated = delegatedState[0];
  var setDelegated = delegatedState[1];
  var boomState = React.useState(false);
  var boom = boomState[0];
  var setBoom = boomState[1];

  React.useEffect(function () {
    function onPop() {
      setRoute(window.location.pathname);
    }
    window.addEventListener("popstate", onPop);
    return function () {
      window.removeEventListener("popstate", onPop);
      window.__reactCleanups += 1;
    };
  }, []);

  function loadUrl(url) {
    setStatus("loading");
    setFetchErr("");
    fetch(url)
      .then(function (r) {
        if (!r.ok) throw new Error("HTTP " + r.status);
        return r.json();
      })
      .then(function (d) {
        setItems(d.items);
        setStatus("ready");
      })
      .catch(function (err) {
        setFetchErr(err && err.message ? err.message : String(err));
        setStatus("error");
      });
  }

  function onSubmit(ev) {
    ev.preventDefault();
    var value = draft.trim();
    if (value) {
      setItems(function (prev) { return prev.concat([{ id: 99, name: value }]); });
      setSubmitted(value);
      setDraft("");
    }
  }

  function onListClick(ev) {
    var target = ev.target && ev.target.closest ? ev.target.closest("[data-action]") : null;
    if (target) {
      setDelegated(target.getAttribute("data-action") + ":" + target.getAttribute("data-item"));
    }
  }

  function navigate(path) {
    window.history.pushState({ path: path }, "", path);
    setRoute(path);
  }

  return React.createElement(
    "div",
    { id: "react-shell" },
    React.createElement("span", { id: "react-count" }, String(count)),
    React.createElement("span", { id: "react-status" }, status),
    React.createElement("span", { id: "react-submitted" }, submitted),
    React.createElement("span", { id: "react-route" }, route),
    React.createElement("span", { id: "react-delegated" }, delegated),
    React.createElement("span", { id: "react-fetch-error" }, fetchErr),
    React.createElement("button", {
      id: "react-inc",
      type: "button",
      onClick: function () { setCount(function (c) { return c + 1; }); }
    }, "Inc"),
    React.createElement("button", {
      id: "react-rev",
      type: "button",
      onClick: function () { setItems(function (prev) { return prev.slice().reverse(); }); }
    }, "Reverse"),
    React.createElement("button", {
      id: "react-fetch",
      type: "button",
      onClick: function () { loadUrl("/api/items"); }
    }, "Load"),
    React.createElement("button", {
      id: "react-fetch-err",
      type: "button",
      onClick: function () { loadUrl("/api/fail"); }
    }, "Fail"),
    React.createElement("button", {
      id: "react-nav-detail",
      type: "button",
      onClick: function () { navigate("/dashboard/detail"); }
    }, "Detail"),
    React.createElement("button", {
      id: "react-crash",
      type: "button",
      onClick: function () { setBoom(true); }
    }, "Crash"),
    React.createElement(
      ErrorBoundary,
      { onReset: function () { setBoom(false); } },
      React.createElement(Bomb, { boom: boom })
    ),
    React.createElement(
      "ul",
      { id: "react-list", onClick: onListClick },
      items.map(function (item) {
        return React.createElement(
          "li",
          { key: item.id, "data-id": String(item.id) },
          React.createElement("span", null, item.name),
          React.createElement("button", {
            className: "react-select",
            type: "button",
            "data-action": "select",
            "data-item": String(item.id)
          }, "sel"),
          React.createElement("button", {
            className: "react-del",
            type: "button",
            onClick: function () {
              setItems(function (prev) {
                return prev.filter(function (entry) { return entry.id !== item.id; });
              });
            }
          }, "x")
        );
      })
    ),
    React.createElement(
      "form",
      { id: "react-form", onSubmit: onSubmit },
      React.createElement("input", {
        id: "react-input",
        name: "title",
        value: draft,
        onChange: function (e) { setDraft(e.target.value); }
      }),
      React.createElement("button", { id: "react-submit", type: "submit" }, "Add")
    )
  );
}
window.__reactAppRoot = ReactDOM.createRoot(document.getElementById("app-root"));
window.__reactAppRoot.render(React.createElement(App));
"#;

const VUE_HYDRATE_JS: &str = r##"
window.__vHydBefore = document.getElementById("v-hyd-count");
Vue.createSSRApp({
  data: function () { return { count: 0 }; },
  render: function () {
    var self = this;
    return Vue.h("div", null, [
      Vue.h("span", { id: "v-hyd-count" }, String(self.count)),
      Vue.h("button", {
        id: "v-hyd-btn",
        type: "button",
        onClick: function () { self.count += 1; }
      }, "+")
    ]);
  }
}).mount("#vue-ssr");
"##;

const VUE_CLIENT_JS: &str = r##"
window.__vueUnmounted = 0;
window.__vueCaught = "";

var VueBomb = {
  props: ["boom"],
  render: function () {
    if (this.boom) {
      throw new Error("vue-boom");
    }
    return Vue.h("span", { id: "vue-safe" }, "ok");
  }
};

window.__vueApp = Vue.createApp({
  components: { VueBomb: VueBomb },
  template: '\
    <div id="vue-shell">\
      <span id="vue-count">{{ count }}</span>\
      <span id="vue-status">{{ status }}</span>\
      <span id="vue-submitted">{{ submitted }}</span>\
      <span id="vue-route">{{ route }}</span>\
      <span id="vue-delegated">{{ delegated }}</span>\
      <span id="vue-fetch-error">{{ fetchError }}</span>\
      <button id="vue-inc" type="button" @click="count += 1">Inc</button>\
      <button id="vue-rev" type="button" @click="items = items.slice().reverse()">Reverse</button>\
      <button id="vue-fetch" type="button" @click="loadRemote(\'/api/items\')">Load</button>\
      <button id="vue-fetch-err" type="button" @click="loadRemote(\'/api/fail\')">Fail</button>\
      <button id="vue-nav-detail" type="button" @click="navigate(\'/vue/detail\')">Detail</button>\
      <button id="vue-crash" type="button" @click="boom = true">Crash</button>\
      <div v-if="caughtError">\
        <span id="vue-fallback">{{ caughtError }}</span>\
        <button id="vue-recover" type="button" @click="recover">Recover</button>\
      </div>\
      <VueBomb v-else :boom="boom" />\
      <ul id="vue-list" @click="onListClick">\
        <li v-for="item in items" :key="item.id" :data-id="item.id">\
          <span>{{ item.name }}</span>\
          <button class="vue-select" type="button" data-action="select" :data-item="item.id">sel</button>\
          <button class="vue-del" type="button" @click="removeItem(item.id)">x</button>\
        </li>\
      </ul>\
      <form id="vue-form" @submit.prevent="onSubmit">\
        <input id="vue-input" name="title" v-model="draft" />\
        <button id="vue-submit" type="submit">Add</button>\
      </form>\
    </div>',
  data: function () {
    return {
      count: 0,
      status: "idle",
      fetchError: "",
      submitted: "",
      draft: "",
      route: window.location.pathname,
      delegated: "",
      boom: false,
      caughtError: "",
      items: [{ id: 1, name: "alpha" }, { id: 2, name: "beta" }]
    };
  },
  mounted: function () {
    var self = this;
    this._onPop = function () {
      self.route = window.location.pathname;
    };
    window.addEventListener("popstate", this._onPop);
  },
  beforeUnmount: function () {
    if (this._onPop) {
      window.removeEventListener("popstate", this._onPop);
    }
    window.__vueUnmounted += 1;
  },
  errorCaptured: function (err) {
    var msg = err && err.message ? err.message : String(err);
    window.__vueCaught = msg;
    this.caughtError = msg;
    return false;
  },
  methods: {
    removeItem: function (id) {
      this.items = this.items.filter(function (x) { return x.id !== id; });
    },
    loadRemote: function (url) {
      var self = this;
      self.status = "loading";
      self.fetchError = "";
      fetch(url)
        .then(function (r) {
          if (!r.ok) throw new Error("HTTP " + r.status);
          return r.json();
        })
        .then(function (d) {
          self.items = d.items;
          self.status = "ready";
        })
        .catch(function (err) {
          self.fetchError = err && err.message ? err.message : String(err);
          self.status = "error";
        });
    },
    onSubmit: function () {
      var text = this.draft.trim();
      if (text) {
        this.items = this.items.concat([{ id: 99, name: text }]);
        this.submitted = text;
        this.draft = "";
      }
    },
    onListClick: function (ev) {
      var target = ev.target && ev.target.closest ? ev.target.closest("[data-action]") : null;
      if (target) {
        this.delegated = target.getAttribute("data-action") + ":" + target.getAttribute("data-item");
      }
    },
    navigate: function (path) {
      window.history.pushState({ path: path }, "", path);
      this.route = path;
    },
    recover: function () {
      this.boom = false;
      this.caughtError = "";
    }
  }
});
window.__vueApp.mount("#vue-app");
"##;

const NEXTJS_APP_JS: &str = r#"
window.__nextCleanups = 0;
window.__nextCaught = "";
window.__nextHydTitleBefore = document.getElementById("next-heading");

var nextData = JSON.parse(document.getElementById("__NEXT_DATA__").textContent);
var headManager = NextClient.initHeadManager();
var initialParsed = NextClient.parsePath(nextData.page);

// Real Next.js Link/RouterContext/HeadManagerContext integration with client-side
// history.pushState + popstate navigation, SSR hydration, keyed list updates,
// delegated events, async fetch + error recovery, ErrorBoundary, and unmount.
class NextErrorBoundary extends React.Component {
  constructor(props) {
    super(props);
    this.state = { error: null };
  }
  static getDerivedStateFromError(error) {
    return { error: error };
  }
  componentDidCatch(error) {
    window.__nextCaught = error && error.message ? error.message : String(error);
  }
  render() {
    var self = this;
    if (this.state.error) {
      return React.createElement(
        "div",
        null,
        React.createElement("span", { id: "next-fallback" }, this.state.error.message),
        React.createElement("button", {
          id: "next-recover",
          type: "button",
          onClick: function () {
            if (self.props.onReset) self.props.onReset();
            self.setState({ error: null });
          }
        }, "Recover")
      );
    }
    return this.props.children;
  }
}

function NextBomb(props) {
  if (props.boom) {
    throw new Error("next-boom");
  }
  return React.createElement("span", { id: "next-safe" }, "ok");
}

function NextApp() {
  var pathState = React.useState(initialParsed.pathname);
  var pathname = pathState[0];
  var setPathname = pathState[1];
  var itemsState = React.useState(nextData.props.items);
  var items = itemsState[0];
  var setItems = itemsState[1];
  var statusState = React.useState("ssr");
  var status = statusState[0];
  var setStatus = statusState[1];
  var fetchErrState = React.useState("");
  var fetchErr = fetchErrState[0];
  var setFetchErr = fetchErrState[1];
  var delegatedState = React.useState("");
  var delegated = delegatedState[0];
  var setDelegated = delegatedState[1];
  var boomState = React.useState(false);
  var boom = boomState[0];
  var setBoom = boomState[1];

  React.useEffect(function () {
    function onPop() {
      setPathname(window.location.pathname);
    }
    window.addEventListener("popstate", onPop);
    return function () {
      window.removeEventListener("popstate", onPop);
      window.__nextCleanups += 1;
    };
  }, []);

  var router = React.useMemo(function () {
    var r = {
      route: pathname,
      pathname: pathname,
      query: {},
      asPath: pathname,
      basePath: "",
      isLocaleDomain: false,
      isReady: true,
      isPreview: false,
      isFallback: false,
      events: { on: function () {}, off: function () {}, emit: function () {} },
      prefetch: function () { return Promise.resolve(); },
      push: function (url) {
        var resolved = NextClient.resolveHref(r, url, true)[1] || String(url);
        var parsed = NextClient.parsePath(resolved);
        window.history.pushState({ url: parsed.pathname }, "", parsed.pathname);
        setPathname(parsed.pathname);
        return Promise.resolve(true);
      },
      replace: function (url) {
        var resolved = NextClient.resolveHref(r, url, true)[1] || String(url);
        var parsed = NextClient.parsePath(resolved);
        window.history.replaceState({ url: parsed.pathname }, "", parsed.pathname);
        setPathname(parsed.pathname);
        return Promise.resolve(true);
      },
      back: function () { window.history.back(); }
    };
    return r;
  }, [pathname]);

  function loadUrl(url) {
    setStatus("loading");
    setFetchErr("");
    fetch(url)
      .then(function (resp) {
        if (!resp.ok) throw new Error("HTTP " + resp.status);
        return resp.json();
      })
      .then(function (data) {
        setItems(data.items);
        setStatus("ready");
      })
      .catch(function (err) {
        setFetchErr(err && err.message ? err.message : String(err));
        setStatus("error");
      });
  }

  function onListClick(ev) {
    var target = ev.target && ev.target.closest ? ev.target.closest("[data-action]") : null;
    if (target) {
      setDelegated(target.getAttribute("data-action") + ":" + target.getAttribute("data-item"));
    }
  }

  return React.createElement(
    NextClient.HeadManagerContext.Provider,
    { value: headManager },
    React.createElement(
      NextClient.RouterContext.Provider,
      { value: router },
      React.createElement(
        "div",
        { id: "next-shell" },
        React.createElement(
          NextClient.Head,
          null,
          React.createElement("title", null, "Next:" + pathname)
        ),
        React.createElement("h1", { id: "next-heading" }, "Route:" + pathname),
        React.createElement("span", { id: "next-status" }, status),
        React.createElement("span", { id: "next-delegated" }, delegated),
        React.createElement("span", { id: "next-fetch-error" }, fetchErr),
        React.createElement(NextClient.Link, { id: "next-link-posts", href: "/posts/42" }, "Post 42"),
        React.createElement("button", {
          id: "next-rev",
          type: "button",
          onClick: function () { setItems(function (prev) { return prev.slice().reverse(); }); }
        }, "Reverse"),
        React.createElement("button", {
          id: "next-fetch",
          type: "button",
          onClick: function () { loadUrl("/api/items"); }
        }, "Load"),
        React.createElement("button", {
          id: "next-fetch-err",
          type: "button",
          onClick: function () { loadUrl("/api/fail"); }
        }, "Fail"),
        React.createElement("button", {
          id: "next-crash",
          type: "button",
          onClick: function () { setBoom(true); }
        }, "Crash"),
        React.createElement(
          NextErrorBoundary,
          { onReset: function () { setBoom(false); } },
          React.createElement(NextBomb, { boom: boom })
        ),
        React.createElement(
          "ul",
          { id: "next-list", onClick: onListClick },
          items.map(function (item) {
            return React.createElement(
              "li",
              { key: item.id, "data-id": String(item.id) },
              React.createElement("span", null, item.name),
              React.createElement("button", {
                className: "next-select",
                type: "button",
                "data-action": "select",
                "data-item": String(item.id)
              }, "sel")
            );
          })
        )
      )
    )
  );
}

window.__nextHydErrors = [];
window.__nextRoot = ReactDOM.hydrateRoot(
  document.getElementById("__next"),
  React.createElement(NextApp),
  {
    onRecoverableError: function (err) {
      window.__nextHydErrors.push("rec:" + (err && err.message ? err.message : String(err)));
    },
    onUncaughtError: function (err) {
      window.__nextHydErrors.push("unc:" + (err && err.message ? err.message : String(err)));
    }
  }
);
"#;

fn setup_app(
    url: &str,
    html: &str,
    bundles: &[&str],
) -> Result<EventLoop, Box<dyn std::error::Error>> {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().install_dom()?;
    event_loop.window().set_url_base(url)?;
    event_loop.window().set_fetch_handler(|req: &HostFetchRequest| {
        if req.url == "https://app.example.test/api/items" {
            Ok(HostFetchResponse {
                status: 200,
                status_text: "OK".to_owned(),
                url: req.url.clone(),
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body: br#"{"items":[{"id":10,"name":"delta"},{"id":11,"name":"epsilon"},{"id":12,"name":"zeta"}]}"#.to_vec(),
                redirected: false,
                response_type: None,
            })
        } else if req.url == "https://app.example.test/api/fail" {
            Ok(HostFetchResponse {
                status: 500,
                status_text: "Internal Server Error".to_owned(),
                url: req.url.clone(),
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body: br#"{"error":"boom"}"#.to_vec(),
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
    event_loop.window().set_document_html(html)?;
    for bundle_js in bundles {
        event_loop.window().eval(bundle_js)?;
    }
    Ok(event_loop)
}

fn verify_client_lifecycle(
    event_loop: &mut EventLoop,
    p: &str,
    mount_js: &str,
    detail_route: &str,
    initial_route: &str,
    expected_boom: &str,
) -> TestResult {
    event_loop.window().eval(mount_js)?;
    event_loop.pump(16)?;

    assert_eq!(
        event_loop
            .window()
            .eval(&format!(
                "document.getElementById('{p}-count').textContent + '|' + document.getElementById('{p}-status').textContent + '|' + Array.from(document.querySelectorAll('#{p}-list li span')).map(function (s) {{ return s.textContent; }}).join(',')"
            ))?
            .value,
        "0|idle|alpha,beta"
    );

    // Click handler + keyed reorder preserving node identity.
    event_loop.window().eval(&format!(
        r##"
        window.__fwLi1 = document.querySelector("#{p}-list li[data-id='1']");
        window.__fwLi2 = document.querySelector("#{p}-list li[data-id='2']");
        document.getElementById("{p}-inc").dispatchEvent(new MouseEvent("click", {{ bubbles: true }}));
        document.getElementById("{p}-rev").dispatchEvent(new MouseEvent("click", {{ bubbles: true }}));
        "##
    ))?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval(&format!(
                "document.getElementById('{p}-count').textContent + '|' + (document.querySelector(\"#{p}-list li[data-id='1']\") === window.__fwLi1) + '|' + (document.querySelector(\"#{p}-list li[data-id='2']\") === window.__fwLi2) + '|' + Array.from(document.querySelectorAll('#{p}-list li span')).map(function (s) {{ return s.textContent; }}).join(',')"
            ))?
            .value,
        "1|true|true|beta,alpha"
    );

    // Event delegation on dynamically reconciled list items.
    event_loop.window().eval(&format!(
        r##"document.querySelector("#{p}-list li[data-id='2'] .{p}-select").dispatchEvent(new MouseEvent("click", {{ bubbles: true }}));"##
    ))?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval(&format!(
                "document.getElementById('{p}-delegated').textContent"
            ))?
            .value,
        "select:2"
    );

    // Item delete + async fetch data load + HTTP error handling.
    event_loop.window().eval(&format!(
        r##"document.querySelector("#{p}-list li[data-id='1'] .{p}-del").dispatchEvent(new MouseEvent("click", {{ bubbles: true }}));"##
    ))?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval(&format!(
                "Array.from(document.querySelectorAll('#{p}-list li span')).map(function (s) {{ return s.textContent; }}).join(',')"
            ))?
            .value,
        "beta"
    );

    event_loop.window().eval(&format!(
        "document.getElementById('{p}-fetch-err').dispatchEvent(new MouseEvent('click', {{ bubbles: true }}));"
    ))?;
    event_loop.pump(32)?;
    assert_eq!(
        event_loop
            .window()
            .eval(&format!(
                "document.getElementById('{p}-status').textContent + '|' + document.getElementById('{p}-fetch-error').textContent"
            ))?
            .value,
        "error|HTTP 500"
    );

    event_loop.window().eval(&format!(
        "document.getElementById('{p}-fetch').dispatchEvent(new MouseEvent('click', {{ bubbles: true }}));"
    ))?;
    event_loop.pump(32)?;
    assert_eq!(
        event_loop
            .window()
            .eval(&format!(
                "document.getElementById('{p}-status').textContent + '|' + Array.from(document.querySelectorAll('#{p}-list li span')).map(function (s) {{ return s.textContent; }}).join(',')"
            ))?
            .value,
        "ready|delta,epsilon,zeta"
    );

    // Client-side navigation (pushState + history.back() popstate), error
    // boundary catch & recovery, and form submission.
    verify_nav_boundary_and_form(event_loop, p, detail_route, initial_route, expected_boom)
}

fn verify_nav_boundary_and_form(
    event_loop: &mut EventLoop,
    p: &str,
    detail_route: &str,
    initial_route: &str,
    expected_boom: &str,
) -> TestResult {
    // Client-side navigation (pushState + history.back() popstate).
    event_loop.window().eval(&format!(
        "document.getElementById('{p}-nav-detail').dispatchEvent(new MouseEvent('click', {{ bubbles: true }}));"
    ))?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval(&format!(
                "document.getElementById('{p}-route').textContent + '|' + window.location.pathname"
            ))?
            .value,
        format!("{detail_route}|{detail_route}")
    );
    event_loop.window().eval("window.history.back();")?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval(&format!(
                "document.getElementById('{p}-route').textContent + '|' + window.location.pathname"
            ))?
            .value,
        format!("{initial_route}|{initial_route}")
    );

    // Error boundary catch & recovery.
    event_loop.window().eval(&format!(
        "document.getElementById('{p}-crash').dispatchEvent(new MouseEvent('click', {{ bubbles: true }}));"
    ))?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval(&format!(
                "document.getElementById('{p}-fallback').textContent"
            ))?
            .value,
        expected_boom
    );
    event_loop.window().eval(&format!(
        "document.getElementById('{p}-recover').dispatchEvent(new MouseEvent('click', {{ bubbles: true }}));"
    ))?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval(&format!("document.getElementById('{p}-safe').textContent"))?
            .value,
        "ok"
    );

    // Input synchronization + form submission with preventDefault().
    event_loop.window().eval(&format!(
        r#"
        var input = document.getElementById("{p}-input");
        var desc = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value");
        desc.set.call(input, "omega");
        input.dispatchEvent(new Event("input", {{ bubbles: true }}));
        "#
    ))?;
    event_loop.pump(16)?;
    event_loop.window().eval(&format!(
        r#"
        var ev = new Event("submit", {{ bubbles: true, cancelable: true }});
        document.getElementById("{p}-form").dispatchEvent(ev);
        window.__fwSubmitCanceled = ev.defaultPrevented;
        "#
    ))?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval(&format!(
                "String(window.__fwSubmitCanceled) + '|' + document.getElementById('{p}-submitted').textContent + '|' + Array.from(document.querySelectorAll('#{p}-list li span')).map(function (s) {{ return s.textContent; }}).join(',')"
            ))?
            .value,
        "true|omega|delta,epsilon,zeta,omega"
    );
    Ok(())
}

#[test]
fn react_19_production_hydrate_delegate_navigate_fetch_error_boundary_and_unmount() -> TestResult {
    let mut event_loop = setup_app(
        "https://app.example.test/dashboard",
        "<!doctype html><html><body>
           <div id=\"hydrate-root\"><div><span id=\"hyd-count\">0</span><button id=\"hyd-btn\" type=\"button\">+</button></div></div>
           <div id=\"app-root\"></div>
         </body></html>",
        &[REACT_PROD_JS],
    )?;

    event_loop.window().eval(REACT_HYDRATE_JS)?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval("document.getElementById('hyd-count') === window.__hydBefore")?
            .value,
        "true"
    );
    event_loop.window().eval(
        "document.getElementById('hyd-btn').dispatchEvent(new MouseEvent('click', { bubbles: true }));",
    )?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval("document.getElementById('hyd-count').textContent")?
            .value,
        "1"
    );

    verify_client_lifecycle(
        &mut event_loop,
        "react",
        REACT_CLIENT_JS,
        "/dashboard/detail",
        "/dashboard",
        "react-boom",
    )?;
    assert_eq!(
        event_loop.window().eval("window.__reactCaught")?.value,
        "react-boom"
    );

    // Clean unmount: removes DOM tree and runs useEffect cleanup.
    event_loop
        .window()
        .eval("window.__reactAppRoot.unmount();")?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval(
                "(document.getElementById('react-shell') === null) + '|' + window.__reactCleanups"
            )?
            .value,
        "true|1"
    );
    Ok(())
}

#[test]
fn nextjs_15_production_hydrate_link_router_head_fetch_error_boundary_and_unmount() -> TestResult {
    let mut event_loop = setup_app(
        "https://app.example.test/home",
        r#"<!doctype html><html><head><title data-next-head="">SSR</title></head><body>
           <div id="__next"><div id="next-shell"><h1 id="next-heading">Route:/home</h1><span id="next-status">ssr</span><span id="next-delegated"></span><span id="next-fetch-error"></span><a id="next-link-posts" href="/posts/42">Post 42</a><button id="next-rev" type="button">Reverse</button><button id="next-fetch" type="button">Load</button><button id="next-fetch-err" type="button">Fail</button><button id="next-crash" type="button">Crash</button><span id="next-safe">ok</span><ul id="next-list"><li data-id="1"><span>alpha</span><button class="next-select" type="button" data-action="select" data-item="1">sel</button></li><li data-id="2"><span>beta</span><button class="next-select" type="button" data-action="select" data-item="2">sel</button></li></ul></div></div>
           <script id="__NEXT_DATA__" type="application/json">{"page":"/home","props":{"items":[{"id":1,"name":"alpha"},{"id":2,"name":"beta"}]}}</script>
         </body></html>"#,
        &[REACT_PROD_JS, NEXTJS_CLIENT_JS],
    )?;

    event_loop.window().eval(NEXTJS_APP_JS)?;
    event_loop.pump(16)?;

    // SSR hydration preserves DOM node identity and updates <head> title via Next.js HeadManager.
    assert_eq!(
        event_loop
            .window()
            .eval("JSON.stringify(window.__nextHydErrors) + '|' + (document.getElementById('next-heading') === window.__nextHydTitleBefore) + '|' + document.querySelector('head title').textContent")?
            .value,
        "[]|true|Next:/home"
    );

    // Real Next.js <Link href="/posts/42"> click triggers client-side navigation + History pushState.
    event_loop.window().eval(
        "document.getElementById('next-link-posts').dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));",
    )?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval("document.getElementById('next-heading').textContent + '|' + window.location.pathname + '|' + document.querySelector('head title').textContent")?
            .value,
        "Route:/posts/42|/posts/42|Next:/posts/42"
    );

    // Browser back navigates back via popstate without full page reload.
    event_loop.window().eval("window.history.back();")?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval("document.getElementById('next-heading').textContent + '|' + window.location.pathname")?
            .value,
        "Route:/home|/home"
    );

    verify_nextjs_list_fetch_boundary_and_unmount(&mut event_loop)
}

fn verify_nextjs_list_fetch_boundary_and_unmount(event_loop: &mut EventLoop) -> TestResult {
    // Keyed list reorder preserving node identity + delegated click + async fetch + HTTP error.
    event_loop.window().eval(
        r##"
        window.__nxLi1 = document.querySelector("#next-list li[data-id='1']");
        document.getElementById("next-rev").dispatchEvent(new MouseEvent("click", { bubbles: true }));
        document.querySelector("#next-list li[data-id='2'] .next-select").dispatchEvent(new MouseEvent("click", { bubbles: true }));
        "##,
    )?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval("(document.querySelector(\"#next-list li[data-id='1']\") === window.__nxLi1) + '|' + document.getElementById('next-delegated').textContent")?
            .value,
        "true|select:2"
    );

    event_loop.window().eval(
        "document.getElementById('next-fetch-err').dispatchEvent(new MouseEvent('click', { bubbles: true }));",
    )?;
    event_loop.pump(32)?;
    assert_eq!(
        event_loop
            .window()
            .eval("document.getElementById('next-status').textContent + '|' + document.getElementById('next-fetch-error').textContent")?
            .value,
        "error|HTTP 500"
    );

    event_loop.window().eval(
        "document.getElementById('next-fetch').dispatchEvent(new MouseEvent('click', { bubbles: true }));",
    )?;
    event_loop.pump(32)?;
    assert_eq!(
        event_loop
            .window()
            .eval("document.getElementById('next-status').textContent + '|' + Array.from(document.querySelectorAll('#next-list li span')).map(function (s) { return s.textContent; }).join(',')")?
            .value,
        "ready|delta,epsilon,zeta"
    );

    // ErrorBoundary catch + recovery + clean unmount.
    event_loop.window().eval(
        "document.getElementById('next-crash').dispatchEvent(new MouseEvent('click', { bubbles: true }));",
    )?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval(
                "document.getElementById('next-fallback').textContent + '|' + window.__nextCaught"
            )?
            .value,
        "next-boom|next-boom"
    );
    event_loop.window().eval(
        "document.getElementById('next-recover').dispatchEvent(new MouseEvent('click', { bubbles: true }));",
    )?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval("document.getElementById('next-safe').textContent")?
            .value,
        "ok"
    );

    event_loop.window().eval("window.__nextRoot.unmount();")?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval("(document.getElementById('next-shell') === null) + '|' + window.__nextCleanups")?
            .value,
        "true|1"
    );
    Ok(())
}

#[test]
fn vue_3_production_hydrate_delegate_navigate_fetch_error_captured_and_unmount() -> TestResult {
    let mut event_loop = setup_app(
        "https://app.example.test/vue",
        "<!doctype html><html><body>
           <div id=\"vue-ssr\"><div><span id=\"v-hyd-count\">0</span><button id=\"v-hyd-btn\" type=\"button\">+</button></div></div>
           <div id=\"vue-app\"></div>
         </body></html>",
        &[VUE_PROD_JS],
    )?;

    event_loop.window().eval(VUE_HYDRATE_JS)?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval("document.getElementById('v-hyd-count') === window.__vHydBefore")?
            .value,
        "true"
    );
    event_loop.window().eval(
        "document.getElementById('v-hyd-btn').dispatchEvent(new MouseEvent('click', { bubbles: true }));",
    )?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval("document.getElementById('v-hyd-count').textContent")?
            .value,
        "1"
    );

    verify_client_lifecycle(
        &mut event_loop,
        "vue",
        VUE_CLIENT_JS,
        "/vue/detail",
        "/vue",
        "vue-boom",
    )?;
    assert_eq!(
        event_loop.window().eval("window.__vueCaught")?.value,
        "vue-boom"
    );

    // Clean unmount: removes DOM tree and runs beforeUnmount hook.
    event_loop.window().eval("window.__vueApp.unmount();")?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval("(document.getElementById('vue-shell') === null) + '|' + window.__vueUnmounted")?
            .value,
        "true|1"
    );
    Ok(())
}

#[test]
fn svelte_5_production_hydrate_delegate_navigate_fetch_boundary_and_unmount() -> TestResult {
    let html = format!(
        "<!doctype html><html><body>
           <div id=\"svelte-ssr\">{SVELTE_SSR_HTML}</div>
           <div id=\"svelte-mount\"></div>
         </body></html>"
    );
    let mut event_loop = setup_app("https://app.example.test/svelte", &html, &[SVELTE_APP_JS])?;

    event_loop.window().eval(
        r#"
        window.__svHydRoot = document.getElementById("svelte-root");
        window.__svHydCount = document.getElementById("sv-count");
        window.__svHydInstance = SvelteFixture.hydrate(SvelteFixture.App, {
          target: document.getElementById("svelte-ssr"),
          props: {
            initialItems: [{ id: 1, name: "alpha" }, { id: 2, name: "beta" }],
            initialStatus: "ssr",
            initialRoute: "/svelte"
          }
        });
        "#,
    )?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval(
                "(document.getElementById('svelte-root') === window.__svHydRoot) + '|' + (document.getElementById('sv-count') === window.__svHydCount) + '|' + document.getElementById('sv-status').textContent"
            )?
            .value,
        "true|true|ssr"
    );
    event_loop.window().eval(
        "document.getElementById('sv-inc').dispatchEvent(new MouseEvent('click', { bubbles: true }));",
    )?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval("document.getElementById('sv-count').textContent")?
            .value,
        "1"
    );

    verify_client_lifecycle(
        &mut event_loop,
        "sv",
        r#"
        SvelteFixture.unmount(window.__svHydInstance);
        document.getElementById("svelte-ssr").innerHTML = "";
        window.__svCleanups = 0;
        window.__svInstance = SvelteFixture.mount(SvelteFixture.App, {
          target: document.getElementById("svelte-mount"),
          props: {
            initialItems: [{ id: 1, name: "alpha" }, { id: 2, name: "beta" }],
            initialStatus: "idle",
            initialRoute: "/svelte",
            onCleanup: function () { window.__svCleanups += 1; }
          }
        });
        "#,
        "/svelte/detail",
        "/svelte",
        "svelte-boom",
    )?;

    // Clean unmount: removes DOM tree and runs $effect teardown.
    event_loop
        .window()
        .eval("SvelteFixture.unmount(window.__svInstance);")?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop
            .window()
            .eval("(document.getElementById('svelte-root') === null) + '|' + window.__svCleanups")?
            .value,
        "true|1"
    );
    Ok(())
}
