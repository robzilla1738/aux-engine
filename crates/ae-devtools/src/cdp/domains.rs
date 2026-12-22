use crate::cdp::runtime::script_parsed_event;
use crate::{Json, SERVER_ERROR, Session, missing_node_id, rpc_error, rpc_ok};

impl Session {
    pub(super) fn dispatch_dom_and_a11y(
        &mut self,
        method: &str,
        request: &Json,
        id: Json,
    ) -> Option<Json> {
        let reply = match method {
            "DOM.getDocument" => match self.document_root() {
                Ok(root) => rpc_ok(id, Json::object([("root", root)])),
                Err(error) => rpc_error(id, SERVER_ERROR, &error.to_string()),
            },
            "DOM.enable" => {
                self.dom_enabled = true;
                rpc_ok(id, Json::object([]))
            }
            "DOM.disable" => {
                self.dom_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "DOM.querySelector" => self.cdp_query_selector(request, id),
            "DOM.querySelectorAll" => self.cdp_query_selector_all(request, id),
            "DOM.getOuterHTML" => self.cdp_outer_html(request, id),
            "DOM.setAttributeValue" => self.cdp_set_attribute_value(request, id),
            "DOM.removeNode" => self.cdp_remove_node(request, id),
            "DOM.requestChildNodes" => self.cdp_request_child_nodes(request, id),
            "DOM.getAttributes" => self.cdp_dom_get_attributes(request, id),
            "DOM.describeNode" => self.cdp_dom_describe_node(request, id),
            "DOM.pushNodesByBackendIdsToFrontend" => self.cdp_dom_push_nodes(request, id),
            "DOM.performSearch" => self.cdp_dom_perform_search(request, id),
            "DOM.getSearchResults" => self.cdp_dom_get_search_results(request, id),
            "DOM.discardSearchResults" => self.cdp_dom_discard_search_results(request, id),
            "DOM.resolveNode" => self.cdp_dom_resolve_node(request, id),
            "DOM.getBoxModel" | "DOM.getContentQuads" => {
                if request.params_field("nodeId").is_none()
                    && request.params_field("backendNodeId").is_none()
                    && request.params_field("objectId").is_none()
                {
                    missing_node_id(id, method)
                } else {
                    rpc_error(
                        id,
                        SERVER_ERROR,
                        &format!("{method}: layout geometry unavailable in this session"),
                    )
                }
            }
            "DOM.focus"
            | "DOM.hideHighlight"
            | "DOM.showHighlight"
            | "DOM.setOuterHTML"
            | "DOM.setNodeValue"
            | "DOM.setNodeName"
            | "DOM.setFileInputFiles"
            | "DOM.getNodeForLocation" => self.unsupported_cdp(id, method),
            "Accessibility.enable" => {
                self.accessibility_enabled = true;
                rpc_ok(id, Json::object([]))
            }
            "Accessibility.disable" => {
                self.accessibility_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Accessibility.getFullAXTree" => rpc_ok(id, self.cdp_accessibility_full()),
            "Accessibility.getPartialAXTree" => self.cdp_accessibility_partial(request, id),
            "Accessibility.getRootAXNode" => self.cdp_accessibility_root(id),
            "Accessibility.getAXNodeAndAncestors" => self.cdp_accessibility_ancestors(request, id),
            "Accessibility.queryAXTree" => self.cdp_accessibility_query(request, id),
            "Accessibility.getChildAXNodes" => self.cdp_accessibility_children(request, id),
            _ => return None,
        };
        Some(reply)
    }

    pub(super) fn dispatch_network_and_misc(
        &mut self,
        method: &str,
        request: &Json,
        id: Json,
    ) -> Option<Json> {
        let reply = match method {
            "Network.enable" => {
                self.network_enabled.set(true);
                rpc_ok(id, Json::object([]))
            }
            "Network.disable" => {
                self.network_enabled.set(false);
                rpc_ok(id, Json::object([]))
            }
            "Network.getResponseBody" | "Fetch.getResponseBody" => {
                self.cdp_network_response_body(request, id)
            }
            "Debugger.enable" => {
                self.debugger_enabled = true;
                // Only report scripts that actually exist in this session; never fabricate one.
                let ids: Vec<String> = self.compiled_scripts.keys().cloned().collect();
                for script_id in ids {
                    self.push_event(script_parsed_event(&script_id, &self.current_url));
                }
                rpc_ok(
                    id,
                    Json::object([("debuggerId", Json::string("aux-debugger-1"))]),
                )
            }
            "Debugger.disable" => {
                self.debugger_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "SystemInfo.getInfo" => rpc_ok(
                id,
                Json::object([
                    ("gpu", Json::object([("devices", Json::Array(Vec::new()))])),
                    ("modelName", Json::string("")),
                    ("modelVersion", Json::string("")),
                    ("commandLine", Json::string("")),
                    ("operatingSystem", Json::string(std::env::consts::OS)),
                ]),
            ),
            _ if is_unsupported_domain_method(method) => self.unsupported_cdp(id, method),
            _ => return None,
        };
        Some(reply)
    }
}

fn is_unsupported_domain_method(method: &str) -> bool {
    matches!(
        method,
        "Network.setCacheDisabled"
            | "Network.setBypassServiceWorker"
            | "Network.setBlockedURLs"
            | "Network.setExtraHTTPHeaders"
            | "Network.setUserAgentOverride"
            | "Network.emulateNetworkConditions"
            | "Network.setCookie"
            | "Network.deleteCookie"
            | "Network.clearBrowserCache"
            | "Network.clearBrowserCookies"
            | "Network.getCookies"
            | "Network.getAllCookies"
            | "Network.getRequestPostData"
            | "Network.setRequestInterception"
            | "Network.setAttachDebugStack"
            | "Fetch.enable"
            | "Fetch.disable"
            | "Fetch.continueRequest"
            | "Fetch.continueWithAuth"
            | "Fetch.continueResponse"
            | "Fetch.fulfillRequest"
            | "Fetch.failRequest"
            | "Emulation.setDeviceMetricsOverride"
            | "Emulation.clearDeviceMetricsOverride"
            | "Emulation.clearGeolocationOverride"
            | "Emulation.setTouchEmulationEnabled"
            | "Emulation.setFocusEmulationEnabled"
            | "Emulation.setScriptExecutionDisabled"
            | "Emulation.setEmulatedMedia"
            | "Emulation.setLocaleOverride"
            | "Emulation.setTimezoneOverride"
            | "Emulation.setGeolocationOverride"
            | "Emulation.setUserAgentOverride"
            | "Emulation.setDefaultBackgroundColorOverride"
            | "Emulation.setEmulatedVisionDeficiency"
            | "Emulation.setCPUThrottlingRate"
            | "Input.dispatchMouseEvent"
            | "Input.dispatchKeyEvent"
            | "Input.insertText"
            | "Input.dispatchTouchEvent"
            | "Input.synthesizeScrollGesture"
            | "Input.setIgnoreInputEvents"
            | "Input.dispatchDragEvent"
            | "Debugger.setBreakpointsActive"
            | "Debugger.setSkipAllPauses"
            | "Debugger.setPauseOnExceptions"
            | "Debugger.setBlackboxPatterns"
            | "Debugger.setAsyncCallStackDepth"
            | "Debugger.removeBreakpoint"
            | "Debugger.continueToLocation"
            | "Debugger.restartFrame"
            | "Debugger.setScriptSource"
            | "Debugger.setBreakpoint"
            | "Debugger.setBreakpointByUrl"
            | "Debugger.getScriptSource"
            | "Debugger.getPossibleBreakpoints"
            | "Debugger.evaluateOnCallFrame"
            | "Debugger.resume"
            | "Debugger.stepOver"
            | "Debugger.stepInto"
            | "Debugger.stepOut"
            | "Debugger.pause"
            | "Performance.enable"
            | "Performance.disable"
            | "Performance.setTimeDomain"
            | "Performance.getMetrics"
            | "Log.enable"
            | "Log.disable"
            | "Log.clear"
            | "Log.startViolationsReport"
            | "Security.enable"
            | "Security.disable"
            | "Security.setIgnoreCertificateErrors"
            | "Tracing.start"
            | "Tracing.end"
            | "Tracing.getCategories"
            | "Tracing.requestMemoryDump"
            | "HeapProfiler.enable"
            | "HeapProfiler.disable"
            | "HeapProfiler.collectGarbage"
            | "HeapProfiler.startTrackingHeapObjects"
            | "HeapProfiler.stopTrackingHeapObjects"
            | "ServiceWorker.enable"
            | "ServiceWorker.disable"
            | "ServiceWorker.skipWaiting"
            | "ServiceWorker.stopAllWorkers"
            | "Overlay.enable"
            | "Overlay.disable"
            | "Overlay.hideHighlight"
            | "Inspector.enable"
            | "Inspector.disable"
            | "Storage.getUsageAndQuota"
            | "Storage.clearDataForOrigin"
    )
}
