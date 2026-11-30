//! WHATWG URL Standard basic URL parser, serializer, getters, and setters.
//!
//! Spec: WHATWG URL §4 (URLs: §4.1–§4.5) and §6.1 (`URL` class).

use std::fmt;

use ae_base::SiteKey;

use crate::host::Host;
use crate::origin::Origin;
use crate::percent::{PercentEncodeSet, push_utf8_percent_encoded_char, utf8_percent_encode};
use crate::search_params::UrlSearchParams;

/// Errors returned when parsing a URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlError {
    /// No scheme and no valid base URL were provided.
    MissingSchemeNonRelativeUrl,
    /// Relative URL cannot be resolved against a base URL with an opaque path.
    CannotBeABase,
    /// Special non-`file` URL is missing a host.
    EmptyHost,
    /// Host contains invalid syntax or forbidden code points.
    InvalidHost,
    /// Domain failed IDNA Domain-to-ASCII conversion.
    InvalidDomain,
    /// IPv4 address failed parsing or overflowed.
    InvalidIpv4Address,
    /// IPv6 address failed parsing.
    InvalidIpv6Address,
    /// Port is not a valid 16-bit unsigned integer (`0..=65535`).
    InvalidPort,
    /// Credentials are disallowed (e.g., missing host, empty host, or `file:` URL).
    CredentialsNotAllowed,
    /// Invalid scheme syntax.
    InvalidScheme,
}

impl fmt::Display for UrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSchemeNonRelativeUrl => f.write_str("missing scheme on non-relative URL"),
            Self::CannotBeABase => f.write_str("base URL has an opaque path"),
            Self::EmptyHost => f.write_str("missing host for special scheme"),
            Self::InvalidHost => f.write_str("invalid host"),
            Self::InvalidDomain => f.write_str("invalid IDNA domain"),
            Self::InvalidIpv4Address => f.write_str("invalid IPv4 address"),
            Self::InvalidIpv6Address => f.write_str("invalid IPv6 address"),
            Self::InvalidPort => f.write_str("invalid port"),
            Self::CredentialsNotAllowed => f.write_str("credentials not allowed on this URL"),
            Self::InvalidScheme => f.write_str("invalid URL scheme"),
        }
    }
}

impl std::error::Error for UrlError {}

/// The 21 parser states defined by WHATWG URL §4.3 (`basic URL parser`).
///
/// Spec: WHATWG URL §4.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParserState {
    SchemeStart,
    Scheme,
    NoScheme,
    SpecialRelativeOrAuthority,
    PathOrAuthority,
    Relative,
    RelativeSlash,
    SpecialAuthoritySlashes,
    SpecialAuthorityIgnoreSlashes,
    Authority,
    Host,
    Hostname,
    Port,
    File,
    FileSlash,
    FileHost,
    PathStart,
    Path,
    OpaquePath,
    Query,
    Fragment,
}

/// URL path representation: either an opaque string or a list of path segments.
///
/// Spec: WHATWG URL §4.1 (URL representation — path).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum UrlPath {
    /// An opaque path string (e.g., `mailto:user@example.com`, `data:text/plain,hi`).
    Opaque(String),
    /// A list of hierarchical path segments.
    Segments(Vec<String>),
}

/// A parsed, normalized WHATWG URL record.
///
/// Spec: WHATWG URL §4.1 (URL representation).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Url {
    scheme: String,
    username: String,
    password: String,
    host: Option<Host>,
    port: Option<u16>,
    path: UrlPath,
    query: Option<String>,
    fragment: Option<String>,
}

/// Returns `true` if `scheme` is a WHATWG special scheme.
///
/// Spec: WHATWG URL §4.2 (special scheme).
#[must_use]
pub fn is_special_scheme(scheme: &str) -> bool {
    matches!(scheme, "ftp" | "file" | "http" | "https" | "ws" | "wss")
}

/// Returns the default port for a special scheme, or `None`.
///
/// Spec: WHATWG URL §4.2 (special scheme default ports).
#[must_use]
pub fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "ftp" => Some(21),
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        _ => None,
    }
}

impl Url {
    /// Parses an absolute URL string.
    ///
    /// Spec: WHATWG URL §4.3 (`URL parser`).
    ///
    /// # Errors
    /// Returns [`UrlError`] if parsing fails.
    pub fn parse(input: &str) -> Result<Self, UrlError> {
        Self::parse_with_base(input, None)
    }

    /// Parses a URL string against an optional base URL.
    ///
    /// Spec: WHATWG URL §4.3 (`basic URL parser`).
    ///
    /// # Errors
    /// Returns [`UrlError`] if parsing fails.
    pub fn parse_with_base(input: &str, base: Option<&Self>) -> Result<Self, UrlError> {
        let mut url = Self::empty();
        run_basic_parser(input, base, &mut url, None)?;
        Ok(url)
    }

    /// Resolves `input` relative to `self`.
    ///
    /// Spec: WHATWG URL §4.3.
    ///
    /// # Errors
    /// Returns [`UrlError`] if `input` cannot be resolved against `self`.
    pub fn join(&self, input: &str) -> Result<Self, UrlError> {
        Self::parse_with_base(input, Some(self))
    }

    fn empty() -> Self {
        Self {
            scheme: String::new(),
            username: String::new(),
            password: String::new(),
            host: None,
            port: None,
            path: UrlPath::Segments(Vec::new()),
            query: None,
            fragment: None,
        }
    }

