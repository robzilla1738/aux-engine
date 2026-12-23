use crate::cdp::runtime::script_parsed_event;
use crate::{
    INVALID_PARAMS, Json, SERVER_ERROR, Session, missing_node_id, missing_param, rpc_error, rpc_ok,
};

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
            "DOM.describeNode" => {
                if request.params_field("objectId").is_some() {
                    self.cdp_describe_node_by_object(request, id)
                } else {
                    self.cdp_dom_describe_node(request, id)
                }
            }
            "DOM.pushNodesByBackendIdsToFrontend" => self.cdp_dom_push_nodes(request, id),
            "DOM.performSearch" => self.cdp_dom_perform_search(request, id),
            "DOM.getSearchResults" => self.cdp_dom_get_search_results(request, id),
            "DOM.discardSearchResults" => self.cdp_dom_discard_search_results(request, id),
            "DOM.resolveNode" => {
                if request.params_field("backendNodeId").is_some() {
                    self.cdp_resolve_backend_node(request, id)
                } else {
                    self.cdp_dom_resolve_node(request, id)
                }
            }
            "DOM.getContentQuads" => {
                if request.params_field("objectId").is_some() {
                    self.cdp_content_quads(request, id)
                } else if request.params_field("nodeId").is_none()
                    && request.params_field("backendNodeId").is_none()
                {
                    missing_node_id(id, method)
                } else {
                    rpc_error(
                        id,
                        SERVER_ERROR,
                        &format!("{method}: pass objectId; node-id geometry is not mapped yet"),
                    )
                }
            }
            "DOM.getBoxModel" => {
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
            "Network.setCacheDisabled" => {
                if request
                    .params_field("cacheDisabled")
                    .and_then(Json::as_bool)
                    .is_none()
                {
                    return Some(missing_param(id, method, "cacheDisabled"));
                }
                // This session's loader keeps no HTTP cache, so either value
                // already holds: nothing is served from a cache when it is
                // disabled, and nothing is cached to reuse when it is not.
                rpc_ok(id, Json::object([]))
            }
            "Emulation.setFocusEmulationEnabled" => {
                let Some(enabled) = request.params_field("enabled").and_then(Json::as_bool) else {
                    return Some(missing_param(id, method, "enabled"));
                };
                // This headless session's document always reports focus, so
                // "emulate focus" asks for the state that already holds;
                // emulating *lost* focus would need real support and fails.
                let focused = self
                    .evaluate(
                        "typeof document === 'undefined' || typeof document.hasFocus !== 'function' || document.hasFocus()",
                    )
                    .ok()
                    .and_then(|v| v.value)
                    .is_some_and(|v| matches!(v, Json::Bool(true)));
                if enabled && focused {
                    rpc_ok(id, Json::object([]))
                } else {
                    rpc_error(
                        id,
                        SERVER_ERROR,
                        "Emulation.setFocusEmulationEnabled: only the live focus state (focused) can be reported",
                    )
                }
            }
            "Emulation.setEmulatedMedia" => self.cdp_set_emulated_media(request, id),
            "Fetch.disable" => {
                // Request interception cannot be enabled on this session
                // (`Fetch.enable` reports an explicit error), so it is off,
                // which is exactly the state this command asks for.
                rpc_ok(id, Json::object([]))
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
            "Audits.enable"
            | "Audits.disable"
            | "Log.enable"
            | "Log.disable"
            | "Log.clear"
            | "Performance.enable"
            | "Performance.disable"
            | "Performance.getMetrics" => {
                return self.dispatch_diagnostics_domains(method, id);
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

    /// `Audits`, `Log`, and `Performance` enables plus their real queries.
    fn dispatch_diagnostics_domains(&mut self, method: &str, id: Json) -> Option<Json> {
        let reply = match method {
            "Audits.enable" => {
                // Turning issue collection on is real; nothing feeds the
                // Audits issue stream yet, so no issueAdded event follows
                // until something is actually recorded.
                self.audits_enabled = true;
                rpc_ok(id, Json::object([]))
            }
            "Audits.disable" => {
                self.audits_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Log.enable" => {
                // No entry is buffered before enabling (this session records
                // nothing into the Log domain yet), so there is nothing to
                // replay; Chrome also replays only what it buffered.
                self.log_enabled = true;
                rpc_ok(id, Json::object([]))
            }
            "Log.disable" => {
                self.log_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Log.clear" => {
                if self.log_enabled {
                    // The buffer this session keeps for the Log domain is
                    // empty (nothing is recorded into it yet), so clearing it
                    // is complete as soon as it is asked for.
                    rpc_ok(id, Json::object([]))
                } else {
                    rpc_error(id, SERVER_ERROR, "Log is not enabled")
                }
            }
            "Performance.enable" => {
                self.performance_enabled = true;
                rpc_ok(id, Json::object([]))
            }
            "Performance.disable" => {
                self.performance_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Performance.getMetrics" => rpc_ok(
                id,
                Json::object([("metrics", Json::Array(self.performance_metrics()))]),
            ),
            _ => return None,
        };
        Some(reply)
    }

    /// `Emulation.setEmulatedMedia`: accepted only when every requested
    /// media type and feature already matches the live values the realm's
    /// `matchMedia` reports, because then the "override" is observationally
    /// identical to reality; anything else would need real emulation this
    /// engine does not do yet, and is refused rather than faked.
    fn cdp_set_emulated_media(&mut self, request: &Json, id: Json) -> Json {
        let media = request
            .params_field("media")
            .and_then(Json::as_str)
            .unwrap_or("");
        let mut queries: Vec<(String, String)> = Vec::new();
        if !media.is_empty() {
            queries.push((media.to_owned(), format!("media type {media}")));
        }
        if let Some(Json::Array(features)) = request.params_field("features") {
            for feature in features {
                let Some(name) = feature.field("name").and_then(Json::as_str) else {
                    return missing_param(id, "Emulation.setEmulatedMedia", "features[].name");
                };
                let value = feature.field("value").and_then(Json::as_str).unwrap_or("");
                if name.contains(')') || value.contains(')') {
                    return rpc_error(id, INVALID_PARAMS, "malformed media feature");
                }
                if value.is_empty() {
                    continue; // An empty value clears that feature override.
                }
                queries.push((format!("({name}: {value})"), format!("{name}={value}")));
            }
        }
        for (query, label) in queries {
            let script = format!(
                "typeof matchMedia === 'function' && matchMedia({}).matches",
                crate::json::stringify(&Json::String(query))
            );
            let matches = self
                .evaluate(&script)
                .ok()
                .and_then(|v| v.value)
                .is_some_and(|v| matches!(v, Json::Bool(true)));
            if !matches {
                return rpc_error(
                    id,
                    SERVER_ERROR,
                    &format!(
                        "Emulation.setEmulatedMedia: {label} does not match the live media state and cannot be emulated yet"
                    ),
                );
            }
        }
        rpc_ok(id, Json::object([]))
    }

    /// Real values only: elapsed session time, live document count, and the
    /// GC heap's committed bytes. Metrics this engine cannot measure yet are
    /// left out rather than reported as zero.
    fn performance_metrics(&self) -> Vec<Json> {
        if !self.performance_enabled {
            return Vec::new();
        }
        let elapsed = self.started.elapsed().as_secs_f64();
        let documents = usize::from(self.document.is_some());
        let heap = self.realm.heap_stats();
        vec![
            metric("Timestamp", &format!("{elapsed:.6}")),
            metric("Documents", &documents.to_string()),
            metric("Frames", &documents.to_string()),
            metric("JSHeapTotalSize", &heap.committed_bytes.to_string()),
        ]
    }
}

fn metric(name: &str, value: &str) -> Json {
    Json::object([
        ("name", Json::string(name)),
        ("value", Json::Number(value.to_owned())),
    ])
}

fn is_unsupported_domain_method(method: &str) -> bool {
    matches!(
        method,
        "Network.setBypassServiceWorker"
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
            | "Fetch.continueRequest"
            | "Fetch.continueWithAuth"
            | "Fetch.continueResponse"
            | "Fetch.fulfillRequest"
            | "Fetch.failRequest"
            | "Emulation.setDeviceMetricsOverride"
            | "Emulation.clearDeviceMetricsOverride"
            | "Emulation.clearGeolocationOverride"
            | "Emulation.setTouchEmulationEnabled"
            | "Emulation.setScriptExecutionDisabled"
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
            | "Performance.setTimeDomain"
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
