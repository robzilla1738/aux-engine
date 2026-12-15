//! Real pinned production framework integration tests (React 19, Vue 3, Svelte 5).
//!
//! Each test loads an unmodified/bundled MIT production build from
//! `tests/fixtures/` inside a real [`EventLoop`] + [`WindowProxy`] DOM host and
//! exercises:
//! - Initial client mount and render
//! - SSR hydration with DOM node identity preservation
//! - Event handlers (`click`, `input`, `submit`) and reactive state updates
//! - Keyed list reconciliation (append, reorder, remove preserving node identity)
//! - Async `fetch()` data loading and UI state settling
//! - Form submission with `preventDefault()` and input state synchronization

use ae_runtime::{EventLoop, HostFetchRequest, HostFetchResponse};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const REACT_PROD_JS: &str = include_str!("fixtures/react.prod.min.js");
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
ReactDOM.hydrateRoot(document.getElementById("hydrate-root"), React.createElement(HydrateCounter));
"#;

const REACT_CLIENT_JS: &str = r#"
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
  var draftState = React.useState("");
  var draft = draftState[0];
  var setDraft = draftState[1];
  var submittedState = React.useState("");
  var submitted = submittedState[0];
  var setSubmitted = submittedState[1];

  function onLoad() {
    setStatus("loading");
    fetch("/api/items")
      .then(function (r) { return r.json(); })
      .then(function (d) {
        setItems(d.items);
        setStatus("ready");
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

  return React.createElement(
    "div",
    { id: "react-shell" },
    React.createElement("span", { id: "react-count" }, String(count)),
    React.createElement("span", { id: "react-status" }, status),
    React.createElement("span", { id: "react-submitted" }, submitted),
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
      onClick: onLoad
    }, "Load"),
    React.createElement(
      "ul",
      { id: "react-list" },
      items.map(function (item) {
        return React.createElement(
          "li",
          { key: item.id, "data-id": String(item.id) },
          React.createElement("span", null, item.name),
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
ReactDOM.createRoot(document.getElementById("app-root")).render(React.createElement(App));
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
Vue.createApp({
  template: '\
    <div id="vue-shell">\
      <span id="vue-count">{{ count }}</span>\
      <span id="vue-status">{{ status }}</span>\
      <span id="vue-submitted">{{ submitted }}</span>\
      <button id="vue-inc" type="button" @click="count += 1">Inc</button>\
      <button id="vue-rev" type="button" @click="items = items.slice().reverse()">Reverse</button>\
      <button id="vue-fetch" type="button" @click="loadRemote">Load</button>\
      <ul id="vue-list">\
        <li v-for="item in items" :key="item.id" :data-id="item.id">\
          <span>{{ item.name }}</span>\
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
      submitted: "",
      draft: "",
      items: [{ id: 1, name: "alpha" }, { id: 2, name: "beta" }]
    };
  },
  methods: {
    removeItem: function (id) {
      this.items = this.items.filter(function (x) { return x.id !== id; });
    },
    loadRemote: function () {
      var self = this;
      self.status = "loading";
      fetch("/api/items")
        .then(function (r) { return r.json(); })
        .then(function (d) {
          self.items = d.items;
          self.status = "ready";
        });
    },
    onSubmit: function () {
      var text = this.draft.trim();
      if (text) {
        this.items = this.items.concat([{ id: 99, name: text }]);
        this.submitted = text;
        this.draft = "";
      }
    }
  }
}).mount("#vue-app");
"##;

fn setup_app(
    url: &str,
    html: &str,
    bundle_js: &str,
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
            })
        } else {
            Ok(HostFetchResponse {
                status: 404,
                status_text: "Not Found".to_owned(),
                url: req.url.clone(),
                headers: Vec::new(),
                body: b"{}".to_vec(),
                redirected: false,
            })
        }
    });
    event_loop.window().set_document_html(html)?;
    event_loop.window().eval(bundle_js)?;
    Ok(event_loop)
}

fn verify_client_lifecycle(event_loop: &mut EventLoop, p: &str, mount_js: &str) -> TestResult {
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

    // Item delete + async fetch data load.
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
fn react_19_production_mount_hydrate_events_reconcile_fetch_and_form() -> TestResult {
    let mut event_loop = setup_app(
        "https://app.example.test/dashboard",
        "<!doctype html><html><body>
           <div id=\"hydrate-root\"><div><span id=\"hyd-count\">0</span><button id=\"hyd-btn\" type=\"button\">+</button></div></div>
           <div id=\"app-root\"></div>
         </body></html>",
        REACT_PROD_JS,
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

    verify_client_lifecycle(&mut event_loop, "react", REACT_CLIENT_JS)
}

#[test]
fn vue_3_production_mount_hydrate_events_reconcile_fetch_and_form() -> TestResult {
    let mut event_loop = setup_app(
        "https://app.example.test/vue",
        "<!doctype html><html><body>
           <div id=\"vue-ssr\"><div><span id=\"v-hyd-count\">0</span><button id=\"v-hyd-btn\" type=\"button\">+</button></div></div>
           <div id=\"vue-app\"></div>
         </body></html>",
        VUE_PROD_JS,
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

    verify_client_lifecycle(&mut event_loop, "vue", VUE_CLIENT_JS)
}

#[test]
fn svelte_5_production_mount_hydrate_events_reconcile_fetch_and_form() -> TestResult {
    let html = format!(
        "<!doctype html><html><body>
           <div id=\"svelte-ssr\">{SVELTE_SSR_HTML}</div>
           <div id=\"svelte-mount\"></div>
         </body></html>"
    );
    let mut event_loop = setup_app("https://app.example.test/svelte", &html, SVELTE_APP_JS)?;

    event_loop.window().eval(
        r#"
        window.__svHydRoot = document.getElementById("svelte-root");
        window.__svHydCount = document.getElementById("sv-count");
        SvelteFixture.hydrate(SvelteFixture.App, {
          target: document.getElementById("svelte-ssr"),
          props: {
            initialItems: [{ id: 1, name: "alpha" }, { id: 2, name: "beta" }],
            initialStatus: "ssr"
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
        document.getElementById("svelte-ssr").innerHTML = "";
        SvelteFixture.mount(SvelteFixture.App, {
          target: document.getElementById("svelte-mount"),
          props: {
            initialItems: [{ id: 1, name: "alpha" }, { id: 2, name: "beta" }],
            initialStatus: "idle"
          }
        });
        "#,
    )
}
