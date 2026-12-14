//! The form submission algorithm's navigation request.
//!
//! Spec: WHATWG HTML §4.10.22.2 (implicit submission), §4.10.22.3 (form
//! submission algorithm), §4.10.22.4 (constructing the entry list), §4.10.22.6
//! (converting an entry list to a list of name-value pairs), §4.10.22.9 (plain
//! text form data), and WHATWG URL §5.2 (`application/x-www-form-urlencoded`
//! serializer). This document is a living standard: the same algorithms were
//! §4.10.21.3 and §4.10.21.4 before the interaction sections were renumbered.
//!
//! [`Document::form_submission`] and [`Document::form_submission_for`] run the
//! algorithm up to the point where the spec's scheme table chooses a
//! navigation behavior, and return the URL, method, encoding, and body the
//! embedder needs to perform the navigation. They never navigate. The steps
//! with other owners are not run: the sandboxed-forms flag (step 4), constraint
//! validation (step 5.4), the `submit` event (step 5.6), the `formdata` event
//! (step 7), and target navigable selection (step 22).
//!
//! Gaps, each explicit rather than stubbed:
//! - `multipart/form-data` is reported as [`SubmitEncoding::MultipartUnsupported`]
//!   with no body. The RFC 7578 encoder is not implemented, and an empty body
//!   is never substituted for it.
//! - Constraint validation does not run, so a `novalidate` form and a
//!   validated form produce the same request. [`Document::report_validity`] is
//!   the validation entry point.
//! - An image submitter's selected coordinate is always `(0, 0)`. That is
//!   exact for keyboard and script activation, which the spec defines as
//!   `(0, 0)`; pointer activation does not record its point here.
//! - `dirname` entries, `range` clamping, `color` normalization, the
//!   `accept-charset` encoding choice, and `mailto:` header/body composition
//!   are not applied.

use ae_base::NodeSlot;
use ae_url::{Url, form_urlencoded_encode_bytes};

use crate::DomError;
use crate::document::Document;
use crate::editing::preorder;
use crate::forms::FormEntry;

/// The HTTP method a submission uses.
///
/// Spec: WHATWG HTML §4.10.19.6 (`method` and `formmethod`). `method=dialog`
/// has no navigation request — it closes a dialog — so it has no variant here;
/// [`Document::form_submission`] and [`Document::form_submission_for`] refuse
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitMethod {
    /// The `get` state: the entry list replaces the action URL's query.
    Get,
    /// The `post` state: the entry list is the request body.
    Post,
}

/// How the entry list is encoded.
///
/// Spec: WHATWG HTML §4.10.19.6 (`enctype` and `formenctype`). A `get`
/// submission ignores the encoding, exactly as the spec's scheme table does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitEncoding {
    /// `application/x-www-form-urlencoded`.
    UrlEncoded,
    /// `text/plain`.
    TextPlain,
    /// `multipart/form-data`. Reported with no body because the
    /// `multipart/form-data` encoding algorithm is not implemented; callers
    /// must not send an empty multipart body in its place.
    MultipartUnsupported,
}

/// One resolved navigation request produced by a form submission.
///
/// Spec: WHATWG HTML §4.10.22.3 steps 10–20 (method, action, enctype, target)
/// and step 26 (`Mutate action URL`, `Submit as entity body`, and `Get action
/// URL`). The entry list that produced it is available from
/// [`Document::submit_form`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormSubmission {
    /// The resolved action URL, serialized.
    ///
    /// A `get` request already carries the entry list in this URL's query, and
    /// a `post` request keeps whatever query the action URL had.
    pub action: String,
    /// The submission method.
    pub method: SubmitMethod,
    /// The submission encoding, even when the request has no body.
    pub encoding: SubmitEncoding,
    /// The UTF-8 request body, or `None` when the navigation has no body.
    ///
    /// `Some` for [`SubmitMethod::Post`] with [`SubmitEncoding::UrlEncoded`] or
    /// [`SubmitEncoding::TextPlain`], and `None` for every
    /// [`SubmitMethod::Get`], for [`SubmitEncoding::MultipartUnsupported`], and
    /// for the scheme rows that discard the entry list.
    pub body: Option<Vec<u8>>,
    /// The resolved navigable target name, or `None` for the embedder's
    /// default (`_self`).
    ///
    /// Spec: WHATWG HTML §4.10.22.3 steps 19–20 ("getting an element's
    /// target"). The submitter's `formtarget` wins over the form's `target`.
    /// The document's base target is not consulted, and an omitted or empty
    /// value stays `None` rather than being rewritten to `_self`.
    pub target: Option<String>,
}

/// The method state, including `dialog`, before the algorithm refuses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MethodState {
    Get,
    Post,
    Dialog,
}

