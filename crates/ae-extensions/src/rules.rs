//! Declarative request rules.
//!
//! `urlFilter` follows the documented constructs: `*` any run, `^` a separator
//! or the end of the URL, a leading or trailing `|` anchors that end, and a
//! leading `||` anchors a hostname or one of its subdomains. Matching is
//! case-insensitive. A filter that would need more than the step budget does
//! not match.

use std::fmt;

use crate::error::ExtensionError;

const MAX_FILTER_LEN: usize = 4096;
const MAX_STARS: usize = 32;
const MAX_URL_LEN: usize = 8192;
const MAX_MATCH_STEPS: u32 = 20_000;

/// Where a declarative filter must begin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Anchor {
    Anywhere,
    Start,
    Host,
}

/// Compiled `urlFilter`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UrlFilter {
    anchor: Anchor,
    end_anchored: bool,
    pattern: String,
}

impl UrlFilter {
    fn parse(filter: &str) -> Result<Self, ExtensionError> {
        if filter.is_empty() || filter.len() > MAX_FILTER_LEN {
            return Err(ExtensionError::InvalidFilter);
        }
        let bytes = filter.as_bytes();
        let host_anchor = bytes.starts_with(b"||");
        let mut start = usize::from(host_anchor) * 2;
        let left_anchor = !host_anchor && bytes.first() == Some(&b'|');
        if left_anchor {
            start = 1;
        }
        let mut end = bytes.len();
        let end_anchored = end > start && bytes.get(end - 1) == Some(&b'|');
        if end_anchored {
            end -= 1;
        }
        let Some(raw) = bytes.get(start..end) else {
            return Err(ExtensionError::InvalidFilter);
        };
        if raw.is_empty() || raw.contains(&b'|') {
            return Err(ExtensionError::InvalidFilter);
        }
        let mut star_count = 0_usize;
        for byte in raw {
            if *byte == b'*' {
                star_count += 1;
            }
        }
        if star_count > MAX_STARS {
            return Err(ExtensionError::InvalidFilter);
        }
        let anchor = if host_anchor {
            Anchor::Host
        } else if left_anchor {
            Anchor::Start
        } else {
            Anchor::Anywhere
        };
        Ok(Self {
            anchor,
            end_anchored,
            pattern: filter[start..end].to_ascii_lowercase(),
        })
    }

    fn matches(&self, url: &str) -> bool {
        if url.len() > MAX_URL_LEN {
            return false;
        }
        let lower = url.to_ascii_lowercase();
        self.matches_bytes(lower.as_bytes())
    }

    fn matches_bytes(&self, url: &[u8]) -> bool {
        let pattern = self.pattern.as_bytes();
        match self.anchor {
            Anchor::Host => self.match_host(url, pattern),
            Anchor::Start => self.match_from(url, 0, pattern),
            Anchor::Anywhere => self.match_anywhere(url, pattern),
        }
    }

    fn match_anywhere(&self, url: &[u8], pattern: &[u8]) -> bool {
        if pattern.is_empty() {
            return !self.end_anchored || url.is_empty();
        }
        if is_literal(pattern) && self.end_anchored {
            return url.ends_with(pattern);
        }
        if is_literal(pattern) {
            return url.windows(pattern.len()).any(|window| window == pattern);
        }
        let mut steps = MAX_MATCH_STEPS;
        let mut index = 0;
        while index <= url.len() {
            if self.match_at(url, index, pattern, &mut steps) {
                return true;
            }
            if steps == 0 {
                return false;
            }
            index += 1;
        }
        false
    }

    fn match_from(&self, url: &[u8], index: usize, pattern: &[u8]) -> bool {
        if is_literal(pattern) {
            return self.literal_at(url, index, pattern);
        }
        let mut steps = MAX_MATCH_STEPS;
        self.match_at(url, index, pattern, &mut steps)
    }

