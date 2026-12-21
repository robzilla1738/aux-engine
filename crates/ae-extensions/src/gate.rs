//! Blocking `webRequest` listeners, then declarative rules.
//!
//! A listener that cancels or redirects wins, including over a declarative
//! allow. `continue` falls through. An unknown listener decision is an error.

use std::collections::HashMap;

use crate::error::ExtensionError;
use crate::host::{ExtensionHost, ExtensionId};
use crate::rules::{DeclarativeRule, RequestAction, ResourceKind};

/// Which extension mechanism produced the decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocker {
    /// A Manifest V2 blocking listener.
    WebRequest(ExtensionId),
    /// A declarative rule id.
    Declarative(u32),
}

/// Network decision for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// Continue, cancel, or redirect.
    pub action: RequestAction,
    /// Who decided, when a listener or a rule matched.
    pub blocker: Option<Blocker>,
}

/// Request-side fields a declarative rule condition can inspect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RequestContext<'a> {
    /// Host of the request URL, if the request URL has a host.
    pub request_domain: Option<&'a str>,
    /// Host of the document that initiated the request.
    pub initiator_domain: Option<&'a str>,
}

#[derive(Debug)]
struct Listener {
    extension: ExtensionId,
    source: String,
}

/// Hosts, declarative rules, and blocking listeners for one extension profile.
#[derive(Debug, Default)]
pub struct FilterEngine {
    hosts: HashMap<ExtensionId, ExtensionHost>,
    rules: Vec<DeclarativeRule>,
    listeners: Vec<Listener>,
}

impl FilterEngine {
    /// Empty engine.
    #[must_use]
    pub fn new() -> Self {
        Self {
            hosts: HashMap::new(),
            rules: Vec::new(),
            listeners: Vec::new(),
        }
    }

    /// Starts an isolated realm for `id`.
    ///
    /// # Errors
    /// Returns [`ExtensionError::DuplicateHost`] or [`ExtensionError::Vm`].
    pub fn open_host(&mut self, id: ExtensionId) -> Result<(), ExtensionError> {
        if self.hosts.contains_key(&id) {
            return Err(ExtensionError::DuplicateHost);
        }
        let host = ExtensionHost::new(id.clone())?;
        self.hosts.insert(id, host);
        Ok(())
    }

    /// Evaluates `source` in the host for `id`.
    ///
    /// # Errors
    /// Returns [`ExtensionError::UnknownHost`], [`ExtensionError::ScriptTooLarge`],
    /// or [`ExtensionError::Vm`].
    pub fn eval(&mut self, id: &ExtensionId, source: &str) -> Result<String, ExtensionError> {
        self.hosts
            .get_mut(id)
            .ok_or(ExtensionError::UnknownHost)?
            .eval(source)
    }

    /// Adds a declarative rule. There is no rule-count cap.
    ///
    /// # Errors
    /// Returns [`ExtensionError::DuplicateRule`] when `rule`'s id is already present.
    pub fn add_rule(&mut self, rule: DeclarativeRule) -> Result<(), ExtensionError> {
        if self.rules.iter().any(|existing| existing.id() == rule.id()) {
            return Err(ExtensionError::DuplicateRule);
        }
        self.rules.push(rule);
        Ok(())
    }

    /// Registers a blocking listener. Listeners run in registration order.
    ///
    /// # Errors
    /// Returns [`ExtensionError::UnknownHost`] when `extension` has no host,
    /// or [`ExtensionError::ScriptTooLarge`].
    pub fn add_blocking_listener(
        &mut self,
        extension: ExtensionId,
        source: &str,
    ) -> Result<(), ExtensionError> {
        if source.len() > 1024 * 1024 {
            return Err(ExtensionError::ScriptTooLarge);
        }
        if !self.hosts.contains_key(&extension) {
            return Err(ExtensionError::UnknownHost);
        }
        self.listeners.push(Listener {
            extension,
            source: source.to_owned(),
        });
        Ok(())
    }