/// The spec's scheme table row for a parsed action URL.
///
/// Spec: WHATWG HTML §4.10.22.3 step 26.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchemeRow {
    /// `http` and `https`: mutate the query for `get`, submit an entity body
    /// for `post`. Schemes the table does not list use the same behavior,
    /// which the spec leaves to "a manner analogous to that defined in this
    /// specification for similar schemes".
    Http,
    /// `data`: mutate the query for `get`, discard the entry list for `post`.
    Data,
    /// `ftp`, `javascript`, and `mailto`: `Get action URL`, which discards the
    /// entry list. `mailto`'s "Mail with headers" and "Mail as body" rows
    /// compose a message instead; this engine composes none, so a `mailto:`
    /// form navigates to the unmodified address and drops its fields.
    Discard,
}

impl SchemeRow {
    /// Selects the row for `scheme`, per the step 26 table.
    ///
    /// `http`, `https`, and every scheme the table does not list share the
    /// `Http` row.
    fn of(scheme: &str) -> Self {
        match scheme {
            "data" => Self::Data,
            "ftp" | "javascript" | "mailto" => Self::Discard,
            _ => Self::Http,
        }
    }
}

impl Document {
    /// Builds the navigation request that activating `submitter` produces.
    ///
    /// `submitter` must be a submit button: a `button` element in the submit
    /// state, or an `input` element in the submit or image button state. Its
    /// `formaction`, `formmethod`, `formenctype`, and `formtarget` override the
    /// form's `action`, `method`, `enctype`, and `target`.
    ///
    /// Spec: WHATWG HTML §4.10.22.3, from step 10 through the URL mutation or
    /// body serialization of step 26. See the module documentation for the
    /// steps that belong to the event, validation, and navigation owners.
    ///
    /// Returns `Ok(None)` when the algorithm returns without navigating: the
    /// submitter has no form owner, so no form is submitted; the method is
    /// `dialog` (step 11); or the action is not a parseable URL (step 15).
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `submitter` is not a submit
    /// button, and [`DomError::NotSupported`] when it is disabled.
    pub fn form_submission(
        &mut self,
        submitter: NodeSlot,
    ) -> Result<Option<FormSubmission>, DomError> {
        self.ensure(submitter)?;
        if !self.is_submit_button(submitter)? {
            return Err(DomError::TypeMismatch);
        }
        if self.effectively_disabled(submitter)? {
            return Err(DomError::NotSupported);
        }
        let Some(form) = self.form_owner(submitter)? else {
            return Ok(None);
        };
        self.submit_form_request(form, Some(submitter))
    }

    /// Builds the navigation request for submitting `form` without an
    /// activated submit button.
    ///
    /// This is the `form.submit()` and "implicit submission with no default
    /// button" entry point: step 10 takes the method from the submitter, and
    /// when the submitter is the form itself every form submission attribute
    /// comes from the form's own `action`, `method`, `enctype`, and `target`.
    /// `submitter`, when present, must be a submit button owned by `form` and
    /// overrides those four attributes.
    ///
    /// Spec: WHATWG HTML §4.10.22.3 (`submit()` and implicit submission both
    /// reach the algorithm with the form as the submitter).
    ///
    /// Returns `Ok(None)` for the same three cases as
    /// [`Self::form_submission`], without the missing-owner case.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `form` is not a form or the
    /// submitter cannot submit, [`DomError::NotFound`] when the submitter
    /// belongs to another form, and [`DomError::NotSupported`] for a disabled
    /// submitter.
    pub fn form_submission_for(
        &mut self,
        form: NodeSlot,
        submitter: Option<NodeSlot>,
    ) -> Result<Option<FormSubmission>, DomError> {
        if !self.is_html(form, "form")? {
            return Err(DomError::TypeMismatch);
        }
        if let Some(submitter) = submitter {
            self.reject_submitter(form, submitter)?;
        }
        self.submit_form_request(form, submitter)
    }

    /// Steps 10–26 of the form submission algorithm for an already validated
    /// `form` and submitter.
    fn submit_form_request(
        &mut self,
        form: NodeSlot,
        submitter: Option<NodeSlot>,
    ) -> Result<Option<FormSubmission>, DomError> {
        let method = match self.method_state(form, submitter)? {
            MethodState::Get => SubmitMethod::Get,
            MethodState::Post => SubmitMethod::Post,
            MethodState::Dialog => return Ok(None),
        };
        let encoding = self.submission_encoding(form, submitter)?;
        let Some(mut action) = self.action_url(form, submitter)? else {
            return Ok(None);
        };
        let entries = self.construct_entry_list(form, submitter)?;
        let mut body = None;
        match (SchemeRow::of(action.scheme()), method) {
            // `Mutate action URL`: replace the query, keep the fragment.
            (SchemeRow::Http | SchemeRow::Data, SubmitMethod::Get) => {
                set_query(&mut action, &urlencoded(&entries));
            }
            // `Submit as entity body`. The action URL keeps its query.
            (SchemeRow::Http, SubmitMethod::Post) => {
                body = match encoding {
                    SubmitEncoding::UrlEncoded => Some(urlencoded(&entries).into_bytes()),
                    SubmitEncoding::TextPlain => Some(plain_text(&entries).into_bytes()),
                    SubmitEncoding::MultipartUnsupported => None,
                };
            }
            // `Get action URL`: the entry list is discarded.
            (SchemeRow::Discard, _) | (SchemeRow::Data, SubmitMethod::Post) => {}
        }
        Ok(Some(FormSubmission {
            action: action.href(),
            method,
            encoding,
            body,
            target: self.submission_target(form, submitter)?,
        }))
    }