    /// Serializes the full URL (`URL.prototype.href`).
    ///
    /// Spec: WHATWG URL §4.4 (`URL serializer`).
    #[must_use]
    pub fn href(&self) -> String {
        self.serialize(false)
    }

    /// Serializes the URL with optional fragment exclusion.
    ///
    /// Spec: WHATWG URL §4.4 (`URL serializer`).
    #[must_use]
    pub fn serialize(&self, exclude_fragment: bool) -> String {
        let mut output = String::with_capacity(64);
        output.push_str(&self.scheme);
        output.push(':');

        if let Some(ref host) = self.host {
            output.push_str("//");
            if self.includes_credentials() {
                output.push_str(&self.username);
                if !self.password.is_empty() {
                    output.push(':');
                    output.push_str(&self.password);
                }
                output.push('@');
            }
            output.push_str(&host.serialize());
            if let Some(port) = self.port {
                use std::fmt::Write as _;
                let _ = write!(output, ":{port}");
            }
        }

        if self.host.is_none()
            && let UrlPath::Segments(ref segs) = self.path
            && segs.len() > 1
            && segs[0].is_empty()
        {
            output.push_str("/.");
        }

        output.push_str(&self.serialize_path());

        if let Some(ref query) = self.query {
            output.push('?');
            output.push_str(query);
        }

        if !exclude_fragment && let Some(ref fragment) = self.fragment {
            output.push('#');
            output.push_str(fragment);
        }

        output
    }

    /// Serializes the URL path component (`URL.prototype.pathname`).
    ///
    /// Spec: WHATWG URL §4.4 (`URL path serializer`).
    #[must_use]
    pub fn serialize_path(&self) -> String {
        match &self.path {
            UrlPath::Opaque(s) => s.clone(),
            UrlPath::Segments(segs) => {
                let mut out = String::new();
                for seg in segs {
                    out.push('/');
                    out.push_str(seg);
                }
                out
            }
        }
    }

    /// Computes the URL's security origin (`URL.prototype.origin`).
    ///
    /// Spec: WHATWG URL §4.5 (Origin).
    #[must_use]
    pub fn origin(&self) -> Origin {
        match self.scheme.as_str() {
            "blob" => {
                let serialized_path = self.serialize_path();
                if let Ok(inner) = Self::parse(&serialized_path)
                    && matches!(inner.scheme.as_str(), "http" | "https")
                {
                    return inner.origin();
                }
                Origin::new_opaque()
            }
            "ftp" | "http" | "https" | "ws" | "wss" => match &self.host {
                Some(host) => Origin::new_tuple(&self.scheme, host.clone(), self.port),
                None => Origin::new_opaque(),
            },
            _ => Origin::new_opaque(),
        }
    }

    /// Returns the URL's scheme without a trailing colon (e.g., `"https"`).
    #[must_use]
    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    /// Returns `protocol` with trailing colon (e.g., `"https:"`), matching `URL.prototype.protocol`.
    ///
    /// Spec: WHATWG URL §6.1 (`protocol` getter).
    #[must_use]
    pub fn protocol(&self) -> String {
        format!("{}:", self.scheme)
    }

    /// Returns the percent-encoded username (`URL.prototype.username`).
    #[must_use]
    pub fn username(&self) -> &str {
        &self.username
    }

    /// Returns the percent-encoded password (`URL.prototype.password`).
    #[must_use]
    pub fn password(&self) -> &str {
        &self.password
    }

    /// Returns the parsed host enum, if present.
    #[must_use]
    pub const fn host_parsed(&self) -> Option<&Host> {
        self.host.as_ref()
    }

    /// Returns `host` (`hostname[:port]`) matching `URL.prototype.host`.
    ///
    /// Spec: WHATWG URL §6.1 (`host` getter).
    #[must_use]
    pub fn host(&self) -> String {
        let Some(ref host) = self.host else {
            return String::new();
        };
        match self.port {
            Some(port) => format!("{}:{port}", host.serialize()),
            None => host.serialize(),
        }
    }

    /// Returns `hostname` (host without port) matching `URL.prototype.hostname`.
    ///
    /// Spec: WHATWG URL §6.1 (`hostname` getter).
    #[must_use]
    pub fn hostname(&self) -> String {
        self.host.as_ref().map_or_else(String::new, Host::serialize)
    }

    /// Returns the explicit non-default port, if present.
    #[must_use]
    pub const fn port(&self) -> Option<u16> {
        self.port
    }

    /// Returns the port string matching `URL.prototype.port` (empty string if `None`).
    ///
    /// Spec: WHATWG URL §6.1 (`port` getter).
    #[must_use]
    pub fn port_str(&self) -> String {
        self.port.map_or_else(String::new, |p| p.to_string())
    }

    /// Returns the explicit port, or the scheme's default port if known.
    #[must_use]
    pub fn port_or_known_default(&self) -> Option<u16> {
        self.port.or_else(|| default_port(&self.scheme))
    }

    /// Returns `pathname` matching `URL.prototype.pathname`.
    ///
    /// Spec: WHATWG URL §6.1 (`pathname` getter).
    #[must_use]
    pub fn pathname(&self) -> String {
        self.serialize_path()
    }

