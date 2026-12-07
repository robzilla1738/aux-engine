//! html5lib `HTMLSerializer` over the serializer-corpus token stream.
//!
//! This is the algorithm the html5lib serializer fixtures drive, including
//! its default optional-tag, boolean-attribute, and attribute-quoting rules.
//! WHATWG fragment serialization stays in [`crate::serializer`].

/// One token in an html5lib serializer fixture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Html5libToken {
    /// A start tag. `attrs` is `(name, value)` in source order.
    StartTag {
        /// Tag name.
        name: String,
        /// Attributes.
        attrs: Vec<(String, String)>,
    },
    /// A void or empty tag.
    EmptyTag {
        /// Tag name.
        name: String,
        /// Attributes.
        attrs: Vec<(String, String)>,
    },
    /// An end tag.
    EndTag {
        /// Tag name.
        name: String,
    },
    /// Character data.
    Characters(String),
    /// A comment.
    Comment(String),
    /// A doctype. Empty public or system identifiers are absent.
    Doctype {
        /// Doctype name.
        name: String,
        /// Public identifier.
        public_id: String,
        /// System identifier.
        system_id: String,
    },
}

/// Quote mode for attribute values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Html5libQuotes {
    /// Quote characters that legacy browsers require to be quoted.
    Legacy,
    /// Quote characters the HTML parsing spec treats as attribute delimiters.
    Spec,
    /// Quote every attribute value.
    Always,
}

/// Options passed through from an html5lib serializer fixture.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Html5libSerializeOptions {
    /// When an attribute value must be quoted.
    pub quote_attr_values: Html5libQuotes,
    /// Quote character used when the best-quote choice is off.
    pub quote_char: char,
    /// Pick `'` or `"` based on which character the value contains.
    pub use_best_quote_char: bool,
    /// Drop optional start and end tags.
    pub omit_optional_tags: bool,
    /// Emit boolean attributes as the bare name.
    pub minimize_boolean_attributes: bool,
    /// End void elements with `/>`.
    pub use_trailing_solidus: bool,
    /// Put a space before that solidus.
    pub space_before_trailing_solidus: bool,
    /// Escape `<` inside attribute values.
    pub escape_lt_in_attrs: bool,
    /// Escape text inside RCDATA elements.
    pub escape_rcdata: bool,
    /// Encoding name used by the meta-charset injector. `None` skips injection.
    pub encoding: Option<String>,
    /// Inject or rewrite a charset meta when `encoding` is set.
    pub inject_meta_charset: bool,
    /// Collapse HTML whitespace outside `pre` and `textarea`.
    pub strip_whitespace: bool,
    /// Emit attributes in alphabetical order, as the html5lib test runner does.
    pub alphabetical_attributes: bool,
}

impl Default for Html5libSerializeOptions {
    fn default() -> Self {
        Self {
            quote_attr_values: Html5libQuotes::Legacy,
            quote_char: '"',
            use_best_quote_char: true,
            omit_optional_tags: true,
            minimize_boolean_attributes: true,
            use_trailing_solidus: false,
            space_before_trailing_solidus: true,
            escape_lt_in_attrs: false,
            escape_rcdata: false,
            encoding: None,
            inject_meta_charset: true,
            strip_whitespace: false,
            alphabetical_attributes: true,
        }
    }
}

/// Serializes `tokens` with the html5lib serializer rules selected by `options`.
#[must_use]
pub fn serialize_html5lib(tokens: &[Html5libToken], options: &Html5libSerializeOptions) -> String {
    // The html5lib walker splits each text node into leading spaces, the
    // middle, and trailing spaces before any filter runs.
    let mut tokens = split_text(tokens);
    if options.inject_meta_charset
        && let Some(encoding) = &options.encoding
    {
        tokens = inject_meta_charset(&tokens, encoding);
    }
    if options.strip_whitespace {
        tokens = strip_whitespace(&tokens);
    }
    if options.omit_optional_tags {
        tokens = omit_optional_tags(&tokens);
    }
    render(&tokens, options)
}

