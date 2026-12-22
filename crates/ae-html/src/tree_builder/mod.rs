//! WHATWG HTML tree construction machinery.
//!
//! Spec: WHATWG HTML §13.2.6 (tree construction), §13.4 (fragment parsing).

// Token ownership mirrors spec move semantics; large insertion-mode functions are direct,
// auditable transliterations of the standard algorithms.
#![allow(
    clippy::needless_pass_by_value,
    clippy::too_many_lines,
    clippy::unused_self
)]

mod data;
mod rules;

pub mod script_host;

pub use script_host::{HostError, ScriptHost};

use ae_base::NodeSlot;

use crate::dom::{
    AttrNamespace, Attribute, HtmlDocument, Namespace, NodeKind, QuirksMode, ShadowRootData,
    ShadowRootMode, SlotAssignmentMode,
};
use crate::tokenizer::{DoctypeToken, RawAttribute, TagToken, Token, Tokenizer, TokenizerState};

use self::data::doctype_error_and_quirks;

/// All 23 insertion modes used by the HTML tree construction dispatcher.
///
/// Spec: WHATWG HTML §13.2.4.1 and §13.2.6.4.1–§13.2.6.4.23.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertionMode {
    /// §13.2.6.4.1 initial.
    Initial,
    /// §13.2.6.4.2 before html.
    BeforeHtml,
    /// §13.2.6.4.3 before head.
    BeforeHead,
    /// §13.2.6.4.4 in head.
    InHead,
    /// §13.2.6.4.5 in head noscript.
    InHeadNoscript,
    /// §13.2.6.4.6 after head.
    AfterHead,
    /// §13.2.6.4.7 in body.
    InBody,
    /// §13.2.6.4.8 text.
    Text,
    /// §13.2.6.4.9 in table.
    InTable,
    /// §13.2.6.4.10 in table text.
    InTableText,
    /// §13.2.6.4.11 in caption.
    InCaption,
    /// §13.2.6.4.12 in column group.
    InColumnGroup,
    /// §13.2.6.4.13 in table body.
    InTableBody,
    /// §13.2.6.4.14 in row.
    InRow,
    /// §13.2.6.4.15 in cell.
    InCell,
    /// §13.2.6.4.16 in select.
    InSelect,
    /// §13.2.6.4.17 in select in table.
    InSelectInTable,
    /// §13.2.6.4.18 in template.
    InTemplate,
    /// §13.2.6.4.19 after body.
    AfterBody,
    /// §13.2.6.4.20 in frameset.
    InFrameset,
    /// §13.2.6.4.21 after frameset.
    AfterFrameset,
    /// §13.2.6.4.22 after after body.
    AfterAfterBody,
    /// §13.2.6.4.23 after after frameset.
    AfterAfterFrameset,
}

/// Options governing tree construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HtmlParserOptions {
    /// Whether scripting is enabled (controls `<noscript>` parsing).
    pub scripting_enabled: bool,
    /// Whether the input is an iframe `srcdoc` document.
    pub iframe_srcdoc: bool,
    /// Whether declarative shadow roots may attach. Defaults to enabled for maximum capability.
    pub allow_declarative_shadow_roots: bool,
}

impl Default for HtmlParserOptions {
    fn default() -> Self {
        Self {
            scripting_enabled: true,
            iframe_srcdoc: false,
            allow_declarative_shadow_roots: true,
        }
    }
}

/// A recoverable WHATWG parse error observed during tree construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlParseError {
    /// Machine-readable error classification.
    pub code: &'static str,
    /// Insertion mode active when the error was observed.
    pub mode: InsertionMode,
    /// End byte position of the token being processed when the error was
    /// observed, when the tokenizer reported one. html5lib-tests tree
    /// construction positions use the offending token's position.
    pub token_end_pos: Option<usize>,
    /// Start byte position of the offending token, when the tokenizer
    /// reported one; combined with `token_end_pos` this spans the token.
    pub token_start_pos: Option<usize>,
}

/// Fatal parser capacity failure. Ordinary HTML parse errors never use this type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlParserFailure {
    /// Static description of the exhausted implementation capacity.
    pub message: &'static str,
}

impl core::fmt::Display for HtmlParserFailure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for HtmlParserFailure {}

/// Result of parsing an HTML document or fragment.
#[derive(Debug)]
pub struct HtmlParseResult {
    /// Constructed arena DOM.
    pub document: HtmlDocument,
    /// Recoverable parse errors in encounter order.
    pub errors: Vec<HtmlParseError>,
    /// Tokenizer-stage parse errors with byte positions, including input-stream
    /// conditions, in input order. Tree-construction conformance merging
    /// interleaves these with `errors` by position per html5lib-tests.
    pub tokenizer_errors: Vec<crate::tokenizer::TokenizeError>,
}

/// Fatal failure of a script-host parse: either parser capacity exhaustion or a
/// script construct outside the host's fixture-scoped language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptHostError {
    /// Node/atom capacity exhausted during parsing.
    Parse(HtmlParserFailure),
    /// A script used a construct the fixture host does not implement. The
    /// message names the construct so the corpus gap is actionable.
    Unsupported(String),
}

impl core::fmt::Display for ScriptHostError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Parse(err) => write!(f, "{err}"),
            Self::Unsupported(detail) => write!(f, "script host: unsupported construct: {detail}"),
        }
    }
}

impl std::error::Error for ScriptHostError {}

/// Internal completion signal for [`TreeBuilder::run`].
enum RunError {
    /// Node/atom capacity exhausted.
    Fatal(HtmlParserFailure),
    /// The script host rejected a script construct (only possible when a host
    /// is installed by the `*_with_script_host` entry points).
    Host(String),
}

/// Parse a complete `text/html` document with default options.
///
/// Spec: WHATWG HTML §13.2.6.
///
/// # Errors
/// Returns [`HtmlParserFailure`] only if node/atom capacity is exhausted.
pub fn parse_document(input: &str) -> Result<HtmlParseResult, HtmlParserFailure> {
    parse_document_with_options(input, HtmlParserOptions::default())
}

/// Parse a complete `text/html` document with explicit parser options.
///
/// Spec: WHATWG HTML §13.2.6.
///
/// # Errors
/// Returns [`HtmlParserFailure`] only if node/atom capacity is exhausted.
pub fn parse_document_with_options(
    input: &str,
    options: HtmlParserOptions,
) -> Result<HtmlParseResult, HtmlParserFailure> {
    TreeBuilder::new_document(input, options)
        .run()
        .map_err(|err| match err {
            RunError::Fatal(fatal) => fatal,
            RunError::Host(_) => HtmlParserFailure {
                message: "script host installed on a plain parse",
            },
        })
}

/// Parse a complete `text/html` document, executing parser-inserted scripts
/// through the fixture-scoped scripting host.
///
/// Spec: WHATWG HTML §13.2.6.4.8 (script execution at `</script>`) with the
/// host standing in for the JavaScript engine: `document.write` output is
/// spliced into the input stream at the insertion point (§13.2.3.5) and
/// tokenized re-entrantly, while DOM reads/writes apply to the live tree at
/// execution time, so adoption-agency cloning observes post-mutation state.
/// Scripts using constructs outside the host language fail loudly with
/// [`ScriptHostError::Unsupported`] instead of parsing silently.
///
/// # Errors
/// Returns [`ScriptHostError::Parse`] on capacity exhaustion or
/// [`ScriptHostError::Unsupported`] for out-of-scope script constructs.
pub fn parse_document_with_script_host(
    input: &str,
    options: HtmlParserOptions,
) -> Result<HtmlParseResult, ScriptHostError> {
    let mut builder = TreeBuilder::new_document(input, options);
    builder.script_host = Some(ScriptHost::new());
    builder.run().map_err(|err| match err {
        RunError::Fatal(fatal) => ScriptHostError::Parse(fatal),
        RunError::Host(detail) => ScriptHostError::Unsupported(detail),
    })
}

/// Namespace of a fragment parsing context element.
///
/// Spec: WHATWG HTML §13.4. The fragment parsing algorithm switches on the context
/// element for the tokenizer stage and treats a context element outside the HTML
/// namespace as foreign content. Only the HTML, SVG, and `MathML` namespaces have
/// specific tree-construction rules; every other namespace — including the null
/// namespace — is generic foreign content: it has no `MathML` or SVG integration
/// points and no tag or attribute name adjustments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FragmentNamespace<'a> {
    /// `http://www.w3.org/1999/xhtml`
    Html,
    /// `http://www.w3.org/2000/svg`
    Svg,
    /// `http://www.w3.org/1998/Math/MathML`
    MathMl,
    /// Any other namespace: `Some(uri)` is the exact namespace URI, `None` is the
    /// null namespace.
    Other(Option<&'a str>),
}

impl FragmentNamespace<'_> {
    /// The fragment namespace for one of the modeled [`Namespace`] values.
    #[must_use]
    pub const fn from_namespace(namespace: Namespace) -> Self {
        match namespace {
            Namespace::Html => Self::Html,
            Namespace::Svg => Self::Svg,
            Namespace::MathMl => Self::MathMl,
        }
    }
}

/// Context element for the HTML fragment parsing algorithm.
///
/// Spec: WHATWG HTML §13.4. The context element determines the tokenizer stage, the
/// tree-construction mode, and the namespace of the elements the parser creates in
/// foreign content. Its attributes participate in integration-point decisions (for
/// example an `annotation-xml` context with `encoding="text/html"` is an HTML
/// integration point).
#[derive(Debug, Clone, Copy)]
pub struct FragmentContext<'a> {
    /// Namespace of the context element.
    pub namespace: FragmentNamespace<'a>,
    /// Local tag name of the context element.
    pub tag: &'a str,
    /// Context element attributes as `(name, value)` pairs, in insertion order.
    pub attributes: &'a [(&'a str, &'a str)],
}

impl<'a> FragmentContext<'a> {
    /// Context element in the HTML namespace with no attributes.
    #[must_use]
    pub const fn html(tag: &'a str) -> Self {
        Self {
            namespace: FragmentNamespace::Html,
            tag,
            attributes: &[],
        }
    }

    /// Context element in one of the modeled namespaces with no attributes.
    #[must_use]
    pub const fn new(namespace: Namespace, tag: &'a str) -> Self {
        Self {
            namespace: FragmentNamespace::from_namespace(namespace),
            tag,
            attributes: &[],
        }
    }

    /// Context element in an arbitrary namespace; `uri` is `None` for the null
    /// namespace. A canonical HTML, SVG, or `MathML` URI is normalized to the
    /// matching modeled variant by the tree builder.
    #[must_use]
    pub const fn other(uri: Option<&'a str>, tag: &'a str) -> Self {
        Self {
            namespace: FragmentNamespace::Other(uri),
            tag,
            attributes: &[],
        }
    }