    /// The submitter that activating `form`'s default button selects.
    ///
    /// Spec: WHATWG HTML §4.10.22.2 (`default button`): the first submit button
    /// in tree order whose form owner is `form`. Returns `None` when the form
    /// has no submit button.
    ///
    /// This is step 1 of "implicitly submit a form", and only step 1: the
    /// caller must still skip a disabled button, fire `click` at it, and apply
    /// the implicit-submission-form and implicit-submission-field conditions
    /// of steps 2–3 (`control` is the focused field that received Enter). A
    /// disabled default button is still returned so the caller can observe it.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `form` is not a `form` element.
    pub fn implicit_submission(&mut self, form: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        if !self.is_html(form, "form")? {
            return Err(DomError::TypeMismatch);
        }
        let root = self.tree_root(form)?;
        for node in preorder(self, root)? {
            if self.is_submit_button(node)? && self.form_owner(node)? == Some(form) {
                return Ok(Some(node));
            }
        }
        Ok(None)
    }

    /// Whether `element` is a submit button: an `input` with type `submit` or
    /// `image`, or a `button` with type `submit` or no type.
    ///
    /// Spec: WHATWG HTML §4.10.22.4 ("submit button"). A form owner is not
    /// required; callers that activate a control check it separately.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot.
    pub fn is_submitter(&mut self, element: NodeSlot) -> Result<bool, DomError> {
        self.must(element)?;
        self.is_submit_button(element)
    }

    /// The method state (§4.10.19.6).
    ///
    /// `formmethod` has no missing value default and a `get` invalid value
    /// default, so an absent attribute falls through to the form's `method`
    /// and a present but unknown value is `get` rather than the form's method.
    fn method_state(
        &self,
        form: NodeSlot,
        submitter: Option<NodeSlot>,
    ) -> Result<MethodState, DomError> {
        let raw = self
            .submission_override(form, submitter, "formmethod", "method")?
            .unwrap_or("");
        Ok(if raw.eq_ignore_ascii_case("post") {
            MethodState::Post
        } else if raw.eq_ignore_ascii_case("dialog") {
            MethodState::Dialog
        } else {
            MethodState::Get
        })
    }

    /// The enctype state (§4.10.19.6).
    ///
    /// Both the missing and the invalid value default are
    /// `application/x-www-form-urlencoded`.
    fn submission_encoding(
        &self,
        form: NodeSlot,
        submitter: Option<NodeSlot>,
    ) -> Result<SubmitEncoding, DomError> {
        let raw = self
            .submission_override(form, submitter, "formenctype", "enctype")?
            .unwrap_or("");
        Ok(if raw.eq_ignore_ascii_case("multipart/form-data") {
            SubmitEncoding::MultipartUnsupported
        } else if raw.eq_ignore_ascii_case("text/plain") {
            SubmitEncoding::TextPlain
        } else {
            SubmitEncoding::UrlEncoded
        })
    }

    /// The resolved action URL (§4.10.22.3 steps 12–15).
    ///
    /// The action is the submitter's `formaction` when the attribute is
    /// present, else the form's `action` when that is present, else the empty
    /// string. An empty action is the document URL, and a relative action is
    /// resolved against the document URL.
    fn action_url(
        &self,
        form: NodeSlot,
        submitter: Option<NodeSlot>,
    ) -> Result<Option<Url>, DomError> {
        match self.submission_override(form, submitter, "formaction", "action")? {
            Some(value) if !value.is_empty() => Ok(self.resolve_url(value)),
            _ => Ok(self.document_url().cloned()),
        }
    }

    /// The target the submission navigates (§4.10.22.3 steps 19–20).
    ///
    /// An omitted or empty `formtarget` falls through to the form's `target`,
    /// and an omitted or empty target is reported as `None`.
    fn submission_target(
        &self,
        form: NodeSlot,
        submitter: Option<NodeSlot>,
    ) -> Result<Option<String>, DomError> {
        if let Some(value) = self.submission_override(form, submitter, "formtarget", "target")?
            && !value.is_empty()
        {
            return Ok(Some(value.to_owned()));
        }
        Ok(self
            .attribute(form, "target")?
            .filter(|value| !value.is_empty())
            .map(str::to_owned))
    }

