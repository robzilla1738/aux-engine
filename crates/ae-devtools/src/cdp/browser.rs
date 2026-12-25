use crate::cdp::Session;
use crate::{Json, browser_version, rpc_ok};

impl Session {
    pub(super) fn dispatch_browser(&self, method: &str, id: Json) -> Option<Json> {
        let reply = match method {
            "Browser.getVersion" => rpc_ok(id, browser_version()),
            "Browser.getBrowserCommandLine" => {
                rpc_ok(id, Json::object([("arguments", Json::Array(Vec::new()))]))
            }
            "Browser.getWindowForTarget" => rpc_ok(id, Self::window_for_target()),
            "Browser.getWindowBounds" => rpc_ok(id, Self::window_bounds()),
            "Browser.setWindowBounds" | "Browser.close" => self.unsupported_cdp(id, method),
            _ => return None,
        };
        Some(reply)
    }
}