    /// Sets the context element attributes.
    #[must_use]
    pub const fn with_attributes(mut self, attributes: &'a [(&'a str, &'a str)]) -> Self {
        self.attributes = attributes;
        self
    }
}

/// Parse an HTML fragment in the given element context.
///
/// `context_namespace` and `context_tag` identify the context element. HTML tag names are
/// ASCII-lowercased before use. The returned document's root is a `DocumentFragment`.
///
/// Spec: WHATWG HTML §13.4.
///
/// # Errors
/// Returns [`HtmlParserFailure`] only if node/atom capacity is exhausted.
pub fn parse_fragment(
    context_namespace: Namespace,
    context_tag: &str,
    input: &str,
) -> Result<HtmlParseResult, HtmlParserFailure> {
    parse_fragment_context(FragmentContext::new(context_namespace, context_tag), input)
}

/// Parse an HTML fragment in an explicit context element.
///
/// Unlike [`parse_fragment`], the context can be in an arbitrary namespace, and its
/// attributes reach the parser, so integration-point decisions match the real element
/// the markup is parsed for.
///
/// Spec: WHATWG HTML §13.4.
///
/// # Errors
/// Returns [`HtmlParserFailure`] only if node/atom capacity is exhausted.
pub fn parse_fragment_context(
    context: FragmentContext<'_>,
    input: &str,
) -> Result<HtmlParseResult, HtmlParserFailure> {
    parse_fragment_context_with_options(context, input, HtmlParserOptions::default())
}

/// Parse an HTML fragment in the given element context with explicit parser options.
///
/// Spec: WHATWG HTML §13.4.
///
/// # Errors
/// Returns [`HtmlParserFailure`] only if node/atom capacity is exhausted.
pub fn parse_fragment_with_options(
    context_namespace: Namespace,
    context_tag: &str,
    input: &str,
    options: HtmlParserOptions,
) -> Result<HtmlParseResult, HtmlParserFailure> {
    parse_fragment_context_with_options(
        FragmentContext::new(context_namespace, context_tag),
        input,
        options,
    )
}

/// Parse an HTML fragment in an explicit context element with explicit parser options.
///
/// Spec: WHATWG HTML §13.4.
///
/// # Errors
/// Returns [`HtmlParserFailure`] only if node/atom capacity is exhausted.
pub fn parse_fragment_context_with_options(
    context: FragmentContext<'_>,
    input: &str,
    options: HtmlParserOptions,
) -> Result<HtmlParseResult, HtmlParserFailure> {
    TreeBuilder::new_fragment(input, context, options)
        .run()
        .map_err(|err| match err {
            RunError::Fatal(fatal) => fatal,
            RunError::Host(_) => HtmlParserFailure {
                message: "script host installed on a plain parse",
            },
        })
}