fn render(tokens: &[Html5libToken], options: &Html5libSerializeOptions) -> String {
    let mut out = String::new();
    let mut in_cdata = false;
    for token in tokens {
        match token {
            Html5libToken::Doctype {
                name,
                public_id,
                system_id,
            } => render_doctype(&mut out, name, public_id, system_id),
            Html5libToken::Characters(data) => {
                if in_cdata {
                    out.push_str(data);
                } else {
                    push_escaped_text(&mut out, data);
                }
            }
            Html5libToken::Comment(data) => {
                out.push_str("<!--");
                out.push_str(data);
                out.push_str("-->");
            }
            Html5libToken::StartTag { name, attrs } | Html5libToken::EmptyTag { name, attrs } => {
                let empty = matches!(token, Html5libToken::EmptyTag { .. });
                if rcdata(name) && !options.escape_rcdata {
                    in_cdata = true;
                }
                render_start(&mut out, name, attrs, empty, options);
            }
            Html5libToken::EndTag { name } => {
                if rcdata(name) {
                    in_cdata = false;
                }
                out.push_str("</");
                out.push_str(name);
                out.push('>');
            }
        }
    }
    out
}

fn render_doctype(out: &mut String, name: &str, public_id: &str, system_id: &str) {
    out.push_str("<!DOCTYPE ");
    out.push_str(name);
    if !public_id.is_empty() {
        out.push_str(" PUBLIC \"");
        out.push_str(public_id);
        out.push('"');
    } else if !system_id.is_empty() {
        out.push_str(" SYSTEM");
    }
    if !system_id.is_empty() {
        let quote = if system_id.contains('"') && !system_id.contains('\'') {
            '\''
        } else {
            '"'
        };
        out.push(' ');
        out.push(quote);
        out.push_str(system_id);
        out.push(quote);
    }
    out.push('>');
}

fn render_start(
    out: &mut String,
    name: &str,
    attrs: &[(String, String)],
    empty: bool,
    options: &Html5libSerializeOptions,
) {
    out.push('<');
    out.push_str(name);
    let mut attrs = attrs.to_vec();
    if options.alphabetical_attributes {
        attrs.sort_by(|left, right| left.0.cmp(&right.0));
    }
    for (attr_name, value) in attrs {
        out.push(' ');
        out.push_str(&attr_name);
        if options.minimize_boolean_attributes && is_boolean_attr(name, &attr_name) {
            continue;
        }
        out.push('=');
        let quote = attribute_quote(&value, options);
        let mut escaped = value.replace('&', "&amp;");
        escaped = escaped.replace('<', "&lt;");
        escaped = escaped.replace('>', "&gt;");
        if options.escape_lt_in_attrs {
            escaped = escaped.replace('<', "&lt;");
        }
        if let Some(quote) = quote {
            if quote == '\'' {
                escaped = escaped.replace('\'', "&#39;");
            } else {
                escaped = escaped.replace('"', "&quot;");
            }
            out.push(quote);
            out.push_str(&escaped);
            out.push(quote);
        } else {
            out.push_str(&escaped);
        }
    }
    if (empty || is_void(name)) && options.use_trailing_solidus && is_void(name) {
        if options.space_before_trailing_solidus {
            out.push_str(" /");
        } else {
            out.push('/');
        }
    }
    out.push('>');
}

fn attribute_quote(value: &str, options: &Html5libSerializeOptions) -> Option<char> {
    let quote_attr = match options.quote_attr_values {
        Html5libQuotes::Always => true,
        Html5libQuotes::Spec => value.is_empty() || needs_spec_quote(value),
        Html5libQuotes::Legacy => value.is_empty() || needs_legacy_quote(value),
    };
    if !quote_attr {
        return None;
    }
    let mut quote = options.quote_char;
    if options.use_best_quote_char {
        if value.contains('\'') && !value.contains('"') {
            quote = '"';
        } else if value.contains('"') && !value.contains('\'') {
            quote = '\'';
        }
    }
    Some(quote)
}

