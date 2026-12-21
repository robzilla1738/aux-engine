//! Content script matching, ordering, and isolated-world execution.
//!
//! Spec: Chrome Extensions "Content scripts" and `content_scripts` manifest
//! key (<https://developer.chrome.com/docs/extensions/develop/concepts/content-scripts>).
//! A content script runs in an isolated world that shares the page DOM but not
//! its JavaScript globals; each extension has its own world. `run_at` order is
//! `document_start`, then `document_end`, then `document_idle`. `matches` uses
//! Chrome match patterns and `exclude_matches` removes matches. `all_frames`
//! selects subframes; when false only the top frame is injected.
//! `match_about_blank` lets a pattern match `about:blank` frames.

use crate::error::ExtensionError;
use crate::host::ExtensionId;
use crate::match_pattern::MatchPattern;

/// Maximum combined source bytes for one content script declaration.
pub const MAX_CONTENT_SCRIPT_BYTES: usize = 1024 * 1024;

/// When the browser injects a content script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RunAt {
    /// Immediately after the document element exists (`document_start`).
    DocumentStart,
    /// After the DOM is complete but before subresources finish (`document_end`).
    DocumentEnd,
    /// After load, when the browser is idle (`document_idle`, the default).
    DocumentIdle,
}

impl RunAt {
    /// Manifest spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DocumentStart => "document_start",
            Self::DocumentEnd => "document_end",
            Self::DocumentIdle => "document_idle",
        }
    }
}

/// One declared content script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentScript {
    /// Script id (unique per extension).
    pub id: String,
    /// Inclusion match patterns.
    pub matches: Vec<MatchPattern>,
    /// Exclusion match patterns.
    pub exclude_matches: Vec<MatchPattern>,
    /// Injection timing.
    pub run_at: RunAt,
    /// Whether the script injects into subframes.
    pub all_frames: bool,
    /// Whether `about:blank` subframes inherit the match.
    pub match_about_blank: bool,
    /// JavaScript source units in declaration order.
    pub js: Vec<String>,
    /// CSS source units in declaration order.
    pub css: Vec<String>,
}

impl ContentScript {
    /// Validates script content and size.
    ///
    /// # Errors
    /// Returns [`ExtensionError::InvalidContentScript`] when there are no
    /// match patterns, no JavaScript or CSS, or the combined source exceeds
    /// [`MAX_CONTENT_SCRIPT_BYTES`].
    pub fn validate(&self) -> Result<(), ExtensionError> {
        if self.id.is_empty() || self.id.len() > 128 || self.matches.is_empty() {
            return Err(ExtensionError::InvalidContentScript);
        }
        if self.js.is_empty() && self.css.is_empty() {
            return Err(ExtensionError::InvalidContentScript);
        }
        let bytes: usize = self.js.iter().chain(self.css.iter()).map(String::len).sum();
        if bytes > MAX_CONTENT_SCRIPT_BYTES {
            return Err(ExtensionError::InvalidContentScript);
        }
        Ok(())
    }

    /// Whether this script matches `url`.
    #[must_use]
    pub fn matches_url(&self, url: &str, is_top_frame: bool, about_blank: bool) -> bool {
        if !is_top_frame && !self.all_frames {
            return false;
        }
        if about_blank && !self.match_about_blank {
            return false;
        }
        if self
            .exclude_matches
            .iter()
            .any(|pattern| pattern.matches(url))
        {
            return false;
        }
        if about_blank {
            return true;
        }
        self.matches.iter().any(|pattern| pattern.matches(url))
    }
}

/// One planned injection into an isolated world.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectedScript {
    /// Owning extension.
    pub extension: ExtensionId,
    /// Content script id.
    pub script_id: String,
    /// Injection timing.
    pub run_at: RunAt,
    /// JavaScript source, if any.
    pub js: Vec<String>,
    /// CSS source, if any.
    pub css: Vec<String>,
    /// Always `true` for content scripts: never the page's JavaScript world.
    pub isolated_world: bool,
}

/// Registered content scripts for one extension profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentScriptRegistry {
    entries: Vec<(ExtensionId, u64, ContentScript)>,
    next_sequence: u64,
}