    fn match_host(&self, url: &[u8], pattern: &[u8]) -> bool {
        let Some(span) = host_span(url) else {
            return false;
        };
        if let Some((host_pattern, rest)) = literal_host_prefix(pattern) {
            let Some(host) = url.get(span.name_start..span.name_end) else {
                return false;
            };
            if !host_is(host, host_pattern) {
                return false;
            }
            return self.match_from(url, span.after, rest);
        }
        let mut steps = MAX_MATCH_STEPS;
        let mut index = span.name_start;
        while index < span.name_end {
            let boundary = index == span.name_start || url.get(index - 1) == Some(&b'.');
            if boundary && self.match_at(url, index, pattern, &mut steps) {
                return true;
            }
            if steps == 0 {
                return false;
            }
            index += 1;
        }
        false
    }

    fn literal_at(&self, url: &[u8], index: usize, pattern: &[u8]) -> bool {
        let Some(tail) = url.get(index..) else {
            return false;
        };
        if self.end_anchored {
            tail == pattern
        } else {
            tail.starts_with(pattern)
        }
    }

    fn match_at(&self, url: &[u8], start: usize, pattern: &[u8], steps: &mut u32) -> bool {
        let mut stack = vec![(start, 0_usize)];
        while let Some((mut url_index, mut pattern_index)) = stack.pop() {
            loop {
                if *steps == 0 {
                    return false;
                }
                *steps -= 1;
                if pattern_index == pattern.len() {
                    if !self.end_anchored || url_index == url.len() {
                        return true;
                    }
                    break;
                }
                let Some(op) = pattern.get(pattern_index).copied() else {
                    break;
                };
                match op {
                    b'*' => {
                        if url_index < url.len() {
                            stack.push((url_index + 1, pattern_index));
                        }
                        pattern_index += 1;
                    }
                    b'^' => {
                        if url_index == url.len() {
                            pattern_index += 1;
                        } else if url.get(url_index).copied().is_some_and(is_separator) {
                            url_index += 1;
                            pattern_index += 1;
                        } else {
                            break;
                        }
                    }
                    literal => {
                        if url.get(url_index) == Some(&literal) {
                            url_index += 1;
                            pattern_index += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
        }
        false
    }
}

struct HostSpan {
    name_start: usize,
    name_end: usize,
    after: usize,
}

fn host_span(url: &[u8]) -> Option<HostSpan> {
    let marker = url.windows(3).position(|window| window == b"://")?;
    let mut name_start = marker + 3;
    let authority_end = url
        .get(name_start..)?
        .iter()
        .position(|byte| matches!(byte, b'/' | b'?' | b'#'))
        .map_or(url.len(), |relative| name_start + relative);
    if let Some(relative) = url
        .get(name_start..authority_end)?
        .iter()
        .rposition(|byte| *byte == b'@')
    {
        name_start += relative + 1;
    }
    let name_end = if url.get(name_start) == Some(&b'[') {
        url.get(name_start..authority_end)?
            .iter()
            .position(|byte| *byte == b']')
            .map_or(authority_end, |relative| name_start + relative + 1)
    } else {
        url.get(name_start..authority_end)?
            .iter()
            .position(|byte| *byte == b':')
            .map_or(authority_end, |relative| name_start + relative)
    };
    Some(HostSpan {
        name_start,
        name_end,
        after: name_end,
    })
}

fn literal_host_prefix(pattern: &[u8]) -> Option<(&[u8], &[u8])> {
    let split = pattern
        .iter()
        .position(|byte| matches!(byte, b'*' | b'^' | b'/' | b'?' | b'#'));
    let (host_pattern, rest) = match split {
        Some(index) => pattern.split_at(index),
        None => (pattern, &[][..]),
    };
    if host_pattern.is_empty() || !host_pattern.iter().copied().all(is_host_label_byte) {
        return None;
    }
    Some((host_pattern, rest))
}

fn is_host_label_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'%')
}

fn host_is(host: &[u8], pattern: &[u8]) -> bool {
    if host == pattern {
        return true;
    }
    match host.strip_suffix(pattern) {
        Some(prefix) => prefix.last() == Some(&b'.'),
        None => false,
    }
}

fn is_literal(pattern: &[u8]) -> bool {
    !pattern.contains(&b'*') && !pattern.contains(&b'^')
}

fn is_separator(byte: u8) -> bool {
    !byte.is_ascii_alphanumeric() && !matches!(byte, b'_' | b'-' | b'.' | b'%')
}

/// `http`, `https`, `ws`, or `wss` redirect target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedirectUrl(String);

impl RedirectUrl {
    /// Accepts only `http`, `https`, `ws`, and `wss` URLs.
    ///
    /// # Errors
    /// Returns [`ExtensionError::InvalidRedirect`] for any other scheme,
    /// including `javascript:` and `data:`, and for non-printable bytes.
    pub fn parse(url: &str) -> Result<Self, ExtensionError> {
        if url.is_empty() || url.len() > MAX_URL_LEN {
            return Err(ExtensionError::InvalidRedirect);
        }
        if url.bytes().any(|byte| !(0x21..=0x7E).contains(&byte)) {
            return Err(ExtensionError::InvalidRedirect);
        }
        let Some((scheme, rest)) = url.split_once(':') else {
            return Err(ExtensionError::InvalidRedirect);
        };
        if !matches!(scheme, "http" | "https" | "ws" | "wss") || !rest.starts_with("//") {
            return Err(ExtensionError::InvalidRedirect);
        }
        if rest.len() < 3 {
            return Err(ExtensionError::InvalidRedirect);
        }
        Ok(Self(url.to_owned()))
    }

    /// The URL text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RedirectUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Request class a rule or listener can see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    /// Top-level document.
    MainFrame,
    /// Nested document.
    SubFrame,
    /// Script request.
    Script,
    /// Image request.
    Image,
    /// `XMLHttpRequest` or `fetch`.
    XmlHttpRequest,
    /// Anything else.
    Other,
}

impl ResourceKind {
    /// Stable name passed to a blocking listener as `requestType`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MainFrame => "main_frame",
            Self::SubFrame => "sub_frame",
            Self::Script => "script",
            Self::Image => "image",
            Self::XmlHttpRequest => "xmlhttprequest",
            Self::Other => "other",
        }
    }
}

