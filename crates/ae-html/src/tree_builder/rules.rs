//! Insertion-mode token rules for HTML tree construction.
//!
//! Spec: WHATWG HTML §13.2.6.4.1–§13.2.6.4.23 and §13.2.6.5.

use super::{
    InsertionMode, MAX_OPEN_ELEMENTS_DEPTH, ProcessResult as R, Scope, SplitStatus, TreeBuilder,
    TreeToken,
};
use crate::dom::Namespace;
use crate::tokenizer::{TagToken, TokenizerState};

fn start(tag: &TagToken, names: &[&str]) -> bool {
    !tag.is_end_tag && names.contains(&tag.name.as_str())
}

fn end(tag: &TagToken, names: &[&str]) -> bool {
    tag.is_end_tag && names.contains(&tag.name.as_str())
}

fn end_any(tag: &TagToken) -> bool {
    tag.is_end_tag
}

fn any_space(text: &str) -> bool {
    text.bytes()
        .any(|b| !matches!(b, b'\t' | b'\n' | 0x0c | b' '))
}

fn reprocess(mode: InsertionMode, token: TreeToken) -> R {
    R::Reprocess(mode, token)
}

impl TreeBuilder<'_> {
    /// Dispatches a token in one insertion mode.
    ///
    /// Spec: WHATWG HTML §13.2.6.4.
    pub(super) fn step(&mut self, mode: InsertionMode, token: TreeToken) -> R {
        match mode {
            InsertionMode::Initial => self.step_initial(token),
            InsertionMode::BeforeHtml => self.step_before_html(token),
            InsertionMode::BeforeHead => self.step_before_head(token),
            InsertionMode::InHead => self.step_in_head(token),
            InsertionMode::InHeadNoscript => self.step_in_head_noscript(token),
            InsertionMode::AfterHead => self.step_after_head(token),
            InsertionMode::InBody => self.step_in_body(token),
            InsertionMode::Text => self.step_text(token),
            InsertionMode::InTable => self.step_in_table(token),
            InsertionMode::InTableText => self.step_in_table_text(token),
            InsertionMode::InCaption => self.step_in_caption(token),
            InsertionMode::InColumnGroup => self.step_in_column_group(token),
            InsertionMode::InTableBody => self.step_in_table_body(token),
            InsertionMode::InRow => self.step_in_row(token),
            InsertionMode::InCell => self.step_in_cell(token),
            InsertionMode::InSelect => self.step_in_select(token),
            InsertionMode::InSelectInTable => self.step_in_select_in_table(token),
            InsertionMode::InTemplate => self.step_in_template(token),
            InsertionMode::AfterBody => self.step_after_body(token),
            InsertionMode::InFrameset => self.step_in_frameset(token),
            InsertionMode::AfterFrameset => self.step_after_frameset(token),
            InsertionMode::AfterAfterBody => self.step_after_after_body(token),
            InsertionMode::AfterAfterFrameset => self.step_after_after_frameset(token),
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.1.
    fn step_initial(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Characters(SplitStatus::NotSplit, text) => R::SplitWhitespace(text),
            TreeToken::Characters(SplitStatus::Whitespace, _) => R::Done,
            TreeToken::Comment(text) => self.append_comment_to_doc(text),
            token => {
                self.parse_error("expected-doctype");
                self.document_mut()
                    .set_quirks_mode(crate::QuirksMode::Quirks);
                reprocess(InsertionMode::BeforeHtml, token)
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.2.
    fn step_before_html(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Characters(SplitStatus::NotSplit, text) => R::SplitWhitespace(text),
            TreeToken::Characters(SplitStatus::Whitespace, _) => R::Done,
            TreeToken::Comment(text) => self.append_comment_to_doc(text),
            TreeToken::Tag(tag) if start(&tag, &["html"]) => {
                self.create_root(tag.attrs);
                self.set_mode(InsertionMode::BeforeHead);
                R::Done
            }
            TreeToken::Tag(tag) if end(&tag, &["head", "body", "html", "br"]) => {
                self.create_root(Vec::new());
                reprocess(InsertionMode::BeforeHead, TreeToken::Tag(tag))
            }
            TreeToken::Tag(tag) if end_any(&tag) => self.unexpected(&TreeToken::Tag(tag)),
            token => {
                self.create_root(Vec::new());
                reprocess(InsertionMode::BeforeHead, token)
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.3.
    fn step_before_head(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Characters(SplitStatus::NotSplit, text) => R::SplitWhitespace(text),
            TreeToken::Characters(SplitStatus::Whitespace, _) => R::Done,
            TreeToken::Comment(text) => self.append_comment(text),
            TreeToken::Tag(tag) if start(&tag, &["html"]) => self.step_in_body(TreeToken::Tag(tag)),
            TreeToken::Tag(tag) if start(&tag, &["head"]) => {
                let head = self.insert_element_for(tag);
                self.set_head_element(head);
                self.set_mode(InsertionMode::InHead);
                R::Done
            }
            TreeToken::Tag(tag) if end(&tag, &["head", "body", "html", "br"]) => {
                let head = self.insert_phantom("head");
                self.set_head_element(head);
                reprocess(InsertionMode::InHead, TreeToken::Tag(tag))
            }
            TreeToken::Tag(tag) if end_any(&tag) => self.unexpected(&TreeToken::Tag(tag)),
            token => {
                let head = self.insert_phantom("head");
                self.set_head_element(head);
                reprocess(InsertionMode::InHead, token)
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.4.
    fn step_in_head(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Characters(SplitStatus::NotSplit, text) => R::SplitWhitespace(text),
            TreeToken::Characters(SplitStatus::Whitespace, text) => self.append_text(text),
            TreeToken::Comment(text) => self.append_comment(text),
            TreeToken::Tag(tag) if start(&tag, &["html"]) => self.step_in_body(TreeToken::Tag(tag)),
            TreeToken::Tag(tag)
                if start(&tag, &["base", "basefont", "bgsound", "link", "meta"]) =>
            {
                self.insert_and_pop_element_for(tag);
                R::DoneAckSelfClosing
            }
            TreeToken::Tag(tag) if start(&tag, &["title"]) => {
                self.parse_raw_data(tag, TokenizerState::Rcdata)
            }
            TreeToken::Tag(tag) if start(&tag, &["noscript"]) && !self.scripting_enabled() => {
                self.insert_element_for(tag);
                self.set_mode(InsertionMode::InHeadNoscript);
                R::Done
            }
            TreeToken::Tag(tag) if start(&tag, &["noframes", "style", "noscript"]) => {
                self.parse_raw_data(tag, TokenizerState::Rawtext)
            }
            TreeToken::Tag(tag) if start(&tag, &["script"]) => self.insert_script_element(tag),
            TreeToken::Tag(tag) if end(&tag, &["head"]) => {
                self.pop();
                self.set_mode(InsertionMode::AfterHead);
                R::Done
            }
            TreeToken::Tag(tag) if end(&tag, &["body", "html", "br"]) => {
                self.pop();
                reprocess(InsertionMode::AfterHead, TreeToken::Tag(tag))
            }
            TreeToken::Tag(tag) if start(&tag, &["template"]) => self.start_template(tag),
            TreeToken::Tag(tag) if end(&tag, &["template"]) => self.end_template(tag),
            TreeToken::Tag(tag) if start(&tag, &["head"]) || end_any(&tag) => {
                self.unexpected(&TreeToken::Tag(tag))
            }
            token => {
                self.pop();
                reprocess(InsertionMode::AfterHead, token)
            }
        }
    }

    fn start_template(&mut self, tag: TagToken) -> R {
        self.push_formatting_marker();
        self.set_frameset_ok(false);
        self.set_mode(InsertionMode::InTemplate);
        self.template_modes().push(InsertionMode::InTemplate);
        if self.should_attach_declarative_shadow(&tag)
            && self.open_elements.len() < MAX_OPEN_ELEMENTS_DEPTH - 1
        {
            let Some(host) = self.adjusted_current_node() else {
                self.insert_element_for(tag);
                return R::Done;
            };
            let template = self.insert_foreign_element(tag.clone(), Namespace::Html, true);
            if !self.attach_declarative_shadow(&tag, host, template) {
                self.pop();
                self.insert_element_for(tag);
            }
        } else {
            self.insert_element_for(tag);
        }
        R::Done
    }

    fn end_template(&mut self, tag: TagToken) -> R {
        if !self.in_template_contents() {
            return self.unexpected(&TreeToken::Tag(tag));
        }
        self.generate_implied_end_tags(true);
        self.expect_to_close("template");
        self.clear_active_formatting_to_marker();
        self.template_modes().pop();
        self.set_mode(self.reset_insertion_mode());
        R::Done
    }

    /// Spec: WHATWG HTML §13.2.6.4.5.
    fn step_in_head_noscript(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Tag(tag) if start(&tag, &["html"]) => self.step_in_body(TreeToken::Tag(tag)),
            TreeToken::Tag(tag) if end(&tag, &["noscript"]) => {
                self.pop();
                self.set_mode(InsertionMode::InHead);
                R::Done
            }
            TreeToken::Characters(SplitStatus::NotSplit, text) => R::SplitWhitespace(text),
            TreeToken::Characters(SplitStatus::Whitespace, _) | TreeToken::Comment(_) => {
                self.step_in_head(token)
            }
            TreeToken::Tag(tag)
                if start(
                    &tag,
                    &["basefont", "bgsound", "link", "meta", "noframes", "style"],
                ) =>
            {
                self.step_in_head(TreeToken::Tag(tag))
            }
            TreeToken::Tag(tag) if end(&tag, &["br"]) => {
                self.noscript_fallback(TreeToken::Tag(tag))
            }
            TreeToken::Tag(tag) if start(&tag, &["head", "noscript"]) || end_any(&tag) => {
                self.unexpected(&TreeToken::Tag(tag))
            }
            token => self.noscript_fallback(token),
        }
    }

    fn noscript_fallback(&mut self, token: TreeToken) -> R {
        self.parse_error("unexpected-token-in-head-noscript");
        self.pop();
        reprocess(InsertionMode::InHead, token)
    }

    /// Spec: WHATWG HTML §13.2.6.4.6.
    fn step_after_head(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Characters(SplitStatus::NotSplit, text) => R::SplitWhitespace(text),
            TreeToken::Characters(SplitStatus::Whitespace, text) => self.append_text(text),
            TreeToken::Comment(text) => self.append_comment(text),
            TreeToken::Tag(tag) if start(&tag, &["html"]) => self.step_in_body(TreeToken::Tag(tag)),
            TreeToken::Tag(tag) if start(&tag, &["body"]) => {
                self.insert_element_for(tag);
                self.set_frameset_ok(false);
                self.set_mode(InsertionMode::InBody);
                R::Done
            }
            TreeToken::Tag(tag) if start(&tag, &["frameset"]) => {
                self.insert_element_for(tag);
                self.set_mode(InsertionMode::InFrameset);
                R::Done
            }
            TreeToken::Tag(tag)
                if start(
                    &tag,
                    &[
                        "base", "basefont", "bgsound", "link", "meta", "noframes", "script",
                        "style", "template", "title",
                    ],
                ) =>
            {
                self.parse_error("misplaced-head-content");
                if let Some(head) = self.head_element() {
                    self.push(head);
                    let result = self.step_in_head(TreeToken::Tag(tag));
                    self.remove_from_stack(head);
                    result
                } else {
                    R::Done
                }
            }
            TreeToken::Tag(tag) if end(&tag, &["template"]) => {
                self.step_in_head(TreeToken::Tag(tag))
            }
            TreeToken::Tag(tag) if end(&tag, &["body", "html", "br"]) => {
                self.insert_phantom("body");
                reprocess(InsertionMode::InBody, TreeToken::Tag(tag))
            }
            TreeToken::Tag(tag) if start(&tag, &["head"]) || end_any(&tag) => {
                self.unexpected(&TreeToken::Tag(tag))
            }
            token => {
                self.insert_phantom("body");
                reprocess(InsertionMode::InBody, token)
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.7.
    fn step_in_body(&mut self, token: TreeToken) -> R {
        match token {
            // The tokenizer reports `unexpected-null-character` for every U+0000 code point,
            // so tree construction ignores the token without a second diagnostic. §13.2.6.4.7
            // requires the tree side to ignore the token; html5lib 1.1, the diagnostic oracle
            // for the corpus, counts the condition once.
            TreeToken::NullCharacter => R::Done,
            TreeToken::Characters(_, text) => {
                self.reconstruct_active_formatting_elements();
                if any_space(&text) {
                    self.set_frameset_ok(false);
                }
                self.append_text(text)
            }
            TreeToken::Comment(text) => self.append_comment(text),
            TreeToken::Eof => {
                if self.template_modes().is_empty() {
                    self.check_body_end();
                    self.stop_parsing()
                } else {
                    self.step_in_template(TreeToken::Eof)
                }
            }
            TreeToken::Tag(tag) => self.step_in_body_tag(tag),
        }
    }

    fn step_in_body_tag(&mut self, mut tag: TagToken) -> R {
        let name = tag.name.as_str();
        if tag.is_end_tag {
            self.in_body_end_tag(tag)
        } else {
            match name {
                "html" => {
                    self.parse_error("unexpected-html-start-tag");
                    if !self.in_template_contents()
                        && let Some(html) = self.html_element_slot()
                    {
                        self.add_attrs_if_missing(html, &tag.attrs);
                    }
                    R::Done
                }
                "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                | "style" | "template" | "title" => self.step_in_head(TreeToken::Tag(tag)),
                "body" => {
                    self.parse_error("unexpected-body-start-tag");
                    if self.open_elements().len() != 1
                        && !self.in_template_contents()
                        && let Some(body) = self.body_element_slot()
                    {
                        self.set_frameset_ok(false);
                        self.add_attrs_if_missing(body, &tag.attrs);
                    }
                    R::Done
                }
                "frameset" => {
                    self.parse_error("unexpected-frameset-start-tag");
                    if !self.frameset_ok() {
                        return R::Done;
                    }
                    let Some(body) = self.body_element_slot() else {
                        return R::Done;
                    };
                    self.document_mut().remove_from_parent(body);
                    self.open_elements_mut().truncate(1);
                    self.insert_element_for(tag);
                    self.set_mode(InsertionMode::InFrameset);
                    R::Done
                }
                "address" | "article" | "aside" | "blockquote" | "center" | "details"
                | "dialog" | "dir" | "div" | "dl" | "fieldset" | "figcaption" | "figure"
                | "footer" | "header" | "hgroup" | "main" | "menu" | "nav" | "ol" | "p"
                | "search" | "section" | "summary" | "ul" => {
                    self.close_p_element_in_button_scope();
                    self.insert_element_for(tag);
                    R::Done
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    self.close_p_element_in_button_scope();
                    if self.current_node_is_heading() {
                        self.parse_error("nested-heading");
                        self.pop();
                    }
                    self.insert_element_for(tag);
                    R::Done
                }
                "pre" | "listing" => {
                    self.close_p_element_in_button_scope();
                    self.insert_element_for(tag);
                    self.set_ignore_lf(true);
                    self.set_frameset_ok(false);
                    R::Done
                }
                "form" => {
                    if self.form_element().is_some() && !self.in_template_contents() {
                        self.parse_error("nested-form");
                    } else {
                        self.close_p_element_in_button_scope();
                        let element = self.insert_element_for(tag);
                        if !self.in_template_contents() {
                            self.set_form_element(Some(element));
                        }
                    }
                    R::Done
                }
                "li" | "dd" | "dt" => self.list_item_start(tag),
                "plaintext" => {
                    self.close_p_element_in_button_scope();
                    self.insert_element_for(tag);
                    R::ToPlaintext
                }
                "button" => {
                    if self.in_scope_named(Scope::Default, "button") {
                        self.parse_error("nested-button");
                        self.generate_implied_end_tags(false);
                        self.pop_until_named("button");
                    }
                    self.reconstruct_active_formatting_elements();
                    self.insert_element_for(tag);
                    self.set_frameset_ok(false);
                    R::Done
                }
                "a" => {
                    self.handle_misnested_a_tags(&tag);
                    self.reconstruct_active_formatting_elements();
                    self.create_formatting_element_for(tag);
                    R::Done
                }
                "b" | "big" | "code" | "em" | "font" | "i" | "s" | "small" | "strike"
                | "strong" | "tt" | "u" => {
                    self.reconstruct_active_formatting_elements();
                    self.create_formatting_element_for(tag);
                    R::Done
                }
                "nobr" => {
                    self.reconstruct_active_formatting_elements();
                    if self.in_scope_named(Scope::Default, "nobr") {
                        self.parse_error("nested-nobr");
                        self.adoption_agency("nobr");
                        self.reconstruct_active_formatting_elements();
                    }
                    self.create_formatting_element_for(tag);
                    R::Done
                }
                "applet" | "marquee" | "object" => {
                    self.reconstruct_active_formatting_elements();
                    self.insert_element_for(tag);
                    self.active_formatting_marker();
                    self.set_frameset_ok(false);
                    R::Done
                }
                "table" => {
                    if self.quirks_mode() != crate::QuirksMode::Quirks {
                        self.close_p_element_in_button_scope();
                    }
                    self.insert_element_for(tag);
                    self.set_frameset_ok(false);
                    self.set_mode(InsertionMode::InTable);
                    R::Done
                }
                "area" | "br" | "embed" | "img" | "keygen" | "wbr" | "input" => {
                    let hidden_input = name == "input" && Self::is_type_hidden(&tag);
                    self.reconstruct_active_formatting_elements();
                    self.insert_and_pop_element_for(tag);
                    if !hidden_input {
                        self.set_frameset_ok(false);
                    }
                    R::DoneAckSelfClosing
                }
                "param" | "source" | "track" => {
                    self.insert_and_pop_element_for(tag);
                    R::DoneAckSelfClosing
                }
                "hr" => {
                    self.close_p_element_in_button_scope();
                    self.insert_and_pop_element_for(tag);
                    self.set_frameset_ok(false);
                    R::DoneAckSelfClosing
                }
                "image" => {
                    self.parse_error("image-start-tag");
                    "img".clone_into(&mut tag.name);
                    self.step_in_body_tag(tag)
                }
                "textarea" => {
                    self.set_ignore_lf(true);
                    self.set_frameset_ok(false);
                    self.parse_raw_data(tag, TokenizerState::Rcdata)
                }
                "xmp" => {
                    self.close_p_element_in_button_scope();
                    self.reconstruct_active_formatting_elements();
                    self.set_frameset_ok(false);
                    self.parse_raw_data(tag, TokenizerState::Rawtext)
                }
                "iframe" => {
                    self.set_frameset_ok(false);
                    self.parse_raw_data(tag, TokenizerState::Rawtext)
                }
                "noembed" => self.parse_raw_data(tag, TokenizerState::Rawtext),
                "select" => {
                    self.reconstruct_active_formatting_elements();
                    self.insert_element_for(tag);
                    self.set_frameset_ok(false);
                    let next = match self.mode() {
                        InsertionMode::InTable
                        | InsertionMode::InCaption
                        | InsertionMode::InTableBody
                        | InsertionMode::InRow
                        | InsertionMode::InCell => InsertionMode::InSelectInTable,
                        _ => InsertionMode::InSelect,
                    };
                    self.set_mode(next);
                    R::Done
                }
                "optgroup" | "option" => {
                    if self.current_node_named("option") {
                        self.pop();
                    }
                    self.reconstruct_active_formatting_elements();
                    self.insert_element_for(tag);
                    R::Done
                }
                "rb" | "rtc" => {
                    if self.in_scope_named(Scope::Default, "ruby") {
                        self.generate_implied_end_tags(false);
                    }
                    if !self.current_node_named("ruby") {
                        self.parse_error("misnested-ruby");
                    }
                    self.insert_element_for(tag);
                    R::Done
                }
                "rp" | "rt" => {
                    if self.in_scope_named(Scope::Default, "ruby") {
                        self.generate_implied_end_except("rtc");
                    }
                    if !self.current_node_named("rtc") && !self.current_node_named("ruby") {
                        self.parse_error("misnested-ruby");
                    }
                    self.insert_element_for(tag);
                    R::Done
                }
                "math" => self.enter_foreign(tag, Namespace::MathMl),
                "svg" => self.enter_foreign(tag, Namespace::Svg),
                "caption" | "col" | "colgroup" | "frame" | "head" | "tbody" | "td" | "tfoot"
                | "th" | "thead" | "tr" => self.unexpected(&TreeToken::Tag(tag)),
                "noscript" if self.scripting_enabled() => {
                    self.parse_raw_data(tag, TokenizerState::Rawtext)
                }
                _ => {
                    self.reconstruct_active_formatting_elements();
                    self.insert_element_for(tag);
                    R::Done
                }
            }
        }
    }

    fn active_formatting_marker(&mut self) {
        self.push_formatting_marker();
    }

    fn list_item_start(&mut self, tag: TagToken) -> R {
        self.set_frameset_ok(false);
        let target_names: &[&str] = if tag.name == "li" {
            &["li"]
        } else {
            &["dd", "dt"]
        };
        let mut to_close = None;
        for &node in self.open_elements().iter().rev() {
            if let Some((ns, node_name)) = self.element_name(node) {
                if ns == Namespace::Html && target_names.contains(&node_name) {
                    to_close = Some(node_name.to_owned());
                    break;
                }
                let excluded =
                    ns == Namespace::Html && matches!(node_name, "address" | "div" | "p");
                if !excluded && self.special_node_for_list(node) {
                    break;
                }
            }
        }
        if let Some(close) = to_close {
            self.generate_implied_end_except(&close);
            self.expect_to_close(&close);
        }
        self.close_p_element_in_button_scope();
        self.insert_element_for(tag);
        R::Done
    }

    fn special_node_for_list(&self, node: ae_base::NodeSlot) -> bool {
        // This predicate mirrors the special-element scan while exempting address/div/p,
        // as required by the li/dd/dt start-tag algorithm.
        self.element_name(node).is_some_and(|(ns, tag)| {
            ns == Namespace::Html
                && matches!(
                    tag,
                    "applet"
                        | "area"
                        | "article"
                        | "aside"
                        | "base"
                        | "basefont"
                        | "bgsound"
                        | "blockquote"
                        | "body"
                        | "br"
                        | "button"
                        | "caption"
                        | "center"
                        | "col"
                        | "colgroup"
                        | "dd"
                        | "details"
                        | "dir"
                        | "dl"
                        | "dt"
                        | "embed"
                        | "fieldset"
                        | "figcaption"
                        | "figure"
                        | "footer"
                        | "form"
                        | "frame"
                        | "frameset"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "head"
                        | "header"
                        | "hgroup"
                        | "hr"
                        | "html"
                        | "iframe"
                        | "img"
                        | "input"
                        | "keygen"
                        | "li"
                        | "link"
                        | "listing"
                        | "main"
                        | "marquee"
                        | "menu"
                        | "meta"
                        | "nav"
                        | "noembed"
                        | "noframes"
                        | "noscript"
                        | "object"
                        | "ol"
                        | "param"
                        | "plaintext"
                        | "pre"
                        | "script"
                        | "search"
                        | "section"
                        | "select"
                        | "source"
                        | "style"
                        | "summary"
                        | "table"
                        | "tbody"
                        | "td"
                        | "template"
                        | "textarea"
                        | "tfoot"
                        | "th"
                        | "thead"
                        | "title"
                        | "tr"
                        | "track"
                        | "ul"
                        | "wbr"
                        | "xmp"
                )
        })
    }

    fn in_body_end_tag(&mut self, tag: TagToken) -> R {
        let name = tag.name.as_str();
        match name {
            "body" => {
                if self.in_scope_named(Scope::Default, "body") {
                    self.check_body_end();
                    self.set_mode(InsertionMode::AfterBody);
                } else {
                    self.parse_error("body-end-tag-not-in-scope");
                }
                R::Done
            }
            "html" => {
                if self.in_scope_named(Scope::Default, "body") {
                    self.check_body_end();
                    reprocess(InsertionMode::AfterBody, TreeToken::Tag(tag))
                } else {
                    self.parse_error("html-end-tag-without-body");
                    R::Done
                }
            }
            "address" | "article" | "aside" | "blockquote" | "button" | "center" | "details"
            | "dialog" | "dir" | "div" | "dl" | "fieldset" | "figcaption" | "figure" | "footer"
            | "header" | "hgroup" | "listing" | "main" | "menu" | "nav" | "ol" | "pre"
            | "search" | "section" | "select" | "summary" | "ul" => {
                if self.in_scope_named(Scope::Default, name) {
                    self.generate_implied_end_tags(false);
                    self.expect_to_close(name);
                    R::Done
                } else {
                    self.unexpected(&TreeToken::Tag(tag))
                }
            }
            "form" => self.end_form(),
            "p" => {
                if !self.in_scope_named(Scope::Button, "p") {
                    self.parse_error("end-p-without-open-p");
                    self.insert_phantom("p");
                }
                self.close_p_element();
                R::Done
            }
            "li" | "dd" | "dt" => {
                let scope = if name == "li" {
                    Scope::ListItem
                } else {
                    Scope::Default
                };
                if self.in_scope_named(scope, name) {
                    self.generate_implied_end_except(name);
                    self.expect_to_close(name);
                } else {
                    self.parse_error("unmatched-list-end-tag");
                }
                R::Done
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if self.in_scope_any(Scope::Default, &["h1", "h2", "h3", "h4", "h5", "h6"]) {
                    self.generate_implied_end_tags(false);
                    if !self.current_node_named(name) {
                        self.parse_error("wrong-heading-end-tag");
                    }
                    self.pop_until_html(&["h1", "h2", "h3", "h4", "h5", "h6"]);
                } else {
                    self.parse_error("unmatched-heading-end-tag");
                }
                R::Done
            }
            "a" | "b" | "big" | "code" | "em" | "font" | "i" | "nobr" | "s" | "small"
            | "strike" | "strong" | "tt" | "u" => {
                self.adoption_agency(name);
                R::Done
            }
            "applet" | "marquee" | "object" => {
                if self.in_scope_named(Scope::Default, name) {
                    self.generate_implied_end_tags(false);
                    self.expect_to_close(name);
                    self.clear_active_formatting_to_marker();
                    R::Done
                } else {
                    self.unexpected(&TreeToken::Tag(tag))
                }
            }
            "br" => {
                self.parse_error("end-br-tag");
                let replacement = TagToken {
                    is_end_tag: false,
                    name: "br".to_owned(),
                    self_closing: false,
                    attrs: Vec::new(),
                };
                self.step_in_body_tag(replacement)
            }
            "template" => self.step_in_head(TreeToken::Tag(tag)),
            _ => {
                self.process_end_tag_in_body(tag);
                R::Done
            }
        }
    }

    fn end_form(&mut self) -> R {
        if self.in_template_contents() {
            if !self.in_scope_named(Scope::Default, "form") {
                self.parse_error("form-not-in-scope");
                return R::Done;
            }
            self.generate_implied_end_tags(false);
            if !self.current_node_named("form") {
                self.parse_error("misnested-form-end");
            }
            self.pop_until_named("form");
        } else {
            let Some(node) = self.form_element() else {
                self.parse_error("form-end-without-form");
                return R::Done;
            };
            self.set_form_element(None);
            if !self.in_scope(Scope::Default, node) {
                self.parse_error("form-not-in-scope");
                return R::Done;
            }
            self.generate_implied_end_tags(false);
            let current = self.current_node();
            self.remove_from_stack(node);
            if current != Some(node) {
                self.parse_error("misnested-form-end");
            }
        }
        R::Done
    }

    /// Spec: WHATWG HTML §13.2.6.4.8.
    fn step_text(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Characters(_, text) => self.append_text(text),
            TreeToken::Eof => {
                self.parse_error("eof-in-text-element");
                self.pop();
                let mode = self.original_mode().unwrap_or(InsertionMode::InBody);
                reprocess(mode, TreeToken::Eof)
            }
            TreeToken::Tag(tag) if tag.is_end_tag => {
                let popped = self.pop();
                let mode = self.original_mode().unwrap_or(InsertionMode::InBody);
                self.set_mode(mode);
                self.maybe_run_script_host(&tag, popped);
                R::Done
            }
            token => self.unexpected(&token),
        }
    }
}

impl TreeBuilder<'_> {
    /// Spec: WHATWG HTML §13.2.6.4.9.
    fn step_in_table(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::NullCharacter | TreeToken::Characters(..) => {
                self.process_chars_in_table(token)
            }
            TreeToken::Comment(text) => self.append_comment(text),
            TreeToken::Eof => self.step_in_body(TreeToken::Eof),
            TreeToken::Tag(tag) => self.step_in_table_tag(tag),
        }
    }

    fn step_in_table_tag(&mut self, tag: TagToken) -> R {
        let n = tag.name.as_str();
        if tag.is_end_tag {
            match n {
                "table" => {
                    if self.in_scope_named(Scope::Table, "table") {
                        // html5lib-tests records the "generate implied end tags, then require the
                        // current node to be the table" diagnostic for `</table>`; a fostered
                        // element still open above the table is reported here.
                        self.generate_implied_end_tags(false);
                        if !self.current_node_named("table") {
                            self.parse_error("end-tag-too-early-named");
                        }
                        self.pop_until_named("table");
                        let mode = self.reset_insertion_mode();
                        self.set_mode(mode);
                    } else {
                        self.parse_error("unmatched-table-end");
                    }
                    R::Done
                }
                "template" => self.step_in_head(TreeToken::Tag(tag)),
                "body" | "caption" | "col" | "colgroup" | "html" | "tbody" | "td" | "tfoot"
                | "th" | "thead" | "tr" => self.unexpected(&TreeToken::Tag(tag)),
                _ => {
                    self.parse_error("unexpected-end-tag-in-table");
                    self.foster_parent_in_body(TreeToken::Tag(tag))
                }
            }
        } else {
            match n {
                "caption" => {
                    self.pop_until_current_html(&["html", "table", "template"]);
                    self.push_formatting_marker();
                    self.insert_element_for(tag);
                    self.set_mode(InsertionMode::InCaption);
                    R::Done
                }
                "colgroup" => {
                    self.pop_until_current_html(&["html", "table", "template"]);
                    self.insert_element_for(tag);
                    self.set_mode(InsertionMode::InColumnGroup);
                    R::Done
                }
                "col" => {
                    self.pop_until_current_html(&["html", "table", "template"]);
                    self.insert_phantom("colgroup");
                    reprocess(InsertionMode::InColumnGroup, TreeToken::Tag(tag))
                }
                "tbody" | "tfoot" | "thead" => {
                    self.pop_until_current_html(&["html", "table", "template"]);
                    self.insert_element_for(tag);
                    self.set_mode(InsertionMode::InTableBody);
                    R::Done
                }
                "td" | "th" | "tr" => {
                    self.pop_until_current_html(&["html", "table", "template"]);
                    self.insert_phantom("tbody");
                    reprocess(InsertionMode::InTableBody, TreeToken::Tag(tag))
                }
                "table" => {
                    self.parse_error("nested-table");
                    if self.in_scope_named(Scope::Table, "table") {
                        self.pop_until_named("table");
                        let mode = self.reset_insertion_mode();
                        reprocess(mode, TreeToken::Tag(tag))
                    } else {
                        R::Done
                    }
                }
                "style" | "script" | "template" => self.step_in_head(TreeToken::Tag(tag)),
                "input" => {
                    self.parse_error("input-in-table");
                    if Self::is_type_hidden(&tag) {
                        self.insert_and_pop_element_for(tag);
                        R::DoneAckSelfClosing
                    } else {
                        self.foster_parent_in_body(TreeToken::Tag(tag))
                    }
                }
                "form" => {
                    self.parse_error("form-in-table");
                    if self.form_element().is_none() {
                        let el = self.insert_and_pop_element_for(tag);
                        if !self.in_template_contents() {
                            self.set_form_element(Some(el));
                        }
                    }
                    R::Done
                }
                _ => {
                    self.parse_error("unexpected-tag-in-table");
                    self.foster_parent_in_body(TreeToken::Tag(tag))
                }
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.10.
    fn step_in_table_text(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::NullCharacter => R::Done,
            TreeToken::Characters(split, text) => {
                self.pending_table_text().push((split, text));
                R::Done
            }
            token => {
                let pending = core::mem::take(self.pending_table_text());
                let nonspace = pending.iter().any(|(split, text)| match split {
                    SplitStatus::Whitespace => false,
                    SplitStatus::NotWhitespace => true,
                    SplitStatus::NotSplit => any_space(text),
                });
                if nonspace {
                    // Every pending character token is reprocessed through the in-table rules,
                    // so each code point reports its own foster-parenting parse error.
                    for (_, text) in &pending {
                        self.parse_error_per_character("non-space-table-text", text);
                    }
                    for (split, text) in pending {
                        let _ = self.foster_parent_in_body(TreeToken::Characters(split, text));
                    }
                } else {
                    for (_, text) in pending {
                        self.append_text(text);
                    }
                }
                let mode = self.original_mode().unwrap_or(InsertionMode::InTable);
                reprocess(mode, token)
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.11.
    fn step_in_caption(&mut self, token: TreeToken) -> R {
        let close = matches!(&token, TreeToken::Tag(tag) if start(tag, &["caption","col","colgroup","tbody","td","tfoot","th","thead","tr"]) || end(tag, &["table","caption"]));
        if close {
            if let TreeToken::Tag(tag) = token {
                if self.in_scope_named(Scope::Table, "caption") {
                    self.generate_implied_end_tags(false);
                    self.expect_to_close("caption");
                    self.clear_active_formatting_to_marker();
                    if end(&tag, &["caption"]) {
                        self.set_mode(InsertionMode::InTable);
                        R::Done
                    } else {
                        reprocess(InsertionMode::InTable, TreeToken::Tag(tag))
                    }
                } else {
                    self.unexpected(&TreeToken::Tag(tag))
                }
            } else {
                self.step_in_body(token)
            }
        } else if matches!(&token, TreeToken::Tag(tag) if end(tag, &["body","col","colgroup","html","tbody","td","tfoot","th","thead","tr"]))
        {
            self.unexpected(&token)
        } else {
            self.step_in_body(token)
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.12.
    fn step_in_column_group(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Characters(SplitStatus::NotSplit, text) => R::SplitWhitespace(text),
            TreeToken::Characters(SplitStatus::Whitespace, text) => self.append_text(text),
            TreeToken::NullCharacter => R::Done,
            TreeToken::Comment(text) => self.append_comment(text),
            TreeToken::Eof => self.step_in_body(TreeToken::Eof),
            TreeToken::Tag(tag) => match tag.name.as_str() {
                "html" if !tag.is_end_tag => self.step_in_body(TreeToken::Tag(tag)),
                "col" if !tag.is_end_tag => {
                    self.insert_and_pop_element_for(tag);
                    R::DoneAckSelfClosing
                }
                "colgroup" if tag.is_end_tag => {
                    if self.current_node_named("colgroup") {
                        self.pop();
                        self.set_mode(InsertionMode::InTable);
                    } else {
                        self.parse_error("unmatched-colgroup-end");
                    }
                    R::Done
                }
                "col" if tag.is_end_tag => self.unexpected(&TreeToken::Tag(tag)),
                "template" => self.step_in_head(TreeToken::Tag(tag)),
                _ => {
                    if self.current_node_named("colgroup") {
                        self.pop();
                        reprocess(InsertionMode::InTable, TreeToken::Tag(tag))
                    } else {
                        self.unexpected(&TreeToken::Tag(tag))
                    }
                }
            },
            TreeToken::Characters(_, text) => {
                if self.current_node_named("colgroup") {
                    self.pop();
                    reprocess(
                        InsertionMode::InTable,
                        TreeToken::Characters(SplitStatus::NotSplit, text),
                    )
                } else {
                    self.parse_error_per_character("unexpected-character-in-colgroup", &text);
                    R::Done
                }
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.13.
    fn step_in_table_body(&mut self, token: TreeToken) -> R {
        if let TreeToken::Tag(tag) = token {
            let n = tag.name.as_str();
            if !tag.is_end_tag {
                match n {
                    "tr" => {
                        self.pop_until_current_html(&[
                            "tbody", "tfoot", "thead", "template", "html",
                        ]);
                        self.insert_element_for(tag);
                        self.set_mode(InsertionMode::InRow);
                        return R::Done;
                    }
                    "td" | "th" => {
                        self.parse_error("cell-start-in-table-body");
                        self.pop_until_current_html(&[
                            "tbody", "tfoot", "thead", "template", "html",
                        ]);
                        self.insert_phantom("tr");
                        return reprocess(InsertionMode::InRow, TreeToken::Tag(tag));
                    }
                    "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" => {
                        if self.in_scope_any(Scope::Table, &["tbody", "tfoot", "thead"]) {
                            self.pop_until_current_html(&[
                                "tbody", "tfoot", "thead", "template", "html",
                            ]);
                            self.pop();
                            return reprocess(InsertionMode::InTable, TreeToken::Tag(tag));
                        }
                        return self.unexpected(&TreeToken::Tag(tag));
                    }
                    _ => return self.step_in_table(TreeToken::Tag(tag)),
                }
            }
            match n {
                "tbody" | "tfoot" | "thead" => {
                    if self.in_scope_named(Scope::Table, n) {
                        self.pop_until_current_html(&[
                            "tbody", "tfoot", "thead", "template", "html",
                        ]);
                        self.pop();
                        self.set_mode(InsertionMode::InTable);
                    } else {
                        self.parse_error("unmatched-table-body-end");
                    }
                    R::Done
                }
                "table" => {
                    if self.in_scope_any(Scope::Table, &["tbody", "tfoot", "thead"]) {
                        self.pop_until_current_html(&[
                            "tbody", "tfoot", "thead", "template", "html",
                        ]);
                        self.pop();
                        reprocess(InsertionMode::InTable, TreeToken::Tag(tag))
                    } else {
                        self.unexpected(&TreeToken::Tag(tag))
                    }
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" | "tr" => {
                    self.unexpected(&TreeToken::Tag(tag))
                }
                _ => self.step_in_table(TreeToken::Tag(tag)),
            }
        } else {
            self.step_in_table(token)
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.14.
    fn step_in_row(&mut self, token: TreeToken) -> R {
        if let TreeToken::Tag(tag) = token {
            let n = tag.name.as_str();
            if !tag.is_end_tag {
                match n {
                    "td" | "th" => {
                        self.pop_until_current_html(&["tr", "template", "html"]);
                        self.insert_element_for(tag);
                        self.set_mode(InsertionMode::InCell);
                        self.push_formatting_marker();
                        return R::Done;
                    }
                    "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" | "tr" => {
                        if self.in_scope_named(Scope::Table, "tr") {
                            self.pop_until_current_html(&["tr", "template", "html"]);
                            self.pop();
                            return reprocess(InsertionMode::InTableBody, TreeToken::Tag(tag));
                        }
                        return self.unexpected(&TreeToken::Tag(tag));
                    }
                    _ => return self.step_in_table(TreeToken::Tag(tag)),
                }
            }
            match n {
                "tr" => {
                    if self.in_scope_named(Scope::Table, "tr") {
                        self.pop_until_current_html(&["tr", "template", "html"]);
                        self.pop();
                        self.set_mode(InsertionMode::InTableBody);
                    } else {
                        self.parse_error("unmatched-tr-end");
                    }
                    R::Done
                }
                "table" => {
                    if self.in_scope_named(Scope::Table, "tr") {
                        self.pop_until_current_html(&["tr", "template", "html"]);
                        self.pop();
                        reprocess(InsertionMode::InTableBody, TreeToken::Tag(tag))
                    } else {
                        self.unexpected(&TreeToken::Tag(tag))
                    }
                }
                "tbody" | "tfoot" | "thead" => {
                    if self.in_scope_named(Scope::Table, n)
                        && self.in_scope_named(Scope::Table, "tr")
                    {
                        self.pop_until_current_html(&["tr", "template", "html"]);
                        self.pop();
                        reprocess(InsertionMode::InTableBody, TreeToken::Tag(tag))
                    } else {
                        self.unexpected(&TreeToken::Tag(tag))
                    }
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" => {
                    self.unexpected(&TreeToken::Tag(tag))
                }
                _ => self.step_in_table(TreeToken::Tag(tag)),
            }
        } else {
            self.step_in_table(token)
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.15.
    fn step_in_cell(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Tag(tag) => {
                let n = tag.name.as_str();
                if tag.is_end_tag && matches!(n, "td" | "th") {
                    if self.in_scope_named(Scope::Table, n) {
                        self.generate_implied_end_tags(false);
                        self.expect_to_close(n);
                        self.clear_active_formatting_to_marker();
                        self.set_mode(InsertionMode::InRow);
                    } else {
                        self.parse_error("unmatched-cell-end");
                    }
                    return R::Done;
                }
                if !tag.is_end_tag
                    && matches!(
                        n,
                        "caption"
                            | "col"
                            | "colgroup"
                            | "tbody"
                            | "td"
                            | "tfoot"
                            | "th"
                            | "thead"
                            | "tr"
                    )
                {
                    if self.in_scope_any(Scope::Table, &["td", "th"]) {
                        self.close_the_cell();
                        return reprocess(InsertionMode::InRow, TreeToken::Tag(tag));
                    }
                    return self.unexpected(&TreeToken::Tag(tag));
                }
                if tag.is_end_tag && matches!(n, "table" | "tbody" | "tfoot" | "thead" | "tr") {
                    if self.in_scope_named(Scope::Table, n) {
                        self.close_the_cell();
                        return reprocess(InsertionMode::InRow, TreeToken::Tag(tag));
                    }
                    return self.unexpected(&TreeToken::Tag(tag));
                }
                if tag.is_end_tag && matches!(n, "body" | "caption" | "col" | "colgroup" | "html") {
                    return self.unexpected(&TreeToken::Tag(tag));
                }
                self.step_in_body(TreeToken::Tag(tag))
            }
            token => self.step_in_body(token),
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.16.
    fn step_in_select(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::NullCharacter => R::Done,
            TreeToken::Characters(_, text) => {
                self.reconstruct_active_formatting_elements();
                self.append_text(text)
            }
            TreeToken::Comment(text) => self.append_comment(text),
            TreeToken::Eof => self.step_in_body(TreeToken::Eof),
            TreeToken::Tag(tag) => {
                let n = tag.name.as_str();
                if tag.is_end_tag {
                    match n {
                        "optgroup" => {
                            let len = self.open_elements().len();
                            if len >= 2
                                && self.current_node_named("option")
                                && self
                                    .open_elements()
                                    .get(len - 2)
                                    .is_some_and(|s| self.is_html_element(*s, "optgroup"))
                            {
                                self.pop();
                            }
                            if self.current_node_named("optgroup") {
                                self.pop();
                            } else {
                                self.parse_error("unmatched-optgroup-end");
                            }
                            R::Done
                        }
                        "option" => {
                            if self.current_node_named("option") {
                                self.pop();
                            } else {
                                self.parse_error("unmatched-option-end");
                            }
                            R::Done
                        }
                        "select" => {
                            // Current HTML matches `select` end tags like any other
                            // ordinary element: there is no select scope, so lenient
                            // content left open inside the select is closed with it.
                            // Spec: WHATWG HTML §13.2.6.4.7 (block end tags).
                            let result = self.step_in_body(TreeToken::Tag(tag));
                            self.set_mode(self.reset_insertion_mode());
                            result
                        }
                        "template" => self.step_in_head(TreeToken::Tag(tag)),
                        // Formatting end tags must not cross the select boundary and rewrite an
                        // outer formatting-element ancestor through adoption-agency processing.
                        "a" | "b" | "big" | "code" | "em" | "font" | "i" | "nobr" | "s"
                        | "small" | "strike" | "strong" | "tt" | "u"
                            if !self.in_select_contents_named(n) =>
                        {
                            self.parse_error("formatting-end-tag-outside-select-scope");
                            R::Done
                        }
                        // Current HTML permits general markup in <select>; use the in-body rules
                        // so formatting elements, foreign content, and form-associated elements are
                        // represented rather than silently discarded.
                        _ => self.step_in_body(TreeToken::Tag(tag)),
                    }
                } else {
                    match n {
                        "option" => {
                            if self.current_node_named("option") {
                                self.pop();
                            }
                            self.reconstruct_active_formatting_elements();
                            self.insert_element_for(tag);
                            R::Done
                        }
                        "optgroup" => {
                            if self.current_node_named("option") {
                                self.pop();
                            }
                            if self.current_node_named("optgroup") {
                                self.pop();
                            }
                            self.insert_element_for(tag);
                            R::Done
                        }
                        "hr" => {
                            if self.current_node_named("option") {
                                self.pop();
                            }
                            if self.current_node_named("optgroup") {
                                self.pop();
                            }
                            self.insert_element_for(tag);
                            self.pop();
                            R::DoneAckSelfClosing
                        }
                        "select" => {
                            self.parse_error("nested-select");
                            if self.in_scope_named(Scope::Default, "select") {
                                self.pop_until_named("select");
                                self.set_mode(self.reset_insertion_mode());
                            }
                            R::Done
                        }
                        "input" => {
                            self.parse_error("input-in-select");
                            if self.in_scope_named(Scope::Select, "select") {
                                self.pop_until_named("select");
                                let m = self.reset_insertion_mode();
                                reprocess(m, TreeToken::Tag(tag))
                            } else {
                                R::Done
                            }
                        }
                        "script" | "template" => self.step_in_head(TreeToken::Tag(tag)),
                        // Customizable-select parsing keeps most other markup in the tree; process
                        // it with ordinary in-body semantics.
                        _ => self.step_in_body(TreeToken::Tag(tag)),
                    }
                }
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.17.
    fn step_in_select_in_table(&mut self, token: TreeToken) -> R {
        if let TreeToken::Tag(tag) = token {
            let n = tag.name.as_str();
            if !tag.is_end_tag
                && matches!(
                    n,
                    "caption" | "table" | "tbody" | "tfoot" | "thead" | "tr" | "td" | "th"
                )
            {
                self.parse_error("table-tag-in-select");
                self.pop_until_named("select");
                let m = self.reset_insertion_mode();
                return reprocess(m, TreeToken::Tag(tag));
            }
            if tag.is_end_tag
                && matches!(
                    n,
                    "caption" | "table" | "tbody" | "tfoot" | "thead" | "tr" | "td" | "th"
                )
            {
                self.parse_error("table-end-tag-in-select");
                if self.in_scope_named(Scope::Table, n) {
                    self.pop_until_named("select");
                    let m = self.reset_insertion_mode();
                    return reprocess(m, TreeToken::Tag(tag));
                }
                return R::Done;
            }
            return self.step_in_select(TreeToken::Tag(tag));
        }
        self.step_in_select(token)
    }

    /// Spec: WHATWG HTML §13.2.6.4.18.
    fn step_in_template(&mut self, token: TreeToken) -> R {
        if let TreeToken::Tag(tag) = token {
            let n = tag.name.as_str();
            if matches!(
                n,
                "base"
                    | "basefont"
                    | "bgsound"
                    | "link"
                    | "meta"
                    | "noframes"
                    | "script"
                    | "style"
                    | "template"
                    | "title"
            ) || end(&tag, &["template"])
            {
                return self.step_in_head(TreeToken::Tag(tag));
            }
            if !tag.is_end_tag {
                let (tm, mode) = match n {
                    "caption" | "colgroup" | "tbody" | "tfoot" | "thead" => {
                        (InsertionMode::InTable, InsertionMode::InTable)
                    }
                    "col" => (InsertionMode::InColumnGroup, InsertionMode::InColumnGroup),
                    "tr" => (InsertionMode::InTableBody, InsertionMode::InTableBody),
                    "td" | "th" => (InsertionMode::InRow, InsertionMode::InRow),
                    _ => (InsertionMode::InBody, InsertionMode::InBody),
                };
                self.template_modes().pop();
                self.template_modes().push(tm);
                return reprocess(mode, TreeToken::Tag(tag));
            }
            return self.unexpected(&TreeToken::Tag(tag));
        }
        match token {
            TreeToken::Eof => {
                // Spec: WHATWG HTML §13.2.6.4.18 — with no template element on the stack of open
                // elements (the fragment case) end-of-file stops parsing without an error. The
                // fragment context element being a template does not put it on that stack.
                if !self.in_open_template_element() {
                    return self.stop_parsing();
                }
                self.parse_error("eof-in-template");
                self.pop_until_named("template");
                self.clear_active_formatting_to_marker();
                self.template_modes().pop();
                self.set_mode(self.reset_insertion_mode());
                let m = self.reset_insertion_mode();
                reprocess(m, TreeToken::Eof)
            }
            token => self.step_in_body(token),
        }
    }

    fn step_after_body(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Characters(SplitStatus::NotSplit, text) => R::SplitWhitespace(text),
            TreeToken::Characters(SplitStatus::Whitespace, text) => {
                self.step_in_body(TreeToken::Characters(SplitStatus::Whitespace, text))
            }
            TreeToken::NullCharacter => self.step_in_body(TreeToken::NullCharacter),
            TreeToken::Comment(text) => self.append_comment_to_html(text),
            TreeToken::Eof => self.stop_parsing(),
            TreeToken::Tag(tag) if start(&tag, &["html"]) => self.step_in_body(TreeToken::Tag(tag)),
            TreeToken::Tag(tag) if end(&tag, &["html"]) => {
                if self.is_fragment() {
                    self.parse_error("html-end-in-fragment");
                } else {
                    self.set_mode(InsertionMode::AfterAfterBody);
                }
                R::Done
            }
            TreeToken::Characters(_, text) => {
                self.parse_error_per_character("token-after-body", &text);
                reprocess(
                    InsertionMode::InBody,
                    TreeToken::Characters(SplitStatus::NotSplit, text),
                )
            }
            token @ TreeToken::Tag(_) => {
                self.parse_error("token-after-body");
                reprocess(InsertionMode::InBody, token)
            }
        }
    }

    fn step_in_frameset(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Characters(SplitStatus::NotSplit, text) => R::SplitWhitespace(text),
            TreeToken::Characters(SplitStatus::Whitespace, text) => self.append_text(text),
            TreeToken::NullCharacter => R::Done,
            TreeToken::Comment(text) => self.append_comment(text),
            TreeToken::Eof => {
                if self.open_elements().len() != 1 {
                    self.parse_error("eof-in-frameset");
                }
                self.stop_parsing()
            }
            TreeToken::Tag(tag) => match (tag.is_end_tag, tag.name.as_str()) {
                (false, "html") => self.step_in_body(TreeToken::Tag(tag)),
                (false, "frameset") => {
                    self.insert_element_for(tag);
                    R::Done
                }
                (true, "frameset") => {
                    if self.open_elements().len() == 1 {
                        self.parse_error("frameset-end-at-root");
                    } else {
                        self.pop();
                        if !self.is_fragment() && !self.current_node_named("frameset") {
                            self.set_mode(InsertionMode::AfterFrameset);
                        }
                    }
                    R::Done
                }
                (false, "frame") => {
                    self.insert_and_pop_element_for(tag);
                    R::DoneAckSelfClosing
                }
                (false, "noframes") => self.step_in_head(TreeToken::Tag(tag)),
                _ => self.unexpected(&TreeToken::Tag(tag)),
            },
            TreeToken::Characters(_, text) => {
                self.parse_error_per_character("unexpected-char-in-frameset", &text);
                R::Done
            }
        }
    }

    fn step_after_frameset(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Characters(SplitStatus::NotSplit, text) => R::SplitWhitespace(text),
            TreeToken::Characters(SplitStatus::Whitespace, text) => self.append_text(text),
            TreeToken::NullCharacter => R::Done,
            TreeToken::Comment(text) => self.append_comment(text),
            TreeToken::Eof => self.stop_parsing(),
            TreeToken::Tag(tag) if start(&tag, &["html"]) => self.step_in_body(TreeToken::Tag(tag)),
            TreeToken::Tag(tag) if end(&tag, &["html"]) => {
                self.set_mode(InsertionMode::AfterAfterFrameset);
                R::Done
            }
            TreeToken::Tag(tag) if start(&tag, &["noframes"]) => {
                self.step_in_head(TreeToken::Tag(tag))
            }
            TreeToken::Tag(tag) => self.unexpected(&TreeToken::Tag(tag)),
            TreeToken::Characters(_, text) => {
                self.parse_error_per_character("unexpected-char-after-frameset", &text);
                R::Done
            }
        }
    }

    fn step_after_after_body(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Characters(SplitStatus::NotSplit, text) => R::SplitWhitespace(text),
            TreeToken::Characters(SplitStatus::Whitespace, text) => {
                self.step_in_body(TreeToken::Characters(SplitStatus::Whitespace, text))
            }
            TreeToken::NullCharacter => self.step_in_body(TreeToken::NullCharacter),
            TreeToken::Comment(text) => self.append_comment_to_doc(text),
            TreeToken::Eof => self.stop_parsing(),
            TreeToken::Tag(tag) if start(&tag, &["html"]) => self.step_in_body(TreeToken::Tag(tag)),
            TreeToken::Characters(_, text) => {
                self.parse_error_per_character("token-after-after-body", &text);
                reprocess(
                    InsertionMode::InBody,
                    TreeToken::Characters(SplitStatus::NotSplit, text),
                )
            }
            token @ TreeToken::Tag(_) => {
                self.parse_error("token-after-after-body");
                reprocess(InsertionMode::InBody, token)
            }
        }
    }

    fn step_after_after_frameset(&mut self, token: TreeToken) -> R {
        match token {
            TreeToken::Characters(SplitStatus::NotSplit, text) => R::SplitWhitespace(text),
            TreeToken::Characters(SplitStatus::Whitespace, text) => {
                self.step_in_body(TreeToken::Characters(SplitStatus::Whitespace, text))
            }
            TreeToken::NullCharacter => self.step_in_body(TreeToken::NullCharacter),
            TreeToken::Comment(text) => self.append_comment_to_doc(text),
            TreeToken::Eof => self.stop_parsing(),
            TreeToken::Tag(tag) if start(&tag, &["html"]) => self.step_in_body(TreeToken::Tag(tag)),
            TreeToken::Tag(tag) if start(&tag, &["noframes"]) => {
                self.step_in_head(TreeToken::Tag(tag))
            }
            TreeToken::Tag(tag) => self.unexpected(&TreeToken::Tag(tag)),
            TreeToken::Characters(_, text) => {
                self.parse_error_per_character("unexpected-char-after-frameset", &text);
                R::Done
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.6.5.
    pub(super) fn step_foreign(&mut self, token: TreeToken) -> R {
        match token {
            // The tokenizer already reported `unexpected-null-character`; replace the
            // character for security without a second diagnostic (§13.2.6.5).
            TreeToken::NullCharacter => self.append_text("\u{fffd}".to_owned()),
            TreeToken::Characters(_, text) => {
                if any_space(&text) {
                    self.set_frameset_ok(false);
                }
                self.append_text(text)
            }
            TreeToken::Comment(text) => self.append_comment(text),
            TreeToken::Eof => self.step(self.mode(), TreeToken::Eof),
            TreeToken::Tag(tag) => {
                if !tag.is_end_tag {
                    const BREAKOUT: &[&str] = &[
                        "b",
                        "big",
                        "blockquote",
                        "body",
                        "br",
                        "center",
                        "code",
                        "dd",
                        "div",
                        "dl",
                        "dt",
                        "em",
                        "embed",
                        "h1",
                        "h2",
                        "h3",
                        "h4",
                        "h5",
                        "h6",
                        "head",
                        "hr",
                        "i",
                        "img",
                        "li",
                        "listing",
                        "menu",
                        "meta",
                        "nobr",
                        "ol",
                        "p",
                        "pre",
                        "ruby",
                        "s",
                        "small",
                        "span",
                        "strong",
                        "strike",
                        "sub",
                        "sup",
                        "table",
                        "tt",
                        "u",
                        "ul",
                        "var",
                    ];
                    let font_bad = tag.name == "font"
                        && tag
                            .attrs
                            .iter()
                            .any(|a| matches!(a.name.as_str(), "color" | "face" | "size"));
                    if BREAKOUT.contains(&tag.name.as_str()) || font_bad {
                        return self.unexpected_start_tag_in_foreign_content(tag);
                    }
                    return self.foreign_start_tag(tag);
                }
                if matches!(tag.name.as_str(), "p" | "br") {
                    return self.unexpected_start_tag_in_foreign_content(tag);
                }
                let mut first = true;
                let mut idx = self.open_elements().len();
                while idx > 0 {
                    idx -= 1;
                    let node = self.open_elements()[idx];
                    let Some((ns, name)) = self.element_name(node) else {
                        break;
                    };
                    if !first && ns == Namespace::Html {
                        let mode = self.mode();
                        return self.step(mode, TreeToken::Tag(tag));
                    }
                    if name.eq_ignore_ascii_case(&tag.name) {
                        self.open_elements_mut().truncate(idx);
                        return R::Done;
                    }
                    if first {
                        self.parse_error("unmatched-foreign-end-tag");
                        first = false;
                    }
                }
                R::Done
            }
        }
    }
}
