//! Honest `/json/protocol` descriptor listing only domains and commands
//! implemented by [`super::transport::CdpServerState`].

use crate::json::{self, Json};

/// Returns the CDP protocol descriptor JSON string.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn protocol_json() -> String {
    let domains = vec![
        domain(
            "Browser",
            &[
                "close",
                "getBrowserCommandLine",
                "getVersion",
                "getWindowBounds",
                "getWindowForTarget",
                "setWindowBounds",
            ],
            &[],
        ),
        domain(
            "Target",
            &[
                "activateTarget",
                "attachToTarget",
                "closeTarget",
                "createTarget",
                "detachFromTarget",
                "getTargetInfo",
                "getTargets",
                "sendMessageToTarget",
                "setAutoAttach",
                "setDiscoverTargets",
            ],
            &[
                "attachedToTarget",
                "detachedFromTarget",
                "receivedMessageFromTarget",
                "targetCreated",
                "targetDestroyed",
                "targetInfoChanged",
            ],
        ),
        domain(
            "Page",
            &[
                "addScriptToEvaluateOnNewDocument",
                "captureScreenshot",
                "disable",
                "enable",
                "getFrameTree",
                "getLayoutMetrics",
                "getNavigationHistory",
                "getResourceTree",
                "navigate",
                "reload",
                "removeScriptToEvaluateOnNewDocument",
            ],
            &[
                "domContentEventFired",
                "frameNavigated",
                "frameStartedLoading",
                "lifecycleEvent",
                "loadEventFired",
            ],
        ),
        domain(
            "Runtime",
            &[
                "callFunctionOn",
                "compileScript",
                "disable",
                "enable",
                "evaluate",
                "getHeapUsage",
                "getIsolateId",
                "runScript",
            ],
            &["executionContextCreated"],
        ),
        domain(
            "Input",
            &["dispatchKeyEvent", "dispatchMouseEvent", "insertText"],
            &[],
        ),
        domain(
            "DOM",
            &[
                "describeNode",
                "disable",
                "discardSearchResults",
                "enable",
                "getAttributes",
                "getDocument",
                "getOuterHTML",
                "getSearchResults",
                "performSearch",
                "pushNodesByBackendIdsToFrontend",
                "querySelector",
                "querySelectorAll",
                "removeNode",
                "requestChildNodes",
                "resolveNode",
                "setAttributeValue",
            ],
            &["setChildNodes"],
        ),
        domain(
            "Accessibility",
            &[
                "disable",
                "enable",
                "getAXNodeAndAncestors",
                "getChildAXNodes",
                "getFullAXTree",
                "getPartialAXTree",
                "getRootAXNode",
                "queryAXTree",
            ],
            &[],
        ),
        domain(
            "Network",
            &[
                "clearBrowserCookies",
                "deleteCookie",
                "disable",
                "enable",
                "getAllCookies",
                "getCookies",
                "getResponseBody",
                "setCookie",
            ],
            &[
                "loadingFailed",
                "loadingFinished",
                "requestWillBeSent",
                "responseReceived",
            ],
        ),
        domain("SystemInfo", &["getInfo"], &[]),
    ];
    json::stringify(&Json::object([
        (
            "version",
            Json::object([("major", Json::string("1")), ("minor", Json::string("3"))]),
        ),
        ("domains", Json::Array(domains)),
    ]))
}

fn domain(name: &str, commands: &[&str], events: &[&str]) -> Json {
    Json::object([
        ("domain", Json::string(name)),
        ("experimental", Json::Bool(false)),
        (
            "commands",
            Json::Array(
                commands
                    .iter()
                    .map(|cmd| Json::object([("name", Json::string(cmd))]))
                    .collect(),
            ),
        ),
        (
            "events",
            Json::Array(
                events
                    .iter()
                    .map(|ev| Json::object([("name", Json::string(ev))]))
                    .collect(),
            ),
        ),
    ])
}
