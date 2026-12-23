//! The Content-Security-Policy in force for one document, asked the questions
//! its loaders and script runner have.
//!
//! Every policy of the document has to allow an action; a policy that has no
//! directive for it, after the fallbacks, allows it.
//!
//! Spec: CSP3 §4.1 (policy delivery), §6.7 (matching), §6.8 (fallbacks); HTML
//! §7.1.5 (the `sandbox` directive).

use ae_url::Url;

use crate::security::{
    ContentSecurityPolicy, CspSourceList, SecurityOrigin, csp_directive_for, csp_source_allows,
    parse_csp, parse_integrity_metadata, sri_matches,
};
use crate::service::RequestDestination;

/// The enforced policies of one document.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentPolicy {
    policies: Vec<ContentSecurityPolicy>,
    base: Url,
}

fn origin_of(url: &Url) -> SecurityOrigin {
    SecurityOrigin::new(url.scheme(), &url.hostname(), url.port_or_known_default())
}

/// Whether `list` lets inline content run without naming it: `'unsafe-inline'`,
/// which a nonce, a hash or `'strict-dynamic'` turns off.
///
/// Spec: CSP3 §6.7.3.3 (does a source list allow all inline behavior).
fn allows_all_inline(list: &CspSourceList) -> bool {
    list.unsafe_inline && list.nonces.is_empty() && list.hashes.is_empty() && !list.strict_dynamic
}

fn has_nonce(list: &CspSourceList, nonce: Option<&str>) -> bool {
    nonce.is_some_and(|nonce| !nonce.is_empty() && list.nonces.contains(nonce))
}

impl DocumentPolicy {
    /// Parses the `Content-Security-Policy` header values of the document at
    /// `document_url`, joined with commas. Returns `None` when they hold no
    /// policy.
    #[must_use]
    pub fn parse(headers: &str, document_url: &Url) -> Option<Self> {
        let policies: Vec<_> = headers
            .split(',')
            .filter(|serialized| !serialized.trim().is_empty())
            .map(parse_csp)
            .collect();
        (!policies.is_empty()).then(|| Self {
            policies,
            base: document_url.clone(),
        })
    }

    fn every(&self, directive: &str, allows: impl Fn(&CspSourceList) -> bool) -> bool {
        self.policies
            .iter()
            .all(|policy| csp_directive_for(policy, directive).is_none_or(&allows))
    }

    fn matches(&self, list: &CspSourceList, url: &Url) -> bool {
        csp_source_allows(
            list,
            &origin_of(&self.base),
            &origin_of(url),
            &url.pathname(),
        )
    }

    fn resolve(&self, reference: &str) -> Option<Url> {
        Url::parse_with_base(reference.trim(), Some(&self.base)).ok()
    }

    /// A `sandbox` directive without both flags would need the document to run
    /// scripts in an opaque origin, which the engine does not provide, so it
    /// runs none.
    fn sandbox_allows(&self, flags: &[&str]) -> bool {
        self.policies.iter().all(|policy| {
            policy
                .sandbox
                .as_ref()
                .is_none_or(|set| flags.iter().all(|flag| set.iter().any(|have| have == flag)))
        })
    }

    /// Whether the document may run any script at all.
    #[must_use]
    pub fn allows_scripting(&self) -> bool {
        self.sandbox_allows(&["allow-scripts", "allow-same-origin"])
    }

    /// Whether the document may submit a form to `action`.
    #[must_use]
    pub fn allows_form_action(&self, action: &str) -> bool {
        self.sandbox_allows(&["allow-forms"]) && self.allows_url("form-action", action)
    }

    /// Whether the fetch directive `directive` allows loading `reference`.
    #[must_use]
    pub fn allows_url(&self, directive: &str, reference: &str) -> bool {
        let Some(url) = self.resolve(reference) else {
            return self.every(directive, |_| false);
        };
        self.every(directive, |list| self.matches(list, &url))
    }

    /// Whether a `<script src>` element may load `reference`.
    ///
    /// Spec: CSP3 §6.7.2.1 and §6.7.2.3 (script directives pre-request check).
    #[must_use]
    pub fn allows_script_element(
        &self,
        reference: &str,
        nonce: Option<&str>,
        parser_inserted: bool,
    ) -> bool {
        let url = self.resolve(reference);
        self.allows_scripting()
            && self.every("script-src-elem", |list| {
                if has_nonce(list, nonce) {
                    return true;
                }
                if list.strict_dynamic {
                    return !parser_inserted;
                }
                url.as_ref().is_some_and(|url| self.matches(list, url))
            })
    }

    /// Whether script code may be fetched from `reference` when no element
    /// names it, as for a module's imports: a policy that trusts scripts by
    /// nonce or `'strict-dynamic'` passes that trust on to what they import.
    #[must_use]
    pub fn allows_script_fetch(&self, reference: &str) -> bool {
        let url = self.resolve(reference);
        self.every("script-src-elem", |list| {
            !list.nonces.is_empty()
                || list.strict_dynamic
                || url.as_ref().is_some_and(|url| self.matches(list, url))
        })
    }