    /// Runs blocking listeners, then declarative rules.
    ///
    /// # Errors
    /// Returns [`ExtensionError`] when a listener's host is missing, its script
    /// fails, or its decision is not cancel, continue, or a legal redirect.
    pub fn intercept(&mut self, url: &str, kind: ResourceKind) -> Result<Decision, ExtensionError> {
        let context = RequestContext::default();
        self.intercept_with_context(url, kind, context)
    }

    /// Runs blocking listeners, then declarative rules with explicit request
    /// and initiator domains (Chrome `declarativeNetRequest` `requestDomains`,
    /// `excludedRequestDomains`, and `initiatorDomains`).
    ///
    /// # Errors
    /// Same as [`Self::intercept`].
    pub fn intercept_with_context(
        &mut self,
        url: &str,
        kind: ResourceKind,
        context: RequestContext<'_>,
    ) -> Result<Decision, ExtensionError> {
        if url.len() > 8192 {
            return Err(ExtensionError::UrlTooLarge);
        }
        if let Some(decision) = self.blocking(url, kind)? {
            return Ok(decision);
        }
        Ok(self.declarative(url, kind, context))
    }

    fn blocking(
        &mut self,
        url: &str,
        kind: ResourceKind,
    ) -> Result<Option<Decision>, ExtensionError> {
        for index in 0..self.listeners.len() {
            let Some(listener) = self.listeners.get(index) else {
                continue;
            };
            let extension = listener.extension.clone();
            let source = listener.source.clone();
            let action = self
                .hosts
                .get_mut(&extension)
                .ok_or(ExtensionError::UnknownHost)?
                .decide(&source, url, kind)?;
            if let RequestAction::Continue = action {
                continue;
            }
            return Ok(Some(Decision {
                action,
                blocker: Some(Blocker::WebRequest(extension)),
            }));
        }
        Ok(None)
    }