    /// Returns path segments if this URL has a hierarchical path.
    #[must_use]
    pub fn path_segments(&self) -> Option<&[String]> {
        match &self.path {
            UrlPath::Segments(segs) => Some(segs),
            UrlPath::Opaque(_) => None,
        }
    }

    /// Returns the raw query string without `?`, if present.
    #[must_use]
    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    /// Returns `search` (`?query` or `""` when absent/empty), matching `URL.prototype.search`.
    ///
    /// Spec: WHATWG URL §6.1 (`search` getter).
    #[must_use]
    pub fn search(&self) -> String {
        match &self.query {
            Some(q) if !q.is_empty() => format!("?{q}"),
            _ => String::new(),
        }
    }

    /// Returns parsed `URLSearchParams` from the current query.
    #[must_use]
    pub fn search_params(&self) -> UrlSearchParams {
        self.query
            .as_deref()
            .map_or_else(UrlSearchParams::new, UrlSearchParams::parse)
    }

    /// Returns the raw fragment without `#`, if present.
    #[must_use]
    pub fn fragment(&self) -> Option<&str> {
        self.fragment.as_deref()
    }

    /// Returns `hash` (`#fragment` or `""` when absent/empty), matching `URL.prototype.hash`.
    ///
    /// Spec: WHATWG URL §6.1 (`hash` getter).
    #[must_use]
    pub fn hash(&self) -> String {
        match &self.fragment {
            Some(f) if !f.is_empty() => format!("#{f}"),
            _ => String::new(),
        }
    }

    /// Returns `true` if this URL uses a special scheme.
    #[must_use]
    pub fn is_special(&self) -> bool {
        is_special_scheme(&self.scheme)
    }

    /// Returns `true` if this URL has an opaque path (`cannot-be-a-base`).
    #[must_use]
    pub const fn has_opaque_path(&self) -> bool {
        matches!(self.path, UrlPath::Opaque(_))
    }

    /// Returns `true` if `username` or `password` is non-empty.
    ///
    /// Spec: WHATWG URL §4.1 (`includes credentials`).
    #[must_use]
    pub const fn includes_credentials(&self) -> bool {
        !self.username.is_empty() || !self.password.is_empty()
    }

    /// Returns `true` if this URL cannot have a username, password, or port.
    ///
    /// Spec: WHATWG URL §4.1 (`cannot have a username/password/port`).
    #[must_use]
    pub fn cannot_have_username_password_port(&self) -> bool {
        self.host.as_ref().is_none_or(Host::is_empty) || self.scheme == "file"
    }

    /// Returns the canonical `ae_base::SiteKey` for process & network isolation, if this URL
    /// has a tuple origin.
    #[must_use]
    pub fn as_site_key(&self) -> Option<SiteKey> {
        self.origin().to_site_key()
    }

    /// Sets `protocol` (`URL.prototype.protocol` setter).
    ///
    /// Spec: WHATWG URL §6.1 (`protocol` setter).
    pub fn set_protocol(&mut self, value: &str) {
        let input = format!("{value}:");
        let _ = run_basic_parser(&input, None, self, Some(ParserState::SchemeStart));
    }

    /// Sets `username` (`URL.prototype.username` setter).
    ///
    /// Spec: WHATWG URL §6.1 (`username` setter).
    pub fn set_username(&mut self, value: &str) {
        if self.cannot_have_username_password_port() {
            return;
        }
        self.username = utf8_percent_encode(value, PercentEncodeSet::Userinfo);
    }

    /// Sets `password` (`URL.prototype.password` setter).
    ///
    /// Spec: WHATWG URL §6.1 (`password` setter).
    pub fn set_password(&mut self, value: &str) {
        if self.cannot_have_username_password_port() {
            return;
        }
        self.password = utf8_percent_encode(value, PercentEncodeSet::Userinfo);
    }

    /// Sets `host` (`URL.prototype.host` setter).
    ///
    /// Spec: WHATWG URL §6.1 (`host` setter).
    pub fn set_host(&mut self, value: &str) {
        if self.has_opaque_path() {
            return;
        }
        let mut clone = self.clone();
        if run_basic_parser(value, None, &mut clone, Some(ParserState::Host)).is_ok() {
            *self = clone;
        }
    }

    /// Sets `hostname` (`URL.prototype.hostname` setter).
    ///
    /// Spec: WHATWG URL §6.1 (`hostname` setter).
    pub fn set_hostname(&mut self, value: &str) {
        if self.has_opaque_path() {
            return;
        }
        let mut clone = self.clone();
        if run_basic_parser(value, None, &mut clone, Some(ParserState::Hostname)).is_ok() {
            *self = clone;
        }
    }

    /// Sets `port` (`URL.prototype.port` setter).
    ///
    /// Spec: WHATWG URL §6.1 (`port` setter).
    pub fn set_port(&mut self, value: &str) {
        if self.cannot_have_username_password_port() {
            return;
        }
        if value.is_empty() {
            self.port = None;
            return;
        }
        let mut clone = self.clone();
        if run_basic_parser(value, None, &mut clone, Some(ParserState::Port)).is_ok() {
            *self = clone;
        }
    }

    /// Sets `pathname` (`URL.prototype.pathname` setter).
    ///
    /// Spec: WHATWG URL §6.1 (`pathname` setter).
    pub fn set_pathname(&mut self, value: &str) {
        if self.has_opaque_path() {
            return;
        }
        self.path = UrlPath::Segments(Vec::new());
        let _ = run_basic_parser(value, None, self, Some(ParserState::PathStart));
    }