    /// Whether a request for `destination` may be made to `reference`, without
    /// the element that names it: the check a redirect gets.
    ///
    /// Spec: CSP3 §4.1.3 (response checks).
    #[must_use]
    pub fn allows_resource(&self, destination: RequestDestination, reference: &str) -> bool {
        match destination {
            RequestDestination::Element => true,
            RequestDestination::Script => self.allows_script_fetch(reference),
            RequestDestination::Style => self.allows_url("style-src-elem", reference),
            RequestDestination::Image => self.allows_url("img-src", reference),
            RequestDestination::Font => self.allows_url("font-src", reference),
            RequestDestination::Frame => self.allows_url("frame-src", reference),
            RequestDestination::Object => self.allows_url("object-src", reference),
            RequestDestination::Fetch => self.allows_url("connect-src", reference),
        }
    }

    /// Whether an inline `<script>` with `source` may run.
    #[must_use]
    pub fn allows_inline_script(&self, nonce: Option<&str>, source: &str) -> bool {
        self.allows_scripting()
            && self.every("script-src-elem", |list| {
                allows_all_inline(list)
                    || has_nonce(list, nonce)
                    || list.hashes.iter().any(|hash| {
                        let metadata = parse_integrity_metadata(hash);
                        !metadata.is_empty() && sri_matches(&metadata, source.as_bytes())
                    })
            })
    }

    /// Whether `on…` content attributes and `javascript:` URLs may run.
    #[must_use]
    pub fn allows_inline_handlers(&self) -> bool {
        self.allows_scripting() && self.every("script-src-attr", allows_all_inline)
    }

    /// Whether `eval`, `Function` and string timers may compile source text.
    #[must_use]
    pub fn allows_eval(&self) -> bool {
        self.allows_scripting() && self.every("script-src", |list| list.unsafe_eval)
    }
}

#[cfg(test)]
mod tests {
    use super::DocumentPolicy;

    fn policy(headers: &str) -> Result<DocumentPolicy, String> {
        let url = ae_url::Url::parse("https://a.test/dir/page").map_err(|e| e.to_string())?;
        DocumentPolicy::parse(headers, &url).ok_or_else(|| "no policy".to_owned())
    }

    #[test]
    fn none_blocks_every_way_to_run_script() -> Result<(), String> {
        let policy = policy("script-src 'none'")?;
        assert!(!policy.allows_inline_script(None, "1"));
        assert!(!policy.allows_script_element("/a.js", None, true));
        assert!(!policy.allows_script_fetch("/a.js"));
        assert!(!policy.allows_inline_handlers());
        assert!(!policy.allows_eval());
        assert!(
            policy.allows_url("img-src", "/a.png"),
            "images are not scripts"
        );
        Ok(())
    }

    #[test]
    fn sources_nonces_and_hashes_allow_what_they_name() -> Result<(), String> {
        // SHA-256 of `ok()`.
        let policy = policy(
            "script-src 'self' 'nonce-r4nd' 'unsafe-inline' \
             'sha256-TD4bijd3KUcHDmm9fAy+0QwyFVw/v4b25yHb8E2F7bY='",
        )?;
        assert!(policy.allows_script_element("/a.js", None, true));
        assert!(!policy.allows_script_element("https://b.test/a.js", None, true));
        assert!(policy.allows_script_element("https://b.test/a.js", Some("r4nd"), true));
        assert!(
            policy.allows_inline_script(None, "ok()"),
            "its hash is named"
        );
        assert!(
            !policy.allows_inline_script(None, "other()"),
            "a nonce is named"
        );
        assert!(policy.allows_inline_script(Some("r4nd"), "other()"));
        assert!(!policy.allows_inline_script(Some("wrong"), "other()"));
        Ok(())
    }

    #[test]
    fn every_policy_has_to_allow() -> Result<(), String> {
        let policy = policy("default-src https:, img-src 'self'")?;
        assert!(policy.allows_url("style-src-elem", "https://b.test/x.css"));
        assert!(!policy.allows_url("style-src-elem", "http://b.test/x.css"));
        assert!(policy.allows_url("img-src", "x.png"));
        assert!(!policy.allows_url("img-src", "https://b.test/x.png"));
        Ok(())
    }

    #[test]
    fn a_sandbox_without_its_own_origin_runs_no_script() -> Result<(), String> {
        assert!(!policy("sandbox allow-scripts")?.allows_scripting());
        assert!(policy("sandbox allow-scripts allow-same-origin")?.allows_scripting());
        assert!(!policy("sandbox")?.allows_form_action("/submit"));
        Ok(())
    }
}