/// What a declarative rule does when it is the winner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleAction {
    /// Cancel the request.
    Block,
    /// Let the request proceed. Beats block and redirect at the same priority.
    Allow,
    /// Replace the request URL.
    Redirect(RedirectUrl),
}

/// What the engine tells the network stack to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestAction {
    /// No cancel and no redirect.
    Continue,
    /// Do not send the request.
    Cancel,
    /// Send the request to this URL instead.
    Redirect(RedirectUrl),
}

/// Additional Chrome `declarativeNetRequest.RuleCondition` filters.
///
/// Spec: Chrome Extensions `declarativeNetRequest`
/// (<https://developer.chrome.com/docs/extensions/reference/api/declarativeNetRequest>).
/// `requestDomains` matches the request URL's host or any subdomain;
/// `excludedRequestDomains` excludes such hosts; `initiatorDomains` matches the
/// initiating document host or any subdomain. Domain names are lowercase ASCII.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuleCondition {
    request: Vec<String>,
    excluded_request: Vec<String>,
    initiator: Vec<String>,
}

impl RuleCondition {
    fn matches(&self, request_host: Option<&str>, initiator_host: Option<&str>) -> bool {
        if !self.request.is_empty() && !domain_matches_any(request_host, &self.request) {
            return false;
        }
        if domain_matches_any(request_host, &self.excluded_request) {
            return false;
        }
        if !self.initiator.is_empty() && !domain_matches_any(initiator_host, &self.initiator) {
            return false;
        }
        true
    }
}

/// One declarative rule. Higher priority wins. At the same priority, allow
/// beats redirect, which beats block. A further tie takes the lower id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclarativeRule {
    id: u32,
    priority: i32,
    action: RuleAction,
    filter: UrlFilter,
    kinds: Vec<ResourceKind>,
    condition: RuleCondition,
}