    /// A form submission attribute, preferring the submitter's `form*`
    /// override when the submitter has one.
    ///
    /// Spec: WHATWG HTML §4.10.19.6: "When omitted, they default to the values
    /// given on the corresponding attributes on the `form` element." A
    /// submission with no activated submit button reads the form's attributes
    /// directly.
    fn submission_override<'a>(
        &'a self,
        form: NodeSlot,
        submitter: Option<NodeSlot>,
        submitter_attribute: &str,
        form_attribute: &str,
    ) -> Result<Option<&'a str>, DomError> {
        if let Some(submitter) = submitter
            && let Some(value) = self.attribute(submitter, submitter_attribute)?
        {
            return Ok(Some(value));
        }
        self.attribute(form, form_attribute)
    }
}

/// Replaces the URL's query with `query` and keeps its fragment.
///
/// Spec: WHATWG HTML §4.10.22.3 ("Mutate action URL") and WHATWG URL §6.1
/// (`search` setter). An empty entry list still yields a present-but-empty
/// query, which serializes as a trailing `?`; the setter's spelling for that
/// state is a lone `?`, because the empty string removes the query instead.
fn set_query(url: &mut Url, query: &str) {
    url.set_search(if query.is_empty() { "?" } else { query });
}

/// Serializes the entry list with the `application/x-www-form-urlencoded`
/// serializer.
///
/// Spec: WHATWG HTML §4.10.22.6 (converting to a list of name-value pairs) and
/// WHATWG URL §5.2. `form_urlencoded_encode_bytes` is the URL standard's byte
/// serializer, including U+0020 as `+` and `~` as `%7E`.
fn urlencoded(entries: &[FormEntry]) -> String {
    let mut output = String::new();
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            output.push('&');
        }
        output.push_str(&form_urlencoded_encode_bytes(
            crlf_normalized(&entry.name).as_bytes(),
        ));
        output.push('=');
        output.push_str(&form_urlencoded_encode_bytes(
            crlf_normalized(&entry.value).as_bytes(),
        ));
    }
    output
}

/// Serializes the entry list with the `text/plain` encoding algorithm.
///
/// Spec: WHATWG HTML §4.10.22.9: every pair is its name, U+003D, its value,
/// and CR LF. `text/plain` escapes nothing, so a name or value that contains
/// `=` or CR LF is ambiguous — the format has no way to say otherwise.
fn plain_text(entries: &[FormEntry]) -> String {
    let mut output = String::new();
    for entry in entries {
        output.push_str(&crlf_normalized(&entry.name));
        output.push('=');
        output.push_str(&crlf_normalized(&entry.value));
        output.push_str("\r\n");
    }
    output
}