fn needs_spec_quote(value: &str) -> bool {
    value.chars().any(needs_spec_quote_char)
}

fn needs_legacy_quote(value: &str) -> bool {
    // The corpus quotes `>` but not `<` or U+000B LINE TABULATION.
    value.chars().any(|ch| {
        matches!(
            ch,
            '\t' | '\n' | '\u{000C}' | ' ' | '\r' | '"' | '\'' | '=' | '>' | '`' | '/'
        ) || matches!(
            ch,
            '\u{00A0}' | '\u{1680}' | '\u{180E}' | '\u{180F}' | '\u{2000}'
                ..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
        )
    })
}

fn needs_spec_quote_char(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\u{000C}' | ' ' | '\r' | '"' | '\'' | '=' | '<' | '>' | '`'
    )
}

fn push_escaped_text(out: &mut String, data: &str) {
    for ch in data.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn is_void(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "command"
            | "embed"
            | "event-source"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn rcdata(name: &str) -> bool {
    matches!(
        name,
        "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript"
    )
}

fn is_boolean_attr(tag: &str, name: &str) -> bool {
    if matches!(name, "irrelevant" | "itemscope") {
        return true;
    }
    match tag {
        "style" => name == "scoped",
        "img" => name == "ismap",
        "audio" | "video" => matches!(name, "autoplay" | "controls"),
        "script" => matches!(name, "defer" | "async"),
        "details" => name == "open",
        "datagrid" => matches!(name, "multiple" | "disabled"),
        "command" => matches!(name, "hidden" | "disabled" | "checked" | "default"),
        "hr" => name == "noshade",
        "menu" => name == "autosubmit",
        "fieldset" => matches!(name, "disabled" | "readonly"),
        "option" => matches!(name, "disabled" | "readonly" | "selected"),
        "optgroup" => matches!(name, "disabled" | "readonly"),
        "button" => matches!(name, "disabled" | "autofocus"),
        "input" => matches!(
            name,
            "disabled" | "readonly" | "required" | "autofocus" | "checked" | "ismap"
        ),
        "select" => matches!(name, "disabled" | "readonly" | "autofocus" | "multiple"),
        "ol" => name == "reversed",
        "output" => matches!(name, "disabled" | "readonly"),
        "iframe" => name == "seamless",
        _ => false,
    }
}

fn strip_whitespace(tokens: &[Html5libToken]) -> Vec<Html5libToken> {
    let mut depth = 0i32;
    tokens
        .iter()
        .map(|token| match token {
            Html5libToken::StartTag { name, .. } | Html5libToken::EmptyTag { name, .. }
                if preserves_whitespace(name) =>
            {
                depth += 1;
                token.clone()
            }
            Html5libToken::EndTag { name } if preserves_whitespace(name) => {
                depth -= 1;
                token.clone()
            }
            Html5libToken::Characters(data) if depth == 0 => {
                Html5libToken::Characters(collapse_space(data))
            }
            other => other.clone(),
        })
        .collect()
}

fn collapse_space(data: &str) -> String {
    let mut out = String::with_capacity(data.len());
    let mut pending = false;
    for ch in data.chars() {
        if is_space(ch) {
            pending = true;
        } else {
            if pending {
                out.push(' ');
                pending = false;
            }
            out.push(ch);
        }
    }
    if pending {
        out.push(' ');
    }
    out
}

fn is_space(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\u{000C}' | ' ' | '\r')
}

fn preserves_whitespace(name: &str) -> bool {
    matches!(name, "pre" | "textarea" | "listing" | "script" | "style")
}

fn split_text(tokens: &[Html5libToken]) -> Vec<Html5libToken> {
    let mut out = Vec::new();
    for token in tokens {
        let Html5libToken::Characters(data) = token else {
            out.push(token.clone());
            continue;
        };
        let chars: Vec<char> = data.chars().collect();
        let mut lead = 0;
        while lead < chars.len() && is_space(chars[lead]) {
            lead += 1;
        }
        let mut trail = chars.len();
        while trail > lead && is_space(chars[trail - 1]) {
            trail -= 1;
        }
        if lead > 0 {
            out.push(Html5libToken::Characters(chars[..lead].iter().collect()));
        }
        if trail > lead {
            out.push(Html5libToken::Characters(
                chars[lead..trail].iter().collect(),
            ));
        }
        if trail < chars.len() {
            out.push(Html5libToken::Characters(chars[trail..].iter().collect()));
        }
    }
    out
}

fn omit_optional_tags(tokens: &[Html5libToken]) -> Vec<Html5libToken> {
    let mut out = Vec::new();
    for index in 0..tokens.len() {
        let previous = index.checked_sub(1).map(|index| &tokens[index]);
        let token = &tokens[index];
        let next = tokens.get(index + 1);
        match token {
            Html5libToken::StartTag { name, attrs } if attrs.is_empty() => {
                if !optional_start(name, previous, next) {
                    out.push(token.clone());
                }
            }
            Html5libToken::EndTag { name } => {
                if !optional_end(name, next) {
                    out.push(token.clone());
                }
            }
            other => out.push(other.clone()),
        }
    }
    out
}

fn token_type_name(token: &Html5libToken) -> (&'static str, Option<&str>) {
    match token {
        Html5libToken::StartTag { name, .. } => ("StartTag", Some(name)),
        Html5libToken::EmptyTag { name, .. } => ("EmptyTag", Some(name)),
        Html5libToken::EndTag { name } => ("EndTag", Some(name)),
        Html5libToken::Comment(_) => ("Comment", None),
        Html5libToken::Characters(data) if data.chars().all(is_space) => ("SpaceCharacters", None),
        Html5libToken::Characters(_) => ("Characters", None),
        Html5libToken::Doctype { .. } => ("Doctype", None),
    }
}

fn optional_start(
    tag: &str,
    previous: Option<&Html5libToken>,
    next: Option<&Html5libToken>,
) -> bool {
    let (next_type, next_name) = next.map_or(("None", None), token_type_name);
    if tag == "html" {
        return next_type != "Comment" && next_type != "SpaceCharacters";
    }
    if tag == "head" {
        if matches!(next_type, "StartTag" | "EmptyTag") {
            return true;
        }
        return next_type == "EndTag" && next_name == Some("head");
    }
    if tag == "body" {
        if matches!(next_type, "Comment" | "SpaceCharacters") {
            return false;
        }
        if next_type == "StartTag" {
            return !matches!(next_name, Some("script" | "style"));
        }
        return true;
    }
    if tag == "colgroup" {
        return matches!(next_type, "StartTag" | "EmptyTag") && next_name == Some("col");
    }
    if tag == "tbody" && next_type == "StartTag" {
        if let Some(Html5libToken::EndTag { name }) = previous
            && matches!(name.as_str(), "tbody" | "thead" | "tfoot")
        {
            return false;
        }
        return next_name == Some("tr");
    }
    false
}

fn optional_end(tag: &str, next: Option<&Html5libToken>) -> bool {
    let (next_type, next_name) = next.map_or(("None", None), token_type_name);
    match tag {
        "html" | "head" | "body" => next_type != "Comment" && next_type != "SpaceCharacters",
        "li" | "optgroup" | "tr" => {
            if next_type == "StartTag" {
                next_name == Some(tag)
            } else {
                next_type == "EndTag" || next.is_none()
            }
        }
        "dt" | "dd" => {
            if next_type == "StartTag" {
                matches!(next_name, Some("dt" | "dd"))
            } else {
                tag == "dd" && (next_type == "EndTag" || next.is_none())
            }
        }
        "p" => {
            if matches!(next_type, "StartTag" | "EmptyTag") {
                matches!(
                    next_name,
                    Some(
                        "address"
                            | "article"
                            | "aside"
                            | "blockquote"
                            | "datagrid"
                            | "dialog"
                            | "dir"
                            | "div"
                            | "dl"
                            | "fieldset"
                            | "footer"
                            | "form"
                            | "h1"
                            | "h2"
                            | "h3"
                            | "h4"
                            | "h5"
                            | "h6"
                            | "header"
                            | "hr"
                            | "menu"
                            | "nav"
                            | "ol"
                            | "p"
                            | "pre"
                            | "section"
                            | "table"
                            | "ul"
                    )
                )
            } else {
                next_type == "EndTag" || next.is_none()
            }
        }
        "option" => {
            if next_type == "StartTag" {
                matches!(next_name, Some("option" | "optgroup"))
            } else {
                next_type == "EndTag" || next.is_none()
            }
        }
        "rt" | "rp" => {
            if next_type == "StartTag" {
                matches!(next_name, Some("rt" | "rp"))
            } else {
                next_type == "EndTag" || next.is_none()
            }
        }
        "colgroup" => match next_type {
            "Comment" | "SpaceCharacters" => false,
            "StartTag" => next_name != Some("colgroup"),
            _ => true,
        },
        "thead" | "tbody" => {
            if next_type == "StartTag" {
                matches!(next_name, Some("tbody" | "tfoot"))
            } else {
                tag == "tbody" && (next_type == "EndTag" || next.is_none())
            }
        }
        "tfoot" => {
            if next_type == "StartTag" {
                next_name == Some("tbody")
            } else {
                next_type == "EndTag" || next.is_none()
            }
        }
        "td" | "th" => {
            if next_type == "StartTag" {
                matches!(next_name, Some("td" | "th"))
            } else {
                next_type == "EndTag" || next.is_none()
            }
        }
        _ => false,
    }
}

fn inject_meta_charset(tokens: &[Html5libToken], encoding: &str) -> Vec<Html5libToken> {
    let mut out = Vec::new();
    let mut state = "pre_head";
    let mut meta_found = false;
    let mut pending: Vec<Html5libToken> = Vec::new();
    for token in tokens {
        let mut token = token.clone();
        let mut skip_append = false;
        match &mut token {
            Html5libToken::StartTag { name, .. } if name.eq_ignore_ascii_case("head") => {
                state = "in_head";
            }
            Html5libToken::EmptyTag { name, attrs } if name.eq_ignore_ascii_case("meta") => {
                rewrite_meta(attrs, encoding, &mut meta_found);
            }
            Html5libToken::EmptyTag { name, attrs } if name.eq_ignore_ascii_case("head") => {
                if !meta_found {
                    out.push(Html5libToken::StartTag {
                        name: "head".to_owned(),
                        attrs: attrs.clone(),
                    });
                    out.push(charset_meta(encoding));
                    out.push(Html5libToken::EndTag {
                        name: "head".to_owned(),
                    });
                    meta_found = true;
                    continue;
                }
            }
            Html5libToken::EndTag { name }
                if name.eq_ignore_ascii_case("head") && !pending.is_empty() =>
            {
                out.push(pending.remove(0));
                if !meta_found {
                    out.push(charset_meta(encoding));
                }
                out.append(&mut pending);
                meta_found = true;
                state = "post_head";
                skip_append = false;
            }
            _ => {}
        }
        if state == "in_head" {
            pending.push(token);
        } else if !skip_append {
            out.push(token);
        }
    }
    if !pending.is_empty() {
        out.append(&mut pending);
    }
    out
}

fn rewrite_meta(attrs: &mut [(String, String)], encoding: &str, meta_found: &mut bool) {
    let mut content_type = false;
    for (name, value) in attrs.iter_mut() {
        if name.eq_ignore_ascii_case("charset") {
            encoding.clone_into(value);
            *meta_found = true;
            return;
        }
        if name == "http-equiv" && value.eq_ignore_ascii_case("content-type") {
            content_type = true;
        }
    }
    if content_type {
        for (name, value) in attrs.iter_mut() {
            if name == "content" {
                *value = format!("text/html; charset={encoding}");
                *meta_found = true;
            }
        }
    }
}

fn charset_meta(encoding: &str) -> Html5libToken {
    Html5libToken::EmptyTag {
        name: "meta".to_owned(),
        attrs: vec![("charset".to_owned(), encoding.to_owned())],
    }
}