impl Default for ContentScriptRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ContentScriptRegistry {
    /// Empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            next_sequence: 0,
        }
    }

    /// Registers a validated content script for `extension`.
    ///
    /// # Errors
    /// Returns [`ExtensionError::DuplicateContentScript`] for a repeated id on
    /// the same extension or [`ExtensionError::InvalidContentScript`].
    pub fn register(
        &mut self,
        extension: ExtensionId,
        script: ContentScript,
    ) -> Result<(), ExtensionError> {
        script.validate()?;
        if self
            .entries
            .iter()
            .any(|(owner, _, existing)| *owner == extension && existing.id == script.id)
        {
            return Err(ExtensionError::DuplicateContentScript);
        }
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        self.entries.push((extension, sequence, script));
        Ok(())
    }

    /// Plans injections for a document URL in `run_at` order, preserving
    /// registration order within one phase.
    #[must_use]
    pub fn plan(&self, url: &str, is_top_frame: bool, about_blank: bool) -> Vec<InjectedScript> {
        let mut matched: Vec<&(ExtensionId, u64, ContentScript)> = self
            .entries
            .iter()
            .filter(|(_, _, script)| script.matches_url(url, is_top_frame, about_blank))
            .collect();
        matched.sort_by_key(|(_, sequence, script)| (script.run_at, *sequence));
        matched
            .into_iter()
            .map(|(extension, _, script)| InjectedScript {
                extension: extension.clone(),
                script_id: script.id.clone(),
                run_at: script.run_at,
                js: script.js.clone(),
                css: script.css.clone(),
                isolated_world: true,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{ContentScript, ContentScriptRegistry, InjectedScript, RunAt};
    use crate::{ExtensionError, ExtensionId, MatchPattern};

    fn pattern(text: &str) -> Result<MatchPattern, ExtensionError> {
        MatchPattern::parse(text)
    }

    #[test]
    fn injection_plan_orders_phases_respects_frames_and_exclusions() -> Result<(), ExtensionError> {
        let ext = ExtensionId::new("ext_a")?;
        let mut registry = ContentScriptRegistry::new();
        registry.register(
            ext.clone(),
            ContentScript {
                id: "late".to_owned(),
                matches: vec![pattern("https://example.com/*")?, pattern("http://*/*")?],
                exclude_matches: vec![pattern("https://example.com/private/*")?],
                run_at: RunAt::DocumentIdle,
                all_frames: false,
                match_about_blank: false,
                js: vec!["window.idle = true".to_owned()],
                css: Vec::new(),
            },
        )?;
        registry.register(
            ext.clone(),
            ContentScript {
                id: "early".to_owned(),
                matches: vec![pattern("https://example.com/*")?],
                exclude_matches: Vec::new(),
                run_at: RunAt::DocumentStart,
                all_frames: true,
                match_about_blank: true,
                js: Vec::new(),
                css: vec!["body { color: red }".to_owned()],
            },
        )?;
        assert_eq!(
            registry.register(
                ext.clone(),
                ContentScript {
                    id: "early".to_owned(),
                    matches: vec![pattern("https://example.com/*")?],
                    exclude_matches: Vec::new(),
                    run_at: RunAt::DocumentStart,
                    all_frames: false,
                    match_about_blank: false,
                    js: vec!["x".to_owned()],
                    css: Vec::new(),
                }
            ),
            Err(ExtensionError::DuplicateContentScript)
        );

        let top = registry.plan("https://example.com/page", true, false);
        assert_eq!(
            top,
            vec![
                InjectedScript {
                    extension: ext.clone(),
                    script_id: "early".to_owned(),
                    run_at: RunAt::DocumentStart,
                    js: Vec::new(),
                    css: vec!["body { color: red }".to_owned()],
                    isolated_world: true,
                },
                InjectedScript {
                    extension: ext.clone(),
                    script_id: "late".to_owned(),
                    run_at: RunAt::DocumentIdle,
                    js: vec!["window.idle = true".to_owned()],
                    css: Vec::new(),
                    isolated_world: true,
                },
            ]
        );

        // Excluded URL gets only early because late excludes /private/*? Early
        // has no exclusion, late does.
        let private = registry.plan("https://example.com/private/a", true, false);
        assert_eq!(private.len(), 1);
        assert_eq!(private[0].script_id, "early");

        // Subframe: only all_frames script.
        let frame = registry.plan("https://example.com/page", false, false);
        assert_eq!(frame.len(), 1);
        assert_eq!(frame[0].script_id, "early");

        // about:blank subframe only matches when match_about_blank is true.
        let blank = registry.plan("about:blank", false, true);
        assert_eq!(blank.len(), 1);
        assert_eq!(blank[0].script_id, "early");
        assert_eq!(registry.plan("https://example.com/", true, false).len(), 2);
        assert_eq!(registry.plan("https://example.com/", true, true).len(), 1);
        Ok(())
    }

    #[test]
    fn invalid_content_scripts_are_rejected() -> Result<(), ExtensionError> {
        let ext = ExtensionId::new("ext_b")?;
        let mut registry = ContentScriptRegistry::new();
        let script = ContentScript {
            id: "bad".to_owned(),
            matches: Vec::new(),
            exclude_matches: Vec::new(),
            run_at: RunAt::DocumentIdle,
            all_frames: false,
            match_about_blank: false,
            js: vec!["x".to_owned()],
            css: Vec::new(),
        };
        assert_eq!(
            registry.register(ext.clone(), script),
            Err(ExtensionError::InvalidContentScript)
        );
        let no_code = ContentScript {
            id: "bad".to_owned(),
            matches: vec![pattern("*://*/*")?],
            exclude_matches: Vec::new(),
            run_at: RunAt::DocumentIdle,
            all_frames: false,
            match_about_blank: false,
            js: Vec::new(),
            css: Vec::new(),
        };
        assert_eq!(
            registry.register(ext, no_code),
            Err(ExtensionError::InvalidContentScript)
        );
        Ok(())
    }
}