impl DeclarativeRule {
    /// Compiles `url_filter`. An empty `kinds` list matches every resource.
    ///
    /// # Errors
    /// Returns [`ExtensionError::InvalidFilter`] when `url_filter` is unusable.
    pub fn new(
        id: u32,
        priority: i32,
        action: RuleAction,
        url_filter: &str,
        kinds: &[ResourceKind],
    ) -> Result<Self, ExtensionError> {
        Ok(Self {
            id,
            priority,
            action,
            filter: UrlFilter::parse(url_filter)?,
            kinds: kinds.to_vec(),
            condition: RuleCondition::default(),
        })
    }

    /// Restricts the rule to requests whose host is `domains` or a subdomain.
    ///
    /// # Errors
    /// Returns [`ExtensionError::InvalidFilter`] for an empty or invalid domain
    /// list (`*` is not allowed in `requestDomains`).
    pub fn with_request_domains(mut self, domains: &[&str]) -> Result<Self, ExtensionError> {
        self.condition.request = parse_domains(domains)?;
        Ok(self)
    }

    /// Excludes requests whose host is `domains` or a subdomain.
    ///
    /// # Errors
    /// Returns [`ExtensionError::InvalidFilter`] for an empty or invalid list.
    pub fn with_excluded_request_domains(
        mut self,
        domains: &[&str],
    ) -> Result<Self, ExtensionError> {
        self.condition.excluded_request = parse_domains(domains)?;
        Ok(self)
    }

    /// Restricts the rule to requests initiated by `domains` or a subdomain.
    ///
    /// # Errors
    /// Returns [`ExtensionError::InvalidFilter`] for an empty or invalid list.
    pub fn with_initiator_domains(mut self, domains: &[&str]) -> Result<Self, ExtensionError> {
        self.condition.initiator = parse_domains(domains)?;
        Ok(self)
    }

    pub(crate) const fn id(&self) -> u32 {
        self.id
    }

    pub(crate) fn applies(&self, url: &str, kind: ResourceKind) -> bool {
        if !self.kinds.is_empty() && !self.kinds.contains(&kind) {
            return false;
        }
        if !self.filter.matches(url) {
            return false;
        }
        let request_host = url_host(url);
        self.condition.matches(request_host.as_deref(), None)
    }

    pub(crate) fn applies_with_context(
        &self,
        url: &str,
        kind: ResourceKind,
        request_host: Option<&str>,
        initiator_host: Option<&str>,
    ) -> bool {
        (self.kinds.is_empty() || self.kinds.contains(&kind))
            && self.filter.matches(url)
            && self.condition.matches(request_host, initiator_host)
    }

    pub(crate) fn outranks(&self, other: &Self) -> bool {
        if self.priority != other.priority {
            return self.priority > other.priority;
        }
        if action_rank(&self.action) != action_rank(&other.action) {
            return action_rank(&self.action) > action_rank(&other.action);
        }
        self.id < other.id
    }

    pub(crate) fn decision(&self) -> (RequestAction, u32) {
        let action = match &self.action {
            RuleAction::Block => RequestAction::Cancel,
            RuleAction::Allow => RequestAction::Continue,
            RuleAction::Redirect(url) => RequestAction::Redirect(url.clone()),
        };
        (action, self.id)
    }
}

fn parse_domains(domains: &[&str]) -> Result<Vec<String>, ExtensionError> {
    if domains.is_empty() || domains.len() > 1024 {
        return Err(ExtensionError::InvalidFilter);
    }
    let mut out = Vec::with_capacity(domains.len());
    for domain in domains {
        if domain.is_empty() || domain.len() > 253 || domain.contains('*') {
            return Err(ExtensionError::InvalidFilter);
        }
        let lower = domain.to_ascii_lowercase();
        if lower.starts_with('.')
            || lower.ends_with('.')
            || lower.contains("..")
            || !lower
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        {
            return Err(ExtensionError::InvalidFilter);
        }
        out.push(lower);
    }
    Ok(out)
}

