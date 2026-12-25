#![allow(clippy::too_many_lines)]
use super::tests_dom::array_at;

use super::{Json, Session, json};
use ae_a11y::{Attribute, Snapshot, SnapshotNode};

fn element(id: u32, parent: Option<u32>, local_name: &str, text_value: &str) -> Vec<SnapshotNode> {
    let mut nodes = vec![SnapshotNode {
        id,
        parent,
        local_name: local_name.to_owned(),
        attributes: vec![Attribute {
            name: "id".to_owned(),
            value: "go".to_owned(),
        }],
        text: String::new(),
    }];
    if !text_value.is_empty() {
        nodes.push(SnapshotNode {
            id: id + 1,
            parent: Some(id),
            local_name: "#text".to_owned(),
            attributes: Vec::new(),
            text: text_value.to_owned(),
        });
    }
    nodes
}

pub(super) fn session() -> Result<Session, String> {
    let snapshot =
        Snapshot::new(element(1, None, "button", "Go")).map_err(|error| error.to_string())?;
    Session::new(snapshot).map_err(|error| error.to_string())
}

pub(super) fn parsed(message: &str) -> Result<Json, String> {
    json::parse(message).map_err(|error| error.to_string())
}

pub(super) fn number_at(value: &Json, path: &[&str]) -> Result<String, String> {
    let mut cursor = value;
    for key in path {
        cursor = cursor.field(key).ok_or_else(|| format!("missing {key}"))?;
    }
    match cursor {
        Json::Number(token) => Ok(token.clone()),
        other => Err(format!("expected a number, got {other:?}")),
    }
}

pub(super) fn string_at<'value>(value: &'value Json, path: &[&str]) -> Result<&'value str, String> {
    let mut cursor = value;
    for key in path {
        cursor = cursor.field(key).ok_or_else(|| format!("missing {key}"))?;
    }
    cursor
        .as_str()
        .ok_or_else(|| format!("expected a string at {path:?}"))
}

pub(super) fn contains_string(value: &Json, needle: &str) -> bool {
    match value {
        Json::String(text) => text == needle,
        Json::Array(items) => items.iter().any(|item| contains_string(item, needle)),
        Json::Object(fields) => fields.iter().any(|(_, item)| contains_string(item, needle)),
        Json::Null | Json::Bool(_) | Json::Number(_) => false,
    }
}