/// Normalizes newlines to CR LF pairs.
///
/// Spec: WHATWG HTML §4.10.22.6 steps 2.1 and 2.3: every CR not followed by an
/// LF, and every LF not preceded by a CR, becomes CR LF.
fn crlf_normalized(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut characters = value.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\r' => {
                output.push('\r');
                output.push('\n');
                if characters.peek() == Some(&'\n') {
                    characters.next();
                }
            }
            '\n' => output.push_str("\r\n"),
            _ => output.push(character),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error;

    fn document() -> Result<Document, Box<dyn Error>> {
        let mut document = Document::new()?;
        document.set_document_url(Url::parse("https://example.test/dir/page?old=1#frag")?);
        Ok(document)
    }

    fn element(
        document: &mut Document,
        name: &str,
        attributes: &[(&str, &str)],
    ) -> Result<NodeSlot, DomError> {
        let node = document.create_element(name)?;
        for (attribute, value) in attributes {
            document.set_attribute(node, attribute, value)?;
        }
        Ok(node)
    }

    fn attach(document: &mut Document, form: NodeSlot, nodes: &[NodeSlot]) -> Result<(), DomError> {
        for node in nodes {
            document.append_child(form, *node)?;
        }
        document.append_child(document.root(), form)?;
        Ok(())
    }

    fn entry(name: &str, value: &str) -> FormEntry {
        FormEntry {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    fn submission(
        document: &mut Document,
        submitter: NodeSlot,
    ) -> Result<FormSubmission, Box<dyn Error>> {
        match document.form_submission(submitter)? {
            Some(submission) => Ok(submission),
            None => Err("the form produced no submission request".into()),
        }
    }

    #[test]
    fn entry_list_covers_text_value_controls() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(
            &mut document,
            "form",
            &[("action", "/submit"), ("method", "post")],
        )?;
        let text_input = element(&mut document, "input", &[("name", "t")])?;
        let search = element(&mut document, "input", &[("type", "search"), ("name", "s")])?;
        let url = element(&mut document, "input", &[("type", "url"), ("name", "u")])?;
        let email = element(
            &mut document,
            "input",
            &[("type", "email"), ("multiple", ""), ("name", "e")],
        )?;
        let number = element(&mut document, "input", &[("type", "number"), ("name", "n")])?;
        let date = element(&mut document, "input", &[("type", "date"), ("name", "d")])?;
        let hidden = element(
            &mut document,
            "input",
            &[("type", "hidden"), ("name", "h"), ("value", "x")],
        )?;
        let charset = element(
            &mut document,
            "input",
            &[("type", "hidden"), ("name", "_charset_")],
        )?;
        let area = element(&mut document, "textarea", &[("name", "a")])?;
        let area_text = document.create_text("line1\r\nline2")?;
        let submit = element(&mut document, "button", &[("name", "go"), ("value", "yes")])?;
        document.append_child(area, area_text)?;
        attach(
            &mut document,
            form,
            &[
                text_input, search, url, email, number, date, hidden, charset, area, submit,
            ],
        )?;
        document.set_control_value(text_input, "one\r\ntwo")?;
        document.set_control_value(search, "two\nlines")?;
        document.set_control_value(url, "  https://e.test/  ")?;
        document.set_control_value(email, " a@b.c , d@e.f ")?;
        document.set_control_value(number, "1x")?;
        document.set_control_value(date, "2026-12-13")?;

        assert_eq!(
            document.submit_form(form, Some(submit))?,
            vec![
                entry("t", "onetwo"),
                entry("s", "twolines"),
                entry("u", "https://e.test/"),
                entry("e", "a@b.c,d@e.f"),
                entry("n", ""),
                entry("d", "2026-12-13"),
                entry("h", "x"),
                entry("_charset_", "UTF-8"),
                entry("a", "line1\nline2"),
                entry("go", "yes"),
            ]
        );
        Ok(())
    }

    #[test]
    fn entry_list_covers_checkable_select_and_file_controls() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(&mut document, "form", &[("action", "/submit")])?;
        let checkbox = element(
            &mut document,
            "input",
            &[("type", "checkbox"), ("name", "c"), ("checked", "")],
        )?;
        let unchecked = element(
            &mut document,
            "input",
            &[("type", "checkbox"), ("name", "x")],
        )?;
        let radio = element(
            &mut document,
            "input",
            &[
                ("type", "radio"),
                ("name", "r"),
                ("value", "1"),
                ("checked", ""),
            ],
        )?;
        let select = element(&mut document, "select", &[("name", "sel")])?;
        let first = element(&mut document, "option", &[("value", "v")])?;
        let second = element(&mut document, "option", &[("selected", "")])?;
        let second_text = document.create_text("label")?;
        let multiple = element(&mut document, "select", &[("name", "m"), ("multiple", "")])?;
        let chosen = element(&mut document, "option", &[("value", "a"), ("selected", "")])?;
        let unchosen = element(&mut document, "option", &[("value", "b")])?;
        let file = element(&mut document, "input", &[("type", "file"), ("name", "f")])?;
        let unnamed = element(&mut document, "input", &[("value", "ignored")])?;
        let disabled = element(
            &mut document,
            "input",
            &[("name", "dis"), ("value", "no"), ("disabled", "")],
        )?;
        let inert = element(
            &mut document,
            "button",
            &[("type", "button"), ("name", "inert")],
        )?;
        let submit = element(&mut document, "button", &[("name", "go")])?;
        document.append_child(select, first)?;
        document.append_child(select, second)?;
        document.append_child(second, second_text)?;
        document.append_child(multiple, chosen)?;
        document.append_child(multiple, unchosen)?;
        attach(
            &mut document,
            form,
            &[
                checkbox, unchecked, radio, select, multiple, file, unnamed, disabled, inert,
                submit,
            ],
        )?;

        assert_eq!(
            document.submit_form(form, None)?,
            vec![
                entry("c", "on"),
                entry("r", "1"),
                entry("sel", "label"),
                entry("m", "a"),
                entry("f", ""),
            ]
        );
        assert!(
            document
                .submit_form(form, Some(submit))?
                .contains(&entry("go", ""))
        );
        Ok(())
    }

    #[test]
    fn charset_hidden_only_applies_to_a_hidden_input() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(&mut document, "form", &[("action", "/a")])?;
        let text_input = element(
            &mut document,
            "input",
            &[("name", "_charset_"), ("value", "text")],
        )?;
        let hidden = element(
            &mut document,
            "input",
            &[
                ("type", "hidden"),
                ("name", "_charset_"),
                ("value", "fixed"),
            ],
        )?;
        attach(&mut document, form, &[text_input, hidden])?;
        assert_eq!(
            document.submit_form(form, None)?,
            vec![entry("_charset_", "text"), entry("_charset_", "UTF-8")]
        );
        Ok(())
    }

    #[test]
    fn spec_introduction_example_loads_find_cgi_with_the_entry_list() -> Result<(), Box<dyn Error>>
    {
        // Spec: WHATWG HTML §4.10.22.1's worked example, including its typed
        // input and its expected `/find.cgi?t=cats&q=fur` URL.
        let mut document = document()?;
        let form = element(
            &mut document,
            "form",
            &[("action", "/find.cgi"), ("method", "get")],
        )?;
        let text_input = element(&mut document, "input", &[("type", "text"), ("name", "t")])?;
        let search = element(&mut document, "input", &[("type", "search"), ("name", "q")])?;
        let submit = element(&mut document, "input", &[("type", "submit")])?;
        attach(&mut document, form, &[text_input, search, submit])?;
        document.set_control_value(text_input, "cats")?;
        document.set_control_value(search, "fur")?;
        let submission = submission(&mut document, submit)?;
        assert_eq!(
            submission.action,
            "https://example.test/find.cgi?t=cats&q=fur"
        );
        assert_eq!(submission.method, SubmitMethod::Get);
        assert_eq!(submission.body, None);
        Ok(())
    }

    #[test]
    fn form_without_a_submit_button_uses_the_form_attributes() -> Result<(), Box<dyn Error>> {
        // The search-box shape from §4.10.22.2: one text field, no button.
        let mut document = document()?;
        let form = element(
            &mut document,
            "form",
            &[("action", "/find.cgi"), ("method", "get")],
        )?;
        let query = element(&mut document, "input", &[("name", "q")])?;
        attach(&mut document, form, &[query])?;
        document.set_control_value(query, "cats fur")?;
        assert_eq!(document.implicit_submission(form)?, None);
        let Some(submission) = document.form_submission_for(form, None)? else {
            return Err("the form produced no submission request".into());
        };
        assert_eq!(
            submission.action,
            "https://example.test/find.cgi?q=cats+fur"
        );
        assert_eq!(submission.method, SubmitMethod::Get);
        assert_eq!(submission.body, None);
        assert_eq!(
            document.form_submission_for(document.root(), None),
            Err(DomError::TypeMismatch)
        );
        Ok(())
    }

    #[test]
    fn get_replaces_the_query_and_keeps_the_fragment() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(&mut document, "form", &[("action", "/search?old=1#frag")])?;
        let query = element(&mut document, "input", &[("name", "q")])?;
        let submit = element(&mut document, "button", &[("name", "go")])?;
        attach(&mut document, form, &[query, submit])?;
        document.set_control_value(query, "a b&c=ü~*")?;
        let submission = submission(&mut document, submit)?;
        assert_eq!(submission.method, SubmitMethod::Get);
        assert_eq!(submission.encoding, SubmitEncoding::UrlEncoded);
        assert_eq!(submission.body, None);
        assert_eq!(
            submission.action,
            "https://example.test/search?q=a+b%26c%3D%C3%BC%7E*&go=#frag"
        );
        Ok(())
    }

    #[test]
    fn get_with_no_entries_still_sets_an_empty_query() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(&mut document, "form", &[("action", "/search")])?;
        let submit = element(&mut document, "button", &[("type", "submit")])?;
        attach(&mut document, form, &[submit])?;
        assert_eq!(
            submission(&mut document, submit)?.action,
            "https://example.test/search?"
        );
        Ok(())
    }

    #[test]
    fn post_urlencoded_keeps_the_action_query() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(
            &mut document,
            "form",
            &[("action", "/p?x=1"), ("method", "post")],
        )?;
        let query = element(&mut document, "input", &[("name", "q")])?;
        let submit = element(&mut document, "button", &[("type", "submit")])?;
        attach(&mut document, form, &[query, submit])?;
        document.set_control_value(query, "a b")?;
        let submission = submission(&mut document, submit)?;
        assert_eq!(submission.method, SubmitMethod::Post);
        assert_eq!(submission.action, "https://example.test/p?x=1");
        assert_eq!(submission.body.as_deref(), Some(b"q=a+b".as_slice()));
        Ok(())
    }

    #[test]
    fn post_text_plain_uses_crlf_lines_and_no_escaping() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(
            &mut document,
            "form",
            &[
                ("action", "/t"),
                ("method", "post"),
                ("enctype", "text/plain"),
            ],
        )?;
        let equal = element(&mut document, "input", &[("name", "a"), ("value", "1=2")])?;
        let area = element(&mut document, "textarea", &[("name", "t")])?;
        let area_text = document.create_text("x\r\ny")?;
        let submit = element(&mut document, "button", &[("type", "submit")])?;
        document.append_child(area, area_text)?;
        attach(&mut document, form, &[equal, area, submit])?;
        let submission = submission(&mut document, submit)?;
        assert_eq!(submission.encoding, SubmitEncoding::TextPlain);
        assert_eq!(
            submission.body.as_deref(),
            Some(b"a=1=2\r\nt=x\r\ny\r\n".as_slice())
        );
        Ok(())
    }

    #[test]
    fn multipart_is_reported_without_a_body() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(
            &mut document,
            "form",
            &[
                ("action", "/m"),
                ("method", "post"),
                ("enctype", "multipart/form-data"),
            ],
        )?;
        let query = element(&mut document, "input", &[("name", "q")])?;
        let submit = element(&mut document, "button", &[("type", "submit")])?;
        attach(&mut document, form, &[query, submit])?;
        document.set_control_value(query, "v")?;
        let submission = submission(&mut document, submit)?;
        assert_eq!(submission.method, SubmitMethod::Post);
        assert_eq!(submission.encoding, SubmitEncoding::MultipartUnsupported);
        assert_eq!(submission.body, None);
        assert_eq!(submission.action, "https://example.test/m");
        Ok(())
    }

    #[test]
    fn submitter_overrides_the_form_attributes() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(
            &mut document,
            "form",
            &[("action", "/form"), ("method", "get"), ("target", "_self")],
        )?;
        let submit = element(
            &mut document,
            "button",
            &[
                ("name", "go"),
                ("formaction", "/override"),
                ("formmethod", "post"),
                ("formenctype", "text/plain"),
                ("formtarget", "_blank"),
            ],
        )?;
        attach(&mut document, form, &[submit])?;
        let submission = submission(&mut document, submit)?;
        assert_eq!(submission.action, "https://example.test/override");
        assert_eq!(submission.method, SubmitMethod::Post);
        assert_eq!(submission.encoding, SubmitEncoding::TextPlain);
        assert_eq!(submission.target.as_deref(), Some("_blank"));
        assert_eq!(submission.body.as_deref(), Some(b"go=\r\n".as_slice()));
        Ok(())
    }

    #[test]
    fn invalid_formmethod_is_get_not_the_form_method() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(
            &mut document,
            "form",
            &[("action", "/f"), ("method", "post"), ("target", "_top")],
        )?;
        let submit = element(
            &mut document,
            "button",
            &[("type", "submit"), ("formmethod", "bogus")],
        )?;
        attach(&mut document, form, &[submit])?;
        let submission = submission(&mut document, submit)?;
        assert_eq!(submission.method, SubmitMethod::Get);
        assert_eq!(submission.body, None);
        assert_eq!(submission.target.as_deref(), Some("_top"));
        Ok(())
    }

    #[test]
    fn disabled_fieldset_datalist_unchecked_and_unnamed_controls_are_excluded()
    -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(&mut document, "form", &[("action", "/f")])?;
        let fieldset = element(&mut document, "fieldset", &[("disabled", "")])?;
        let legend = element(&mut document, "legend", &[])?;
        let in_legend = element(&mut document, "input", &[("name", "legend")])?;
        let in_fieldset = element(&mut document, "input", &[("name", "blocked")])?;
        let datalist = element(&mut document, "datalist", &[])?;
        let option = element(&mut document, "input", &[("name", "hinted")])?;
        let unnamed = element(&mut document, "input", &[("value", "anon")])?;
        let unchecked = element(
            &mut document,
            "input",
            &[("type", "checkbox"), ("name", "off")],
        )?;
        let submit = element(&mut document, "button", &[("type", "submit")])?;
        document.append_child(legend, in_legend)?;
        document.append_child(fieldset, legend)?;
        document.append_child(fieldset, in_fieldset)?;
        document.append_child(datalist, option)?;
        attach(
            &mut document,
            form,
            &[fieldset, datalist, unnamed, unchecked, submit],
        )?;
        assert_eq!(
            document.submit_form(form, Some(submit))?,
            vec![entry("legend", "")]
        );
        Ok(())
    }

    #[test]
    fn image_submitter_contributes_zero_coordinates_and_its_formaction()
    -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(&mut document, "form", &[("action", "/form")])?;
        let image = element(
            &mut document,
            "input",
            &[("type", "image"), ("name", "go"), ("formaction", "/image")],
        )?;
        attach(&mut document, form, &[image])?;
        assert_eq!(
            document.submit_form(form, Some(image))?,
            vec![entry("go.x", "0"), entry("go.y", "0")]
        );
        assert_eq!(
            submission(&mut document, image)?.action,
            "https://example.test/image?go.x=0&go.y=0"
        );
        Ok(())
    }

    #[test]
    fn unnamed_image_submitter_contributes_bare_coordinates() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(&mut document, "form", &[("action", "/form")])?;
        let image = element(&mut document, "input", &[("type", "image")])?;
        attach(&mut document, form, &[image])?;
        assert_eq!(
            document.submit_form(form, Some(image))?,
            vec![entry("x", "0"), entry("y", "0")]
        );
        Ok(())
    }

    #[test]
    fn dialog_method_is_refused() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let dialog = element(&mut document, "dialog", &[])?;
        let form = element(&mut document, "form", &[("method", "dialog")])?;
        let submit = element(&mut document, "button", &[("type", "submit")])?;
        document.append_child(form, submit)?;
        document.append_child(dialog, form)?;
        document.append_child(document.root(), dialog)?;
        assert_eq!(document.form_submission(submit)?, None);

        let overriding = element(
            &mut document,
            "button",
            &[("type", "submit"), ("formmethod", "DIALOG")],
        )?;
        document.append_child(form, overriding)?;
        assert_eq!(document.form_submission(overriding)?, None);
        Ok(())
    }

    #[test]
    fn no_action_falls_back_to_the_document_url() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(&mut document, "form", &[("action", "")])?;
        let query = element(&mut document, "input", &[("name", "q")])?;
        let submit = element(&mut document, "button", &[("type", "submit")])?;
        attach(&mut document, form, &[query, submit])?;
        document.set_control_value(query, "v")?;
        assert_eq!(
            submission(&mut document, submit)?.action,
            "https://example.test/dir/page?q=v#frag"
        );

        let mut without_url = Document::new()?;
        let relative = element(&mut without_url, "form", &[("action", "/f")])?;
        let button = element(&mut without_url, "button", &[("type", "submit")])?;
        attach(&mut without_url, relative, &[button])?;
        assert_eq!(without_url.form_submission(button)?, None);
        Ok(())
    }

    #[test]
    fn an_absolute_action_resolves_without_a_document_url() -> Result<(), Box<dyn Error>> {
        let mut document = Document::new()?;
        let form = element(
            &mut document,
            "form",
            &[("action", "https://other.test/form")],
        )?;
        let submit = element(&mut document, "button", &[("type", "submit")])?;
        attach(&mut document, form, &[submit])?;
        assert_eq!(
            submission(&mut document, submit)?.action,
            "https://other.test/form?"
        );
        Ok(())
    }

    #[test]
    fn non_http_schemes_discard_the_entry_list() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(
            &mut document,
            "form",
            &[("action", "ftp://files.test/pub/")],
        )?;
        let query = element(&mut document, "input", &[("name", "q")])?;
        let submit = element(&mut document, "button", &[("type", "submit")])?;
        attach(&mut document, form, &[query, submit])?;
        document.set_control_value(query, "v")?;
        let get = submission(&mut document, submit)?;
        assert_eq!(get.method, SubmitMethod::Get);
        assert_eq!(get.action, "ftp://files.test/pub/");
        assert_eq!(get.body, None);

        document.set_attribute(form, "method", "post")?;
        let post = submission(&mut document, submit)?;
        assert_eq!(post.method, SubmitMethod::Post);
        assert_eq!(post.body, None);

        // `data` mutates the query for `get` but discards the entry list for
        // `post`, per the step 26 table.
        document.set_attribute(form, "action", "data:text/plain,hi")?;
        document.set_attribute(form, "method", "get")?;
        assert_eq!(
            submission(&mut document, submit)?.action,
            "data:text/plain,hi?q=v"
        );
        document.set_attribute(form, "method", "post")?;
        assert_eq!(
            submission(&mut document, submit)?.action,
            "data:text/plain,hi"
        );
        Ok(())
    }

    #[test]
    fn unparseable_action_returns_no_request() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(&mut document, "form", &[("action", "https://")])?;
        let submit = element(&mut document, "button", &[("type", "submit")])?;
        attach(&mut document, form, &[submit])?;
        assert_eq!(document.form_submission(submit)?, None);
        Ok(())
    }

    #[test]
    fn submission_requires_an_enabled_submit_button() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let form = element(&mut document, "form", &[("action", "/f")])?;
        let text_input = element(&mut document, "input", &[("name", "q")])?;
        let reset = element(&mut document, "button", &[("type", "reset")])?;
        let disabled = element(
            &mut document,
            "button",
            &[("type", "submit"), ("disabled", "")],
        )?;
        let detached = element(&mut document, "button", &[("type", "submit")])?;
        attach(&mut document, form, &[text_input, reset, disabled])?;
        assert_eq!(
            document.form_submission(text_input),
            Err(DomError::TypeMismatch)
        );
        assert_eq!(document.form_submission(reset), Err(DomError::TypeMismatch));
        assert_eq!(
            document.form_submission(disabled),
            Err(DomError::NotSupported)
        );
        assert_eq!(document.form_submission(detached)?, None);
        assert_eq!(
            document.form_submission(document.root()),
            Err(DomError::TypeMismatch)
        );
        Ok(())
    }

    #[test]
    fn implicit_submission_picks_the_first_owned_submit_button() -> Result<(), Box<dyn Error>> {
        let mut document = document()?;
        let host = element(&mut document, "div", &[])?;
        let form = element(&mut document, "form", &[("action", "/f")])?;
        let other = element(&mut document, "form", &[("id", "other")])?;
        let inert = element(&mut document, "button", &[("type", "button")])?;
        let reset = element(&mut document, "button", &[("type", "reset")])?;
        let foreign = element(
            &mut document,
            "button",
            &[("type", "submit"), ("form", "other")],
        )?;
        let submission_button = element(&mut document, "button", &[("type", "submit")])?;
        let image = element(&mut document, "input", &[("type", "image")])?;
        document.append_child(form, inert)?;
        document.append_child(form, reset)?;
        document.append_child(form, foreign)?;
        document.append_child(form, submission_button)?;
        document.append_child(form, image)?;
        document.append_child(host, form)?;
        document.append_child(host, other)?;
        document.append_child(document.root(), host)?;
        assert_eq!(document.implicit_submission(form)?, Some(submission_button));
        assert_eq!(document.implicit_submission(other)?, Some(foreign));

        let empty = element(&mut document, "form", &[])?;
        document.append_child(host, empty)?;
        assert_eq!(document.implicit_submission(empty)?, None);
        assert_eq!(
            document.implicit_submission(document.root()),
            Err(DomError::TypeMismatch)
        );
        Ok(())
    }
}
