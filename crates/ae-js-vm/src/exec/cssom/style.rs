use super::*;

impl<'gc> Interp<'gc> {
    pub(super) fn detach_rule_subtree(
        &mut self,
        rule_cell: Gc<'gc, JsCell>,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(rule_cell, |c, _| {
                c.set_home(ae_gc::GcField::null());
                c.set_parent(ae_gc::GcField::null());
            })
            .map_err(fail_gc)?;
        if let Some(list_cell) = self
            .scope
            .read_field(rule_cell, |c| c.target())
            .map_err(fail_gc)?
            && let Some(arr_cell) = self
                .scope
                .read_field(list_cell, |c| c.target())
                .map_err(fail_gc)?
        {
            let len = value::to_uint32(self.length_of(Val::from_cell(arr_cell))?);
            for i in 0..len {
                let child = self.get_index(Val::from_cell(arr_cell), i)?;
                if let Some(child_cell) = child.cell {
                    self.detach_rule_subtree(child_cell)?;
                }
            }
        }
        Ok(())
    }

    /// Initializes or refreshes a DOM-backed `CSSStyleSheet`'s `CSSRuleList`
    /// whenever the underlying connected `<style>` element's text changed.
    pub(crate) fn cssom_ensure_dom_sheet_initialized(
        &mut self,
        sheet_cell: Gc<'gc, JsCell>,
        owner: u64,
    ) -> Result<(), Fail<'gc>> {
        if self.scope.get(sheet_cell).map_err(fail_gc)?.primitive_id() == SHEET_CONSTRUCTED {
            return Ok(());
        }
        let has_list = self
            .scope
            .read_field(sheet_cell, |c| c.target())
            .map_err(fail_gc)?
            .is_some();
        let host_text = match self.dom_host.as_mut() {
            Some(host) => host.style_sheet_css_text(owner).ok().flatten(),
            None => None,
        };
        if let Some(live_text) = host_text {
            let last_synced = self
                .scope
                .get(sheet_cell)
                .map_err(fail_gc)?
                .flags_str()
                .to_owned();
            if !has_list || last_synced != live_text {
                self.populate_sheet_from_text(sheet_cell, &live_text)?;
            }
        } else if !has_list {
            self.populate_sheet_from_text(sheet_cell, "")?;
        }
        Ok(())
    }

    fn serialize_rule_cell(&mut self, rule_cell: Gc<'gc, JsCell>) -> Result<String, Fail<'gc>> {
        let (kind, header, decl_text, aux) = {
            let view = self.scope.get(rule_cell).map_err(fail_gc)?;
            (
                view.primitive_id(),
                view.name().to_owned(),
                view.text().to_owned(),
                view.keys_slice().to_vec(),
            )
        };
        match kind {
            RULE_NESTED_DECLARATIONS => {
                if decl_text.is_empty() {
                    Ok(String::new())
                } else {
                    Ok(format!("{decl_text};"))
                }
            }
            RULE_STYLE => {
                let child_texts = self.serialize_non_empty_children(rule_cell)?;
                if child_texts.is_empty() {
                    if decl_text.is_empty() {
                        Ok(format!("{header} {{ }}"))
                    } else {
                        Ok(format!("{header} {{ {decl_text}; }}"))
                    }
                } else {
                    let mut lines = Vec::with_capacity(child_texts.len() + 1);
                    if !decl_text.is_empty() {
                        lines.push(format!("{decl_text};"));
                    }
                    lines.extend(child_texts);
                    Ok(format!("{header} {{\n  {}\n}}", lines.join("\n  ")))
                }
            }
            RULE_MEDIA => self.serialize_grouping_block(&format!("@media {header}"), rule_cell),
            RULE_SUPPORTS => {
                self.serialize_grouping_block(&format!("@supports {header}"), rule_cell)
            }
            RULE_CONTAINER => {
                self.serialize_grouping_block(&format!("@container {header}"), rule_cell)
            }
            RULE_LAYER_BLOCK => {
                let prefix = if header.is_empty() {
                    "@layer".to_owned()
                } else {
                    format!("@layer {header}")
                };
                self.serialize_grouping_block(&prefix, rule_cell)
            }
            RULE_LAYER_STATEMENT => Ok(format!("@layer {header};")),
            RULE_SCOPE => {
                let prefix = if header.is_empty() {
                    "@scope".to_owned()
                } else {
                    format!("@scope {header}")
                };
                self.serialize_grouping_block(&prefix, rule_cell)
            }
            RULE_STARTING_STYLE => self.serialize_grouping_block("@starting-style", rule_cell),
            RULE_PROPERTY => {
                let syntax = aux.first().cloned().unwrap_or_else(|| "*".to_owned());
                let inherits = aux.get(1).cloned().unwrap_or_else(|| "false".to_owned());
                let has_init = aux.get(3).is_some_and(|f| f == "1");
                if has_init {
                    let init = aux.get(2).cloned().unwrap_or_default();
                    Ok(format!(
                        "@property {header} {{ syntax: \"{syntax}\"; inherits: {inherits}; initial-value: {init}; }}"
                    ))
                } else {
                    Ok(format!(
                        "@property {header} {{ syntax: \"{syntax}\"; inherits: {inherits}; }}"
                    ))
                }
            }
            RULE_FONT_FACE => {
                if decl_text.is_empty() {
                    Ok("@font-face { }".to_owned())
                } else {
                    Ok(format!("@font-face {{ {decl_text}; }}"))
                }
            }
            RULE_NAMESPACE => {
                let prefix = aux.first().cloned().unwrap_or_default();
                let uri = aux.get(1).cloned().unwrap_or_default();
                if prefix.is_empty() {
                    Ok(format!("@namespace url(\"{uri}\");"))
                } else {
                    Ok(format!("@namespace {prefix} url(\"{uri}\");"))
                }
            }
            RULE_IMPORT => Ok(format!("@import {header};")),
            RULE_KEYFRAMES => Ok(format!("@keyframes {header} {{ {decl_text} }}")),
            RULE_COUNTER_STYLE => Ok(format!("@counter-style {header} {{ {decl_text} }}")),
            RULE_FONT_FEATURE_VALUES => {
                Ok(format!("@font-feature-values {header} {{ {decl_text} }}"))
            }
            RULE_FONT_PALETTE_VALUES => {
                Ok(format!("@font-palette-values {header} {{ {decl_text} }}"))
            }
            _ => Ok(header),
        }
    }

    fn serialize_non_empty_children(
        &mut self,
        grouping_cell: Gc<'gc, JsCell>,
    ) -> Result<Vec<String>, Fail<'gc>> {
        let Some(list_cell) = self
            .scope
            .read_field(grouping_cell, |c| c.target())
            .map_err(fail_gc)?
        else {
            return Ok(Vec::new());
        };
        let Some(arr_cell) = self
            .scope
            .read_field(list_cell, |c| c.target())
            .map_err(fail_gc)?
        else {
            return Ok(Vec::new());
        };
        let len = value::to_uint32(self.length_of(Val::from_cell(arr_cell))?);
        let mut out = Vec::new();
        for i in 0..len {
            let item = self.get_index(Val::from_cell(arr_cell), i)?;
            if let Some(child_cell) = item.cell {
                let text = self.serialize_rule_cell(child_cell)?;
                if !text.is_empty() {
                    out.push(text);
                }
            }
        }
        Ok(out)
    }

    fn serialize_grouping_block(
        &mut self,
        prefix: &str,
        grouping_cell: Gc<'gc, JsCell>,
    ) -> Result<String, Fail<'gc>> {
        let children = self.serialize_non_empty_children(grouping_cell)?;
        if children.is_empty() {
            Ok(format!("{prefix} {{\n}}"))
        } else {
            Ok(format!("{prefix} {{\n  {}\n}}", children.join("\n  ")))
        }
    }

    fn serialize_sheet_rules(&mut self, sheet_cell: Gc<'gc, JsCell>) -> Result<String, Fail<'gc>> {
        let Some(list_cell) = self
            .scope
            .read_field(sheet_cell, |c| c.target())
            .map_err(fail_gc)?
        else {
            return Ok(String::new());
        };
        let Some(arr_cell) = self
            .scope
            .read_field(list_cell, |c| c.target())
            .map_err(fail_gc)?
        else {
            return Ok(String::new());
        };
        let len = value::to_uint32(self.length_of(Val::from_cell(arr_cell))?);
        let mut out = Vec::new();
        for i in 0..len {
            let item = self.get_index(Val::from_cell(arr_cell), i)?;
            if let Some(rule_cell) = item.cell {
                let text = self.serialize_rule_cell(rule_cell)?;
                if !text.is_empty() {
                    out.push(text);
                }
            }
        }
        let body = out.join("\n");
        let media = self
            .scope
            .get(sheet_cell)
            .map_err(fail_gc)?
            .name()
            .to_owned();
        if !media.trim().is_empty() && !body.is_empty() {
            Ok(format!("@media {media} {{\n{body}\n}}"))
        } else {
            Ok(body)
        }
    }

    fn flush_sheet(&mut self, sheet_cell: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        let mode = self.scope.get(sheet_cell).map_err(fail_gc)?.primitive_id();
        let css_text = self.serialize_sheet_rules(sheet_cell)?;
        self.scope
            .mutate_cell(sheet_cell, |c, _| {
                c.extra_mut().assign_flags(&css_text);
            })
            .map_err(fail_gc)?;
        if mode == SHEET_CONSTRUCTED {
            self.cssom_sync_all_adopted_sheets()
        } else {
            let owner = self.dom_cell_handle(sheet_cell)?;
            self.dom_host_call_raw(|host| host.set_style_sheet_css_text(owner, &css_text))
        }
    }

    /// Flushes a rule mutation (such as `rule.style.color = ...` or `selectorText = ...`)
    /// back to its owning `CSSStyleSheet`, if attached.
    pub(crate) fn cssom_flush_rule_mutation(
        &mut self,
        rule_cell: Gc<'gc, JsCell>,
    ) -> Result<(), Fail<'gc>> {
        if let Some(sheet_cell) = self
            .scope
            .read_field(rule_cell, |c| c.home())
            .map_err(fail_gc)?
        {
            self.flush_sheet(sheet_cell)?;
        }
        Ok(())
    }

    /// Synchronizes all tree scopes with non-empty `adoptedStyleSheets` to the host.
    pub(crate) fn cssom_sync_all_adopted_sheets(&mut self) -> Result<(), Fail<'gc>> {
        if self.dom_host.is_none() {
            return Ok(());
        }
        let Ok(cache) = self.scope.handle_from_named_root::<JsCell>(DOM_CACHE_ROOT) else {
            return Ok(());
        };
        let roots_arr = self.get_str(Val::from_cell(cache), ADOPTED_ROOTS_KEY)?;
        if self.is_undefined(roots_arr) {
            return Ok(());
        }
        let count = value::to_uint32(self.length_of(roots_arr)?);
        for i in 0..count {
            let entry = self.get_index(roots_arr, i)?;
            let root_str = self.to_string(entry)?;
            if let Ok(root_handle) = root_str.parse::<u64>() {
                self.sync_adopted_sheets_for_root(root_handle)?;
            }
        }
        Ok(())
    }

    fn sync_adopted_sheets_for_root(&mut self, root: u64) -> Result<(), Fail<'gc>> {
        let cache = self.cssom_cache_cell()?;
        let key = format!("adopted:{root}");
        let list_val = self.get_str(Val::from_cell(cache), &key)?;
        if self.is_undefined(list_val) {
            return Ok(());
        }
        let len = value::to_uint32(self.length_of(list_val)?);
        let mut active_texts = Vec::new();
        for i in 0..len {
            let item = self.get_index(list_val, i)?;
            let Some(sheet_cell) = item.cell else {
                continue;
            };
            if self.kind(sheet_cell)? != KIND_DOM_STYLE_SHEET {
                continue;
            }
            let disabled = self.scope.get(sheet_cell).map_err(fail_gc)?.iter_done();
            if disabled {
                continue;
            }
            active_texts.push(self.serialize_sheet_rules(sheet_cell)?);
        }
        let _ = self.dom_host_call_raw(|host| host.set_adopted_style_sheets(root, active_texts));
        Ok(())
    }

    /// Live `Window` `[id]` named-element fallback (WHATWG HTML §7.3.3).
    pub(crate) fn dom_window_named_element(
        &mut self,
        name: &str,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if name.is_empty() || self.dom_host.is_none() {
            return Ok(None);
        }
        let Ok(_) = self
            .scope
            .handle_from_named_root::<JsCell>(crate::native::DOM_DOCUMENT_ROOT)
        else {
            return Ok(None);
        };
        let found = match self.dom_host.as_mut() {
            Some(host) => host.get_element_by_id(name).ok().flatten(),
            None => None,
        };
        match found {
            Some(handle) => self.dom_wrap(handle).map(Some),
            None => Ok(None),
        }
    }

    /// `HTMLElement.prototype.innerText` getter (WHATWG HTML §3.2.7).
    pub(crate) fn dom_html_inner_text(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.require_html_element_handle(this)?;
        let text = self.dom_host_call(|host| host.text_content(handle))?;
        self.new_string(&text)
    }

    /// `HTMLElement.prototype.innerText` setter (WHATWG HTML §3.2.7).
    pub(super) fn dom_html_set_inner_text(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.require_html_element_handle(this)?;
        let text = if self.is_null(value) {
            String::new()
        } else {
            self.to_string(value)?
        };
        // Convert CR / CRLF / LF per HTML §3.2.7; inside `<style>`/`<script>` raw text
        // elements or single-line text, normalizing `\r\n` -> `\n` preserves CSS/script lines.
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let s = self.new_string(&normalized)?;
        self.dom_set_text_content(this, s)
    }

    fn require_html_element_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let ns = self.dom_host_call(|host| host.namespace_uri(handle))?;
        if ns.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// `CSS.supports(property, value)` and `CSS.supports(conditionText)` (CSS Conditional 3 §7.1).
    pub(super) fn css_supports(&mut self, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        if args.is_empty() {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if args.len() == 1 {
            let cond = self.to_string(args[0])?;
            let ok = if self.dom_host.is_some() {
                self.dom_host_call_raw(|host| Ok(host.css_supports_condition(&cond)))?
            } else {
                parse_supports_condition(&parse_component_values_str(&cond)).is_ok()
            };
            return Ok(Val::bool(ok));
        }
        let prop = self.to_string(args[0])?;
        let val = self.to_string(args[1])?;
        let ok = if self.dom_host.is_some() {
            self.dom_host_call_raw(|host| Ok(host.css_supports_declaration(&prop, &val)))?
        } else {
            !ae_css::parser::parse_declaration_list(&format!("{prop}: {val}")).is_empty()
        };
        Ok(Val::bool(ok))
    }

    /// `CSS.escape(ident)` (CSSOM §8.1).
    pub(super) fn css_escape(&mut self, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(&first) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let text = self.to_string(first)?;
        self.new_string(&css_escape_ident(&text))
    }

    /// `window.matchMedia(query)` (CSSOM View §4.2).
    pub(super) fn window_match_media(&mut self, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(&first) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let raw_query = self.to_string(first)?;
        let normalized = if self.dom_host.is_some() {
            let (media, _) =
                self.dom_host_call_raw(|host| Ok(host.media_query_matches(&raw_query)))?;
            media
        } else {
            serialize_component_values(trim_whitespace_slice(&parse_component_values_str(
                &raw_query,
            )))
        };
        let proto = self.cssom_proto(PROTO_MQL)?;
        let key = self.dom_event_target_allocate_key()?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.set_proto(token.field(proto));
            cell.assign_name(BRAND_MQL);
            cell.set_text(normalized);
            cell.extra_mut().keys_mut().push(key.clone());
            cell
        })?;
        let obj = Val::from_cell(cell);
        let cache = self.dom_cache_value()?;
        self.set_str(cache, &key, obj, true)?;
        self.set_str(obj, "onchange", Val::null(), false)?;
        Ok(obj)
    }

    /// Returns the listener-registry key when `this` is a `MediaQueryList`.
    pub(crate) fn mql_event_target_key(&self, this: Val<'gc>) -> Result<Option<String>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Ok(None);
        };
        if self.kind(cell)? != KIND_ORDINARY {
            return Ok(None);
        }
        let obj = self.scope.get(cell).map_err(fail_gc)?;
        if obj.name() != BRAND_MQL {
            return Ok(None);
        }
        Ok(obj.keys_slice().first().cloned())
    }

    /// Legacy `MediaQueryList.addListener` / `removeListener` (CSSOM View §4.2).
    pub(super) fn mql_legacy_listener(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        add: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_mql_cell(this)?;
        let Some(&callback) = args.first() else {
            return Ok(Val::undef());
        };
        if self.is_nullish(callback) {
            return Ok(Val::undef());
        }
        let event_type = self.new_string("change")?;
        if add {
            self.dom_event_target_add_listener(this, event_type, callback, Val::undef(), 2)
        } else {
            self.dom_event_target_remove_listener(this, event_type, callback, Val::undef(), 2)
        }
    }

    fn require_mql_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.name() != BRAND_MQL {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    pub(super) fn mql_media(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_mql_cell(this)?;
        let media = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        self.new_string(&media)
    }

    pub(super) fn mql_matches(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_mql_cell(this)?;
        let query = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        let matched = if self.dom_host.is_some() {
            let (_, m) = self.dom_host_call_raw(|host| Ok(host.media_query_matches(&query)))?;
            m
        } else {
            let tokens = parse_component_values_str(&query);
            ae_css::media::parse_media_query_list(&tokens)
                .matches(&ae_css::media::MediaEnvironment::default())
        };
        Ok(Val::bool(matched))
    }

    /// `new CSSStyleSheet(options = {})` (CSSOM §6.2.2).
    pub(super) fn css_style_sheet_ctor(
        &mut self,
        options: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor CSSStyleSheet requires 'new'"));
        }
        let mut base_url = String::new();
        let mut media_text = String::new();
        let mut disabled = false;
        if !self.is_undefined(options) && !self.is_null(options) {
            if !self.is_object(options)? {
                return Err(self.type_error("CSSStyleSheet options must be an object"));
            }
            let raw_base = self.get_str(options, "baseURL")?;
            if !self.is_undefined(raw_base) && !self.is_null(raw_base) {
                base_url = self.to_string(raw_base)?;
            }
            let raw_media = self.get_str(options, "media")?;
            if !self.is_undefined(raw_media) {
                media_text = self.extract_media_init(raw_media)?;
            }
            let raw_disabled = self.get_str(options, "disabled")?;
            if !self.is_undefined(raw_disabled) {
                disabled = self.to_boolean(raw_disabled)?;
            }
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_STYLE_SHEET_PROTO_ROOT)
            .map_err(fail_gc)?;
        let sheet_cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_STYLE_SHEET);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(SHEET_CONSTRUCTED);
            cell.set_iter_done(disabled);
            cell.set_text(base_url);
            cell.set_name(media_text);
            cell
        })?;
        let (list_cell, _) = self.alloc_rule_list(sheet_cell)?;
        self.scope
            .mutate_cell(sheet_cell, |c, token| {
                c.set_target(token.field(list_cell));
            })
            .map_err(fail_gc)?;
        apply_new_target(self, Val::from_cell(sheet_cell), new_target)
    }

    fn extract_media_init(&mut self, val: Val<'gc>) -> Result<String, Fail<'gc>> {
        if let Some(cell) = val.cell
            && self.scope.get(cell).map_err(fail_gc)?.name() == BRAND_MEDIA_LIST
        {
            return self.media_list_read_text(cell);
        }
        self.to_string(val)
    }

    pub(super) fn require_sheet_cell(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_STYLE_SHEET {
            return Err(self.type_error("Illegal invocation"));
        }
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id() == SHEET_DOM {
            let owner = self.dom_cell_handle(cell)?;
            self.cssom_ensure_dom_sheet_initialized(cell, owner)?;
        }
        Ok(cell)
    }

    fn sheet_rule_list_cell(
        &mut self,
        sheet_cell: Gc<'gc, JsCell>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        match self
            .scope
            .read_field(sheet_cell, |c| c.target())
            .map_err(fail_gc)?
        {
            Some(list) => Ok(list),
            None => {
                let (list, _) = self.alloc_rule_list(sheet_cell)?;
                self.scope
                    .mutate_cell(sheet_cell, |c, token| {
                        c.set_target(token.field(list));
                    })
                    .map_err(fail_gc)?;
                Ok(list)
            }
        }
    }

    /// Appends the `@font-face` rule objects that apply in `sheet` to the
    /// array `out`, in cascade order. Rules inside a `@media` or `@supports`
    /// block that does not match are not connected.
    pub(crate) fn sheet_font_face_rules(
        &mut self,
        sheet: Val<'gc>,
        out: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(sheet)?;
        let list_cell = self.sheet_rule_list_cell(sheet_cell)?;
        self.append_font_face_rules(list_cell, out)
    }

    fn append_font_face_rules(
        &mut self,
        list_cell: Gc<'gc, JsCell>,
        out: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        for index in 0..self.css_rule_list_len(list_cell)? {
            let Some(rule) = self.css_rule_list_index(list_cell, index)? else {
                continue;
            };
            let Some(rule_cell) = rule.cell else {
                continue;
            };
            let (kind, header) = {
                let view = self.scope.get(rule_cell).map_err(fail_gc)?;
                (view.primitive_id(), view.name().to_owned())
            };
            let applies = match kind {
                RULE_FONT_FACE => {
                    let len = self.get_str(out, "length")?;
                    let len = self.to_index(len)?;
                    self.create_data_str(out, &len.to_string(), rule)?;
                    continue;
                }
                RULE_MEDIA => {
                    self.dom_host_call_raw(|host| Ok(host.media_query_matches(&header)))?
                        .1
                }
                RULE_SUPPORTS => {
                    self.dom_host_call_raw(|host| Ok(host.css_supports_condition(&header)))?
                }
                RULE_LAYER_BLOCK => true,
                _ => false,
            };
            if applies
                && let Some(children) = self
                    .scope
                    .read_field(rule_cell, |c| c.target())
                    .map_err(fail_gc)?
            {
                self.append_font_face_rules(children, out)?;
            }
        }
        Ok(())
    }

    pub(super) fn sheet_css_rules(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        let list_cell = self.sheet_rule_list_cell(sheet_cell)?;
        Ok(Val::from_cell(list_cell))
    }

    pub(super) fn sheet_insert_rule(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        let Some(&rule_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let rule_text = self.to_string(rule_arg)?;
        let index = match args.get(1) {
            Some(&idx) if !self.is_undefined(idx) => self.dom_unsigned_long(idx)?,
            _ => 0,
        };
        let list_cell = self.sheet_rule_list_cell(sheet_cell)?;
        let inserted = self.insert_into_rule_list(
            list_cell,
            sheet_cell,
            None,
            NestingMode::TopLevel,
            &rule_text,
            index,
        )?;
        self.flush_sheet(sheet_cell)?;
        Ok(Val::number(f64::from(inserted)))
    }

    pub(super) fn sheet_delete_rule(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        let Some(&idx_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let index = self.dom_unsigned_long(idx_arg)?;
        let list_cell = self.sheet_rule_list_cell(sheet_cell)?;
        self.delete_from_rule_list(list_cell, index)?;
        self.flush_sheet(sheet_cell)?;
        Ok(Val::undef())
    }

    /// `CSSStyleSheet.prototype.removeRule(index = 0)` (CSSOM §6.2.2 legacy alias).
    pub(super) fn sheet_remove_rule(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        let index = match args.first() {
            Some(&idx) if !self.is_undefined(idx) => self.dom_unsigned_long(idx)?,
            _ => 0,
        };
        let list_cell = self.sheet_rule_list_cell(sheet_cell)?;
        self.delete_from_rule_list(list_cell, index)?;
        self.flush_sheet(sheet_cell)?;
        Ok(Val::undef())
    }

    /// `CSSStyleSheet.prototype.addRule(selector = "undefined", style = "undefined", index)` (CSSOM §6.2.2).
    pub(super) fn sheet_add_rule(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        let sel = match args.first() {
            Some(&v) if !self.is_undefined(v) => self.to_string(v)?,
            _ => "undefined".to_owned(),
        };
        let blk = match args.get(1) {
            Some(&v) if !self.is_undefined(v) => self.to_string(v)?,
            _ => "undefined".to_owned(),
        };
        let list_cell = self.sheet_rule_list_cell(sheet_cell)?;
        let len = self.css_rule_list_len(list_cell)?;
        let index = match args.get(2) {
            Some(&idx) if !self.is_undefined(idx) => self.dom_unsigned_long(idx)?,
            _ => len,
        };
        let rule_text = format!("{sel} {{ {blk} }}");
        self.insert_into_rule_list(
            list_cell,
            sheet_cell,
            None,
            NestingMode::TopLevel,
            &rule_text,
            index,
        )?;
        self.flush_sheet(sheet_cell)?;
        Ok(Val::number(-1.0))
    }

    pub(super) fn sheet_replace_sync(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        if self.scope.get(sheet_cell).map_err(fail_gc)?.primitive_id() != SHEET_CONSTRUCTED {
            return Err(self.dom_exception(
                "NotAllowedError",
                "replaceSync can only be called on a constructed CSSStyleSheet",
            ));
        }
        let Some(&text_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let text = self.to_string(text_arg)?;
        self.populate_sheet_from_text(sheet_cell, &text)?;
        self.flush_sheet(sheet_cell)?;
        Ok(Val::undef())
    }

    pub(super) fn sheet_replace(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        if self.scope.get(sheet_cell).map_err(fail_gc)?.primitive_id() != SHEET_CONSTRUCTED {
            let err = match self.dom_exception(
                "NotAllowedError",
                "replace can only be called on a constructed CSSStyleSheet",
            ) {
                Fail::Throw(v) => v,
                Fail::Host(msg) => return Err(Fail::Host(msg)),
            };
            let promise_ctor = Val::from_cell(self.promise_ctor);
            let reject_fn = self.get_str(promise_ctor, "reject")?;
            return self.call_value(reject_fn, promise_ctor, &[err], CallMode::Call);
        }
        let Some(&text_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let text = self.to_string(text_arg)?;
        self.populate_sheet_from_text(sheet_cell, &text)?;
        self.flush_sheet(sheet_cell)?;
        let promise_ctor = Val::from_cell(self.promise_ctor);
        let resolve_fn = self.get_str(promise_ctor, "resolve")?;
        self.call_value(
            resolve_fn,
            promise_ctor,
            &[Val::from_cell(sheet_cell)],
            CallMode::Call,
        )
    }

    pub(super) fn sheet_media(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        if let Some(existing) = self
            .scope
            .read_field(sheet_cell, |c| c.parent())
            .map_err(fail_gc)?
        {
            return Ok(Val::from_cell(existing));
        }
        let ml = self.alloc_media_list(sheet_cell, 0)?;
        self.scope
            .mutate_cell(sheet_cell, |c, token| {
                c.set_parent(token.field(ml));
            })
            .map_err(fail_gc)?;
        Ok(Val::from_cell(ml))
    }

    pub(super) fn sheet_set_media(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let media_list = self.sheet_media(this)?;
        self.media_list_set_media_text(media_list, value)
    }

    /// `Document.prototype.adoptedStyleSheets` & `ShadowRoot.prototype.adoptedStyleSheets`.
    fn require_tree_scope_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("Illegal invocation"));
        }
        let handle = self.dom_cell_handle(cell)?;
        let is_doc = self.dom_host_call_raw(|host| host.node_type(handle))? == NODE_TYPE_DOCUMENT;
        let is_shadow = !is_doc
            && self
                .dom_host_call_raw(|host| host.shadow_root_info(handle))?
                .is_some();
        if !is_doc && !is_shadow {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    pub(super) fn adopted_style_sheets(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self.require_tree_scope_handle(this)?;
        let cache = self.cssom_cache_cell()?;
        let key = format!("adopted:{root}");
        let existing = self.get_str(Val::from_cell(cache), &key)?;
        if !self.is_undefined(existing) {
            return Ok(existing);
        }
        let arr = self.new_array()?;
        self.def_val(cache, &PKey::Str(key.into()), arr, true, false, true)?;
        Ok(arr)
    }

    pub(super) fn set_adopted_style_sheets(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self.require_tree_scope_handle(this)?;
        if !self.is_object(value)? {
            return Err(self.type_error("adoptedStyleSheets requires an array or iterable"));
        }
        let len_val = self.get_str(value, "length")?;
        if self.is_undefined(len_val) {
            return Err(self.type_error("adoptedStyleSheets requires an array-like object"));
        }
        let len = value::to_uint32(self.to_number(len_val)?);
        let stored = self.new_array()?;
        for i in 0..len {
            let item = self.get(value, PKey::Index(i), value)?;
            let Some(sheet_cell) = item.cell else {
                return Err(self.type_error("adoptedStyleSheets member is not a CSSStyleSheet"));
            };
            if self.kind(sheet_cell)? != KIND_DOM_STYLE_SHEET {
                return Err(self.type_error("adoptedStyleSheets member is not a CSSStyleSheet"));
            }
            if self.scope.get(sheet_cell).map_err(fail_gc)?.primitive_id() != SHEET_CONSTRUCTED {
                return Err(self
                    .dom_exception("NotAllowedError", "Can't adopt non-constructed stylesheets"));
            }
            self.create_data_index(stored, i, item)?;
        }

        let cache = self.cssom_cache_cell()?;
        let key = format!("adopted:{root}");
        self.def_val(cache, &PKey::Str(key.into()), stored, true, false, true)?;

        // Register `root` in `ADOPTED_ROOTS_KEY` so future mutations on any constructed
        // stylesheet re-sync this tree scope automatically.
        let roots_arr = self.get_str(Val::from_cell(cache), ADOPTED_ROOTS_KEY)?;
        if !self.is_undefined(roots_arr) {
            let root_text = root.to_string();
            let rlen = value::to_uint32(self.length_of(roots_arr)?);
            let mut already = false;
            for i in 0..rlen {
                let entry = self.get_index(roots_arr, i)?;
                if self.to_string(entry)? == root_text {
                    already = true;
                    break;
                }
            }
            if !already {
                let s = self.new_string(&root_text)?;
                self.create_data_index(roots_arr, rlen, s)?;
            }
        }

        self.sync_adopted_sheets_for_root(root)?;
        Ok(Val::undef())
    }

    // -----------------------------------------------------------------------
    // CSSRuleList & CSSGroupingRule operations
    // -----------------------------------------------------------------------

    fn require_rule_list_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_CSS_RULE_LIST {
            return Err(self.type_error("Illegal invocation"));
        }
        self.refresh_rule_list_owner_if_needed(cell)?;
        Ok(cell)
    }

    fn refresh_rule_list_owner_if_needed(
        &mut self,
        list_cell: Gc<'gc, JsCell>,
    ) -> Result<(), Fail<'gc>> {
        if let Some(owner) = self
            .scope
            .read_field(list_cell, |c| c.parent())
            .map_err(fail_gc)?
            && self.kind(owner)? == KIND_DOM_STYLE_SHEET
            && self.scope.get(owner).map_err(fail_gc)?.primitive_id() == SHEET_DOM
        {
            let handle = self.dom_cell_handle(owner)?;
            self.cssom_ensure_dom_sheet_initialized(owner, handle)?;
        }
        Ok(())
    }

    /// Number of rules in a `KIND_CSS_RULE_LIST` cell (used by `dom_collections` & `exec_ops`).
    pub(crate) fn css_rule_list_len(
        &mut self,
        list_cell: Gc<'gc, JsCell>,
    ) -> Result<u32, Fail<'gc>> {
        self.refresh_rule_list_owner_if_needed(list_cell)?;
        let Some(arr_cell) = self
            .scope
            .read_field(list_cell, |c| c.target())
            .map_err(fail_gc)?
        else {
            return Ok(0);
        };
        Ok(value::to_uint32(self.length_of(Val::from_cell(arr_cell))?))
    }

    /// Indexed getter for `KIND_CSS_RULE_LIST` (`0 <= index < length`).
    pub(crate) fn css_rule_list_index(
        &mut self,
        list_cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let len = self.css_rule_list_len(list_cell)?;
        if index >= len {
            return Ok(None);
        }
        let Some(arr_cell) = self
            .scope
            .read_field(list_cell, |c| c.target())
            .map_err(fail_gc)?
        else {
            return Ok(None);
        };
        self.get_index(Val::from_cell(arr_cell), index).map(Some)
    }

    pub(super) fn rule_list_length_getter(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let list_cell = self.require_rule_list_cell(this)?;
        let len = self.css_rule_list_len(list_cell)?;
        Ok(Val::number(f64::from(len)))
    }

    pub(super) fn rule_list_item(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let list_cell = self.require_rule_list_cell(this)?;
        let Some(&idx_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let index = self.dom_unsigned_long(idx_arg)?;
        match self.css_rule_list_index(list_cell, index)? {
            Some(rule) => Ok(rule),
            None => Ok(Val::null()),
        }
    }

    pub(super) fn rule_list_iterator(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let list_cell = self.require_rule_list_cell(this)?;
        let len = self.css_rule_list_len(list_cell)?;
        let snap = self.new_array()?;
        for i in 0..len {
            if let Some(v) = self.css_rule_list_index(list_cell, i)? {
                self.create_data_index(snap, i, v)?;
            }
        }
        let values_fn = self.get_str(snap, "values")?;
        self.call_value(values_fn, snap, &[], CallMode::Call)
    }

    fn insert_into_rule_list(
        &mut self,
        list_cell: Gc<'gc, JsCell>,
        sheet_cell: Gc<'gc, JsCell>,
        parent_rule: Option<Gc<'gc, JsCell>>,
        mode: NestingMode,
        rule_text: &str,
        index: u32,
    ) -> Result<u32, Fail<'gc>> {
        let len = self.css_rule_list_len(list_cell)?;
        if index > len {
            return Err(self.dom_exception(
                "IndexSizeError",
                "The index provided is greater than the maximum bound",
            ));
        }
        let Some(parsed) = self.parse_single_inserted_rule(rule_text, mode)? else {
            if mode != NestingMode::TopLevel
                && self
                    .parse_single_inserted_rule(rule_text, NestingMode::TopLevel)?
                    .is_some()
            {
                return Err(self.dom_exception(
                    "HierarchyRequestError",
                    "Rule cannot be nested inside a style rule",
                ));
            }
            return Err(self.dom_exception("SyntaxError", "Failed to parse CSS rule"));
        };
        // CSSOM §6.4.3: `@import` cannot follow any rule other than `@import`,
        // and `@namespace` cannot follow any rule other than `@import` or `@namespace`.
        if mode == NestingMode::TopLevel {
            self.validate_top_level_ordering(list_cell, len, index, parsed.kind)?;
        }

        let new_rule = self.alloc_rule_tree(parsed, sheet_cell, parent_rule)?;
        let old_arr = self
            .scope
            .read_field(list_cell, |c| c.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("CSSRuleList lost its backing array"))?;
        let next_arr = self.new_array()?;
        let next_arr_cell = next_arr
            .cell
            .ok_or_else(|| host("CSSRuleList array missing cell"))?;
        let mut dst = 0u32;
        for i in 0..len {
            if i == index {
                self.create_data_index(next_arr, dst, Val::from_cell(new_rule))?;
                dst = dst.saturating_add(1);
            }
            let existing = self.get_index(Val::from_cell(old_arr), i)?;
            self.create_data_index(next_arr, dst, existing)?;
            dst = dst.saturating_add(1);
        }
        if index == len {
            self.create_data_index(next_arr, dst, Val::from_cell(new_rule))?;
        }
        self.scope
            .mutate_cell(list_cell, |c, token| {
                c.set_target(token.field(next_arr_cell));
            })
            .map_err(fail_gc)?;
        Ok(index)
    }

    fn validate_top_level_ordering(
        &mut self,
        list_cell: Gc<'gc, JsCell>,
        len: u32,
        index: u32,
        new_kind: u32,
    ) -> Result<(), Fail<'gc>> {
        let Some(arr_cell) = self
            .scope
            .read_field(list_cell, |c| c.target())
            .map_err(fail_gc)?
        else {
            return Ok(());
        };
        if new_kind == RULE_IMPORT {
            for i in 0..index {
                let r = self.get_index(Val::from_cell(arr_cell), i)?;
                if let Some(rc) = r.cell
                    && !matches!(
                        self.scope.get(rc).map_err(fail_gc)?.primitive_id(),
                        RULE_IMPORT | RULE_LAYER_STATEMENT
                    )
                {
                    return Err(self.dom_exception(
                        "HierarchyRequestError",
                        "@import rules must precede all other rules",
                    ));
                }
            }
        } else if new_kind == RULE_NAMESPACE {
            for i in 0..index {
                let r = self.get_index(Val::from_cell(arr_cell), i)?;
                if let Some(rc) = r.cell
                    && !matches!(
                        self.scope.get(rc).map_err(fail_gc)?.primitive_id(),
                        RULE_IMPORT | RULE_NAMESPACE | RULE_LAYER_STATEMENT
                    )
                {
                    return Err(self.dom_exception(
                        "InvalidStateError",
                        "@namespace rules must precede style rules",
                    ));
                }
            }
            for i in index..len {
                let r = self.get_index(Val::from_cell(arr_cell), i)?;
                if let Some(rc) = r.cell
                    && self.scope.get(rc).map_err(fail_gc)?.primitive_id() == RULE_IMPORT
                {
                    return Err(self.dom_exception(
                        "InvalidStateError",
                        "@namespace rules cannot precede @import rules",
                    ));
                }
            }
        } else {
            for i in index..len {
                let r = self.get_index(Val::from_cell(arr_cell), i)?;
                if let Some(rc) = r.cell
                    && matches!(
                        self.scope.get(rc).map_err(fail_gc)?.primitive_id(),
                        RULE_IMPORT | RULE_NAMESPACE
                    )
                {
                    if new_kind == RULE_LAYER_STATEMENT
                        && self.scope.get(rc).map_err(fail_gc)?.primitive_id() == RULE_IMPORT
                    {
                        continue;
                    }
                    return Err(self.dom_exception(
                        "HierarchyRequestError",
                        "Rule cannot be inserted before @import or @namespace",
                    ));
                }
            }
        }
        Ok(())
    }

    fn delete_from_rule_list(
        &mut self,
        list_cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<(), Fail<'gc>> {
        let len = self.css_rule_list_len(list_cell)?;
        if index >= len {
            return Err(self.dom_exception(
                "IndexSizeError",
                "The index provided is greater than the maximum bound",
            ));
        }
        let old_arr = self
            .scope
            .read_field(list_cell, |c| c.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("CSSRuleList lost its backing array"))?;
        let next_arr = self.new_array()?;
        let next_arr_cell = next_arr
            .cell
            .ok_or_else(|| host("CSSRuleList array missing cell"))?;
        let mut dst = 0u32;
        for i in 0..len {
            let item = self.get_index(Val::from_cell(old_arr), i)?;
            if i == index {
                if let Some(removed_cell) = item.cell {
                    self.detach_rule_subtree(removed_cell)?;
                }
            } else {
                self.create_data_index(next_arr, dst, item)?;
                dst = dst.saturating_add(1);
            }
        }
        self.scope
            .mutate_cell(list_cell, |c, token| {
                c.set_target(token.field(next_arr_cell));
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // CSSRule & subclasses
    // -----------------------------------------------------------------------

    pub(super) fn require_rule_cell(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_CSS_RULE {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn require_rule_of(
        &mut self,
        this: Val<'gc>,
        pred: impl FnOnce(u32) -> bool,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cell = self.require_rule_cell(this)?;
        let kind = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        if !pred(kind) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    pub(super) fn rule_type_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_cell(this)?;
        let kind = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        let legacy_type = if kind <= RULE_SUPPORTS || kind == RULE_FONT_FEATURE_VALUES {
            kind
        } else {
            0
        };
        Ok(Val::number(f64::from(legacy_type)))
    }

    pub(super) fn rule_css_text_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_cell(this)?;
        let text = self.serialize_rule_cell(cell)?;
        self.new_string(&text)
    }

    pub(super) fn rule_parent_rule_getter(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_cell(this)?;
        match self
            .scope
            .read_field(cell, |c| c.parent())
            .map_err(fail_gc)?
        {
            Some(parent) => Ok(Val::from_cell(parent)),
            None => Ok(Val::null()),
        }
    }

    pub(super) fn rule_parent_sheet_getter(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_cell(this)?;
        match self.scope.read_field(cell, |c| c.home()).map_err(fail_gc)? {
            Some(sheet) => Ok(Val::from_cell(sheet)),
            None => Ok(Val::null()),
        }
    }

    fn grouping_nesting_mode(
        &mut self,
        rule_cell: Gc<'gc, JsCell>,
    ) -> Result<NestingMode, Fail<'gc>> {
        let mut cursor = Some(rule_cell);
        while let Some(curr) = cursor {
            let kind = self.scope.get(curr).map_err(fail_gc)?.primitive_id();
            if kind == RULE_STYLE {
                return Ok(NestingMode::StyleRule);
            }
            if kind == RULE_SCOPE {
                return Ok(NestingMode::ScopeBody);
            }
            cursor = self
                .scope
                .read_field(curr, |c| c.parent())
                .map_err(fail_gc)?;
        }
        Ok(NestingMode::TopLevel)
    }

    pub(super) fn grouping_css_rules_getter(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, is_grouping_rule_kind)?;
        let list = self
            .scope
            .read_field(cell, |c| c.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("CSSGroupingRule missing CSSRuleList"))?;
        Ok(Val::from_cell(list))
    }

    pub(super) fn grouping_insert_rule(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let group_cell = self.require_rule_of(this, is_grouping_rule_kind)?;
        let Some(&rule_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let rule_text = self.to_string(rule_arg)?;
        let index = match args.get(1) {
            Some(&idx) if !self.is_undefined(idx) => self.dom_unsigned_long(idx)?,
            _ => 0,
        };
        let list_cell = self
            .scope
            .read_field(group_cell, |c| c.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("CSSGroupingRule missing CSSRuleList"))?;
        let sheet_cell = match self
            .scope
            .read_field(group_cell, |c| c.home())
            .map_err(fail_gc)?
        {
            Some(s) => s,
            None => {
                // Detached grouping rule still holds a dummy sheet reference if needed;
                // use `group_cell` only if sheet was detached, then clear `home` on child.
                group_cell
            }
        };
        let mode = self.grouping_nesting_mode(group_cell)?;
        let inserted = self.insert_into_rule_list(
            list_cell,
            sheet_cell,
            Some(group_cell),
            mode,
            &rule_text,
            index,
        )?;
        if sheet_cell.compressed().raw() == group_cell.compressed().raw() {
            if let Some(child_val) = self.css_rule_list_index(list_cell, inserted)?
                && let Some(child_cell) = child_val.cell
            {
                self.scope
                    .mutate_cell(child_cell, |c, _| {
                        c.set_home(ae_gc::GcField::null());
                    })
                    .map_err(fail_gc)?;
            }
        } else {
            self.flush_sheet(sheet_cell)?;
        }
        Ok(Val::number(f64::from(inserted)))
    }

    pub(super) fn grouping_delete_rule(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let group_cell = self.require_rule_of(this, is_grouping_rule_kind)?;
        let Some(&idx_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let index = self.dom_unsigned_long(idx_arg)?;
        let list_cell = self
            .scope
            .read_field(group_cell, |c| c.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("CSSGroupingRule missing CSSRuleList"))?;
        self.delete_from_rule_list(list_cell, index)?;
        self.cssom_flush_rule_mutation(group_cell)?;
        Ok(Val::undef())
    }

    pub(super) fn condition_rule_text_getter(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| {
            matches!(k, RULE_MEDIA | RULE_SUPPORTS | RULE_CONTAINER)
        })?;
        let text = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
        self.new_string(&text)
    }

    pub(super) fn media_rule_media_getter(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_MEDIA)?;
        if let Some(existing) = self
            .scope
            .read_field(cell, JsCell::captured_this_field)
            .map_err(fail_gc)?
        {
            return Ok(Val::from_cell(existing));
        }
        let ml = self.alloc_media_list(cell, 1)?;
        self.scope
            .mutate_cell(cell, |c, token| {
                c.extra_mut().set_captured_this(token.field(ml));
            })
            .map_err(fail_gc)?;
        Ok(Val::from_cell(ml))
    }

    pub(super) fn media_rule_set_media(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.media_rule_media_getter(this)?;
        self.media_list_set_media_text(ml, value)
    }

    pub(super) fn style_rule_selector_text(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_STYLE)?;
        let text = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
        self.new_string(&text)
    }

    /// `CSSStyleRule.prototype.selectorText` setter (CSSOM §6.4.2 & CSS Nesting 1 §4.3).
    pub(super) fn style_rule_set_selector_text(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_STYLE)?;
        let raw_sel = self.to_string(value)?;
        let parent_mode = match self
            .scope
            .read_field(cell, |c| c.parent())
            .map_err(fail_gc)?
        {
            Some(parent_rule) => self.grouping_nesting_mode(parent_rule)?,
            None => NestingMode::TopLevel,
        };
        let tokens = parse_component_values_str(&raw_sel);
        if let Some(normalized) = parse_and_normalize_selector_prelude(&tokens, parent_mode) {
            self.scope
                .mutate_cell(cell, |c, _| {
                    c.set_name(normalized);
                })
                .map_err(fail_gc)?;
            self.cssom_flush_rule_mutation(cell)?;
        }
        Ok(Val::undef())
    }

    pub(super) fn rule_style_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| {
            matches!(k, RULE_STYLE | RULE_NESTED_DECLARATIONS | RULE_FONT_FACE)
        })?;
        if let Some(style) = self.scope.read_field(cell, |c| c.env()).map_err(fail_gc)? {
            return Ok(Val::from_cell(style));
        }
        let style = self.alloc_rule_style_declaration(cell)?;
        self.scope
            .mutate_cell(cell, |c, token| {
                c.set_env(token.field(style));
            })
            .map_err(fail_gc)?;
        Ok(Val::from_cell(style))
    }

    pub(super) fn rule_set_style(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let style = self.rule_style_getter(this)?;
        self.style_set_css_text(style, value)
    }

    pub(super) fn layer_block_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_LAYER_BLOCK)?;
        let name = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
        self.new_string(&name)
    }

    pub(super) fn layer_statement_name_list(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_LAYER_STATEMENT)?;
        let names = self.scope.get(cell).map_err(fail_gc)?.keys_slice().to_vec();
        let arr = self.new_array()?;
        for (i, n) in names.iter().enumerate() {
            let s = self.new_string(n)?;
            let idx = u32::try_from(i).unwrap_or(u32::MAX);
            self.create_data_index(arr, idx, s)?;
        }
        Ok(arr)
    }

    pub(super) fn scope_bound_getter(
        &mut self,
        this: Val<'gc>,
        bound_idx: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_SCOPE)?;
        let keys = self.scope.get(cell).map_err(fail_gc)?.keys_slice().to_vec();
        let present = keys.get(bound_idx + 2).is_some_and(|f| f == "1");
        if !present {
            return Ok(Val::null());
        }
        let val = keys.get(bound_idx).cloned().unwrap_or_default();
        self.new_string(&val)
    }

    pub(super) fn property_rule_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_PROPERTY)?;
        let name = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
        self.new_string(&name)
    }

    pub(super) fn property_rule_field(
        &mut self,
        this: Val<'gc>,
        idx: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_PROPERTY)?;
        let val = self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .keys_slice()
            .get(idx)
            .cloned()
            .unwrap_or_default();
        self.new_string(&val)
    }

    pub(super) fn property_rule_inherits(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_PROPERTY)?;
        let flag = self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .keys_slice()
            .get(1)
            .is_some_and(|v| v == "true");
        Ok(Val::bool(flag))
    }

    pub(super) fn property_rule_initial_value(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_PROPERTY)?;
        let keys = self.scope.get(cell).map_err(fail_gc)?.keys_slice().to_vec();
        if keys.get(3).is_some_and(|f| f == "1") {
            let val = keys.get(2).cloned().unwrap_or_default();
            self.new_string(&val)
        } else {
            Ok(Val::null())
        }
    }

    pub(super) fn namespace_rule_uri(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_NAMESPACE)?;
        let uri = self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .keys_slice()
            .get(1)
            .cloned()
            .unwrap_or_default();
        self.new_string(&uri)
    }

    pub(super) fn namespace_rule_prefix(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_NAMESPACE)?;
        let prefix = self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .keys_slice()
            .first()
            .cloned()
            .unwrap_or_default();
        self.new_string(&prefix)
    }

    // -----------------------------------------------------------------------
    // MediaList (CSSOM §6.1)
    // -----------------------------------------------------------------------

    /// `owner_kind`: `0` = `CSSStyleSheet` (`owner.name`), `1` = `CSSMediaRule` (`owner.name`).
    fn alloc_media_list(
        &mut self,
        owner: Gc<'gc, JsCell>,
        owner_kind: u32,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let proto = self.cssom_proto(PROTO_MEDIA_LIST)?;
        self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.set_proto(token.field(proto));
            cell.assign_name(BRAND_MEDIA_LIST);
            cell.set_primitive_id(owner_kind);
            cell.set_target(token.field(owner));
            cell
        })
    }

    fn require_media_list_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.name() != BRAND_MEDIA_LIST {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn media_list_read_text(&mut self, ml_cell: Gc<'gc, JsCell>) -> Result<String, Fail<'gc>> {
        let Some(owner) = self
            .scope
            .read_field(ml_cell, |c| c.target())
            .map_err(fail_gc)?
        else {
            return Ok(String::new());
        };
        Ok(self.scope.get(owner).map_err(fail_gc)?.name().to_owned())
    }

    fn media_list_write_text(
        &mut self,
        ml_cell: Gc<'gc, JsCell>,
        new_text: String,
    ) -> Result<(), Fail<'gc>> {
        let owner_kind = self.scope.get(ml_cell).map_err(fail_gc)?.primitive_id();
        let Some(owner) = self
            .scope
            .read_field(ml_cell, |c| c.target())
            .map_err(fail_gc)?
        else {
            return Ok(());
        };
        self.scope
            .mutate_cell(owner, |c, _| {
                c.set_name(new_text);
            })
            .map_err(fail_gc)?;
        if owner_kind == 0 {
            self.flush_sheet(owner)
        } else {
            self.cssom_flush_rule_mutation(owner)
        }
    }

    fn media_list_items_vec(&mut self, ml_cell: Gc<'gc, JsCell>) -> Result<Vec<String>, Fail<'gc>> {
        let text = self.media_list_read_text(ml_cell)?;
        if text.trim().is_empty() {
            return Ok(Vec::new());
        }
        let cvs = parse_component_values_str(&text);
        Ok(split_top_level_commas(&cvs)
            .into_iter()
            .map(|part| serialize_component_values(trim_whitespace_slice(part)))
            .filter(|s| !s.is_empty())
            .collect())
    }

    pub(super) fn media_list_media_text(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.require_media_list_cell(this)?;
        let text = self.media_list_read_text(ml)?;
        self.new_string(&text)
    }

    pub(super) fn media_list_set_media_text(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.require_media_list_cell(this)?;
        let raw = if self.is_null(value) {
            String::new()
        } else {
            self.to_string(value)?
        };
        let normalized = if raw.trim().is_empty() {
            String::new()
        } else {
            split_top_level_commas(&parse_component_values_str(&raw))
                .into_iter()
                .map(|p| serialize_component_values(trim_whitespace_slice(p)))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        };
        self.media_list_write_text(ml, normalized)?;
        Ok(Val::undef())
    }

    pub(super) fn media_list_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.require_media_list_cell(this)?;
        let len = u32::try_from(self.media_list_items_vec(ml)?.len()).unwrap_or(u32::MAX);
        Ok(Val::number(f64::from(len)))
    }

    pub(super) fn media_list_item(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.require_media_list_cell(this)?;
        let idx = usize::try_from(self.dom_unsigned_long(index)?).unwrap_or(usize::MAX);
        let items = self.media_list_items_vec(ml)?;
        match items.get(idx) {
            Some(item) => self.new_string(item),
            None => Ok(Val::null()),
        }
    }

    pub(super) fn media_list_append(
        &mut self,
        this: Val<'gc>,
        medium: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.require_media_list_cell(this)?;
        let med = serialize_component_values(trim_whitespace_slice(&parse_component_values_str(
            &self.to_string(medium)?,
        )));
        let mut items = self.media_list_items_vec(ml)?;
        items.retain(|m| !m.eq_ignore_ascii_case(&med));
        if !med.is_empty() {
            items.push(med);
        }
        self.media_list_write_text(ml, items.join(", "))?;
        Ok(Val::undef())
    }

    pub(super) fn media_list_delete(
        &mut self,
        this: Val<'gc>,
        medium: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.require_media_list_cell(this)?;
        let med = serialize_component_values(trim_whitespace_slice(&parse_component_values_str(
            &self.to_string(medium)?,
        )));
        let mut items = self.media_list_items_vec(ml)?;
        let before = items.len();
        items.retain(|m| !m.eq_ignore_ascii_case(&med));
        if items.len() == before {
            return Err(self.dom_exception("NotFoundError", "Medium not found in MediaList"));
        }
        self.media_list_write_text(ml, items.join(", "))?;
        Ok(Val::undef())
    }

    pub(super) fn element_computed_style_map(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let proto = self
            .get_str(Val::from_cell(cache), PROTO_STYLE_PROP_MAP_RO)?
            .cell
            .ok_or_else(|| host("StylePropertyMapReadOnly prototype missing"))?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.set_proto(token.field(proto));
            cell.assign_name("StylePropertyMapReadOnly");
            cell.set_text(handle.to_string());
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    fn style_map_element_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let borrowed = self.scope.get(cell).map_err(fail_gc)?;
        if borrowed.name() != "StylePropertyMapReadOnly" {
            return Err(self.type_error("Illegal invocation"));
        }
        let raw = borrowed.text().to_owned();
        raw.parse::<u64>()
            .map_err(|_| self.type_error("Illegal invocation"))
    }

    pub(super) fn style_property_map_get(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.style_map_element_handle(this)?;
        let Some(&prop_arg) = args.first() else {
            return Err(self.type_error("StylePropertyMapReadOnly.get requires 1 argument"));
        };
        let property = self.to_string(prop_arg)?;
        if !property.starts_with("--")
            && !self.dom_host_call_raw(|h| {
                Ok::<bool, crate::DomHostError>(h.css_supports_declaration(&property, "initial"))
            })?
        {
            return Err(self.type_error(&format!("Invalid property name: {property}")));
        }
        let val = self.dom_host_call(|h| h.typed_om_property_value(handle, &property))?;
        let Some(serialized) = val else {
            return Ok(Val::undef());
        };
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let proto = self
            .get_str(Val::from_cell(cache), PROTO_CSS_STYLE_VALUE)?
            .cell
            .ok_or_else(|| host("CSSStyleValue prototype missing"))?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.set_proto(token.field(proto));
            cell.assign_name("CSSStyleValue");
            cell.set_text(serialized);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    pub(super) fn style_property_map_has(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let got = self.style_property_map_get(this, args)?;
        Ok(Val::bool(!self.is_undefined(got)))
    }

    pub(super) fn style_property_map_size(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.style_map_element_handle(this)?;
        let names = self.dom_host_call(|h| h.computed_property_names(handle, None))?;
        #[allow(clippy::cast_precision_loss)]
        Ok(Val::number(names.len() as f64))
    }

    pub(super) fn css_style_value_to_string(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let borrowed = self.scope.get(cell).map_err(fail_gc)?;
        if borrowed.name() != "CSSStyleValue" {
            return Err(self.type_error("Illegal invocation"));
        }
        let text = borrowed.text().to_owned();
        self.new_string(&text)
    }

    pub(super) fn element_get_animations(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let names = self.dom_host_call(|h| h.active_css_animations(handle))?;
        let arr = self.new_array()?;
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let anim_proto = self
            .get_str(Val::from_cell(cache), "waAnimationProto")?
            .cell;
        for (idx, name) in names.into_iter().enumerate() {
            let anim = self.new_object()?;
            if let Some(anim_cell) = anim.cell {
                if let Some(proto_cell) = anim_proto {
                    self.scope
                        .write_field(anim_cell, |c| c.proto(), Some(proto_cell))
                        .map_err(fail_gc)?;
                }
                let name_val = self.new_string(&name)?;
                self.def_val(
                    anim_cell,
                    &PKey::Str("animationName".into()),
                    name_val,
                    false,
                    true,
                    true,
                )?;
            }
            let idx_u32 = u32::try_from(idx).unwrap_or(u32::MAX);
            self.create_data_index(arr, idx_u32, anim)?;
        }
        Ok(arr)
    }

    /// The element handle when `this` is an SVG element with one of the given
    /// local names.
    fn require_svg_element(&mut self, this: Val<'gc>, names: &[&str]) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let ns = self.dom_host_call(|h| h.namespace_uri(handle))?;
        let local = self.dom_host_call(|h| h.local_name(handle))?;
        if ns.as_deref() != Some("http://www.w3.org/2000/svg") || !names.contains(&local.as_str()) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    pub(super) fn svg_set_current_time(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.require_svg_element(this, &["svg"])?;
        let seconds = match args.first() {
            Some(&value) => self.to_number(value)?,
            None => 0.0,
        };
        self.dom_host_call(|h| h.svg_set_current_time(handle, seconds))?;
        Ok(Val::undef())
    }

    pub(super) fn svg_get_current_time(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.require_svg_element(this, &["svg"])?;
        let seconds = self.dom_host_call(|h| h.svg_current_time(handle))?;
        Ok(Val::number(seconds))
    }

    pub(super) fn svg_set_paused(
        &mut self,
        this: Val<'gc>,
        paused: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.require_svg_element(this, &["svg"])?;
        self.dom_host_call(|h| h.svg_pause_animations(handle, paused))?;
        Ok(Val::undef())
    }

    pub(super) fn svg_animations_paused_native(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.require_svg_element(this, &["svg"])?;
        let paused = self.dom_host_call(|h| h.svg_animations_paused(handle))?;
        Ok(Val::bool(paused))
    }

    pub(super) fn svg_begin_or_end_element(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        end: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.require_svg_element(
            this,
            &["animate", "set", "animateTransform", "animateMotion"],
        )?;
        let offset_ms = match args.first() {
            Some(&value) => self.to_number(value)? * 1000.0,
            None => 0.0,
        };
        if end {
            self.dom_host_call(|h| h.svg_animation_end(handle, offset_ms))?;
        } else {
            self.dom_host_call(|h| h.svg_animation_begin(handle, offset_ms))?;
        }
        Ok(Val::undef())
    }

    fn require_svg_text_content_element(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let ns = self.dom_host_call(|h| h.namespace_uri(handle))?;
        let local = self.dom_host_call(|h| h.local_name(handle))?;
        if ns.as_deref() != Some("http://www.w3.org/2000/svg")
            || !matches!(local.as_str(), "text" | "tspan" | "textPath")
        {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    pub(super) fn svg_get_number_of_chars(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.require_svg_text_content_element(this)?;
        let count = self.dom_host_call(|h| h.svg_text_char_count(handle))?;
        Ok(Val::number(f64::from(count)))
    }

    pub(super) fn svg_get_start_pos_of_char(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.require_svg_text_content_element(this)?;
        let Some(&idx_arg) = args.first() else {
            return Err(self.type_error("getStartPositionOfChar requires 1 argument"));
        };
        let n = self.to_number(idx_arg)?;
        let charnum = value::to_uint32(n);
        let (x, y) = self.dom_host_call(|h| h.svg_text_char_start_pos(handle, charnum))?;
        let pt = self.new_object()?;
        if let Some(pt_cell) = pt.cell {
            self.def_val(
                pt_cell,
                &PKey::Str("x".into()),
                Val::number(x),
                false,
                true,
                true,
            )?;
            self.def_val(
                pt_cell,
                &PKey::Str("y".into()),
                Val::number(y),
                false,
                true,
                true,
            )?;
        }
        Ok(pt)
    }
}

impl crate::Realm {
    /// Updates the host pointer position and fires synthetic mouse boundary/move
    /// events without exposing a non-standard global to page scripts.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when a dispatched mouse listener throws.
    pub fn set_pointer_position(&mut self, x: f64, y: f64) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.dom_set_pointer_position(&[Val::number(x), Val::number(y)])
                .map(|_| ())
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }
}

impl<'gc> Interp<'gc> {
    pub(super) fn dom_set_pointer_position(
        &mut self,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let x = self.to_number(args.first().copied().unwrap_or_else(Val::undef))?;
        let y = self.to_number(args.get(1).copied().unwrap_or_else(Val::undef))?;
        if x.is_finite() && y.is_finite() {
            let (previous, current) = self.dom_host_call(|h| h.set_pointer_position(x, y))?;
            if previous != current {
                if let Some(previous) = previous {
                    self.dom_fire_pointer_mouse_event(previous, "mouseout", x, y, current)?;
                }
                if let Some(current) = current {
                    self.dom_fire_pointer_mouse_event(current, "mouseover", x, y, previous)?;
                }
            }
            if let Some(current) = current {
                self.dom_fire_pointer_mouse_event(current, "mousemove", x, y, None)?;
            }
        }
        Ok(Val::undef())
    }

    /// Fires one untrusted mouse event produced by the synthetic pointer
    /// position bridge. The event uses the real `MouseEvent` constructor and
    /// dispatch machinery; only its input provenance is synthetic.
    fn dom_fire_pointer_mouse_event(
        &mut self,
        target_handle: u64,
        type_name: &str,
        x: f64,
        y: f64,
        related_handle: Option<u64>,
    ) -> Result<(), Fail<'gc>> {
        let target = self.dom_wrap(target_handle)?;
        let name = self.new_string(type_name)?;
        let init = self.new_object()?;
        self.set_str(init, "bubbles", Val::bool(true), true)?;
        self.set_str(init, "cancelable", Val::bool(true), true)?;
        self.set_str(init, "composed", Val::bool(true), true)?;
        self.set_str(init, "clientX", Val::number(x), true)?;
        self.set_str(init, "clientY", Val::number(y), true)?;
        self.set_str(init, "screenX", Val::number(x), true)?;
        self.set_str(init, "screenY", Val::number(y), true)?;
        self.set_str(init, "button", Val::number(0.0), true)?;
        self.set_str(init, "buttons", Val::number(0.0), true)?;
        let related = match related_handle {
            Some(handle) => self.dom_wrap(handle)?,
            None => Val::null(),
        };
        self.set_str(init, "relatedTarget", related, true)?;
        let event = self.dom_mouse_event_constructor(name, init, Val::undef(), true, 1)?;
        self.dom_dispatch_event(target, event, 1)?;
        Ok(())
    }

    /// Queues asynchronous event-loop tasks for any `<link rel="stylesheet">`
    /// elements connected or mutated by the immediately preceding DOM call.
    ///
    /// Spec: WHATWG HTML §4.2.4 & §4.2.4.11 — stylesheet `load` / `error`
    /// events fire on a queued networking task so listeners attached
    /// synchronously after `appendChild(link)` observe the event.
    pub(crate) fn queue_pending_stylesheet_links(&mut self) {
        let handles = match self.dom_host.as_mut() {
            Some(dom) => dom.take_pending_stylesheet_links(),
            None => return,
        };
        if handles.is_empty() {
            return;
        }
        let Ok(cache) = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map(Val::from_cell)
        else {
            return;
        };
        let Ok(task_fn) = self.get_str(cache, KEY_LINK_LOAD_TASK_FN) else {
            return;
        };
        if task_fn.cell.is_none() {
            return;
        }
        let _ = self.with_native_roots(|vm| {
            let task_fn_root = vm.root_native(task_fn);
            for handle in handles {
                let handle_arg = vm.new_string(&handle.to_string())?;
                vm.queue_event_loop_task(task_fn_root.get(vm), &[handle_arg])?;
            }
            Ok(())
        });
    }

    /// Executes one queued `<link rel="stylesheet">` resource load task and
    /// dispatches `load` or `error` on the `<link>` element.
    ///
    /// Spec: WHATWG HTML §4.2.4.11 ("Link type `stylesheet`").
    pub(super) fn dom_link_load_task_run(
        &mut self,
        handle_val: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Ok(handle) = self.to_string(handle_val)?.parse::<u64>() else {
            return Ok(Val::undef());
        };
        let outcome = self.dom_host_call_raw(|host| host.load_linked_stylesheet(handle))?;
        match outcome {
            crate::LinkedStylesheetOutcome::Skip => {}
            crate::LinkedStylesheetOutcome::Loaded => {
                self.fire_element_load(handle)?;
            }
            crate::LinkedStylesheetOutcome::Failed => {
                self.fire_element_error(handle)?;
            }
        }
        Ok(Val::undef())
    }
}