fn domain_matches_any(host: Option<&str>, domains: &[String]) -> bool {
    let Some(host) = host else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    domains.iter().any(|domain| {
        host == *domain
            || host
                .strip_suffix(domain.as_str())
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

fn url_host(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = rest.get(..end)?;
    let host_port = match authority.rfind('@') {
        Some(index) => authority.get(index + 1..)?,
        None => authority,
    };
    let host = if host_port.starts_with('[') {
        host_port
            .find(']')
            .and_then(|i| host_port.get(..=i))
            .unwrap_or(host_port)
    } else {
        match host_port.rfind(':') {
            Some(index) if host_port[index + 1..].bytes().all(|b| b.is_ascii_digit()) => {
                host_port.get(..index)?
            }
            _ => host_port,
        }
    };
    Some(host.to_ascii_lowercase())
}

fn action_rank(action: &RuleAction) -> u8 {
    match action {
        RuleAction::Allow => 2,
        RuleAction::Redirect(_) => 1,
        RuleAction::Block => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::{DeclarativeRule, RedirectUrl, ResourceKind, RuleAction};
    use crate::ExtensionError;

    fn block(id: u32, priority: i32, filter: &str) -> Result<DeclarativeRule, ExtensionError> {
        DeclarativeRule::new(id, priority, RuleAction::Block, filter, &[])
    }

    #[test]
    fn host_anchor_is_the_registrable_host_or_a_subdomain() -> Result<(), ExtensionError> {
        let rule = block(1, 1, "||example.com^")?;
        assert!(rule.applies("https://example.com/", ResourceKind::MainFrame));
        assert!(rule.applies("https://a.example.com/x", ResourceKind::Script));
        assert!(rule.applies("HTTPS://Example.COM:8443/x", ResourceKind::Other));
        assert!(!rule.applies("https://notexample.com/", ResourceKind::MainFrame));
        assert!(!rule.applies("https://example.com.evil.test/", ResourceKind::MainFrame));
        assert!(!rule.applies("https://example.org/", ResourceKind::MainFrame));
        Ok(())
    }

    #[test]
    fn anchors_wildcards_and_separators() -> Result<(), ExtensionError> {
        let exact = block(1, 1, "|https://example.com/a|")?;
        assert!(exact.applies("https://example.com/a", ResourceKind::Other));
        assert!(!exact.applies("https://example.com/a/b", ResourceKind::Other));
        assert!(!exact.applies("xhttps://example.com/a", ResourceKind::Other));

        let wildcard = block(2, 1, "*ads*")?;
        assert!(wildcard.applies("https://cdn.test/ads.js", ResourceKind::Script));
        assert!(!wildcard.applies("https://cdn.test/safe.js", ResourceKind::Script));

        let separator = block(3, 1, "file^")?;
        assert!(separator.applies("https://cdn.test/file", ResourceKind::Other));
        assert!(separator.applies("https://cdn.test/file/x", ResourceKind::Other));
        assert!(!separator.applies("https://cdn.test/filex", ResourceKind::Other));

        let subdomain = block(4, 1, "||*.example.com^")?;
        assert!(subdomain.applies("https://a.example.com/", ResourceKind::MainFrame));
        assert!(!subdomain.applies("https://example.com/", ResourceKind::MainFrame));
        assert!(!subdomain.applies("https://example.com.evil.test/", ResourceKind::MainFrame));
        Ok(())
    }

    #[test]
    fn unsafe_redirects_and_broken_filters_are_rejected() {
        assert!(RedirectUrl::parse("https://example.com/safe").is_ok());
        assert!(RedirectUrl::parse("wss://example.com/socket").is_ok());
        assert!(RedirectUrl::parse("javascript:alert(1)").is_err());
        assert!(RedirectUrl::parse("data:text/html,hi").is_err());
        assert!(RedirectUrl::parse("https://").is_err());
        assert!(DeclarativeRule::new(1, 1, RuleAction::Block, "", &[]).is_err());
        assert!(DeclarativeRule::new(1, 1, RuleAction::Block, "||", &[]).is_err());
        assert!(DeclarativeRule::new(1, 1, RuleAction::Block, "|foo|bar|", &[]).is_err());
        let stars = "*".repeat(33);
        assert!(DeclarativeRule::new(1, 1, RuleAction::Block, &stars, &[]).is_err());
    }

    #[test]
    fn priority_then_action_then_lower_id() -> Result<(), ExtensionError> {
        let low_block = block(1, 1, "||example.com^")?;
        let high_allow = DeclarativeRule::new(
            9,
            5,
            RuleAction::Allow,
            "||example.com^",
            &[ResourceKind::Script],
        )?;
        assert!(high_allow.outranks(&low_block));
        assert!(!low_block.outranks(&high_allow));
        assert!(!high_allow.applies("https://example.com/", ResourceKind::Image));

        let allow = DeclarativeRule::new(3, 1, RuleAction::Allow, "||example.com^", &[])?;
        let redirect = DeclarativeRule::new(
            4,
            1,
            RuleAction::Redirect(RedirectUrl::parse("https://example.com/go")?),
            "||example.com^",
            &[],
        )?;
        let block_high_id = block(8, 1, "||example.com^")?;
        let block_low_id = block(2, 1, "||example.com^")?;
        assert!(allow.outranks(&redirect));
        assert!(redirect.outranks(&block_high_id));
        assert!(block_low_id.outranks(&block_high_id));
        assert!(!block_high_id.outranks(&block_low_id));
        Ok(())
    }

    #[test]
    fn request_and_initiator_domain_conditions_filter_rules() -> Result<(), ExtensionError> {
        let rule = block(1, 1, "||cdn.test^")?
            .with_request_domains(&["cdn.test"])?
            .with_excluded_request_domains(&["private.cdn.test"])?
            .with_initiator_domains(&["app.example"])?;
        assert!(rule.applies_with_context(
            "https://cdn.test/a.js",
            ResourceKind::Script,
            Some("cdn.test"),
            Some("app.example")
        ));
        assert!(rule.applies_with_context(
            "https://cdn.test/a.js",
            ResourceKind::Script,
            Some("cdn.test"),
            Some("sub.app.example")
        ));
        assert!(!rule.applies_with_context(
            "https://cdn.test/a.js",
            ResourceKind::Script,
            Some("cdn.test"),
            Some("evil.example")
        ));
        assert!(!rule.applies_with_context(
            "https://private.cdn.test/a.js",
            ResourceKind::Script,
            Some("private.cdn.test"),
            Some("app.example")
        ));
        assert!(rule.clone().with_request_domains(&[]).is_err());
        assert!(rule.clone().with_request_domains(&["*.example"]).is_err());
        assert!(rule.with_initiator_domains(&["bad host"]).is_err());
        Ok(())
    }

    #[test]
    fn many_rules_are_accepted() -> Result<(), ExtensionError> {
        let mut rules = Vec::new();
        for id in 0..300_u32 {
            let filter = format!("nomatch{id}.example");
            rules.push(block(id, 1, &filter)?);
        }
        rules.push(block(301, 1, "||ads.example^")?);
        assert_eq!(rules.len(), 301);
        assert!(
            rules
                .iter()
                .any(|rule| rule.applies("https://ads.example/unit.js", ResourceKind::Script))
        );
        Ok(())
    }

    #[test]
    fn wildcard_backtracking_stays_bounded() -> Result<(), ExtensionError> {
        let filter = "*a".repeat(20);
        let rule = block(1, 1, &filter)?;
        let url = format!("https://example.com/{}", "b".repeat(80));
        assert!(!rule.applies(&url, ResourceKind::Other));
        Ok(())
    }
}