    /// Sets `search` (`URL.prototype.search` setter).
    ///
    /// Spec: WHATWG URL §6.1 (`search` setter).
    pub fn set_search(&mut self, value: &str) {
        if value.is_empty() {
            self.query = None;
            return;
        }
        let input = value.strip_prefix('?').unwrap_or(value);
        self.query = Some(String::new());
        let _ = run_basic_parser(input, None, self, Some(ParserState::Query));
    }

    /// Sets `hash` (`URL.prototype.hash` setter).
    ///
    /// Spec: WHATWG URL §6.1 (`hash` setter).
    pub fn set_hash(&mut self, value: &str) {
        if value.is_empty() {
            self.fragment = None;
            return;
        }
        let input = value.strip_prefix('#').unwrap_or(value);
        self.fragment = Some(String::new());
        let _ = run_basic_parser(input, None, self, Some(ParserState::Fragment));
    }

    /// Shortens the URL's path list, preserving normalized Windows drive letters on `file:` URLs.
    ///
    /// Spec: WHATWG URL §4.1 (`shorten a url's path`).
    fn shorten_path(&mut self) {
        let UrlPath::Segments(ref mut segs) = self.path else {
            return;
        };
        if self.scheme == "file" && segs.len() == 1 && is_normalized_windows_drive_letter(&segs[0])
        {
            return;
        }
        segs.pop();
    }

    fn push_segment(&mut self, segment: String) {
        match &mut self.path {
            UrlPath::Segments(segs) => segs.push(segment),
            UrlPath::Opaque(_) => {
                self.path = UrlPath::Segments(vec![segment]);
            }
        }
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.href())
    }
}

enum StepAction {
    Advance,
    Reconsume,
    RewindTo(usize),
    Done,
}

struct ParserCtx<'a> {
    chars: Vec<char>,
    pointer: usize,
    state: ParserState,
    state_override: Option<ParserState>,
    base: Option<&'a Url>,
    url: &'a mut Url,
    buffer: String,
    at_sign_seen: bool,
    inside_brackets: bool,
    password_token_seen: bool,
}