#[test]
fn version_document_and_unknown_commands() -> Result<(), String> {
    let mut session = session()?;
    let version = parsed(&session.cdp(r#"{"id":8,"method":"Browser.getVersion"}"#))?;
    assert_eq!(
        string_at(&version, &["result", "product"])?,
        "Aux Engine/0.1.0"
    );
    assert_eq!(string_at(&version, &["result", "jsVersion"])?, "ae-js-vm");
    assert_eq!(number_at(&version, &["id"])?, "8");

    let document = parsed(&session.cdp(r#"{"id":9,"method":"DOM.getDocument"}"#))?;
    let root = document
        .field("result")
        .and_then(|result| result.field("root"))
        .ok_or("missing document root")?;
    assert!(contains_string(root, "BUTTON"));
    assert!(contains_string(root, "Go"));
    assert_eq!(string_at(root, &["nodeName"])?, "#document");

    let unknown = parsed(
        &session.cdp(r#"{"id":6,"method":"Emulation.experimentalNotACommand","params":{}}"#),
    )?;
    assert_eq!(number_at(&unknown, &["error", "code"])?, "-32601");

    let broken = parsed(&session.cdp("{"))?;
    assert_eq!(number_at(&broken, &["error", "code"])?, "-32700");

    let missing = parsed(&session.cdp(r#"{"id":10,"method":"Runtime.evaluate","params":{}}"#))?;
    assert_eq!(number_at(&missing, &["error", "code"])?, "-32602");

    let bidi_unknown =
        parsed(&session.bidi(r#"{"id":7,"method":"browsingContext.doesNotExist","params":{}}"#))?;
    assert_eq!(string_at(&bidi_unknown, &["type"])?, "error");
    assert_eq!(string_at(&bidi_unknown, &["error"])?, "unknown command");

    let mut deep = String::new();
    for _ in 0..70 {
        deep.push('[');
    }
    deep.push('1');
    for _ in 0..70 {
        deep.push(']');
    }
    let nested = parsed(&session.cdp(&deep))?;
    assert_eq!(number_at(&nested, &["error", "code"])?, "-32700");
    Ok(())
}

#[test]
fn cdp_and_bidi_evaluate_the_same_value() -> Result<(), String> {
    let mut session = session()?;
    let cdp = parsed(
        &session.cdp(r#"{"id":1,"method":"Runtime.evaluate","params":{"expression":"1+2*3"}}"#),
    )?;
    let bidi = parsed(
        &session.bidi(r#"{"id":2,"method":"script.evaluate","params":{"expression":"1+2*3"}}"#),
    )?;
    assert_eq!(number_at(&cdp, &["result", "result", "value"])?, "7");
    assert_eq!(string_at(&cdp, &["result", "result", "type"])?, "number");
    assert_eq!(number_at(&bidi, &["result", "value"])?, "7");
    assert_eq!(string_at(&bidi, &["result", "type"])?, "number");
    assert_eq!(session.evaluate_value("1+2*3")?, "7");
    assert_eq!(session.evaluate_value("'hi'")?, "hi");
    assert!(
        session
            .evaluate_value("missingGlobal")
            .is_err_and(|message| message.contains("ReferenceError"))
    );

    let assigned = session
        .cdp(r#"{"id":3,"method":"Runtime.evaluate","params":{"expression":"let answer = 40"}}"#);
    assert!(assigned.contains("\"id\":3"));
    let cdp_later = parsed(
        &session
            .cdp(r#"{"id":4,"method":"Runtime.evaluate","params":{"expression":"answer + 2"}}"#),
    )?;
    let bidi_later = parsed(
        &session
            .bidi(r#"{"id":5,"method":"script.evaluate","params":{"expression":"answer + 2"}}"#),
    )?;
    let value = number_at(&cdp_later, &["result", "result", "value"])?;
    assert_eq!(value, "42");
    assert_eq!(number_at(&bidi_later, &["result", "value"])?, value);

    let text = parsed(
        &session.cdp(r#"{"id":11,"method":"Runtime.evaluate","params":{"expression":"'hi'"}}"#),
    )?;
    let bidi_text = parsed(
        &session.bidi(r#"{"id":12,"method":"script.evaluate","params":{"expression":"'hi'"}}"#),
    )?;
    assert_eq!(string_at(&text, &["result", "result", "value"])?, "hi");
    assert_eq!(string_at(&bidi_text, &["result", "value"])?, "hi");

    let thrown = parsed(
        &session.cdp(r#"{"id":13,"method":"Runtime.evaluate","params":{"expression":"nope"}}"#),
    )?;
    let details = string_at(&thrown, &["result", "exceptionDetails", "text"])?;
    assert!(details.contains("ReferenceError"), "{details}");
    assert!(thrown.field("error").is_none());
    Ok(())
}

#[test]
fn cdp_domain_shapes_and_events() -> Result<(), String> {
    let mut session = session()?;
    let runtime = parsed(&session.cdp(r#"{"id":1,"method":"Runtime.enable"}"#))?;
    assert_eq!(runtime.field("result"), Some(&Json::Object(Vec::new())));
    let events = session.take_events();
    assert_eq!(events.len(), 1, "Runtime.enable emits one context event");
    let context = parsed(&events[0])?;
    assert_eq!(
        string_at(&context, &["method"])?,
        "Runtime.executionContextCreated"
    );
    assert!(context.field("id").is_none(), "events carry no JSON-RPC id");
    assert_eq!(number_at(&context, &["params", "context", "id"])?, "1");
    assert!(contains_string(&context, "aux-frame-1"));

    let page = parsed(&session.cdp(r#"{"id":2,"method":"Page.enable"}"#))?;
    assert!(page.field("error").is_none());
    let navigation =
        parsed(&session.cdp(
            r#"{"id":3,"method":"Page.navigate","params":{"url":"https://example.test/app"}}"#,
        ))?;
    assert_eq!(
        string_at(&navigation, &["result", "frameId"])?,
        "aux-frame-1"
    );
    assert_eq!(
        string_at(&navigation, &["result", "loaderId"])?,
        "aux-loader-1"
    );
    let events = session.take_events();
    let methods: Vec<String> = events
        .iter()
        .map(|event| {
            parsed(event).and_then(|value| string_at(&value, &["method"]).map(str::to_owned))
        })
        .collect::<Result<_, _>>()?;
    assert_eq!(
        &methods[..4],
        [
            "Page.frameStartedLoading",
            "Page.frameNavigated",
            "Page.lifecycleEvent",
            "Page.lifecycleEvent"
        ]
    );
    assert_eq!(methods[4], "Page.domContentEventFired");
    assert_eq!(methods[5], "Page.loadEventFired");
    assert!(contains_string(
        &parsed(&events[1])?,
        "https://example.test/app"
    ));

    let history = parsed(&session.cdp(r#"{"id":4,"method":"Page.getNavigationHistory"}"#))?;
    let entries = array_at(&history, &["result", "entries"])?;
    assert_eq!(
        string_at(entries.last().ok_or("missing history entry")?, &["url"])?,
        "https://example.test/app"
    );
    let tree = parsed(&session.cdp(r#"{"id":5,"method":"Page.getFrameTree"}"#))?;
    assert_eq!(
        string_at(&tree, &["result", "frameTree", "frame", "id"])?,
        "aux-frame-1"
    );
    let metrics = parsed(&session.cdp(r#"{"id":6,"method":"Page.getLayoutMetrics"}"#))?;
    assert_eq!(
        number_at(&metrics, &["result", "layoutViewport", "clientWidth"])?,
        "800"
    );
    let screenshot = parsed(&session.cdp(r#"{"id":7,"method":"Page.captureScreenshot"}"#))?;
    assert_eq!(number_at(&screenshot, &["error", "code"])?, "-32000");

    let script = parsed(&session.cdp(
            r#"{"id":8,"method":"Page.addScriptToEvaluateOnNewDocument","params":{"source":"window.__preload=1"}}"#,
        ))?;
    assert_eq!(string_at(&script, &["result", "identifier"])?, "script-1");
    let removed = parsed(&session.cdp(
            r#"{"id":9,"method":"Page.removeScriptToEvaluateOnNewDocument","params":{"identifier":"script-1"}}"#,
        ))?;
    assert!(removed.field("error").is_none());

    let missing_url = parsed(&session.cdp(r#"{"id":10,"method":"Page.navigate","params":{}}"#))?;
    assert_eq!(number_at(&missing_url, &["error", "code"])?, "-32602");
    assert_eq!(
        string_at(&missing_url, &["error", "message"])?,
        "Page.navigate requires params.url"
    );
    Ok(())
}

#[test]
fn cdp_runtime_target_and_input_protocol() -> Result<(), String> {
    let mut session = session()?;
    let called = parsed(&session.cdp(
            r#"{"id":1,"method":"Runtime.callFunctionOn","params":{"functionDeclaration":"function(a,b){return a+b;}","arguments":[{"value":2},{"value":3}]}}"#,
        ))?;
    assert_eq!(number_at(&called, &["result", "result", "value"])?, "5");
    let missing_fn =
        parsed(&session.cdp(r#"{"id":2,"method":"Runtime.callFunctionOn","params":{}}"#))?;
    assert_eq!(number_at(&missing_fn, &["error", "code"])?, "-32602");

    let props = parsed(
        &session.cdp(r#"{"id":3,"method":"Runtime.getProperties","params":{"objectId":"node-1"}}"#),
    )?;
    assert_eq!(number_at(&props, &["error", "code"])?, "-32000");
    let lexical = parsed(&session.cdp(r#"{"id":4,"method":"Runtime.globalLexicalScopeNames"}"#))?;
    assert_eq!(number_at(&lexical, &["error", "code"])?, "-32000");

    let compiled = parsed(&session.cdp(
        r#"{"id":5,"method":"Runtime.compileScript","params":{"expression":"6*7","sourceURL":""}}"#,
    ))?;
    assert_eq!(string_at(&compiled, &["result", "scriptId"])?, "script-1");
    let ran = parsed(
        &session.cdp(r#"{"id":6,"method":"Runtime.runScript","params":{"scriptId":"script-1"}}"#),
    )?;
    assert_eq!(number_at(&ran, &["result", "result", "value"])?, "42");
    let unknown_script = parsed(
        &session.cdp(r#"{"id":7,"method":"Runtime.runScript","params":{"scriptId":"missing"}}"#),
    )?;
    assert_eq!(number_at(&unknown_script, &["error", "code"])?, "-32000");

    let discover = parsed(
        &session.cdp(r#"{"id":8,"method":"Target.setDiscoverTargets","params":{"discover":true}}"#),
    )?;
    assert!(discover.field("error").is_none());
    let auto_attach = parsed(&session.cdp(
            r#"{"id":9,"method":"Target.setAutoAttach","params":{"autoAttach":true,"waitForDebuggerOnStart":false,"flatten":true}}"#,
        ))?;
    assert!(auto_attach.field("error").is_none());
    let events = session.take_events();
    assert_eq!(events.len(), 2);
    assert_eq!(
        string_at(&parsed(&events[0])?, &["method"])?,
        "Target.targetCreated"
    );
    assert_eq!(
        string_at(&parsed(&events[1])?, &["method"])?,
        "Target.attachedToTarget"
    );
    let targets = parsed(&session.cdp(r#"{"id":10,"method":"Target.getTargets"}"#))?;
    let infos = array_at(&targets, &["result", "targetInfos"])?;
    assert_eq!(string_at(&infos[0], &["targetId"])?, "aux-target-1");
    let attached = parsed(&session.cdp(
            r#"{"id":11,"method":"Target.attachToTarget","params":{"targetId":"aux-target-1","flatten":true}}"#,
        ))?;
    assert_eq!(
        string_at(&attached, &["result", "sessionId"])?,
        "aux-session-2"
    );
    let missing_target = parsed(
        &session.cdp(r#"{"id":12,"method":"Target.attachToTarget","params":{"flatten":true}}"#),
    )?;
    assert_eq!(number_at(&missing_target, &["error", "code"])?, "-32602");
    let unknown_target = parsed(&session.cdp(
            r#"{"id":120,"method":"Target.attachToTarget","params":{"targetId":"missing","flatten":true}}"#,
        ))?;
    assert_eq!(number_at(&unknown_target, &["error", "code"])?, "-32000");
    let prior_events = session.take_events();
    assert_eq!(prior_events.len(), 1);
    assert_eq!(
        string_at(&parsed(&prior_events[0])?, &["method"])?,
        "Target.attachedToTarget"
    );
    let debugger_on = parsed(&session.cdp(r#"{"id":121,"method":"Debugger.enable"}"#))?;
    assert!(debugger_on.field("error").is_none());
    let parsed_events = session.take_events();
    assert_eq!(
        parsed_events.len(),
        1,
        "Debugger.enable reports the real compiled script-1"
    );
    assert_eq!(
        string_at(&parsed(&parsed_events[0])?, &["params", "scriptId"])?,
        "script-1"
    );
    let mut fresh = self::session()?;
    let fresh_dbg = parsed(&fresh.cdp(r#"{"id":1,"method":"Debugger.enable"}"#))?;
    assert!(fresh_dbg.field("error").is_none());
    assert!(
        fresh.take_events().is_empty(),
        "Debugger.enable must not fabricate scriptParsed events when no scripts exist"
    );
    let bad_session = parsed(&session.cdp(
            r#"{"id":122,"sessionId":"missing-session","method":"Runtime.evaluate","params":{"expression":"1"}}"#,
        ))?;
    assert_eq!(number_at(&bad_session, &["error", "code"])?, "-32001");
    let flat_eval = parsed(&session.cdp(&format!(
            r#"{{"id":123,"sessionId":"{}","method":"Runtime.evaluate","params":{{"expression":"2+2"}}}}"#,
            string_at(&attached, &["result", "sessionId"])?
        )))?;
    assert_eq!(
        string_at(&flat_eval, &["sessionId"])?,
        string_at(&attached, &["result", "sessionId"])?
    );
    assert_eq!(number_at(&flat_eval, &["result", "result", "value"])?, "4");

    let mouse = parsed(&session.cdp(
            r#"{"id":13,"method":"Input.dispatchMouseEvent","params":{"type":"mousePressed","x":4,"y":5,"button":"left","clickCount":1}}"#,
        ))?;
    assert_eq!(number_at(&mouse, &["error", "code"])?, "-32000");
    let key = parsed(&session.cdp(
            r#"{"id":15,"method":"Input.dispatchKeyEvent","params":{"type":"keyDown","key":"Enter","code":"Enter","windowsVirtualKeyCode":13}}"#,
        ))?;
    assert_eq!(number_at(&key, &["error", "code"])?, "-32000");
    let text =
        parsed(&session.cdp(r#"{"id":16,"method":"Input.insertText","params":{"text":"hello"}}"#))?;
    assert_eq!(number_at(&text, &["error", "code"])?, "-32000");
    Ok(())
}

#[test]
fn cdp_dom_extensions_and_network_shapes() -> Result<(), String> {
    let mut session = session()?;
    let attributes =
        parsed(&session.cdp(r#"{"id":1,"method":"DOM.getAttributes","params":{"nodeId":1}}"#))?;
    assert_eq!(
        array_at(&attributes, &["result", "attributes"])?,
        [Json::String("id".to_owned()), Json::String("go".to_owned())]
    );
    let described =
        parsed(&session.cdp(r#"{"id":2,"method":"DOM.describeNode","params":{"nodeId":1}}"#))?;
    assert_eq!(
        string_at(&described, &["result", "node", "nodeName"])?,
        "BUTTON"
    );
    let pushed = parsed(&session.cdp(
            r#"{"id":3,"method":"DOM.pushNodesByBackendIdsToFrontend","params":{"backendNodeIds":[1,2]}}"#,
        ))?;
    let ids = array_at(&pushed, &["result", "nodeIds"])?;
    assert_eq!(ids.len(), 2);
    let missing_pushed = parsed(&session.cdp(
            r#"{"id":30,"method":"DOM.pushNodesByBackendIdsToFrontend","params":{"backendNodeIds":[999]}}"#,
        ))?;
    assert_eq!(number_at(&missing_pushed, &["error", "code"])?, "-32000");
    let focus = parsed(&session.cdp(r#"{"id":31,"method":"DOM.focus","params":{"nodeId":1}}"#))?;
    assert_eq!(number_at(&focus, &["error", "code"])?, "-32000");
    let missing_ids = parsed(
        &session.cdp(r#"{"id":4,"method":"DOM.pushNodesByBackendIdsToFrontend","params":{}}"#),
    )?;
    assert_eq!(number_at(&missing_ids, &["error", "code"])?, "-32602");

    let search =
        parsed(&session.cdp(r#"{"id":5,"method":"DOM.performSearch","params":{"query":"Go"}}"#))?;
    let search_id = string_at(&search, &["result", "searchId"])?.to_owned();
    assert_eq!(number_at(&search, &["result", "resultCount"])?, "2");
    let results = parsed(&session.cdp(&format!(
            r#"{{"id":6,"method":"DOM.getSearchResults","params":{{"searchId":"{search_id}","fromIndex":0,"toIndex":2}}}}"#
        )))?;
    assert_eq!(array_at(&results, &["result", "nodeIds"])?.len(), 2);
    let discarded = parsed(&session.cdp(&format!(
        r#"{{"id":7,"method":"DOM.discardSearchResults","params":{{"searchId":"{search_id}"}}}}"#
    )))?;
    assert!(discarded.field("error").is_none());
    let stale = parsed(&session.cdp(&format!(
            r#"{{"id":8,"method":"DOM.getSearchResults","params":{{"searchId":"{search_id}","fromIndex":0,"toIndex":1}}}}"#
        )))?;
    assert_eq!(number_at(&stale, &["error", "code"])?, "-32000");

    let resolved =
        parsed(&session.cdp(r#"{"id":9,"method":"DOM.resolveNode","params":{"nodeId":1}}"#))?;
    assert_eq!(
        string_at(&resolved, &["result", "object", "objectId"])?,
        "node-1"
    );
    let missing_node =
        parsed(&session.cdp(r#"{"id":10,"method":"DOM.resolveNode","params":{"nodeId":99}}"#))?;
    assert_eq!(number_at(&missing_node, &["error", "code"])?, "-32000");
    let box_model =
        parsed(&session.cdp(r#"{"id":11,"method":"DOM.getBoxModel","params":{"nodeId":1}}"#))?;
    assert_eq!(number_at(&box_model, &["error", "code"])?, "-32000");
    assert!(string_at(&box_model, &["error", "message"])?.contains("layout geometry"));
    let unsupported = parsed(&session.cdp(
        r#"{"id":12,"method":"DOM.setOuterHTML","params":{"nodeId":1,"outerHTML":"<p>x</p>"}}"#,
    ))?;
    assert_eq!(number_at(&unsupported, &["error", "code"])?, "-32000");

    let network = parsed(
        &session.cdp(r#"{"id":13,"method":"Network.enable","params":{"maxTotalBufferSize":1000}}"#),
    )?;
    assert!(network.field("error").is_none());
    let cache =
        parsed(&session.cdp(
            r#"{"id":14,"method":"Network.setCacheDisabled","params":{"cacheDisabled":true}}"#,
        ))?;
    // Real since DEV-01: this session keeps no HTTP cache, so either value of
    // `cacheDisabled` already describes the live behaviour.
    assert!(cache.field("error").is_none());
    let cookies = parsed(&session.cdp(
        r#"{"id":16,"method":"Network.getCookies","params":{"urls":["https://example.test"]}}"#,
    ))?;
    assert_eq!(number_at(&cookies, &["error", "code"])?, "-32000");
    let body =
        parsed(&session.cdp(
            r#"{"id":17,"method":"Network.getResponseBody","params":{"requestId":"missing"}}"#,
        ))?;
    assert_eq!(number_at(&body, &["error", "code"])?, "-32000");
    Ok(())
}

#[test]
fn cdp_accessibility_tree_shapes() -> Result<(), String> {
    let mut session = session()?;
    let enabled = parsed(&session.cdp(r#"{"id":1,"method":"Accessibility.enable"}"#))?;
    assert!(enabled.field("error").is_none());
    let full = parsed(&session.cdp(r#"{"id":2,"method":"Accessibility.getFullAXTree"}"#))?;
    let nodes = array_at(&full, &["result", "nodes"])?;
    assert_eq!(nodes.len(), 1);
    let node = &nodes[0];
    assert_eq!(number_at(node, &["backendDOMNodeId"])?, "1");
    assert_eq!(string_at(node, &["role", "value"])?, "button");
    assert_eq!(string_at(node, &["name", "value"])?, "Go");
    assert_eq!(string_at(node, &["nodeId"])?, "ax-1");
    assert_eq!(node.field("ignored"), Some(&Json::Bool(false)));
    let partial = parsed(&session.cdp(
            r#"{"id":3,"method":"Accessibility.getPartialAXTree","params":{"backendNodeId":1,"fetchRelatives":true}}"#,
        ))?;
    assert_eq!(array_at(&partial, &["result", "nodes"])?.len(), 1);
    let root = parsed(&session.cdp(r#"{"id":4,"method":"Accessibility.getRootAXNode"}"#))?;
    assert_eq!(
        string_at(&root, &["result", "node", "role", "value"])?,
        "button"
    );
    let query = parsed(&session.cdp(
            r#"{"id":5,"method":"Accessibility.queryAXTree","params":{"role":"button","accessibleName":"go"}}"#,
        ))?;
    assert_eq!(array_at(&query, &["result", "nodes"])?.len(), 1);
    let no_match = parsed(
        &session.cdp(r#"{"id":6,"method":"Accessibility.queryAXTree","params":{"role":"link"}}"#),
    )?;
    assert_eq!(array_at(&no_match, &["result", "nodes"])?.len(), 0);
    let missing =
        parsed(&session.cdp(r#"{"id":7,"method":"Accessibility.getPartialAXTree","params":{}}"#))?;
    assert_eq!(number_at(&missing, &["error", "code"])?, "-32602");
    let missing_child_id =
        parsed(&session.cdp(r#"{"id":8,"method":"Accessibility.getChildAXNodes","params":{}}"#))?;
    assert_eq!(number_at(&missing_child_id, &["error", "code"])?, "-32602");
    let children = parsed(
        &session
            .cdp(r#"{"id":9,"method":"Accessibility.getChildAXNodes","params":{"nodeId":"ax-1"}}"#),
    )?;
    assert_eq!(array_at(&children, &["result", "nodes"])?.len(), 0);
    Ok(())
}

#[test]
fn bidi_session_browsing_context_and_script_protocol() -> Result<(), String> {
    let mut session = session()?;
    let status = parsed(&session.bidi(r#"{"id":1,"method":"session.status","params":{}}"#))?;
    assert_eq!(string_at(&status, &["type"])?, "success");
    assert_eq!(
        status.field("result").and_then(|r| r.field("ready")),
        Some(&Json::Bool(true))
    );
    let new =
        parsed(&session.bidi(r#"{"id":2,"method":"session.new","params":{"capabilities":{}}}"#))?;
    assert_eq!(
        string_at(&new, &["result", "capabilities", "browserName"])?,
        "aux-engine"
    );
    assert_eq!(
        string_at(&new, &["result", "sessionId"])?,
        "aux-bidi-session-1"
    );

    let subscribe = parsed(&session.bidi(
            r#"{"id":3,"method":"session.subscribe","params":{"events":["browsingContext.navigationStarted","browsingContext.domContentLoaded","browsingContext.load"]}}"#,
        ))?;
    let subscription = string_at(&subscribe, &["result", "subscription"])?.to_owned();
    assert!(subscription.starts_with("sub-"), "{subscription}");
    let navigate = parsed(&session.bidi(
            r#"{"id":4,"method":"browsingContext.navigate","params":{"context":"aux-context-1","url":"https://example.test/page","wait":"complete"}}"#,
        ))?;
    assert_eq!(string_at(&navigate, &["result", "navigation"])?, "nav-1");
    assert_eq!(
        string_at(&navigate, &["result", "url"])?,
        "https://example.test/page"
    );
    let events = session.take_bidi_events();
    assert_eq!(events.len(), 3);
    let methods: Vec<String> = events
        .iter()
        .map(|event| {
            parsed(event).and_then(|value| {
                assert_eq!(string_at(&value, &["type"])?, "event");
                string_at(&value, &["method"]).map(str::to_owned)
            })
        })
        .collect::<Result<_, _>>()?;
    assert_eq!(
        methods,
        [
            "browsingContext.navigationStarted",
            "browsingContext.domContentLoaded",
            "browsingContext.load"
        ]
    );
    assert!(contains_string(&parsed(&events[0])?, "nav-1"));

    let tree = parsed(&session.bidi(r#"{"id":5,"method":"browsingContext.getTree","params":{}}"#))?;
    let contexts = array_at(&tree, &["result", "contexts"])?;
    assert_eq!(string_at(&contexts[0], &["context"])?, "aux-context-1");
    assert_eq!(
        string_at(&contexts[0], &["url"])?,
        "https://example.test/page"
    );
    let back =
        parsed(&session.bidi(
            r#"{"id":6,"method":"browsingContext.back","params":{"context":"aux-context-1"}}"#,
        ))?;
    assert_eq!(string_at(&back, &["result", "url"])?, "about:blank");
    let forward = parsed(&session.bidi(
        r#"{"id":7,"method":"browsingContext.forward","params":{"context":"aux-context-1"}}"#,
    ))?;
    assert_eq!(
        string_at(&forward, &["result", "url"])?,
        "https://example.test/page"
    );

    let source = parsed(&session.bidi(
            r#"{"id":8,"method":"script.evaluate","params":{"expression":{"type":"string","value":"2+3"}}}"#,
        ))?;
    assert_eq!(number_at(&source, &["result", "value"])?, "5");
    let call = parsed(&session.bidi(
            r#"{"id":9,"method":"script.callFunction","params":{"functionDeclaration":"function(a,b){return a*b;}","arguments":[{"type":"number","value":6},{"type":"number","value":7}]}}"#,
        ))?;
    assert_eq!(number_at(&call, &["result", "value"])?, "42");
    let realms = parsed(&session.bidi(r#"{"id":10,"method":"script.getRealms","params":{}}"#))?;
    assert_eq!(array_at(&realms, &["result", "realms"])?.len(), 1);

    let bad_eval = parsed(&session.bidi(r#"{"id":11,"method":"script.evaluate","params":{}}"#))?;
    assert_eq!(string_at(&bad_eval, &["type"])?, "error");
    assert_eq!(string_at(&bad_eval, &["error"])?, "invalid argument");
    let bad_navigate =
        parsed(&session.bidi(r#"{"id":12,"method":"browsingContext.navigate","params":{}}"#))?;
    assert_eq!(string_at(&bad_navigate, &["error"])?, "invalid argument");
    let bad_viewport = parsed(&session.bidi(
            r#"{"id":13,"method":"browsingContext.setViewport","params":{"context":"aux-context-1","viewport":{"width":0,"height":600}}}"#,
        ))?;
    assert_eq!(string_at(&bad_viewport, &["error"])?, "invalid argument");
    let viewport = parsed(&session.bidi(
            r#"{"id":14,"method":"browsingContext.setViewport","params":{"context":"aux-context-1","viewport":{"width":1024,"height":768}}}"#,
        ))?;
    assert!(viewport.field("error").is_none());
    let unknown_context = parsed(&session.bidi(
            r#"{"id":15,"method":"browsingContext.navigate","params":{"context":"missing","url":"https://example.test/"}}"#,
        ))?;
    assert_eq!(string_at(&unknown_context, &["error"])?, "no such frame");

    let _ = parsed(&session.bidi(&format!(
            r#"{{"id":16,"method":"session.unsubscribe","params":{{"subscriptions":["{subscription}"]}}}}"#
        )))?;
    let create = parsed(
        &session.bidi(r#"{"id":17,"method":"browsingContext.create","params":{"type":"tab"}}"#),
    )?;
    let created_context = string_at(&create, &["result", "context"])?.to_owned();
    assert!(created_context.starts_with("aux-context-"));
    Ok(())
}

#[test]
fn bidi_subscribed_events_follow_subscription_state() -> Result<(), String> {
    let mut session = session()?;
    let created = parsed(
        &session.bidi(r#"{"id":1,"method":"browsingContext.create","params":{"type":"tab"}}"#),
    )?;
    assert!(created.field("result").is_some());
    assert!(
        session.take_bidi_events().is_empty(),
        "unsubscribed events are not sent"
    );
    let subscribe =
        parsed(&session.bidi(
            r#"{"id":2,"method":"session.subscribe","params":{"events":["browsingContext"]}}"#,
        ))?;
    assert!(subscribe.field("error").is_none());
    let _ = parsed(
        &session.bidi(r#"{"id":3,"method":"browsingContext.create","params":{"type":"tab"}}"#),
    )?;
    let events = session.take_bidi_events();
    assert_eq!(events.len(), 1);
    assert_eq!(
        string_at(&parsed(&events[0])?, &["method"])?,
        "browsingContext.contextCreated"
    );
    let malformed = parsed(&session.bidi("{"))?;
    assert_eq!(string_at(&malformed, &["type"])?, "error");
    assert_eq!(string_at(&malformed, &["error"])?, "invalid argument");
    Ok(())
}