    fn declarative(&self, url: &str, kind: ResourceKind, context: RequestContext<'_>) -> Decision {
        let mut winner: Option<&DeclarativeRule> = None;
        for rule in &self.rules {
            let matches = if context.request_domain.is_none() && context.initiator_domain.is_none()
            {
                rule.applies(url, kind)
            } else {
                rule.applies_with_context(
                    url,
                    kind,
                    context.request_domain,
                    context.initiator_domain,
                )
            };
            if !matches {
                continue;
            }
            winner = Some(match winner {
                Some(current) if rule.outranks(current) => rule,
                Some(current) => current,
                None => rule,
            });
        }
        match winner {
            None => Decision {
                action: RequestAction::Continue,
                blocker: None,
            },
            Some(rule) => {
                let (action, id) = rule.decision();
                Decision {
                    action,
                    blocker: Some(Blocker::Declarative(id)),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Blocker, FilterEngine};
    use crate::ExtensionId;
    use crate::rules::{DeclarativeRule, RedirectUrl, RequestAction, ResourceKind, RuleAction};

    fn engine() -> Result<FilterEngine, crate::ExtensionError> {
        let mut engine = FilterEngine::new();
        engine.open_host(ExtensionId::new("blocker")?)?;
        Ok(engine)
    }

    #[test]
    fn web_request_cancel_beats_declarative_allow() -> Result<(), crate::ExtensionError> {
        let mut engine = engine()?;
        engine.add_rule(DeclarativeRule::new(
            1,
            100,
            RuleAction::Allow,
            "||example.com^",
            &[],
        )?)?;
        engine.add_blocking_listener(ExtensionId::new("blocker")?, "\"cancel\"")?;
        let decision = engine.intercept("https://example.com/ads", ResourceKind::Script)?;
        assert_eq!(decision.action, RequestAction::Cancel);
        assert_eq!(
            decision.blocker,
            Some(Blocker::WebRequest(ExtensionId::new("blocker")?))
        );
        Ok(())
    }

    #[test]
    fn listeners_run_in_order_then_rules() -> Result<(), crate::ExtensionError> {
        let mut engine = engine()?;
        engine.open_host(ExtensionId::new("second")?)?;
        engine.add_blocking_listener(ExtensionId::new("blocker")?, "\"continue\"")?;
        engine.add_blocking_listener(
            ExtensionId::new("second")?,
            "\"redirect:https://example.com/safe\"",
        )?;
        engine.add_blocking_listener(ExtensionId::new("blocker")?, "\"cancel\"")?;
        engine.add_rule(DeclarativeRule::new(
            7,
            1,
            RuleAction::Block,
            "||example.com^",
            &[],
        )?)?;
        let decision = engine.intercept("https://example.com/a", ResourceKind::MainFrame)?;
        assert_eq!(
            decision.action,
            RequestAction::Redirect(RedirectUrl::parse("https://example.com/safe")?)
        );
        assert_eq!(
            decision.blocker,
            Some(Blocker::WebRequest(ExtensionId::new("second")?))
        );

        let mut rules_only = FilterEngine::new();
        rules_only.add_rule(DeclarativeRule::new(
            4,
            1,
            RuleAction::Allow,
            "||example.com^",
            &[],
        )?)?;
        rules_only.add_rule(DeclarativeRule::new(
            2,
            1,
            RuleAction::Block,
            "||example.com^",
            &[],
        )?)?;
        let allowed = rules_only.intercept("https://a.example.com/", ResourceKind::Image)?;
        assert_eq!(allowed.action, RequestAction::Continue);
        assert_eq!(allowed.blocker, Some(Blocker::Declarative(4)));

        let mut blocked = FilterEngine::new();
        blocked.add_rule(DeclarativeRule::new(
            3,
            1,
            RuleAction::Block,
            "*tracker*",
            &[ResourceKind::Script],
        )?)?;
        let miss = blocked.intercept("https://cdn.test/tracker.js", ResourceKind::Image)?;
        assert_eq!(miss.action, RequestAction::Continue);
        assert_eq!(miss.blocker, None);
        let hit = blocked.intercept("https://cdn.test/tracker.js", ResourceKind::Script)?;
        assert_eq!(hit.action, RequestAction::Cancel);
        assert_eq!(hit.blocker, Some(Blocker::Declarative(3)));
        Ok(())
    }

    #[test]
    fn unknown_decision_is_an_error_and_duplicate_rules_are_rejected()
    -> Result<(), crate::ExtensionError> {
        let mut engine = engine()?;
        engine.add_blocking_listener(ExtensionId::new("blocker")?, "\"nope\"")?;
        assert!(matches!(
            engine.intercept("https://example.com/", ResourceKind::Other),
            Err(crate::ExtensionError::UnknownDecision)
        ));
        engine.add_rule(DeclarativeRule::new(
            1,
            1,
            RuleAction::Block,
            "||example.com^",
            &[],
        )?)?;
        assert!(
            engine
                .add_rule(DeclarativeRule::new(
                    1,
                    2,
                    RuleAction::Allow,
                    "||example.com^",
                    &[],
                )?)
                .is_err()
        );
        assert!(
            engine
                .add_blocking_listener(ExtensionId::new("missing")?, "\"cancel\"")
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn hundreds_of_rules_still_match() -> Result<(), crate::ExtensionError> {
        let mut engine = FilterEngine::new();
        for id in 0..250_u32 {
            let filter = format!("||nomatch{id}.example^");
            engine.add_rule(DeclarativeRule::new(
                id,
                1,
                RuleAction::Block,
                &filter,
                &[],
            )?)?;
        }
        engine.add_rule(DeclarativeRule::new(
            250,
            1,
            RuleAction::Block,
            "||ads.example^",
            &[],
        )?)?;
        let decision = engine.intercept("https://ads.example/unit.js", ResourceKind::Script)?;
        assert_eq!(decision.action, RequestAction::Cancel);
        assert_eq!(decision.blocker, Some(Blocker::Declarative(250)));
        let miss = engine.intercept("https://other.test/", ResourceKind::Script)?;
        assert_eq!(miss.blocker, None);
        Ok(())
    }
}