/// Runs the WHATWG basic URL parser state machine.
///
/// Spec: WHATWG URL §4.3 (`basic URL parser`).
fn run_basic_parser(
    raw_input: &str,
    base: Option<&Url>,
    url: &mut Url,
    state_override: Option<ParserState>,
) -> Result<(), UrlError> {
    let trimmed = if state_override.is_none() {
        raw_input.trim_matches(|c: char| c <= '\u{0020}')
    } else {
        raw_input
    };

    let chars: Vec<char> = trimmed
        .chars()
        .filter(|&c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();

    let mut ctx = ParserCtx {
        chars,
        pointer: 0,
        state: state_override.unwrap_or(ParserState::SchemeStart),
        state_override,
        base,
        url,
        buffer: String::new(),
        at_sign_seen: false,
        inside_brackets: false,
        password_token_seen: false,
    };

    loop {
        let c = ctx.chars.get(ctx.pointer).copied();
        let action = match ctx.state {
            ParserState::SchemeStart => ctx.step_scheme_start(c)?,
            ParserState::Scheme => ctx.step_scheme(c)?,
            ParserState::NoScheme => ctx.step_no_scheme(c)?,
            ParserState::SpecialRelativeOrAuthority => ctx.step_special_relative_or_authority(c),
            ParserState::PathOrAuthority => ctx.step_path_or_authority(c),
            ParserState::Relative => ctx.step_relative(c)?,
            ParserState::RelativeSlash => ctx.step_relative_slash(c),
            ParserState::SpecialAuthoritySlashes => ctx.step_special_authority_slashes(c),
            ParserState::SpecialAuthorityIgnoreSlashes => {
                ctx.step_special_authority_ignore_slashes(c)
            }
            ParserState::Authority => ctx.step_authority(c)?,
            ParserState::Host | ParserState::Hostname => ctx.step_host(c)?,
            ParserState::Port => ctx.step_port(c)?,
            ParserState::File => ctx.step_file(c),
            ParserState::FileSlash => ctx.step_file_slash(c),
            ParserState::FileHost => ctx.step_file_host(c)?,
            ParserState::PathStart => ctx.step_path_start(c),
            ParserState::Path => ctx.step_path(c),
            ParserState::OpaquePath => ctx.step_opaque_path(c),
            ParserState::Query => ctx.step_query(c),
            ParserState::Fragment => ctx.step_fragment(c),
        };

        match action {
            StepAction::Advance => {
                if c.is_none() {
                    break;
                }
                ctx.pointer += 1;
            }
            StepAction::Reconsume => {}
            StepAction::RewindTo(pos) => {
                ctx.pointer = pos;
            }
            StepAction::Done => break,
        }
    }

    Ok(())
}

impl ParserCtx<'_> {
    fn remaining_from_current(&self) -> &[char] {
        if self.pointer < self.chars.len() {
            &self.chars[self.pointer..]
        } else {
            &[]
        }
    }

    /// Spec: WHATWG URL §4.3 — scheme start state.
    fn step_scheme_start(&mut self, c: Option<char>) -> Result<StepAction, UrlError> {
        if let Some(ch) = c
            && ch.is_ascii_alphabetic()
        {
            self.buffer.push(ch.to_ascii_lowercase());
            self.state = ParserState::Scheme;
            return Ok(StepAction::Advance);
        }
        if self.state_override.is_none() {
            self.state = ParserState::NoScheme;
            return Ok(StepAction::Reconsume);
        }
        Err(UrlError::InvalidScheme)
    }

    /// Spec: WHATWG URL §4.3 — scheme state.
    fn step_scheme(&mut self, c: Option<char>) -> Result<StepAction, UrlError> {
        if let Some(ch) = c
            && (ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
        {
            self.buffer.push(ch.to_ascii_lowercase());
            return Ok(StepAction::Advance);
        }

        if c == Some(':') {
            if self.state_override.is_some() {
                let was_special = self.url.is_special();
                let now_special = is_special_scheme(&self.buffer);
                if was_special != now_special {
                    return Ok(StepAction::Done);
                }
                if (self.url.includes_credentials() || self.url.port.is_some())
                    && self.buffer == "file"
                {
                    return Ok(StepAction::Done);
                }
                if self.url.scheme == "file" && self.url.host.as_ref().is_some_and(Host::is_empty) {
                    return Ok(StepAction::Done);
                }
            }

            self.url.scheme = std::mem::take(&mut self.buffer);

            if self.state_override.is_some() {
                if self.url.port == default_port(&self.url.scheme) {
                    self.url.port = None;
                }
                return Ok(StepAction::Done);
            }

            if self.url.scheme == "file" {
                self.state = ParserState::File;
            } else if self.url.is_special()
                && self.base.is_some_and(|b| b.scheme == self.url.scheme)
            {
                self.state = ParserState::SpecialRelativeOrAuthority;
            } else if self.url.is_special() {
                self.state = ParserState::SpecialAuthoritySlashes;
            } else if self.chars.get(self.pointer + 1) == Some(&'/') {
                self.state = ParserState::PathOrAuthority;
                self.pointer += 1;
            } else {
                self.url.path = UrlPath::Opaque(String::new());
                self.state = ParserState::OpaquePath;
            }
            return Ok(StepAction::Advance);
        }

        if self.state_override.is_none() {
            self.buffer.clear();
            self.state = ParserState::NoScheme;
            return Ok(StepAction::RewindTo(0));
        }

        Err(UrlError::InvalidScheme)
    }

    /// Spec: WHATWG URL §4.3 — no scheme state.
    fn step_no_scheme(&mut self, c: Option<char>) -> Result<StepAction, UrlError> {
        let Some(base) = self.base else {
            return Err(UrlError::MissingSchemeNonRelativeUrl);
        };
        if base.has_opaque_path() && c != Some('#') {
            return Err(UrlError::CannotBeABase);
        }
        if base.has_opaque_path() && c == Some('#') {
            self.url.scheme.clone_from(&base.scheme);
            self.url.path.clone_from(&base.path);
            self.url.query.clone_from(&base.query);
            self.url.fragment = Some(String::new());
            self.state = ParserState::Fragment;
            return Ok(StepAction::Advance);
        }
        if base.scheme != "file" {
            self.state = ParserState::Relative;
            return Ok(StepAction::Reconsume);
        }
        self.state = ParserState::File;
        Ok(StepAction::Reconsume)
    }

    /// Spec: WHATWG URL §4.3 — special relative or authority state.
    fn step_special_relative_or_authority(&mut self, c: Option<char>) -> StepAction {
        if c == Some('/') && self.chars.get(self.pointer + 1) == Some(&'/') {
            self.state = ParserState::SpecialAuthorityIgnoreSlashes;
            self.pointer += 1;
            return StepAction::Advance;
        }
        self.state = ParserState::Relative;
        StepAction::Reconsume
    }

    /// Spec: WHATWG URL §4.3 — path or authority state.
    fn step_path_or_authority(&mut self, c: Option<char>) -> StepAction {
        if c == Some('/') {
            self.state = ParserState::Authority;
            return StepAction::Advance;
        }
        self.state = ParserState::Path;
        StepAction::Reconsume
    }

    /// Spec: WHATWG URL §4.3 — relative state.
    fn step_relative(&mut self, c: Option<char>) -> Result<StepAction, UrlError> {
        let Some(base) = self.base else {
            return Err(UrlError::MissingSchemeNonRelativeUrl);
        };
        self.url.scheme.clone_from(&base.scheme);

        if c == Some('/') || (self.url.is_special() && c == Some('\\')) {
            self.state = ParserState::RelativeSlash;
            return Ok(StepAction::Advance);
        }

        self.url.username.clone_from(&base.username);
        self.url.password.clone_from(&base.password);
        self.url.host.clone_from(&base.host);
        self.url.port = base.port;
        self.url.path.clone_from(&base.path);
        self.url.query.clone_from(&base.query);

        match c {
            Some('?') => {
                self.url.query = Some(String::new());
                self.state = ParserState::Query;
                Ok(StepAction::Advance)
            }
            Some('#') => {
                self.url.fragment = Some(String::new());
                self.state = ParserState::Fragment;
                Ok(StepAction::Advance)
            }
            Some(_) => {
                self.url.query = None;
                self.url.shorten_path();
                self.state = ParserState::Path;
                Ok(StepAction::Reconsume)
            }
            None => Ok(StepAction::Advance),
        }
    }

    /// Spec: WHATWG URL §4.3 — relative slash state.
    fn step_relative_slash(&mut self, c: Option<char>) -> StepAction {
        if self.url.is_special() && matches!(c, Some('/' | '\\')) {
            self.state = ParserState::SpecialAuthorityIgnoreSlashes;
            return StepAction::Advance;
        }
        if c == Some('/') {
            self.state = ParserState::Authority;
            return StepAction::Advance;
        }
        if let Some(base) = self.base {
            self.url.username.clone_from(&base.username);
            self.url.password.clone_from(&base.password);
            self.url.host.clone_from(&base.host);
            self.url.port = base.port;
        }
        self.state = ParserState::Path;
        StepAction::Reconsume
    }

    /// Spec: WHATWG URL §4.3 — special authority slashes state.
    fn step_special_authority_slashes(&mut self, c: Option<char>) -> StepAction {
        if c == Some('/') && self.chars.get(self.pointer + 1) == Some(&'/') {
            self.state = ParserState::SpecialAuthorityIgnoreSlashes;
            self.pointer += 1;
            return StepAction::Advance;
        }
        self.state = ParserState::SpecialAuthorityIgnoreSlashes;
        StepAction::Reconsume
    }

    /// Spec: WHATWG URL §4.3 — special authority ignore slashes state.
    fn step_special_authority_ignore_slashes(&mut self, c: Option<char>) -> StepAction {
        if !matches!(c, Some('/' | '\\')) {
            self.state = ParserState::Authority;
            return StepAction::Reconsume;
        }
        StepAction::Advance
    }

    /// Spec: WHATWG URL §4.3 — authority state.
    fn step_authority(&mut self, c: Option<char>) -> Result<StepAction, UrlError> {
        if c == Some('@') {
            if self.at_sign_seen {
                self.buffer.insert_str(0, "%40");
            }
            self.at_sign_seen = true;
            let buf = std::mem::take(&mut self.buffer);
            for ch in buf.chars() {
                if ch == ':' && !self.password_token_seen {
                    self.password_token_seen = true;
                    continue;
                }
                let encoded = utf8_percent_encode(&ch.to_string(), PercentEncodeSet::Userinfo);
                if self.password_token_seen {
                    self.url.password.push_str(&encoded);
                } else {
                    self.url.username.push_str(&encoded);
                }
            }
            return Ok(StepAction::Advance);
        }

        let is_delimiter =
            matches!(c, None | Some('/' | '?' | '#')) || (self.url.is_special() && c == Some('\\'));

        if is_delimiter {
            if self.at_sign_seen && self.buffer.is_empty() {
                return Err(UrlError::EmptyHost);
            }
            let buf_chars = self.buffer.chars().count();
            let rewind_to = self.pointer.saturating_sub(buf_chars);
            self.buffer.clear();
            self.state = ParserState::Host;
            return Ok(StepAction::RewindTo(rewind_to));
        }

        if let Some(ch) = c {
            self.buffer.push(ch);
        }
        Ok(StepAction::Advance)
    }

    /// Spec: WHATWG URL §4.3 — host state and hostname state.
    fn step_host(&mut self, c: Option<char>) -> Result<StepAction, UrlError> {
        if self.state_override.is_some() && self.url.scheme == "file" {
            self.state = ParserState::FileHost;
            return Ok(StepAction::Reconsume);
        }

        if c == Some(':') && !self.inside_brackets {
            if self.buffer.is_empty() {
                return Err(UrlError::EmptyHost);
            }
            if self.state_override == Some(ParserState::Hostname) {
                return Ok(StepAction::Done);
            }
            let host = Host::parse(&self.buffer, !self.url.is_special())?;
            self.url.host = Some(host);
            self.buffer.clear();
            self.state = ParserState::Port;
            return Ok(StepAction::Advance);
        }

        let is_delimiter =
            matches!(c, None | Some('/' | '?' | '#')) || (self.url.is_special() && c == Some('\\'));

        if is_delimiter {
            if self.url.is_special() && self.buffer.is_empty() {
                return Err(UrlError::EmptyHost);
            }
            if self.state_override.is_some()
                && self.buffer.is_empty()
                && (self.url.includes_credentials() || self.url.port.is_some())
            {
                return Ok(StepAction::Done);
            }
            let host = if self.buffer.is_empty() && !self.url.is_special() {
                Host::Opaque(String::new())
            } else {
                Host::parse(&self.buffer, !self.url.is_special())?
            };
            self.url.host = Some(host);
            self.buffer.clear();
            self.state = ParserState::PathStart;
            if self.state_override.is_some() {
                return Ok(StepAction::Done);
            }
            return Ok(StepAction::Reconsume);
        }

        if let Some(ch) = c {
            if ch == '[' {
                self.inside_brackets = true;
            } else if ch == ']' {
                self.inside_brackets = false;
            }
            self.buffer.push(ch);
        }
        Ok(StepAction::Advance)
    }

    /// Spec: WHATWG URL §4.3 — port state.
    fn step_port(&mut self, c: Option<char>) -> Result<StepAction, UrlError> {
        if let Some(ch) = c
            && ch.is_ascii_digit()
        {
            self.buffer.push(ch);
            return Ok(StepAction::Advance);
        }

        let is_delimiter = matches!(c, None | Some('/' | '?' | '#'))
            || (self.url.is_special() && c == Some('\\'))
            || self.state_override.is_some();

        if is_delimiter {
            if !self.buffer.is_empty() {
                let port = parse_port_digits(&self.buffer)?;
                self.url.port = if default_port(&self.url.scheme) == Some(port) {
                    None
                } else {
                    Some(port)
                };
                self.buffer.clear();
                if self.state_override.is_some() {
                    return Ok(StepAction::Done);
                }
            }
            if self.state_override.is_some() {
                return Err(UrlError::InvalidPort);
            }
            self.state = ParserState::PathStart;
            return Ok(StepAction::Reconsume);
        }

        Err(UrlError::InvalidPort)
    }

    /// Spec: WHATWG URL §4.3 — file state.
    fn step_file(&mut self, c: Option<char>) -> StepAction {
        "file".clone_into(&mut self.url.scheme);
        self.url.host = Some(Host::Domain(String::new()));

        if matches!(c, Some('/' | '\\')) {
            self.state = ParserState::FileSlash;
            return StepAction::Advance;
        }

        if let Some(base) = self.base
            && base.scheme == "file"
        {
            self.url.host.clone_from(&base.host);
            self.url.path.clone_from(&base.path);
            self.url.query.clone_from(&base.query);
            match c {
                Some('?') => {
                    self.url.query = Some(String::new());
                    self.state = ParserState::Query;
                    return StepAction::Advance;
                }
                Some('#') => {
                    self.url.fragment = Some(String::new());
                    self.state = ParserState::Fragment;
                    return StepAction::Advance;
                }
                Some(_) => {
                    self.url.query = None;
                    if starts_with_windows_drive_letter(self.remaining_from_current()) {
                        self.url.path = UrlPath::Segments(Vec::new());
                    } else {
                        self.url.shorten_path();
                    }
                    self.state = ParserState::Path;
                    return StepAction::Reconsume;
                }
                None => return StepAction::Advance,
            }
        }

        self.state = ParserState::Path;
        StepAction::Reconsume
    }

    /// Spec: WHATWG URL §4.3 — file slash state.
    fn step_file_slash(&mut self, c: Option<char>) -> StepAction {
        if matches!(c, Some('/' | '\\')) {
            self.state = ParserState::FileHost;
            return StepAction::Advance;
        }
        if let Some(base) = self.base
            && base.scheme == "file"
        {
            self.url.host.clone_from(&base.host);
            if !starts_with_windows_drive_letter(self.remaining_from_current())
                && let UrlPath::Segments(ref base_segs) = base.path
                && let Some(first) = base_segs.first()
                && is_normalized_windows_drive_letter(first)
            {
                self.url.push_segment(first.clone());
            }
        }
        self.state = ParserState::Path;
        StepAction::Reconsume
    }

    /// Spec: WHATWG URL §4.3 — file host state.
    fn step_file_host(&mut self, c: Option<char>) -> Result<StepAction, UrlError> {
        if matches!(c, None | Some('/' | '\\' | '?' | '#')) {
            if self.state_override.is_none() && is_windows_drive_letter(&self.buffer) {
                self.state = ParserState::Path;
                return Ok(StepAction::Reconsume);
            }
            if self.buffer.is_empty() {
                self.url.host = Some(Host::Domain(String::new()));
                if self.state_override.is_some() {
                    return Ok(StepAction::Done);
                }
                self.state = ParserState::PathStart;
                return Ok(StepAction::Reconsume);
            }

            let mut host = Host::parse(&self.buffer, false)?;
            if host == Host::Domain("localhost".to_owned()) {
                host = Host::Domain(String::new());
            }
            self.url.host = Some(host);
            if self.state_override.is_some() {
                return Ok(StepAction::Done);
            }
            self.buffer.clear();
            self.state = ParserState::PathStart;
            return Ok(StepAction::Reconsume);
        }

        if let Some(ch) = c {
            self.buffer.push(ch);
        }
        Ok(StepAction::Advance)
    }

    /// Spec: WHATWG URL §4.3 — path start state.
    fn step_path_start(&mut self, c: Option<char>) -> StepAction {
        if self.url.is_special() {
            self.state = ParserState::Path;
            if matches!(c, Some('/' | '\\')) {
                return StepAction::Advance;
            }
            return StepAction::Reconsume;
        }

        if self.state_override.is_none() && c == Some('?') {
            self.url.query = Some(String::new());
            self.state = ParserState::Query;
            return StepAction::Advance;
        }

        if self.state_override.is_none() && c == Some('#') {
            self.url.fragment = Some(String::new());
            self.state = ParserState::Fragment;
            return StepAction::Advance;
        }

        if let Some(ch) = c {
            self.state = ParserState::Path;
            if ch == '/' {
                return StepAction::Advance;
            }
            return StepAction::Reconsume;
        }

        if self.state_override.is_some() && self.url.host.is_none() {
            self.url.push_segment(String::new());
        }
        StepAction::Advance
    }

    /// Spec: WHATWG URL §4.3 — path state.
    fn step_path(&mut self, c: Option<char>) -> StepAction {
        let is_slash = c == Some('/') || (self.url.is_special() && c == Some('\\'));
        let is_boundary = c.is_none()
            || is_slash
            || (self.state_override.is_none() && matches!(c, Some('?' | '#')));

        if is_boundary {
            let segment = std::mem::take(&mut self.buffer);
            if is_double_dot_segment(&segment) {
                self.url.shorten_path();
                if !is_slash {
                    self.url.push_segment(String::new());
                }
            } else if is_single_dot_segment(&segment) {
                if !is_slash {
                    self.url.push_segment(String::new());
                }
            } else {
                let mut seg = segment;
                if self.url.scheme == "file"
                    && matches!(&self.url.path, UrlPath::Segments(s) if s.is_empty())
                    && is_windows_drive_letter(&seg)
                {
                    let bytes = seg.as_bytes();
                    seg = format!("{}:", char::from(bytes[0]));
                }
                self.url.push_segment(seg);
            }

            if c == Some('?') {
                self.url.query = Some(String::new());
                self.state = ParserState::Query;
            } else if c == Some('#') {
                self.url.fragment = Some(String::new());
                self.state = ParserState::Fragment;
            }
            return StepAction::Advance;
        }

        if let Some(ch) = c {
            push_utf8_percent_encoded_char(&mut self.buffer, ch, PercentEncodeSet::Path);
        }
        StepAction::Advance
    }

    /// Spec: WHATWG URL §4.3 — opaque path state.
    fn step_opaque_path(&mut self, c: Option<char>) -> StepAction {
        // WHATWG URL §4.3 opaque-path trailing-space rule: a SPACE immediately
        // preceding the query/fragment delimiter (or EOF) is percent-encoded.
        // Otherwise the serialization would round-trip incorrectly: trailing
        // input whitespace is stripped on reparse, silently mutating the path.
        // Interior spaces remain literal — only the delimiter-adjacent one.
        if matches!(c, None | Some('?' | '#'))
            && let UrlPath::Opaque(ref mut path) = self.url.path
            && path.ends_with(' ')
        {
            let len = path.len();
            let replace_at = len.saturating_sub(1);
            path.replace_range(replace_at..len, "%20");
        }
        match c {
            Some('?') => {
                self.url.query = Some(String::new());
                self.state = ParserState::Query;
            }
            Some('#') => {
                self.url.fragment = Some(String::new());
                self.state = ParserState::Fragment;
            }
            Some(ch) => {
                if let UrlPath::Opaque(ref mut path) = self.url.path {
                    push_utf8_percent_encoded_char(path, ch, PercentEncodeSet::C0Control);
                }
            }
            None => {}
        }
        StepAction::Advance
    }

    /// Spec: WHATWG URL §4.3 — query state.
    fn step_query(&mut self, c: Option<char>) -> StepAction {
        if c.is_none() || (self.state_override.is_none() && c == Some('#')) {
            let set = if self.url.is_special() {
                PercentEncodeSet::SpecialQuery
            } else {
                PercentEncodeSet::Query
            };
            let encoded = utf8_percent_encode(&self.buffer, set);
            if let Some(ref mut query) = self.url.query {
                query.push_str(&encoded);
            }
            self.buffer.clear();
            if c == Some('#') {
                self.url.fragment = Some(String::new());
                self.state = ParserState::Fragment;
            }
            return StepAction::Advance;
        }

        if let Some(ch) = c {
            self.buffer.push(ch);
        }
        StepAction::Advance
    }

    /// Spec: WHATWG URL §4.3 — fragment state.
    fn step_fragment(&mut self, c: Option<char>) -> StepAction {
        if let Some(ch) = c
            && let Some(ref mut fragment) = self.url.fragment
        {
            push_utf8_percent_encoded_char(fragment, ch, PercentEncodeSet::Fragment);
        }
        StepAction::Advance
    }
}

fn parse_port_digits(digits: &str) -> Result<u16, UrlError> {
    let mut value: u32 = 0;
    for byte in digits.bytes() {
        if !byte.is_ascii_digit() {
            return Err(UrlError::InvalidPort);
        }
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(u32::from(byte - b'0')))
            .ok_or(UrlError::InvalidPort)?;
        if value > u32::from(u16::MAX) {
            return Err(UrlError::InvalidPort);
        }
    }
    u16::try_from(value).map_err(|_| UrlError::InvalidPort)
}

/// Spec: WHATWG URL §4.3 (Windows drive letter).
fn is_windows_drive_letter(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && matches!(bytes[1], b':' | b'|')
}

/// Spec: WHATWG URL §4.3 (normalized Windows drive letter).
fn is_normalized_windows_drive_letter(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Spec: WHATWG URL §4.3 (starts with a Windows drive letter).
fn starts_with_windows_drive_letter(chars: &[char]) -> bool {
    chars.len() >= 2
        && chars[0].is_ascii_alphabetic()
        && matches!(chars[1], ':' | '|')
        && (chars.len() == 2 || matches!(chars[2], '/' | '\\' | '?' | '#'))
}

/// Spec: WHATWG URL §4.3 (single-dot path segment).
fn is_single_dot_segment(s: &str) -> bool {
    s == "." || s.eq_ignore_ascii_case("%2e")
}

/// Spec: WHATWG URL §4.3 (double-dot path segment).
fn is_double_dot_segment(s: &str) -> bool {
    s == ".."
        || s.eq_ignore_ascii_case(".%2e")
        || s.eq_ignore_ascii_case("%2e.")
        || s.eq_ignore_ascii_case("%2e%2e")
}
