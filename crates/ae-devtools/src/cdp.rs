use super::{
    INVALID_PARAMS, INVALID_REQUEST, Json, METHOD_NOT_FOUND, PARSE_ERROR, SERVER_ERROR, Session,
    browser_version, cdp_remote, execution_context_created_event, expression, frame_tree, json,
    layout_metrics, missing_node_id, missing_param, page_target_info, request_id, request_method,
    rpc_error, rpc_ok, target_attached_event, target_created_event,
};

impl Session {
    #[allow(clippy::too_many_lines)]
    #[allow(clippy::match_same_arms)]
    pub(super) fn cdp_message(&mut self, message: &str) -> Json {
        let request = match json::parse(message) {
            Ok(value) => value,
            Err(error) => return rpc_error(Json::Null, PARSE_ERROR, &error.to_string()),
        };
        let id = request_id(&request);
        let Some(method) = request_method(&request) else {
            return rpc_error(id, INVALID_REQUEST, "method is missing");
        };
        match method {
            "Browser.getVersion" => rpc_ok(id, browser_version()),
            "Browser.getBrowserCommandLine" => {
                rpc_ok(id, Json::object([("arguments", Json::Array(Vec::new()))]))
            }
            "Browser.getWindowForTarget" => rpc_ok(id, Self::window_for_target()),
            "Browser.getWindowBounds" => rpc_ok(id, Self::window_bounds()),
            "Browser.setWindowBounds" | "Browser.close" => rpc_error(
                id,
                SERVER_ERROR,
                &format!("{method}: unsupported by this standalone session"),
            ),
            "Target.setDiscoverTargets" => {
                let Some(discover) = request.params_field("discover").and_then(Json::as_bool)
                else {
                    return missing_param(id, method, "discover");
                };
                if discover {
                    self.push_event(target_created_event());
                }
                rpc_ok(id, Json::object([]))
            }
            "Target.setAutoAttach" => {
                let Some(auto_attach) = request.params_field("autoAttach").and_then(Json::as_bool)
                else {
                    return missing_param(id, method, "autoAttach");
                };
                if auto_attach {
                    self.push_event(target_attached_event());
                }
                rpc_ok(id, Json::object([]))
            }
            "Target.getTargets" => rpc_ok(
                id,
                Json::object([(
                    "targetInfos",
                    Json::Array(vec![page_target_info(&self.current_url)]),
                )]),
            ),
            "Target.getTargetInfo" => rpc_ok(
                id,
                Json::object([("targetInfo", page_target_info(&self.current_url))]),
            ),
            "Target.attachToTarget" => {
                if request
                    .params_field("targetId")
                    .and_then(Json::as_str)
                    .is_none()
                {
                    return missing_param(id, method, "targetId");
                }
                rpc_ok(
                    id,
                    Json::object([("sessionId", Json::string("aux-session-1"))]),
                )
            }
            "Target.attachToBrowserTarget" => rpc_ok(
                id,
                Json::object([("sessionId", Json::string("aux-browser-session-1"))]),
            ),
            "Target.detachFromTarget"
            | "Target.activateTarget"
            | "Target.sendMessageToTarget"
            | "Target.createTarget"
            | "Target.closeTarget" => rpc_error(
                id,
                SERVER_ERROR,
                &format!("{method}: unsupported by this standalone session"),
            ),
            "Page.enable" => {
                self.page_enabled = true;
                rpc_ok(id, Json::object([]))
            }
            "Page.disable" => {
                self.page_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Page.navigate" => self.cdp_page_navigate(&request, id),
            "Page.reload" => self.cdp_page_reload(id),
            "Page.getFrameTree" | "Page.getResourceTree" => rpc_ok(
                id,
                Json::object([("frameTree", frame_tree(&self.current_url))]),
            ),
            "Page.getNavigationHistory" => rpc_ok(id, self.navigation_history()),
            "Page.setLifecycleEventsEnabled"
            | "Page.setBypassCSP"
            | "Page.bringToFront"
            | "Page.handleJavaScriptDialog"
            | "Page.stopLoading"
            | "Page.stopScreencast"
            | "Page.setDownloadBehavior"
            | "Page.setDocumentContent"
            | "Page.captureScreenshot"
            | "Page.createIsolatedWorld"
            | "Page.startScreencast" => rpc_error(
                id,
                SERVER_ERROR,
                &format!("{method}: unsupported by this standalone session"),
            ),
            "Page.addScriptToEvaluateOnNewDocument" => {
                let Some(source) = request.params_field("source").and_then(Json::as_str) else {
                    return missing_param(id, method, "source");
                };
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
                    return missing_param(id, method, "identifier");
                };
                self.scripts_on_new_document.remove(identifier);
                rpc_ok(id, Json::object([]))
            }
            "Page.getLayoutMetrics" => rpc_ok(id, layout_metrics()),
            "Runtime.evaluate" => self.cdp_evaluate(&request, id),
            "Runtime.enable" => {
                self.runtime_enabled = true;
                self.push_event(execution_context_created_event(&self.current_url));
                rpc_ok(id, Json::object([]))
            }
            "Runtime.disable" => {
                self.runtime_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Runtime.callFunctionOn" => self.cdp_call_function_on(&request, id),
            "Runtime.getProperties" => Self::cdp_get_properties(&request, id),
            "Runtime.globalLexicalScopeNames" => {
                rpc_ok(id, Json::object([("names", Json::Array(Vec::new()))]))
            }
            "Runtime.compileScript" => {
                let Some(expression) = request.params_field("expression").and_then(Json::as_str)
                else {
                    return missing_param(id, method, "source");
                };
                self.next_script_id = self.next_script_id.saturating_add(1);
                let script_id = format!("script-{}", self.next_script_id);
                self.compiled_scripts
                    .insert(script_id.clone(), expression.to_owned());
                rpc_ok(id, Json::object([("scriptId", Json::string(&script_id))]))
            }
            "Runtime.runScript" => {
                let Some(script_id) = request.params_field("scriptId").and_then(Json::as_str)
                else {
                    return missing_param(id, method, "scriptId");
                };
                let Some(expression) = self.compiled_scripts.get(script_id).cloned() else {
                    return rpc_error(id, SERVER_ERROR, "Runtime.runScript: unknown scriptId");
                };
                match self.evaluate(&expression) {
                    Ok(value) => rpc_ok(id, Json::object([("result", cdp_remote(&value))])),
                    Err(text) => rpc_ok(
                        id,
                        Json::object([
                            (
                                "result",
                                Json::object([("type", Json::string("undefined"))]),
                            ),
                            (
                                "exceptionDetails",
                                Json::object([("text", Json::string(&text))]),
                            ),
                        ]),
                    ),
                }
            }
            "Runtime.releaseObject"
            | "Runtime.releaseObjectGroup"
            | "Runtime.discardConsoleEntries"
            | "Runtime.setCustomObjectFormatterEnabled"
            | "Runtime.runIfWaitingForDebugger"
            | "Runtime.terminateExecution"
            | "Runtime.addBinding"
            | "Runtime.removeBinding" => rpc_error(
                id,
                SERVER_ERROR,
                &format!("{method}: unsupported by this standalone session"),
            ),
            "Runtime.getIsolateId" => {
                rpc_ok(id, Json::object([("id", Json::string("aux-isolate-1"))]))
            }
            "Runtime.getHeapUsage" => rpc_ok(
                id,
                Json::object([
                    (
                        "usedSize",
                        Json::number(&self.realm.heap_stats().live_cells),
                    ),
                    (
                        "totalSize",
                        Json::number(&self.realm.heap_stats().live_cells),
                    ),
                ]),
            ),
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
            "DOM.hideHighlight" | "DOM.showHighlight" => rpc_error(
                id,
                SERVER_ERROR,
                &format!("{method}: unsupported by this standalone session"),
            ),
            "DOM.querySelector" => self.cdp_query_selector(&request, id),
            "DOM.querySelectorAll" => self.cdp_query_selector_all(&request, id),
            "DOM.getOuterHTML" => self.cdp_outer_html(&request, id),
            "DOM.setAttributeValue" => self.cdp_set_attribute_value(&request, id),
            "DOM.removeNode" => self.cdp_remove_node(&request, id),
            "DOM.requestChildNodes" => self.cdp_request_child_nodes(&request, id),
            "DOM.getAttributes" => self.cdp_dom_get_attributes(&request, id),
            "DOM.describeNode" => self.cdp_dom_describe_node(&request, id),
            "DOM.pushNodesByBackendIdsToFrontend" => Self::cdp_dom_push_nodes(&request, id),
            "DOM.focus" => self.cdp_dom_focus(&request, id),
            "DOM.performSearch" => self.cdp_dom_perform_search(&request, id),
            "DOM.getSearchResults" => self.cdp_dom_get_search_results(&request, id),
            "DOM.discardSearchResults" => self.cdp_dom_discard_search_results(&request, id),
            "DOM.resolveNode" => self.cdp_dom_resolve_node(&request, id),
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
            "DOM.setOuterHTML"
            | "DOM.setNodeValue"
            | "DOM.setNodeName"
            | "DOM.setFileInputFiles"
            | "DOM.getNodeForLocation" => rpc_error(
                id,
                SERVER_ERROR,
                &format!("{method}: unsupported by this document bridge"),
            ),
            "Accessibility.enable" => {
                self.accessibility_enabled = true;
                rpc_ok(id, Json::object([]))
            }
            "Accessibility.disable" => {
                self.accessibility_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Accessibility.getFullAXTree" => rpc_ok(id, self.cdp_accessibility_full()),
            "Accessibility.getPartialAXTree" => self.cdp_accessibility_partial(&request, id),
            "Accessibility.getRootAXNode" => self.cdp_accessibility_root(id),
            "Accessibility.getAXNodeAndAncestors" => self.cdp_accessibility_ancestors(&request, id),
            "Accessibility.queryAXTree" => self.cdp_accessibility_query(&request, id),
            "Accessibility.getChildAXNodes" => self.cdp_accessibility_children(id),
            "Network.enable" => {
                self.network_enabled.set(true);
                rpc_ok(id, Json::object([]))
            }
            "Network.disable" => {
                self.network_enabled.set(false);
                rpc_ok(id, Json::object([]))
            }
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
            | "Fetch.failRequest" => rpc_error(
                id,
                SERVER_ERROR,
                &format!("{method}: unsupported by this standalone session"),
            ),
            "Network.getResponseBody" | "Fetch.getResponseBody" => {
                self.cdp_network_response_body(&request, id)
            }
            "Emulation.setDeviceMetricsOverride"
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
            | "Input.dispatchDragEvent" => rpc_error(
                id,
                SERVER_ERROR,
                &format!("{method}: unsupported by this standalone session"),
            ),
            "Debugger.enable" => {
                self.debugger_enabled = true;
                self.push_event(Json::object([
                    ("method", Json::string("Debugger.scriptParsed")),
                    (
                        "params",
                        Json::object([
                            ("scriptId", Json::string("script-1")),
                            ("url", Json::string(&self.current_url)),
                            ("startLine", Json::number(&0)),
                            ("startColumn", Json::number(&0)),
                            ("endLine", Json::number(&0)),
                            ("endColumn", Json::number(&0)),
                            ("executionContextId", Json::number(&1)),
                            ("hash", Json::string("")),
                        ]),
                    ),
                ]));
                rpc_ok(
                    id,
                    Json::object([("debuggerId", Json::string("aux-debugger-1"))]),
                )
            }
            "Debugger.disable" => {
                self.debugger_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Debugger.setBreakpointsActive"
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
            | "Debugger.resume"
            | "Debugger.stepOver"
            | "Debugger.stepInto"
            | "Debugger.stepOut"
            | "Debugger.pause" => rpc_error(
                id,
                SERVER_ERROR,
                &format!("{method}: unsupported by this standalone session"),
            ),
            "Debugger.evaluateOnCallFrame" => {
                let Some(expression) = request.params_field("expression").and_then(Json::as_str)
                else {
                    return missing_param(id, method, "expression");
                };
                match self.evaluate(expression) {
                    Ok(value) => rpc_ok(id, Json::object([("result", cdp_remote(&value))])),
                    Err(text) => rpc_ok(
                        id,
                        Json::object([
                            (
                                "result",
                                Json::object([("type", Json::string("undefined"))]),
                            ),
                            (
                                "exceptionDetails",
                                Json::object([("text", Json::string(&text))]),
                            ),
                        ]),
                    ),
                }
            }
            "Performance.enable"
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
            | "Storage.clearDataForOrigin" => rpc_error(
                id,
                SERVER_ERROR,
                &format!("{method}: unsupported by this standalone session"),
            ),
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
            _ => rpc_error(id, METHOD_NOT_FOUND, "method not found"),
        }
    }

    fn cdp_evaluate(&mut self, request: &Json, id: Json) -> Json {
        let Some(expression) = expression(request) else {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "Runtime.evaluate requires params.expression",
            );
        };
        match self.evaluate(expression) {
            Ok(value) => rpc_ok(id, Json::object([("result", cdp_remote(&value))])),
            Err(text) => rpc_ok(
                id,
                Json::object([
                    (
                        "result",
                        Json::object([
                            ("type", Json::string("object")),
                            ("subtype", Json::string("error")),
                            ("description", Json::string(&text)),
                        ]),
                    ),
                    (
                        "exceptionDetails",
                        Json::object([("text", Json::string(&text))]),
                    ),
                ]),
            ),
        }
    }
}