/// Parse an HTML fragment in an explicit context element, executing
/// parser-inserted scripts through the fixture-scoped scripting host.
///
/// See [`parse_document_with_script_host`] for the host semantics.
///
/// # Errors
/// Returns [`ScriptHostError::Parse`] on capacity exhaustion or
/// [`ScriptHostError::Unsupported`] for out-of-scope script constructs.
pub fn parse_fragment_context_with_script_host(
    context: FragmentContext<'_>,
    input: &str,
    options: HtmlParserOptions,
) -> Result<HtmlParseResult, ScriptHostError> {
    let mut builder = TreeBuilder::new_fragment(input, context, options);
    builder.script_host = Some(ScriptHost::new());
    builder.run().map_err(|err| match err {
        RunError::Fatal(fatal) => ScriptHostError::Parse(fatal),
        RunError::Host(detail) => ScriptHostError::Unsupported(detail),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SplitStatus {
    NotSplit,
    Whitespace,
    NotWhitespace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TreeToken {
    Tag(TagToken),
    Comment(String),
    Characters(SplitStatus, String),
    NullCharacter,
    Eof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ProcessResult {
    Done,
    DoneAckSelfClosing,
    SplitWhitespace(String),
    Reprocess(InsertionMode, TreeToken),
    ToPlaintext,
    ToRawData(TokenizerState),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FormattingTag {
    name: String,
    attrs: Vec<RawAttribute>,
}

impl FormattingTag {
    fn equivalent_modulo_attr_order(&self, other: &Self) -> bool {
        if self.name != other.name || self.attrs.len() != other.attrs.len() {
            return false;
        }
        let mut a: Vec<(&str, &str)> = self
            .attrs
            .iter()
            .map(|attr| (attr.name.as_str(), attr.value.as_str()))
            .collect();
        let mut b: Vec<(&str, &str)> = other
            .attrs
            .iter()
            .map(|attr| (attr.name.as_str(), attr.value.as_str()))
            .collect();
        a.sort_unstable();
        b.sort_unstable();
        a == b
    }
}

impl From<&TagToken> for FormattingTag {
    fn from(tag: &TagToken) -> Self {
        Self {
            name: tag.name.clone(),
            attrs: tag.attrs.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FormatEntry {
    Element(NodeSlot, FormattingTag),
    Marker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InsertionPoint {
    Append(NodeSlot),
    TableFoster { table: NodeSlot, fallback: NodeSlot },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Default,
    ListItem,
    Button,
    Table,
    Select,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bookmark {
    Replace(NodeSlot),
    InsertAfter(NodeSlot),
}

/// Maximum open-element nesting depth enforced by the HTML parser, matching Chromium's
/// `kMaximumHTMLParserDOMTreeDepth` (512).
pub const MAX_OPEN_ELEMENTS_DEPTH: usize = 512;

/// Streaming WHATWG tree builder over the complete input stream.
#[derive(Debug)]
pub(super) struct TreeBuilder<'a> {
    tokenizer: Tokenizer<'a>,
    document: HtmlDocument,
    options: HtmlParserOptions,
    mode: InsertionMode,
    original_mode: Option<InsertionMode>,
    template_modes: Vec<InsertionMode>,
    pending_table_text: Vec<(SplitStatus, String)>,
    open_elements: Vec<NodeSlot>,
    active_formatting: Vec<FormatEntry>,
    head_element: Option<NodeSlot>,
    form_element: Option<NodeSlot>,
    frameset_ok: bool,
    ignore_lf: bool,
    foster_parenting: bool,
    context_element: Option<NodeSlot>,
    errors: Vec<HtmlParseError>,
    fatal: Option<HtmlParserFailure>,
    /// Fixture-scoped scripting host, installed only by the
    /// `*_with_script_host` entry points. [`None`] parses never execute scripts.
    script_host: Option<ScriptHost>,
    /// Detail for a rejected script construct; [`TreeBuilder::run`] converts
    /// it into [`RunError::Host`] so failures stay loud and attributable.
    host_error: Option<String>,
}

impl<'a> TreeBuilder<'a> {
    fn new_document(input: &'a str, options: HtmlParserOptions) -> Self {
        let mut document = HtmlDocument::new();
        document.set_scripting_enabled(options.scripting_enabled);
        Self {
            tokenizer: Tokenizer::new(input),
            document,
            options,
            mode: InsertionMode::Initial,
            original_mode: None,
            template_modes: Vec::new(),
            pending_table_text: Vec::new(),
            open_elements: Vec::new(),
            active_formatting: Vec::new(),
            head_element: None,
            form_element: None,
            frameset_ok: true,
            ignore_lf: false,
            foster_parenting: false,
            context_element: None,
            errors: Vec::new(),
            fatal: None,
            script_host: None,
            host_error: None,
        }
    }

    fn new_fragment(
        input: &'a str,
        context: FragmentContext<'_>,
        options: HtmlParserOptions,
    ) -> Self {
        let mut document = HtmlDocument::new_fragment();
        document.set_scripting_enabled(options.scripting_enabled);
        // Spec: WHATWG HTML §13.4. An arbitrary-namespace context is generic foreign
        // content. It runs the SVG family of the foreign-content rules because that
        // family carries no MathML integration points, and the recorded namespace URI
        // suppresses the SVG tag/attribute adjustments and SVG integration points.
        let (family, namespace_uri) = match context.namespace {
            FragmentNamespace::Html => (Namespace::Html, None),
            FragmentNamespace::Svg => (Namespace::Svg, None),
            FragmentNamespace::MathMl => (Namespace::MathMl, None),
            // A canonical URI passed through the arbitrary variant names a modeled
            // namespace, not generic foreign content.
            FragmentNamespace::Other(uri) => match uri.and_then(Namespace::from_uri) {
                Some(namespace) => (namespace, None),
                None => (Namespace::Svg, Some(uri.unwrap_or(""))),
            },
        };
        let mut tokenizer = Tokenizer::new(input);
        if family == Namespace::Html {
            match context.tag {
                "title" | "textarea" => tokenizer.set_state(TokenizerState::Rcdata),
                "style" | "xmp" | "iframe" | "noembed" | "noframes" => {
                    tokenizer.set_state(TokenizerState::Rawtext);
                }
                "noscript" if options.scripting_enabled => {
                    tokenizer.set_state(TokenizerState::Rawtext);
                }
                "script" => tokenizer.set_state(TokenizerState::ScriptData),
                "plaintext" => tokenizer.set_state(TokenizerState::Plaintext),
                _ => {}
            }
        }

        let mut builder = Self {
            tokenizer,
            document,
            options,
            mode: InsertionMode::Initial,
            original_mode: None,
            template_modes: Vec::new(),
            pending_table_text: Vec::new(),
            open_elements: Vec::new(),
            active_formatting: Vec::new(),
            head_element: None,
            form_element: None,
            frameset_ok: true,
            ignore_lf: false,
            foster_parenting: false,
            context_element: None,
            errors: Vec::new(),
            fatal: None,
            script_host: None,
            host_error: None,
        };

        // The context element never joins the stack of open elements, but the tree
        // builder consults it for the foreign-content dispatcher and for integration
        // points, so it keeps the real element's attributes (§13.4 step 5).
        let raw_attributes: Vec<RawAttribute> = context
            .attributes
            .iter()
            .map(|(name, value)| RawAttribute {
                name: (*name).to_owned(),
                value: (*value).to_owned(),
            })
            .collect();
        let attributes = if family == Namespace::Html {
            builder.attrs_from_raw_no_foreign(&raw_attributes)
        } else {
            builder.attrs_from_raw(&raw_attributes)
        };
        let created = builder
            .document
            .create_element(family, context.tag, attributes);
        let context_element = if let Some(element) = created {
            if let Some(uri) = namespace_uri
                && !builder
                    .document
                    .set_element_namespace_override(element, uri)
            {
                builder.capacity_failure();
            }
            Some(element)
        } else {
            builder.capacity_failure();
            None
        };
        builder.context_element = context_element;
        builder.create_root(Vec::new());
        builder.mode = builder.reset_insertion_mode();
        builder
    }

    fn run(mut self) -> Result<HtmlParseResult, RunError> {
        loop {
            if let Some(detail) = self.host_error.take() {
                return Err(RunError::Host(detail));
            }
            self.sync_cdata_policy();
            let token = self.tokenizer.next_token();
            let eof = matches!(token, Token::Eof);
            self.process_tokenizer_token(token);
            if let Some(fatal) = self.fatal.clone() {
                return Err(RunError::Fatal(fatal));
            }
            if eof {
                break;
            }
        }

        self.document.update_selectedcontent_mirrors();
        if self.context_element.is_some() {
            self.finish_fragment();
        }
        let tokenizer_errors = self.tokenizer.merged_errors();
        Ok(HtmlParseResult {
            document: self.document,
            errors: self.errors,
            tokenizer_errors,
        })
    }

    fn finish_fragment(&mut self) {
        let root = self.document.root();
        // The html element is a fragment-parser implementation artifact, regardless of how
        // malformed form/template/table markup mutated the open-element stack. Unwrap that
        // artifact by identity in the fragment root instead of assuming it remains stack bottom.
        let html = self.document.children(root).iter().copied().find(|node| {
            self.document
                .element_name(*node)
                .is_some_and(|(ns, tag)| ns == crate::Namespace::Html && tag == "html")
        });
        if let Some(html) = html {
            let children: Vec<_> = self.document.children(html).clone();
            for child in children {
                self.document.append_child(root, child);
            }
            self.document.remove_from_parent(html);
        }
    }

    fn process_tokenizer_token(&mut self, token: Token) {
        let ignore_lf = core::mem::take(&mut self.ignore_lf);
        let internal = match token {
            Token::Doctype(doctype) => {
                self.process_doctype(doctype);
                return;
            }
            Token::Tag(tag) => TreeToken::Tag(tag),
            Token::Comment(data) => TreeToken::Comment(data),
            Token::ProcessingInstruction { target, data } => {
                self.insert_processing_instruction(target, data);
                return;
            }
            Token::NullChar => TreeToken::NullCharacter,
            Token::Eof => TreeToken::Eof,
            Token::Characters(mut text) => {
                if ignore_lf && text.starts_with('\n') {
                    text.remove(0);
                }
                if text.is_empty() {
                    return;
                }
                TreeToken::Characters(SplitStatus::NotSplit, text)
            }
        };
        self.process_to_completion(internal);
    }

    /// Spec: WHATWG HTML §13.2.6.4.1 (DOCTYPE processing in the initial insertion mode).
    fn process_doctype(&mut self, doctype: DoctypeToken) {
        if self.mode != InsertionMode::Initial {
            self.parse_error("doctype-in-body");
            return;
        }
        // Spec: WHATWG HTML §13.2.6.4.1 (initial insertion mode) — a DOCTYPE
        // whose name is not `html` or whose identifiers are non-conforming is
        // a parse error in addition to whatever the tokenizer reported.
        let (error, quirks) = doctype_error_and_quirks(&doctype, self.options.iframe_srcdoc);
        if error {
            self.parse_error("unexpected-doctype");
        }
        if let Some(node) =
            self.document
                .create_doctype(doctype.name, doctype.public_id, doctype.system_id)
        {
            let root = self.document.root();
            self.document.append_child(root, node);
        } else {
            self.capacity_failure();
        }
        self.document.set_quirks_mode(quirks);
        self.mode = InsertionMode::BeforeHtml;
    }

    /// Processes reprocessing and whitespace splitting until a token is consumed.
    ///
    /// Spec: WHATWG HTML §13.2.6 (tree construction dispatcher).
    fn process_to_completion(&mut self, mut token: TreeToken) {
        let mut more_tokens: std::collections::VecDeque<TreeToken> =
            std::collections::VecDeque::default();
        loop {
            let self_closing_needs_ack = matches!(
                &token,
                TreeToken::Tag(tag) if !tag.is_end_tag && tag.self_closing
            );
            let result = if self.is_foreign(&token) {
                self.step_foreign(token)
            } else {
                self.step(self.mode, token)
            };

            match result {
                ProcessResult::Done => {
                    if self_closing_needs_ack {
                        self.parse_error("non-void-html-element-start-tag-with-trailing-solidus");
                    }
                    let Some(next) = more_tokens.pop_front() else {
                        return;
                    };
                    token = next;
                }
                ProcessResult::DoneAckSelfClosing => {
                    let Some(next) = more_tokens.pop_front() else {
                        return;
                    };
                    token = next;
                }
                ProcessResult::Reprocess(mode, next) => {
                    self.mode = mode;
                    token = next;
                }
                ProcessResult::SplitWhitespace(mut text) => {
                    if text.is_empty() {
                        return;
                    }
                    let mut split_at = 0usize;
                    let leading_ws = text
                        .as_bytes()
                        .first()
                        .is_some_and(|b| matches!(b, b'\t' | b'\n' | 0x0c | b' '));
                    for (index, ch) in text.char_indices() {
                        let is_ws = matches!(ch, '\t' | '\n' | '\x0c' | ' ');
                        if is_ws != leading_ws {
                            split_at = index;
                            break;
                        }
                    }
                    if split_at == 0 {
                        split_at = text.len();
                    }
                    let rest = if split_at < text.len() {
                        Some(text.split_off(split_at))
                    } else {
                        None
                    };
                    let status = if leading_ws {
                        SplitStatus::Whitespace
                    } else {
                        SplitStatus::NotWhitespace
                    };
                    token = TreeToken::Characters(status, text);
                    if let Some(rest) = rest {
                        more_tokens.push_back(TreeToken::Characters(SplitStatus::NotSplit, rest));
                    }
                }
                ProcessResult::ToPlaintext => {
                    self.tokenizer.set_state(TokenizerState::Plaintext);
                    return;
                }
                ProcessResult::ToRawData(state) => {
                    self.tokenizer.set_state(state);
                    return;
                }
            }
        }
    }

    fn sync_cdata_policy(&mut self) {
        let foreign = self
            .adjusted_current_node()
            .and_then(|node| self.document.element_name(node))
            .is_some_and(|(ns, _)| ns != Namespace::Html);
        self.tokenizer.set_allow_cdata(foreign);
    }

    fn capacity_failure(&mut self) -> NodeSlot {
        self.fatal = Some(HtmlParserFailure {
            message: "HTML parser node or atom capacity exhausted",
        });
        self.document.root()
    }

    pub(super) fn parse_error(&mut self, code: &'static str) {
        let token_end_pos = self.tokenizer.last_token_end_pos();
        let token_start_pos = self.tokenizer.last_token_start_pos();
        self.errors.push(HtmlParseError {
            code,
            mode: self.mode,
            token_end_pos,
            token_start_pos,
        });
    }

    /// Records one parse error per code point of a character token run.
    ///
    /// Spec: WHATWG HTML §13.2.6 (tree construction) — character tokens are code points; a
    /// run carries one error per code point, positioned on that code point.
    pub(super) fn parse_error_per_character(&mut self, code: &'static str, text: &str) {
        for (offset, ch) in text.char_indices() {
            let start = self
                .tokenizer
                .last_token_start_pos()
                .map(|base| base + offset);
            self.errors.push(HtmlParseError {
                code,
                mode: self.mode,
                token_start_pos: start,
                token_end_pos: start.map(|start| start + ch.len_utf8()),
            });
        }
    }

    pub(super) fn unexpected(&mut self, _token: &TreeToken) -> ProcessResult {
        self.parse_error("unexpected-token");
        ProcessResult::Done
    }

    fn attrs_from_raw(&mut self, attrs: &[RawAttribute]) -> Vec<Attribute> {
        let mut out = Vec::with_capacity(attrs.len());
        for raw in attrs {
            let mut local = raw.name.as_str();
            let mut namespace = AttrNamespace::None;
            let mut prefix: Option<&str> = None;
            if let Some((pfx, ns, adjusted_local)) = data::adjust_foreign_attribute_name(local) {
                prefix = (!pfx.is_empty()).then_some(pfx);
                namespace = match ns {
                    "xml" => AttrNamespace::Xml,
                    "xmlns" => AttrNamespace::Xmlns,
                    "xlink" => AttrNamespace::XLink,
                    _ => AttrNamespace::None,
                };
                local = adjusted_local;
            }
            let Some(local_atom) = self.document.intern(local) else {
                self.capacity_failure();
                continue;
            };
            let prefix_atom = prefix.and_then(|p| self.document.intern(p));
            out.push(Attribute {
                namespace,
                prefix: prefix_atom,
                local_name: local_atom,
                value: raw.value.clone(),
            });
        }
        out
    }

    fn attrs_from_raw_no_foreign(&mut self, attrs: &[RawAttribute]) -> Vec<Attribute> {
        let mut out = Vec::with_capacity(attrs.len());
        for raw in attrs {
            let Some(local_atom) = self.document.intern(&raw.name) else {
                self.capacity_failure();
                continue;
            };
            out.push(Attribute {
                namespace: AttrNamespace::None,
                prefix: None,
                local_name: local_atom,
                value: raw.value.clone(),
            });
        }
        out
    }

    fn create_html_element(&mut self, name: &str, attrs: Vec<Attribute>) -> NodeSlot {
        self.document
            .create_element(Namespace::Html, name, attrs)
            .unwrap_or_else(|| self.capacity_failure())
    }

    /// Spec: WHATWG HTML §13.2.6.1 (appropriate place for inserting a node).
    fn appropriate_place_for_insertion(&self, override_target: Option<NodeSlot>) -> InsertionPoint {
        let target = override_target
            .or_else(|| self.current_node())
            .unwrap_or(self.document.root());
        let foster_target = self.document.element_name(target).is_some_and(|(ns, tag)| {
            ns == Namespace::Html && matches!(tag, "table" | "tbody" | "tfoot" | "thead" | "tr")
        });

        if !(self.foster_parenting && foster_target) {
            if self.document.is_html_element(target, "template")
                && let Some(contents) = self.document.template_contents(target)
            {
                return InsertionPoint::Append(contents);
            }
            return InsertionPoint::Append(target);
        }

        for (index, element) in self.open_elements.iter().enumerate().rev() {
            if self.document.is_html_element(*element, "template") {
                if let Some(contents) = self.document.template_contents(*element) {
                    return InsertionPoint::Append(contents);
                }
            } else if self.document.is_html_element(*element, "table") {
                let fallback = index
                    .checked_sub(1)
                    .and_then(|i| self.open_elements.get(i).copied())
                    .unwrap_or(self.document.root());
                return InsertionPoint::TableFoster {
                    table: *element,
                    fallback,
                };
            }
        }
        self.open_elements.first().copied().map_or(
            InsertionPoint::Append(self.document.root()),
            InsertionPoint::Append,
        )
    }

    fn insert_node_at(&mut self, point: InsertionPoint, child: NodeSlot) {
        let (parent, before) = self.insertion_point_details(point);
        // Spec: WHATWG HTML §13.2.6.1 (insert an element at the adjusted
        // insertion location), step 2 — an element is never inserted into a
        // `Document` node that already has an element child. This only bites
        // when scripting detaches the document element (a scripted
        // `documentElement.remove()` + `appendChild` re-roots the document);
        // ordinary parses never target the `Document` node with an element.
        let child_is_element = matches!(
            self.document.node(child).map(|node| &node.kind),
            Some(NodeKind::Element(_))
        );
        if child_is_element
            && self.document.is_document_node(parent)
            && self.document.document_element().is_some()
        {
            return;
        }
        match before {
            Some(reference) => self.document.insert_before(parent, child, Some(reference)),
            None => self.document.append_child(parent, child),
        }
    }

    fn insertion_point_details(&self, point: InsertionPoint) -> (NodeSlot, Option<NodeSlot>) {
        match point {
            InsertionPoint::Append(parent) => (parent, None),
            InsertionPoint::TableFoster { table, fallback } => {
                if let Some(parent) = self.document.node(table).and_then(|node| node.parent) {
                    (parent, Some(table))
                } else {
                    (fallback, None)
                }
            }
        }
    }

    fn insert_text_appropriately(&mut self, text: &str, override_target: Option<NodeSlot>) {
        let point = self.appropriate_place_for_insertion(override_target);
        let (parent, before) = self.insertion_point_details(point);
        // Spec: WHATWG HTML §13.2.6.1 (insert a character), step 6 — text
        // never lands directly in the `Document` node. Reachable only after
        // scripting detaches the document element; see `insert_node_at`.
        if self.document.is_document_node(parent) {
            return;
        }
        self.document.insert_text(parent, before, text);
    }

    pub(super) fn append_text(&mut self, text: String) -> ProcessResult {
        self.insert_text_appropriately(&text, None);
        ProcessResult::Done
    }

    /// Splits the data of an HTML "bogus comment" token that came from `<?…?>` into
    /// a processing instruction's `(target, data)`.
    ///
    /// Spec: WHATWG HTML §13.2.5.42 (bogus comment, which `<?` enters) with the
    /// declarative-partial-updates processing-instruction extension. The marker is the
    /// `?` the tokenizer leaves at each end of the bogus comment; `<!--?x?-->` is
    /// therefore also taken as an instruction, which is the ambiguity the extension
    /// leaves open. Data after the target is kept verbatim, minus the separating run
    /// of whitespace.
    fn processing_instruction_parts(text: &str) -> Option<(String, String)> {
        let inner = text.strip_prefix('?')?.strip_suffix('?')?;
        let split = inner
            .find([' ', '\t', '\n', '\r', '\x0c'])
            .unwrap_or(inner.len());
        let target = &inner[..split];
        let data = inner[split..].trim_start_matches([' ', '\t', '\n', '\r', '\x0c']);
        Some((target.to_owned(), data.to_owned()))
    }

    pub(super) fn append_comment(&mut self, text: String) -> ProcessResult {
        if let Some((target, data)) = Self::processing_instruction_parts(&text) {
            self.insert_processing_instruction(target, data);
            return ProcessResult::Done;
        }
        let Some(comment) = self.document.create_comment(text) else {
            self.capacity_failure();
            return ProcessResult::Done;
        };
        let point = self.appropriate_place_for_insertion(None);
        self.insert_node_at(point, comment);
        ProcessResult::Done
    }

    fn insert_processing_instruction(&mut self, target: String, data: String) {
        let Some(node) = self.document.create_processing_instruction(target, data) else {
            self.capacity_failure();
            return;
        };
        match self.mode {
            InsertionMode::Initial
            | InsertionMode::BeforeHtml
            | InsertionMode::AfterAfterBody
            | InsertionMode::AfterAfterFrameset => {
                let root = self.document.root();
                self.document.append_child(root, node);
            }
            InsertionMode::AfterBody => {
                if let Some(&html) = self.open_elements.first() {
                    self.document.append_child(html, node);
                }
            }
            _ => {
                let point = self.appropriate_place_for_insertion(None);
                self.insert_node_at(point, node);
            }
        }
    }

    pub(super) fn append_comment_to_doc(&mut self, text: String) -> ProcessResult {
        if let Some((target, data)) = Self::processing_instruction_parts(&text) {
            self.insert_processing_instruction(target, data);
            return ProcessResult::Done;
        }
        if let Some(comment) = self.document.create_comment(text) {
            let root = self.document.root();
            self.document.append_child(root, comment);
        } else {
            self.capacity_failure();
        }
        ProcessResult::Done
    }

    pub(super) fn append_comment_to_html(&mut self, text: String) -> ProcessResult {
        if let Some((target, data)) = Self::processing_instruction_parts(&text) {
            self.insert_processing_instruction(target, data);
            return ProcessResult::Done;
        }
        let Some(comment) = self.document.create_comment(text) else {
            self.capacity_failure();
            return ProcessResult::Done;
        };
        if let Some(&html) = self.open_elements.first() {
            self.document.append_child(html, comment);
        } else {
            self.append_comment_to_doc(String::new());
        }
        ProcessResult::Done
    }

    pub(super) fn create_root(&mut self, attrs: Vec<RawAttribute>) {
        let attrs = self.attrs_from_raw_no_foreign(&attrs);
        let html = self.create_html_element("html", attrs);
        let root = self.document.root();
        self.document.append_child(root, html);
        self.push(html);
    }

    /// Spec: WHATWG HTML §13.2.6.1 (insert an element at the adjusted insertion location).
    pub(super) fn insert_element(
        &mut self,
        push: bool,
        namespace: Namespace,
        name: &str,
        attrs: Vec<Attribute>,
    ) -> NodeSlot {
        let element = self
            .document
            .create_element(namespace, name, attrs)
            .unwrap_or_else(|| self.capacity_failure());
        if push && self.open_elements.len() >= MAX_OPEN_ELEMENTS_DEPTH - 1 {
            // Attach beneath the penultimate open element instead of deepening the stack,
            // keeping DOM depth <= 512 matching Chromium.
            self.parse_error("tree-depth-limit-exceeded");
            if let Some(&parent) = self
                .open_elements
                .get(self.open_elements.len().saturating_sub(2))
            {
                self.document.append_child(parent, element);
                return element;
            }
        }
        let point = self.appropriate_place_for_insertion(None);
        self.insert_node_at(point, element);
        if push {
            self.push(element);
        }
        element
    }

    pub(super) fn insert_element_for(&mut self, tag: TagToken) -> NodeSlot {
        let attrs = self.attrs_from_raw_no_foreign(&tag.attrs);
        self.insert_element(true, Namespace::Html, &tag.name, attrs)
    }

    pub(super) fn insert_and_pop_element_for(&mut self, tag: TagToken) -> NodeSlot {
        let attrs = self.attrs_from_raw_no_foreign(&tag.attrs);
        self.insert_element(false, Namespace::Html, &tag.name, attrs)
    }

    pub(super) fn insert_phantom(&mut self, name: &str) -> NodeSlot {
        let node = self.insert_element(true, Namespace::Html, name, Vec::new());
        if name == "body" {
            self.frameset_ok = true;
        }
        node
    }

    /// Spec: WHATWG HTML §13.2.6.2 (generic RCDATA/RAWTEXT parsing algorithm).
    pub(super) fn parse_raw_data(&mut self, tag: TagToken, state: TokenizerState) -> ProcessResult {
        self.insert_element_for(tag);
        self.original_mode = Some(self.mode);
        self.mode = InsertionMode::Text;
        ProcessResult::ToRawData(state)
    }

    pub(super) fn insert_script_element(&mut self, tag: TagToken) -> ProcessResult {
        self.insert_element_for(tag);
        self.original_mode = Some(self.mode);
        self.mode = InsertionMode::Text;
        ProcessResult::ToRawData(TokenizerState::ScriptData)
    }

    pub(super) fn push(&mut self, element: NodeSlot) {
        self.open_elements.push(element);
    }

    pub(super) fn pop(&mut self) -> Option<NodeSlot> {
        self.open_elements.pop()
    }

    /// Executes a just-closed parser-inserted `<script>` element through the
    /// fixture host, if one is installed and scripting is enabled.
    ///
    /// Spec: WHATWG HTML §13.2.6.4.8 (`</script>` prepares the element, which
    /// may write into the input stream). `document.write` output is spliced at
    /// the tokenizer insertion point so the main loop tokenizes it
    /// re-entrantly; DOM reads/writes already applied to the live tree, so
    /// later tree-construction steps observe post-mutation state. A rejected
    /// construct is stashed for [`TreeBuilder::run`] to report loudly.
    pub(super) fn maybe_run_script_host(&mut self, tag: &TagToken, popped: Option<NodeSlot>) {
        if tag.name != "script" || !self.options.scripting_enabled || self.script_host.is_none() {
            return;
        }
        let Some(slot) = popped else {
            return;
        };
        if !self.document.is_html_element(slot, "script") {
            return;
        }
        let mut text = String::new();
        for child in self.document.children(slot) {
            if let Some(crate::dom::NodeKind::Text(data)) =
                self.document.node(child).map(|node| &node.kind)
            {
                text.push_str(data);
            }
        }
        let Some(mut host) = self.script_host.take() else {
            return;
        };
        match host.execute(&text, &mut self.document) {
            Ok(writes) => {
                for chunk in writes {
                    self.tokenizer.insert_at_current_pos(&chunk);
                }
            }
            Err(err) => {
                self.host_error = Some(err.into_detail());
            }
        }
        self.script_host = Some(host);
    }

    pub(super) fn current_node(&self) -> Option<NodeSlot> {
        self.open_elements.last().copied()
    }

    pub(super) fn adjusted_current_node(&self) -> Option<NodeSlot> {
        if self.context_element.is_some() && self.open_elements.len() == 1 {
            self.context_element
        } else {
            self.current_node()
        }
    }

    pub(super) fn is_fragment(&self) -> bool {
        self.context_element.is_some()
    }

    pub(super) fn html_element_slot(&self) -> Option<NodeSlot> {
        self.open_elements.first().copied()
    }

    pub(super) fn body_element_slot(&self) -> Option<NodeSlot> {
        let slot = self.open_elements.get(1).copied()?;
        self.document.is_html_element(slot, "body").then_some(slot)
    }

    pub(super) fn element_name(&self, slot: NodeSlot) -> Option<(Namespace, &str)> {
        self.document.element_name(slot)
    }

    pub(super) fn is_html_element(&self, slot: NodeSlot, name: &str) -> bool {
        self.document.is_html_element(slot, name)
    }

    pub(super) fn current_node_named(&self, name: &str) -> bool {
        self.current_node()
            .is_some_and(|node| self.is_html_element(node, name))
    }

    pub(super) fn in_html_elem_named(&self, name: &str) -> bool {
        self.open_elements
            .iter()
            .any(|node| self.is_html_element(*node, name))
    }

    /// Whether `name` occurs before the nearest enclosing select when scanning inward from the
    /// current node. Unlike select scope, formatting elements are transparent here; this predicate
    /// only determines whether an end tag belongs to markup inside the current select.
    pub(super) fn in_select_contents_named(&self, name: &str) -> bool {
        for &node in self.open_elements.iter().rev() {
            if self.is_html_element(node, name) {
                return true;
            }
            if self.is_html_element(node, "select") {
                return false;
            }
        }
        false
    }

    /// Whether a `template` element is currently on the stack of open elements.
    pub(super) fn in_open_template_element(&self) -> bool {
        self.in_html_elem_named("template")
    }

    /// Whether template parsing semantics apply. During fragment parsing the context element is
    /// not itself pushed onto the stack, but a template context still selects the template-specific
    /// form algorithms used for template contents.
    pub(super) fn in_template_contents(&self) -> bool {
        self.in_html_elem_named("template")
            || self
                .context_element
                .is_some_and(|node| self.is_html_element(node, "template"))
    }

    fn is_mathml_text_integration_point(&self, slot: NodeSlot) -> bool {
        self.element_name(slot).is_some_and(|(ns, tag)| {
            ns == Namespace::MathMl && matches!(tag, "mi" | "mo" | "mn" | "ms" | "mtext")
        })
    }

    fn is_svg_html_integration_point(&self, slot: NodeSlot) -> bool {
        // An arbitrary-namespace fragment element named `foreignObject`, `desc`, or
        // `title` is generic foreign content, not an SVG integration point
        // (WHATWG HTML §13.4).
        self.document.element_namespace_override(slot).is_none()
            && self.element_name(slot).is_some_and(|(ns, tag)| {
                ns == Namespace::Svg && matches!(tag, "foreignObject" | "desc" | "title")
            })
    }

    fn is_mathml_annotation_xml_integration_point(&self, slot: NodeSlot) -> bool {
        if !self
            .element_name(slot)
            .is_some_and(|(ns, tag)| ns == Namespace::MathMl && tag == "annotation-xml")
        {
            return false;
        }
        self.document
            .attr_value(slot, "encoding")
            .is_some_and(|value| {
                value.eq_ignore_ascii_case("text/html")
                    || value.eq_ignore_ascii_case("application/xhtml+xml")
            })
    }

    /// Spec: WHATWG HTML §13.2.6 (tree construction dispatcher foreign-content conditions).
    pub(super) fn is_foreign(&self, token: &TreeToken) -> bool {
        if matches!(token, TreeToken::Eof) || self.open_elements.is_empty() {
            return false;
        }
        let Some(current) = self.adjusted_current_node() else {
            return false;
        };
        let Some((ns, _)) = self.element_name(current) else {
            return false;
        };
        if ns == Namespace::Html {
            return false;
        }

        if self.is_mathml_text_integration_point(current) {
            match token {
                TreeToken::Characters(..) | TreeToken::NullCharacter => return false,
                TreeToken::Tag(tag)
                    if !tag.is_end_tag && !matches!(tag.name.as_str(), "mglyph" | "malignmark") =>
                {
                    return false;
                }
                _ => {}
            }
        }

        if self.is_svg_html_integration_point(current) {
            match token {
                TreeToken::Characters(..) | TreeToken::NullCharacter => return false,
                TreeToken::Tag(tag) if !tag.is_end_tag => return false,
                _ => {}
            }
        }

        if self
            .element_name(current)
            .is_some_and(|(ens, tag)| ens == Namespace::MathMl && tag == "annotation-xml")
        {
            match token {
                TreeToken::Tag(tag) if !tag.is_end_tag && tag.name == "svg" => return false,
                TreeToken::Characters(..) | TreeToken::NullCharacter => {
                    return !self.is_mathml_annotation_xml_integration_point(current);
                }
                TreeToken::Tag(tag) if !tag.is_end_tag => {
                    return !self.is_mathml_annotation_xml_integration_point(current);
                }
                _ => {}
            }
        }
        true
    }

    pub(super) fn foreign_start_tag(&mut self, mut tag: TagToken) -> ProcessResult {
        let Some(current) = self.adjusted_current_node() else {
            return ProcessResult::Done;
        };
        let ns = self
            .element_name(current)
            .map_or(Namespace::Html, |(element_ns, _)| element_ns);
        // Spec: WHATWG HTML §13.4 — elements created in an arbitrary-namespace
        // fragment context keep that exact namespace, and none of the SVG/MathML name
        // adjustments apply to them (§13.2.6.5 applies the adjustment tables to tokens
        // in MathML and SVG foreign content only).
        let namespace_override = self
            .document
            .element_namespace_override(current)
            .map(str::to_owned);
        if namespace_override.is_none() {
            match ns {
                Namespace::MathMl => {
                    for attr in &mut tag.attrs {
                        if attr.name == "definitionurl" {
                            "definitionURL".clone_into(&mut attr.name);
                        }
                    }
                }
                Namespace::Svg => {
                    tag.name = data::adjust_svg_tag_name(&tag.name).to_owned();
                    for attr in &mut tag.attrs {
                        attr.name = data::adjust_svg_attribute_name(&attr.name).to_owned();
                    }
                }
                Namespace::Html => {}
            }
        }
        let attrs = self.attrs_from_raw(&tag.attrs);
        let push = !tag.self_closing;
        let element = self.insert_element(push, ns, &tag.name, attrs);
        if let Some(uri) = &namespace_override
            && !self.document.set_element_namespace_override(element, uri)
        {
            self.capacity_failure();
        }
        if tag.self_closing {
            ProcessResult::DoneAckSelfClosing
        } else {
            ProcessResult::Done
        }
    }

    /// Enters `MathML` or SVG foreign content from HTML content, applying all adjustment tables.
    ///
    /// Spec: WHATWG HTML §13.2.6.4.7 (`math`/`svg`) and §13.2.6.5.
    pub(super) fn enter_foreign(
        &mut self,
        mut tag: TagToken,
        namespace: Namespace,
    ) -> ProcessResult {
        match namespace {
            Namespace::MathMl => {
                for attr in &mut tag.attrs {
                    if attr.name == "definitionurl" {
                        "definitionURL".clone_into(&mut attr.name);
                    }
                }
            }
            Namespace::Svg => {
                tag.name = data::adjust_svg_tag_name(&tag.name).to_owned();
                for attr in &mut tag.attrs {
                    attr.name = data::adjust_svg_attribute_name(&attr.name).to_owned();
                }
            }
            Namespace::Html => {}
        }
        let attrs = self.attrs_from_raw(&tag.attrs);
        if tag.self_closing {
            self.insert_element(false, namespace, &tag.name, attrs);
            ProcessResult::DoneAckSelfClosing
        } else {
            self.insert_element(true, namespace, &tag.name, attrs);
            ProcessResult::Done
        }
    }

    /// Spec: WHATWG HTML §13.2.6.5 (unexpected HTML start tag in foreign content).
    pub(super) fn unexpected_start_tag_in_foreign_content(
        &mut self,
        tag: TagToken,
    ) -> ProcessResult {
        self.parse_error("unexpected-html-element-in-foreign-content");
        while let Some(current) = self.current_node() {
            if self
                .element_name(current)
                .is_some_and(|(ns, _)| ns == Namespace::Html)
                || self.is_mathml_text_integration_point(current)
                || self.is_svg_html_integration_point(current)
                || self.is_mathml_annotation_xml_integration_point(current)
            {
                break;
            }
            self.pop();
        }
        self.step(self.mode, TreeToken::Tag(tag))
    }

    /// Spec: WHATWG HTML §13.2.6.1 (insert a foreign element).
    pub(super) fn insert_foreign_element(
        &mut self,
        tag: TagToken,
        namespace: Namespace,
        only_add_to_stack: bool,
    ) -> NodeSlot {
        let attrs = self.attrs_from_raw_no_foreign(&tag.attrs);
        let element = self
            .document
            .create_element(namespace, &tag.name, attrs)
            .unwrap_or_else(|| self.capacity_failure());
        if !only_add_to_stack {
            let point = self.appropriate_place_for_insertion(None);
            self.insert_node_at(point, element);
        }
        self.push(element);
        element
    }

    fn valid_shadow_host(&self, host: NodeSlot) -> bool {
        let Some((namespace, local)) = self.document.element_name(host) else {
            return false;
        };
        if namespace != Namespace::Html {
            return false;
        }
        matches!(
            local,
            "article"
                | "aside"
                | "blockquote"
                | "body"
                | "div"
                | "footer"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "header"
                | "main"
                | "nav"
                | "p"
                | "section"
                | "span"
        ) || (local.contains('-') && Self::valid_custom_element_name(local))
    }

    /// HTML custom-element-name production and reserved-name exclusion.
    /// Spec: WHATWG HTML §4.13.2 (valid custom element name).
    fn valid_custom_element_name(name: &str) -> bool {
        const RESERVED: &[&str] = &[
            "annotation-xml",
            "color-profile",
            "font-face",
            "font-face-src",
            "font-face-uri",
            "font-face-format",
            "font-face-name",
            "missing-glyph",
        ];
        let mut chars = name.chars();
        if !chars.next().is_some_and(|c| c.is_ascii_lowercase())
            || !chars.all(pcen_char)
            || !name.contains('-')
        {
            return false;
        }
        !RESERVED.contains(&name)
    }

    pub(super) fn should_attach_declarative_shadow(&self, tag: &TagToken) -> bool {
        self.options.allow_declarative_shadow_roots
            && tag.attrs.iter().any(|attr| {
                attr.name == "shadowrootmode"
                    && matches!(attr.value.to_ascii_lowercase().as_str(), "open" | "closed")
            })
            && self
                .adjusted_current_node()
                .is_some_and(|host| self.valid_shadow_host(host))
    }

    /// Spec: WHATWG HTML §13.2.6.4.4 (`template shadowrootmode`) and WHATWG DOM §4.8.
    pub(super) fn attach_declarative_shadow(
        &mut self,
        tag: &TagToken,
        host: NodeSlot,
        template: NodeSlot,
    ) -> bool {
        let mode = match tag
            .attrs
            .iter()
            .find(|attr| attr.name == "shadowrootmode")
            .map(|attr| attr.value.as_str())
        {
            Some(value) if value.eq_ignore_ascii_case("open") => ShadowRootMode::Open,
            Some(value) if value.eq_ignore_ascii_case("closed") => ShadowRootMode::Closed,
            _ => return false,
        };
        let has = |name: &str| tag.attrs.iter().any(|attr| attr.name == name);
        let Some(contents) = self.document.template_contents(template) else {
            return false;
        };
        let shadow = ShadowRootData {
            mode,
            delegates_focus: has("shadowrootdelegatesfocus"),
            clonable: has("shadowrootclonable"),
            serializable: has("shadowrootserializable"),
            slot_assignment: if tag.attrs.iter().any(|attr| {
                attr.name == "shadowrootslotassignment" && attr.value.eq_ignore_ascii_case("manual")
            }) {
                SlotAssignmentMode::Manual
            } else {
                SlotAssignmentMode::Named
            },
            root: contents,
        };
        self.document.set_shadow_root(host, shadow)
    }

    /// Spec: WHATWG HTML §13.2.4.3 (Noah's Ark clause for active formatting elements).
    pub(super) fn create_formatting_element_for(&mut self, tag: TagToken) -> NodeSlot {
        let formatting = FormattingTag::from(&tag);
        let mut matches = 0usize;
        let mut first_match = None;
        for (index, entry) in self.active_formatting.iter().enumerate().rev() {
            match entry {
                FormatEntry::Marker => break,
                FormatEntry::Element(_, old) if old.equivalent_modulo_attr_order(&formatting) => {
                    first_match = Some(index);
                    matches += 1;
                }
                FormatEntry::Element(..) => {}
            }
        }
        if matches >= 3
            && let Some(index) = first_match
        {
            self.active_formatting.remove(index);
        }
        let attrs = self.attrs_from_raw_no_foreign(&tag.attrs);
        let element = self.insert_element(true, Namespace::Html, &tag.name, attrs);
        self.active_formatting
            .push(FormatEntry::Element(element, formatting));
        element
    }

    pub(super) fn push_formatting_marker(&mut self) {
        self.active_formatting.push(FormatEntry::Marker);
    }

    pub(super) fn clear_active_formatting_to_marker(&mut self) {
        while let Some(entry) = self.active_formatting.pop() {
            if matches!(entry, FormatEntry::Marker) {
                break;
            }
        }
    }

    fn position_in_active_formatting(&self, element: NodeSlot) -> Option<usize> {
        self.active_formatting
            .iter()
            .position(|entry| matches!(entry, FormatEntry::Element(slot, _) if *slot == element))
    }

    fn is_marker_or_open(&self, entry: &FormatEntry) -> bool {
        match entry {
            FormatEntry::Marker => true,
            FormatEntry::Element(slot, _) => self.open_elements.contains(slot),
        }
    }

    /// Spec: WHATWG HTML §13.2.6.1 (reconstruct the active formatting elements).
    pub(super) fn reconstruct_active_formatting_elements(&mut self) {
        let Some(last) = self.active_formatting.last() else {
            return;
        };
        if self.is_marker_or_open(last) {
            return;
        }

        let mut entry_index = self.active_formatting.len().saturating_sub(1);
        loop {
            if entry_index == 0 {
                break;
            }
            entry_index -= 1;
            if self.is_marker_or_open(&self.active_formatting[entry_index]) {
                entry_index += 1;
                break;
            }
        }

        loop {
            let Some(FormatEntry::Element(_, formatting)) =
                self.active_formatting.get(entry_index).cloned()
            else {
                return;
            };
            let attrs = self.attrs_from_raw_no_foreign(&formatting.attrs);
            let element = self.insert_element(true, Namespace::Html, &formatting.name, attrs);
            self.active_formatting[entry_index] = FormatEntry::Element(element, formatting);
            if entry_index + 1 >= self.active_formatting.len() {
                break;
            }
            entry_index += 1;
        }
    }

    fn special_element(&self, slot: NodeSlot) -> bool {
        // Arbitrary-namespace fragment elements are not in the special category: the
        // special MathML and SVG element lists are namespace-qualified.
        if self.document.element_namespace_override(slot).is_some() {
            return false;
        }
        let Some((ns, tag)) = self.element_name(slot) else {
            return false;
        };
        match ns {
            Namespace::Html => matches!(
                tag,
                "address"
                    | "applet"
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
                    | "div"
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
                    | "p"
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
            ),
            Namespace::MathMl => {
                matches!(tag, "mi" | "mo" | "mn" | "ms" | "mtext" | "annotation-xml")
            }
            Namespace::Svg => matches!(tag, "foreignObject" | "desc" | "title"),
        }
    }

    fn scope_boundary(&self, slot: NodeSlot, scope: Scope) -> bool {
        let Some((ns, tag)) = self.element_name(slot) else {
            return false;
        };
        let default_html = ns == Namespace::Html
            && matches!(
                tag,
                "applet"
                    | "caption"
                    | "html"
                    | "table"
                    | "td"
                    | "th"
                    | "marquee"
                    | "object"
                    | "template"
            );
        let default = default_html
            || self.is_mathml_text_integration_point(slot)
            || self.is_svg_html_integration_point(slot)
            || (ns == Namespace::MathMl && tag == "annotation-xml");
        match scope {
            Scope::Default => default,
            Scope::ListItem => default || (ns == Namespace::Html && matches!(tag, "ol" | "ul")),
            Scope::Button => default || (ns == Namespace::Html && tag == "button"),
            Scope::Table => ns == Namespace::Html && matches!(tag, "html" | "table" | "template"),
            Scope::Select => !(ns == Namespace::Html && matches!(tag, "optgroup" | "option")),
        }
    }

    /// Spec: WHATWG HTML §13.2.4.2 (element-specific scopes).
    pub(super) fn in_scope(&self, scope: Scope, target: NodeSlot) -> bool {
        for &node in self.open_elements.iter().rev() {
            if node == target {
                return true;
            }
            if self.scope_boundary(node, scope) {
                return false;
            }
        }
        false
    }

    pub(super) fn in_scope_named(&self, scope: Scope, name: &str) -> bool {
        for &node in self.open_elements.iter().rev() {
            if self.is_html_element(node, name) {
                return true;
            }
            if self.scope_boundary(node, scope) {
                return false;
            }
        }
        false
    }

    pub(super) fn in_scope_any(&self, scope: Scope, names: &[&str]) -> bool {
        for &node in self.open_elements.iter().rev() {
            if names.iter().any(|name| self.is_html_element(node, name)) {
                return true;
            }
            if self.scope_boundary(node, scope) {
                return false;
            }
        }
        false
    }

    fn cursory_implied_end(&self, slot: NodeSlot) -> bool {
        self.element_name(slot).is_some_and(|(ns, tag)| {
            ns == Namespace::Html
                && matches!(
                    tag,
                    "dd" | "dt" | "li" | "option" | "optgroup" | "p" | "rb" | "rp" | "rt" | "rtc"
                )
        })
    }

    fn thorough_implied_end(&self, slot: NodeSlot) -> bool {
        self.cursory_implied_end(slot)
            || self.element_name(slot).is_some_and(|(ns, tag)| {
                ns == Namespace::Html
                    && matches!(
                        tag,
                        "caption" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr"
                    )
            })
    }

    /// Spec: WHATWG HTML §13.2.6.3 (generate implied end tags).
    pub(super) fn generate_implied_end_tags(&mut self, thorough: bool) {
        loop {
            let Some(current) = self.current_node() else {
                return;
            };
            let matches = if thorough {
                self.thorough_implied_end(current)
            } else {
                self.cursory_implied_end(current)
            };
            if !matches {
                return;
            }
            self.pop();
        }
    }

    pub(super) fn generate_implied_end_except(&mut self, except: &str) {
        loop {
            let Some(current) = self.current_node() else {
                return;
            };
            if self.is_html_element(current, except) || !self.cursory_implied_end(current) {
                return;
            }
            self.pop();
        }
    }

    pub(super) fn pop_until_current_html(&mut self, names: &[&str]) {
        while let Some(current) = self.current_node() {
            if names.iter().any(|name| self.is_html_element(current, name)) {
                return;
            }
            if self.pop().is_none() {
                return;
            }
        }
    }

    pub(super) fn pop_until_html(&mut self, names: &[&str]) -> usize {
        let mut count = 0usize;
        while let Some(current) = self.current_node() {
            count += 1;
            let matched = names.iter().any(|name| self.is_html_element(current, name));
            self.pop();
            if matched {
                break;
            }
        }
        count
    }

    pub(super) fn pop_until_named(&mut self, name: &str) -> usize {
        self.pop_until_html(&[name])
    }

    pub(super) fn expect_to_close(&mut self, name: &str) {
        if self.pop_until_named(name) != 1 {
            self.parse_error("unexpected-open-element-while-closing");
        }
    }

    pub(super) fn close_p_element(&mut self) {
        self.generate_implied_end_except("p");
        self.expect_to_close("p");
    }

    pub(super) fn close_p_element_in_button_scope(&mut self) {
        if self.in_scope_named(Scope::Button, "p") {
            self.close_p_element();
        }
    }

    pub(super) fn is_type_hidden(tag: &TagToken) -> bool {
        tag.attrs
            .iter()
            .any(|attr| attr.name == "type" && attr.value.eq_ignore_ascii_case("hidden"))
    }

    pub(super) fn foster_parent_in_body(&mut self, token: TreeToken) -> ProcessResult {
        self.foster_parenting = true;
        let result = self.step(InsertionMode::InBody, token);
        self.foster_parenting = false;
        result
    }

    pub(super) fn process_chars_in_table(&mut self, token: TreeToken) -> ProcessResult {
        // §13.2.6.4.10 handles U+0000 NULL before collection; the tokenizer already reported
        // `unexpected-null-character`, so ignore the token without a second diagnostic.
        if matches!(token, TreeToken::NullCharacter) {
            return ProcessResult::Done;
        }
        let table_outer = self.current_node().is_some_and(|node| {
            self.element_name(node).is_some_and(|(ns, tag)| {
                ns == Namespace::Html
                    && matches!(
                        tag,
                        "table" | "tbody" | "tfoot" | "thead" | "tr" | "template"
                    )
            })
        });
        if table_outer {
            self.pending_table_text.clear();
            self.original_mode = Some(self.mode);
            ProcessResult::Reprocess(InsertionMode::InTableText, token)
        } else {
            if let TreeToken::Characters(_, text) = &token {
                self.parse_error_per_character("unexpected-characters-in-table", text);
            } else {
                self.parse_error("unexpected-characters-in-table");
            }
            self.foster_parent_in_body(token)
        }
    }

    /// Spec: WHATWG HTML §13.2.6 (reset the insertion mode appropriately).
    pub(super) fn reset_insertion_mode(&self) -> InsertionMode {
        for (index, node) in self.open_elements.iter().enumerate().rev() {
            let last = index == 0;
            let effective = if last {
                self.context_element.unwrap_or(*node)
            } else {
                *node
            };
            let Some((ns, tag)) = self.element_name(effective) else {
                continue;
            };
            if ns != Namespace::Html {
                continue;
            }
            match tag {
                "select" => {
                    if last {
                        return InsertionMode::InSelect;
                    }
                    for ancestor in self.open_elements[..index].iter().rev() {
                        if self.is_html_element(*ancestor, "template") {
                            return InsertionMode::InSelect;
                        }
                        if self.is_html_element(*ancestor, "table") {
                            return InsertionMode::InSelectInTable;
                        }
                    }
                    return InsertionMode::InSelect;
                }
                "td" | "th" if !last => return InsertionMode::InCell,
                "tr" => return InsertionMode::InRow,
                "tbody" | "thead" | "tfoot" => return InsertionMode::InTableBody,
                "caption" => return InsertionMode::InCaption,
                "colgroup" => return InsertionMode::InColumnGroup,
                "table" => return InsertionMode::InTable,
                "template" => {
                    return self
                        .template_modes
                        .last()
                        .copied()
                        .unwrap_or(InsertionMode::InTemplate);
                }
                "head" if !last => return InsertionMode::InHead,
                "body" => return InsertionMode::InBody,
                "frameset" => return InsertionMode::InFrameset,
                "html" => {
                    return if self.head_element.is_none() {
                        InsertionMode::BeforeHead
                    } else {
                        InsertionMode::AfterHead
                    };
                }
                _ => {}
            }
        }
        InsertionMode::InBody
    }

    pub(super) fn close_the_cell(&mut self) {
        self.generate_implied_end_tags(false);
        if self.pop_until_html(&["td", "th"]) != 1 {
            self.parse_error("expected-to-close-cell");
        }
        self.clear_active_formatting_to_marker();
    }

    pub(super) fn check_body_end(&mut self) {
        const OK: &[&str] = &[
            "dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt", "rtc", "tbody", "td",
            "tfoot", "th", "thead", "tr", "body", "html",
        ];
        for &element in &self.open_elements {
            let ok = self
                .element_name(element)
                .is_some_and(|(ns, tag)| ns == Namespace::Html && OK.contains(&tag));
            if !ok {
                self.parse_error("unexpected-open-element-at-end-of-body");
                return;
            }
        }
    }

    pub(super) fn stop_parsing(&mut self) -> ProcessResult {
        ProcessResult::Done
    }

    /// Spec: WHATWG HTML §13.2.6.4.7 (the adoption agency algorithm).
    pub(super) fn adoption_agency(&mut self, subject: &str) {
        if self.current_node_named(subject)
            && self
                .current_node()
                .and_then(|node| self.position_in_active_formatting(node))
                .is_none()
        {
            self.pop();
            return;
        }

        for _ in 0..8 {
            let mut formatting_entry = None;
            for (index, entry) in self.active_formatting.iter().enumerate().rev() {
                match entry {
                    FormatEntry::Marker => break,
                    FormatEntry::Element(slot, tag) if tag.name == subject => {
                        formatting_entry = Some((index, *slot, tag.clone()));
                        break;
                    }
                    FormatEntry::Element(..) => {}
                }
            }
            let Some((formatting_index, formatting_element, formatting_tag)) = formatting_entry
            else {
                self.process_end_tag_in_body(TagToken {
                    is_end_tag: true,
                    name: subject.to_owned(),
                    self_closing: false,
                    attrs: Vec::new(),
                });
                return;
            };

            let Some(mut formatting_stack_index) = self
                .open_elements
                .iter()
                .rposition(|slot| *slot == formatting_element)
            else {
                self.parse_error("formatting-element-not-open");
                self.active_formatting.remove(formatting_index);
                return;
            };

            if !self.in_scope(Scope::Default, formatting_element) {
                self.parse_error("formatting-element-not-in-scope");
                return;
            }
            if self.current_node() != Some(formatting_element) {
                self.parse_error("formatting-element-not-current-node");
            }

            let mut furthest = None;
            for (index, slot) in self
                .open_elements
                .iter()
                .enumerate()
                .skip(formatting_stack_index + 1)
            {
                if self.special_element(*slot) {
                    furthest = Some((index, *slot));
                    break;
                }
            }
            let Some((furthest_block_index, furthest_block)) = furthest else {
                self.open_elements.truncate(formatting_stack_index);
                self.active_formatting.remove(formatting_index);
                return;
            };

            let Some(common_ancestor) = formatting_stack_index
                .checked_sub(1)
                .and_then(|index| self.open_elements.get(index).copied())
            else {
                return;
            };
            let mut bookmark = Bookmark::Replace(formatting_element);
            let mut node_index = furthest_block_index;
            let mut last_node = furthest_block;
            let mut inner_counter = 0usize;

            loop {
                inner_counter += 1;
                if node_index == 0 {
                    return;
                }
                node_index -= 1;
                let mut node = self.open_elements[node_index];
                if node == formatting_element {
                    break;
                }

                if inner_counter > 3 {
                    if let Some(position) = self.position_in_active_formatting(node) {
                        self.active_formatting.remove(position);
                    }
                    self.open_elements.remove(node_index);
                    if node_index < formatting_stack_index {
                        formatting_stack_index = formatting_stack_index.saturating_sub(1);
                    }
                    continue;
                }

                let Some(node_formatting_index) = self.position_in_active_formatting(node) else {
                    self.open_elements.remove(node_index);
                    if node_index < formatting_stack_index {
                        formatting_stack_index = formatting_stack_index.saturating_sub(1);
                    }
                    continue;
                };

                let Some(FormatEntry::Element(_, node_tag)) =
                    self.active_formatting.get(node_formatting_index).cloned()
                else {
                    return;
                };
                let attrs = self.attrs_from_raw_no_foreign(&node_tag.attrs);
                let new_element = self
                    .document
                    .create_element(Namespace::Html, &node_tag.name, attrs)
                    .unwrap_or_else(|| self.capacity_failure());
                self.open_elements[node_index] = new_element;
                self.active_formatting[node_formatting_index] =
                    FormatEntry::Element(new_element, node_tag);
                node = new_element;

                if last_node == furthest_block {
                    bookmark = Bookmark::InsertAfter(node);
                }
                self.document.remove_from_parent(last_node);
                self.document.append_child(node, last_node);
                last_node = node;
            }

            self.document.remove_from_parent(last_node);
            self.insert_node_at(
                self.appropriate_place_for_insertion(Some(common_ancestor)),
                last_node,
            );

            let attrs = self.attrs_from_raw_no_foreign(&formatting_tag.attrs);
            let new_element = self
                .document
                .create_element(Namespace::Html, &formatting_tag.name, attrs)
                .unwrap_or_else(|| self.capacity_failure());
            let new_entry = FormatEntry::Element(new_element, formatting_tag);

            self.document.reparent_children(furthest_block, new_element);
            self.document.append_child(furthest_block, new_element);

            match bookmark {
                Bookmark::Replace(to_replace) => {
                    if let Some(index) = self.position_in_active_formatting(to_replace) {
                        self.active_formatting[index] = new_entry;
                    }
                }
                Bookmark::InsertAfter(previous) => {
                    if let Some(index) = self.position_in_active_formatting(previous) {
                        self.active_formatting.insert(index + 1, new_entry);
                    }
                    if let Some(old_index) = self.position_in_active_formatting(formatting_element)
                    {
                        self.active_formatting.remove(old_index);
                    }
                }
            }

            if let Some(position) = self
                .open_elements
                .iter()
                .rposition(|slot| *slot == formatting_element)
            {
                self.open_elements.remove(position);
            }
            if let Some(index) = self
                .open_elements
                .iter()
                .position(|slot| *slot == furthest_block)
            {
                self.open_elements.insert(index + 1, new_element);
            }
        }
    }

    /// Spec: WHATWG HTML §13.2.6.4.7 (any other end tag in the "in body" insertion mode).
    pub(super) fn process_end_tag_in_body(&mut self, tag: TagToken) {
        let mut match_index = None;
        for (index, element) in self.open_elements.iter().enumerate().rev() {
            if self.is_html_element(*element, &tag.name) {
                match_index = Some(index);
                break;
            }
            if self.special_element(*element) {
                self.parse_error("special-element-while-closing-generic-tag");
                return;
            }
        }
        let Some(index) = match_index else {
            self.parse_error("unmatched-end-tag");
            return;
        };
        self.generate_implied_end_except(&tag.name);
        if index + 1 != self.open_elements.len() {
            self.parse_error("misnested-end-tag");
        }
        self.open_elements.truncate(index);
    }

    pub(super) fn handle_misnested_a_tags(&mut self, tag: &TagToken) {
        let mut found = None;
        for entry in self.active_formatting.iter().rev() {
            match entry {
                FormatEntry::Marker => break,
                FormatEntry::Element(slot, _) if self.is_html_element(*slot, "a") => {
                    found = Some(*slot);
                    break;
                }
                FormatEntry::Element(..) => {}
            }
        }
        let Some(node) = found else {
            return;
        };
        self.parse_error("misnested-a-tag");
        self.adoption_agency("a");
        if let Some(index) = self.position_in_active_formatting(node) {
            self.active_formatting.remove(index);
        }
        if let Some(index) = self.open_elements.iter().rposition(|slot| *slot == node) {
            self.open_elements.remove(index);
        }
        let _ = tag;
    }

    pub(super) fn add_attrs_if_missing(&mut self, element: NodeSlot, attrs: &[RawAttribute]) {
        for attr in attrs {
            let Some(local) = self.document.intern(&attr.name) else {
                self.capacity_failure();
                continue;
            };
            self.document.set_attr_if_missing(
                element,
                Attribute {
                    namespace: AttrNamespace::None,
                    prefix: None,
                    local_name: local,
                    value: attr.value.clone(),
                },
            );
        }
    }

    pub(super) fn current_node_is_heading(&self) -> bool {
        self.current_node().is_some_and(|node| {
            self.element_name(node).is_some_and(|(ns, tag)| {
                ns == Namespace::Html && matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
            })
        })
    }

    pub(super) fn quirks_mode(&self) -> QuirksMode {
        self.document.quirks_mode()
    }

    pub(super) fn mode(&self) -> InsertionMode {
        self.mode
    }

    pub(super) fn set_mode(&mut self, mode: InsertionMode) {
        self.mode = mode;
    }

    pub(super) fn original_mode(&mut self) -> Option<InsertionMode> {
        self.original_mode.take()
    }

    pub(super) fn template_modes(&mut self) -> &mut Vec<InsertionMode> {
        &mut self.template_modes
    }

    pub(super) fn head_element(&self) -> Option<NodeSlot> {
        self.head_element
    }

    pub(super) fn set_head_element(&mut self, element: NodeSlot) {
        self.head_element = Some(element);
    }

    pub(super) fn form_element(&self) -> Option<NodeSlot> {
        self.form_element
    }

    pub(super) fn set_form_element(&mut self, element: Option<NodeSlot>) {
        self.form_element = element;
    }

    pub(super) fn frameset_ok(&self) -> bool {
        self.frameset_ok
    }

    pub(super) fn set_frameset_ok(&mut self, value: bool) {
        self.frameset_ok = value;
    }

    pub(super) fn set_ignore_lf(&mut self, value: bool) {
        self.ignore_lf = value;
    }

    pub(super) fn scripting_enabled(&self) -> bool {
        self.options.scripting_enabled
    }

    pub(super) fn open_elements(&self) -> &[NodeSlot] {
        &self.open_elements
    }

    pub(super) fn open_elements_mut(&mut self) -> &mut Vec<NodeSlot> {
        &mut self.open_elements
    }

    pub(super) fn remove_from_stack(&mut self, element: NodeSlot) {
        if let Some(index) = self.open_elements.iter().rposition(|slot| *slot == element) {
            self.open_elements.remove(index);
        }
    }

    pub(super) fn document_mut(&mut self) -> &mut HtmlDocument {
        &mut self.document
    }

    pub(super) fn pending_table_text(&mut self) -> &mut Vec<(SplitStatus, String)> {
        &mut self.pending_table_text
    }
}

fn pcen_char(c: char) -> bool {
    matches!(c,
        '-' | '.' | '0'..='9' | '_' | 'a'..='z'
        | '\u{b7}' | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}' | '\u{f8}'..='\u{37d}'
        | '\u{37f}'..='\u{1fff}' | '\u{200c}'..='\u{200d}' | '\u{203f}'..='\u{2040}'
        | '\u{2070}'..='\u{218f}' | '\u{2c00}'..='\u{2fef}' | '\u{3001}'..='\u{d7ff}'
        | '\u{f900}'..='\u{fdcf}' | '\u{fdf0}'..='\u{fffd}' | '\u{10000}'..='\u{effff}')
}
#[cfg(test)]
mod tests {
    use crate::{
        HtmlParserOptions, Namespace, parse_document_with_options, parse_fragment_with_options,
        serialize_document,
    };

    #[test]
    fn null_character_is_reported_once_by_the_tokenizer() -> Result<(), String> {
        let result =
            parse_document_with_options("<!doctype html><body>a\0b", HtmlParserOptions::default())
                .map_err(|err| err.to_string())?;
        // §13.2.6.4.7 ignores the token; the diagnostic belongs to §13.2.5.1.
        assert!(
            result.errors.is_empty(),
            "tree diagnostics: {:?}",
            result.errors
        );
        assert_eq!(
            result
                .tokenizer_errors
                .iter()
                .filter(|error| error.code == "unexpected-null-character")
                .count(),
            1
        );
        Ok(())
    }

    #[test]
    fn null_character_in_foreign_content_is_replaced_without_a_second_diagnostic()
    -> Result<(), String> {
        let result = parse_fragment_with_options(
            Namespace::Svg,
            "path",
            "\0x",
            HtmlParserOptions::default(),
        )
        .map_err(|err| err.to_string())?;
        // §13.2.6.5 replaces the character for security; the tokenizer reported the error.
        assert!(
            result.errors.is_empty(),
            "tree diagnostics: {:?}",
            result.errors
        );
        assert_eq!(result.tokenizer_errors.len(), 1);
        assert!(serialize_document(&result.document).contains('\u{fffd}'));
        Ok(())
    }

    #[test]
    fn template_is_a_table_character_outer_node() -> Result<(), String> {
        // §13.2.6.4.9 includes `template` among the nodes that start character collection, so
        // whitespace inside a template's table context is inserted, not foster-parented.
        let result = parse_document_with_options(
            "<!DOCTYPE HTML><template> <tr> <td>cell</td> </tr> </template>",
            HtmlParserOptions::default(),
        )
        .map_err(|err| err.to_string())?;
        assert!(
            !result
                .errors
                .iter()
                .any(|error| error.code == "unexpected-characters-in-table"),
            "unexpected diagnostics: {:?}",
            result.errors
        );
        Ok(())
    }

    // Fragments in arbitrary namespace contexts (WHATWG HTML §13.4).
    use super::*;

    fn children(document: &HtmlDocument) -> Vec<NodeSlot> {
        document.children(document.root()).clone()
    }

    fn tag(document: &HtmlDocument, slot: NodeSlot) -> &str {
        document.tag_name(slot).unwrap_or("")
    }

    fn uri(document: &HtmlDocument, slot: NodeSlot) -> Option<&str> {
        document.element_namespace_uri(slot)
    }

    /// Spec: WHATWG HTML §13.4 — a non-HTML context element selects foreign content,
    /// and the elements the parser creates there keep the context namespace.
    #[test]
    fn arbitrary_namespace_context_keeps_namespace_and_local_name() -> Result<(), HtmlParserFailure>
    {
        let result = parse_fragment_context(
            FragmentContext::other(Some("urn:example"), "ex:root"),
            "<figure></figure><font color=x></font><p:child p:a=1>t</p:child>",
        )?;
        let document = &result.document;
        let nodes = children(document);
        assert_eq!(nodes.len(), 3);

        assert_eq!(tag(document, nodes[0]), "figure");
        assert_eq!(uri(document, nodes[0]), Some("urn:example"));

        // An HTML start tag in foreign content is reprocessed with the HTML rules
        // (§13.2.6.5), so the `font` breakout keeps the HTML namespace.
        assert_eq!(tag(document, nodes[1]), "font");
        assert_eq!(uri(document, nodes[1]), Some(Namespace::Html.as_uri()));

        // The parser records the token's tag name as the local name; a colon is not
        // split into a prefix (browsers report `localName === "p:child"`).
        assert_eq!(tag(document, nodes[2]), "p:child");
        assert_eq!(uri(document, nodes[2]), Some("urn:example"));
        Ok(())
    }

    /// Spec: WHATWG HTML §13.4 — the null namespace is foreign content too, and the
    /// empty URI distinguishes it from the HTML namespace.
    #[test]
    fn null_namespace_context_is_foreign_content() -> Result<(), HtmlParserFailure> {
        let result =
            parse_fragment_context(FragmentContext::other(None, "root"), "<figure>x</figure>")?;
        let document = &result.document;
        let nodes = children(document);
        assert_eq!(nodes.len(), 1);
        assert_eq!(tag(document, nodes[0]), "figure");
        assert_eq!(uri(document, nodes[0]), Some(""));
        assert_eq!(document.children(nodes[0]).len(), 1);
        Ok(())
    }

    /// Spec: WHATWG HTML §13.4 — an `annotation-xml` context with
    /// `encoding="text/html"` is an HTML integration point.
    #[test]
    fn mathml_context_attributes_select_html_integration_point() -> Result<(), HtmlParserFailure> {
        let integration = [("encoding", "text/html")];
        let html_point = parse_fragment_context(
            FragmentContext::new(Namespace::MathMl, "annotation-xml").with_attributes(&integration),
            "<figure></figure>",
        )?;
        let figure = children(&html_point.document)[0];
        assert_eq!(
            uri(&html_point.document, figure),
            Some(Namespace::Html.as_uri())
        );

        let not_html = [("encoding", "application/xml")];
        let math_point = parse_fragment_context(
            FragmentContext::new(Namespace::MathMl, "annotation-xml").with_attributes(&not_html),
            "<figure></figure>",
        )?;
        let figure = children(&math_point.document)[0];
        assert_eq!(
            uri(&math_point.document, figure),
            Some(Namespace::MathMl.as_uri())
        );
        Ok(())
    }

    /// Spec: WHATWG HTML §13.2.6.5 — the SVG tag/attribute adjustments and the SVG
    /// integration points apply to SVG content only, not to generic foreign content.
    #[test]
    fn arbitrary_namespace_context_has_no_svg_adjustments_or_integration_points()
    -> Result<(), HtmlParserFailure> {
        let generic = parse_fragment_context(
            FragmentContext::other(Some("urn:example"), "root"),
            "<lineargradient></lineargradient><foreignobject><figure>f</figure></foreignobject>",
        )?;
        let document = &generic.document;
        let nodes = children(document);
        assert_eq!(tag(document, nodes[0]), "lineargradient");
        assert_eq!(tag(document, nodes[1]), "foreignobject");
        let figure = document.children(nodes[1])[0];
        assert_eq!(tag(document, figure), "figure");
        assert_eq!(uri(document, figure), Some("urn:example"));

        let svg = parse_fragment(
            Namespace::Svg,
            "path",
            "<lineargradient></lineargradient><foreignObject><figure>f</figure></foreignObject>",
        )?;
        let document = &svg.document;
        let nodes = children(document);
        assert_eq!(tag(document, nodes[0]), "linearGradient");
        let figure = document.children(nodes[1])[0];
        assert_eq!(tag(document, figure), "figure");
        assert_eq!(uri(document, figure), Some(Namespace::Html.as_uri()));
        Ok(())
    }

    /// Spec: WHATWG HTML §13.4, §13.2.6.5 — an `<svg>` element nested in an HTML
    /// subtree re-enters SVG content even when the fragment context is generic.
    #[test]
    fn arbitrary_namespace_context_html_subtree_enters_svg() -> Result<(), HtmlParserFailure> {
        let result = parse_fragment_context(
            FragmentContext::other(Some("urn:example"), "root"),
            "<div><svg viewBox=\"0 0 1 1\"><rect></rect></svg></div>",
        )?;
        let document = &result.document;
        let div = children(document)[0];
        assert_eq!(uri(document, div), Some(Namespace::Html.as_uri()));
        let svg = document.children(div)[0];
        assert_eq!(tag(document, svg), "svg");
        assert_eq!(uri(document, svg), Some(Namespace::Svg.as_uri()));
        assert_eq!(document.attr_value(svg, "viewBox"), Some("0 0 1 1"));
        let rect = document.children(svg)[0];
        assert_eq!(uri(document, rect), Some(Namespace::Svg.as_uri()));
        Ok(())
    }

    /// A canonical URI passed through the arbitrary variant names a modeled
    /// namespace, not generic foreign content.
    #[test]
    fn arbitrary_context_with_canonical_uri_uses_modeled_namespace() -> Result<(), HtmlParserFailure>
    {
        let result = parse_fragment_context(
            FragmentContext::other(Some(Namespace::Svg.as_uri()), "path"),
            "<lineargradient></lineargradient>",
        )?;
        let node = children(&result.document)[0];
        assert_eq!(tag(&result.document, node), "linearGradient");
        assert_eq!(uri(&result.document, node), Some(Namespace::Svg.as_uri()));
        Ok(())
    }

    /// The html5lib tree dump has no convention for arbitrary namespaces; the URI is
    /// printed in braces so it cannot be mistaken for SVG or `MathML`.
    #[test]
    fn arbitrary_namespace_fragment_dump_prints_uri() -> Result<(), HtmlParserFailure> {
        let result = parse_fragment_context(
            FragmentContext::other(Some("urn:example"), "root"),
            "<figure></figure>",
        )?;
        assert!(
            result
                .document
                .html5lib_tree_dump()
                .contains("| <{urn:example} figure>")
        );
        Ok(())
    }
}
