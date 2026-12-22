use crate::{Json, Session, frame_tree, layout_metrics, missing_param, rpc_ok};

impl Session {
    pub(super) fn dispatch_page(&mut self, method: &str, request: &Json, id: Json) -> Option<Json> {
        let reply = match method {
            "Page.enable" => {
                self.page_enabled = true;
                rpc_ok(id, Json::object([]))
            }
            "Page.disable" => {
                self.page_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Page.navigate" => self.cdp_page_navigate(request, id),
            "Page.reload" => self.cdp_page_reload(id),
            "Page.getFrameTree" | "Page.getResourceTree" => {
                let loader_id = format!("aux-loader-{}", self.cdp_navigation.max(1));
                rpc_ok(
                    id,
                    Json::object([(
                        "frameTree",
                        frame_tree(&self.current_url, &loader_id, &self.frame_id),
                    )]),
                )
            }
            "Page.getNavigationHistory" => rpc_ok(id, self.navigation_history()),
            "Page.createIsolatedWorld" => self.cdp_create_isolated_world(request, id),
            "Page.addScriptToEvaluateOnNewDocument" => {
                let Some(source) = request.params_field("source").and_then(Json::as_str) else {
                    return Some(missing_param(id, method, "source"));
                };
                if let Some(world) = request.params_field("worldName").and_then(Json::as_str)
                    && !world.is_empty()
                {
                    // Registering a script for a named world keeps that world
                    // alive across navigations; announce its context so
                    // clients can use it in the current document too.
                    let _ = self.ensure_world(world, true);
                }
                self.next_script_id = self.next_script_id.saturating_add(1);
                let identifier = format!("script-{}", self.next_script_id);
                self.scripts_on_new_document
                    .insert(identifier.clone(), source.to_owned());
                rpc_ok(
                    id,
                    Json::object([("identifier", Json::string(&identifier))]),
                )
            }
            "Page.removeScriptToEvaluateOnNewDocument" => {
                let Some(identifier) = request.params_field("identifier").and_then(Json::as_str)
                else {
                    return Some(missing_param(id, method, "identifier"));
                };
                self.scripts_on_new_document.remove(identifier);
                rpc_ok(id, Json::object([]))
            }
            "Page.getLayoutMetrics" => rpc_ok(id, layout_metrics()),
            "Page.setLifecycleEventsEnabled"
            | "Page.setBypassCSP"
            | "Page.bringToFront"
            | "Page.handleJavaScriptDialog"
            | "Page.stopLoading"
            | "Page.stopScreencast"
            | "Page.setDownloadBehavior"
            | "Page.setDocumentContent"
            | "Page.captureScreenshot"
            | "Page.startScreencast" => self.unsupported_cdp(id, method),
            _ => return None,
        };
        Some(reply)
    }
}
