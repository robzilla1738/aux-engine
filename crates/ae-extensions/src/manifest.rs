//! Unpacked extension manifest parsing and validation.
//!
//! Spec: Chrome Extensions manifest file format and `content_scripts`
//! (<https://developer.chrome.com/docs/extensions/reference/manifest>).
//! Supports Manifest V2 and V3 fields: `manifest_version`, `name`, `version`,
//! `permissions`, `host_permissions`, `background.service_worker` (MV3) or
//! `background.scripts` (MV2), `action`/`browser_action`, and
//! `content_scripts`. CRX archive signature verification is not implemented.

use serde_json::Value;

use crate::content_script::{ContentScript, ContentScriptRegistry, RunAt};
use crate::error::ExtensionError;
use crate::host::ExtensionId;
use crate::match_pattern::MatchPattern;

/// One validated unpacked extension manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// Manifest version (`2` or `3`).
    pub manifest_version: u8,
    /// Extension name.
    pub name: String,
    /// Extension version string.
    pub version: String,
    /// API permissions declared by the extension.
    pub permissions: Vec<String>,
    /// Match-pattern host permissions.
    pub host_permissions: Vec<MatchPattern>,
    /// MV3 background service worker path, if any.
    pub background_service_worker: Option<String>,
    /// MV2 background scripts, if any.
    pub background_scripts: Vec<String>,
    /// Toolbar action/browser action label, if declared.
    pub action_title: Option<String>,
    /// Declared content scripts, already validated.
    pub content_scripts: Vec<ContentScript>,
}

impl Manifest {
    /// Registers all declared content scripts for `extension`.
    ///
    /// # Errors
    /// Returns [`ExtensionError::DuplicateContentScript`] on an id collision.
    pub fn register_content_scripts(
        &self,
        extension: &ExtensionId,
        registry: &mut ContentScriptRegistry,
    ) -> Result<(), ExtensionError> {
        for script in &self.content_scripts {
            registry.register(extension.clone(), script.clone())?;
        }
        Ok(())
    }
}

/// Parses and validates a `manifest.json` document.
///
/// # Errors
/// Returns [`ExtensionError::InvalidManifest`] for malformed JSON, an
/// unsupported `manifest_version`, missing name/version, invalid permission or
/// host-permission types, or invalid `content_scripts` entries.
pub fn parse_manifest(json: &str) -> Result<Manifest, ExtensionError> {
    let root: Value = serde_json::from_str(json).map_err(|_| ExtensionError::InvalidManifest)?;
    let object = root.as_object().ok_or(ExtensionError::InvalidManifest)?;

    let manifest_version = object
        .get("manifest_version")
        .and_then(Value::as_u64)
        .and_then(|value| u8::try_from(value).ok())
        .filter(|version| matches!(version, 2 | 3))
        .ok_or(ExtensionError::InvalidManifest)?;
    let name = required_nonempty_string(object.get("name"))?;
    let version = required_nonempty_string(object.get("version"))?;

    let mut permissions = Vec::new();
    let mut host_permissions = Vec::new();
    if let Some(raw) = object.get("permissions") {
        let array = raw.as_array().ok_or(ExtensionError::InvalidManifest)?;
        for item in array {
            let text = item.as_str().ok_or(ExtensionError::InvalidManifest)?;
            if text.contains("://") || text == "<all_urls>" {
                let pattern =
                    MatchPattern::parse(text).map_err(|_| ExtensionError::InvalidManifest)?;
                host_permissions.push(pattern);
            } else {
                permissions.push(text.to_owned());
            }
        }
    }
    if let Some(raw) = object.get("host_permissions") {
        let array = raw.as_array().ok_or(ExtensionError::InvalidManifest)?;
        for item in array {
            let text = item.as_str().ok_or(ExtensionError::InvalidManifest)?;
            let pattern = MatchPattern::parse(text).map_err(|_| ExtensionError::InvalidManifest)?;
            host_permissions.push(pattern);
        }
    }

    let mut background_service_worker = None;
    let mut background_scripts = Vec::new();
    if let Some(background) = object.get("background") {
        let background = background
            .as_object()
            .ok_or(ExtensionError::InvalidManifest)?;
        if let Some(worker) = background.get("service_worker") {
            let worker = worker.as_str().ok_or(ExtensionError::InvalidManifest)?;
            if !worker.is_empty() {
                background_service_worker = Some(worker.to_owned());
            }
        }
        if let Some(scripts) = background.get("scripts") {
            let array = scripts.as_array().ok_or(ExtensionError::InvalidManifest)?;
            for script in array {
                let script = script.as_str().ok_or(ExtensionError::InvalidManifest)?;
                background_scripts.push(script.to_owned());
            }
        }
    }
    if manifest_version == 3 && !background_scripts.is_empty() {
        return Err(ExtensionError::InvalidManifest);
    }

    let action_title = object
        .get("action")
        .or_else(|| object.get("browser_action"))
        .and_then(Value::as_object)
        .and_then(|action| action.get("default_title"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let content_scripts = match object.get("content_scripts") {
        None => Vec::new(),
        Some(raw) => parse_content_scripts(raw)?,
    };

    Ok(Manifest {
        manifest_version,
        name,
        version,
        permissions,
        host_permissions,
        background_service_worker,
        background_scripts,
        action_title,
        content_scripts,
    })
}

fn required_nonempty_string(value: Option<&Value>) -> Result<String, ExtensionError> {
    let text = value
        .and_then(Value::as_str)
        .ok_or(ExtensionError::InvalidManifest)?;
    if text.trim().is_empty() || text.len() > 512 {
        return Err(ExtensionError::InvalidManifest);
    }
    Ok(text.to_owned())
}

fn parse_content_scripts(raw: &Value) -> Result<Vec<ContentScript>, ExtensionError> {
    let entries = raw.as_array().ok_or(ExtensionError::InvalidManifest)?;
    if entries.len() > 1024 {
        return Err(ExtensionError::InvalidManifest);
    }
    let mut scripts = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let object = entry.as_object().ok_or(ExtensionError::InvalidManifest)?;
        let matches = parse_patterns(object.get("matches"), true)?;
        let exclude_matches = parse_patterns(object.get("exclude_matches"), false)?;
        let js = parse_string_array(object.get("js"))?;
        let css = parse_string_array(object.get("css"))?;
        let run_at = match object.get("run_at") {
            None => RunAt::DocumentIdle,
            Some(value) => match value.as_str().ok_or(ExtensionError::InvalidManifest)? {
                "document_start" => RunAt::DocumentStart,
                "document_end" => RunAt::DocumentEnd,
                "document_idle" => RunAt::DocumentIdle,
                _ => return Err(ExtensionError::InvalidManifest),
            },
        };
        let all_frames = optional_bool(object.get("all_frames"))?;
        let match_about_blank = optional_bool(object.get("match_about_blank"))?;
        let id = match object.get("id") {
            None => format!("content_{index}"),
            Some(value) => value
                .as_str()
                .map(ToOwned::to_owned)
                .ok_or(ExtensionError::InvalidManifest)?,
        };
        let script = ContentScript {
            id,
            matches,
            exclude_matches,
            run_at,
            all_frames,
            match_about_blank,
            js,
            css,
        };
        script
            .validate()
            .map_err(|_| ExtensionError::InvalidManifest)?;
        scripts.push(script);
    }
    Ok(scripts)
}

fn parse_patterns(
    value: Option<&Value>,
    required: bool,
) -> Result<Vec<MatchPattern>, ExtensionError> {
    let Some(value) = value else {
        if required {
            return Err(ExtensionError::InvalidManifest);
        }
        return Ok(Vec::new());
    };
    let array = value.as_array().ok_or(ExtensionError::InvalidManifest)?;
    if array.len() > 4096 {
        return Err(ExtensionError::InvalidManifest);
    }
    let mut patterns = Vec::with_capacity(array.len());
    for item in array {
        let text = item.as_str().ok_or(ExtensionError::InvalidManifest)?;
        let pattern = MatchPattern::parse(text).map_err(|_| ExtensionError::InvalidManifest)?;
        patterns.push(pattern);
    }
    Ok(patterns)
}

fn parse_string_array(value: Option<&Value>) -> Result<Vec<String>, ExtensionError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let array = value.as_array().ok_or(ExtensionError::InvalidManifest)?;
    let mut out = Vec::with_capacity(array.len());
    for item in array {
        out.push(
            item.as_str()
                .ok_or(ExtensionError::InvalidManifest)?
                .to_owned(),
        );
    }
    Ok(out)
}

fn optional_bool(value: Option<&Value>) -> Result<bool, ExtensionError> {
    match value {
        None => Ok(false),
        Some(item) => item.as_bool().ok_or(ExtensionError::InvalidManifest),
    }
}

#[cfg(test)]
mod tests {
    use super::parse_manifest;
    use crate::{ContentScriptRegistry, ExtensionError, ExtensionId, RunAt};

    #[test]
    fn mv3_manifest_parses_and_registers_content_scripts() -> Result<(), String> {
        let manifest = parse_manifest(
            r#"{
                "manifest_version": 3,
                "name": "Blocker",
                "version": "1.2.3",
                "permissions": ["storage", "declarativeNetRequest", "https://cdn.example/*"],
                "host_permissions": ["*://*.example.com/*"],
                "background": {"service_worker": "sw.js"},
                "action": {"default_title": "Blocker"},
                "content_scripts": [{
                    "matches": ["https://example.com/*"],
                    "exclude_matches": ["https://example.com/admin/*"],
                    "js": ["content.js"],
                    "css": ["content.css"],
                    "run_at": "document_start",
                    "all_frames": true,
                    "match_about_blank": true
                }]
            }"#,
        )
        .map_err(|e| e.to_string())?;
        assert_eq!(manifest.manifest_version, 3);
        assert_eq!(manifest.name, "Blocker");
        assert_eq!(manifest.host_permissions.len(), 2);
        assert_eq!(
            manifest.permissions,
            vec!["storage", "declarativeNetRequest"]
        );
        assert_eq!(manifest.background_service_worker.as_deref(), Some("sw.js"));
        assert_eq!(manifest.action_title.as_deref(), Some("Blocker"));
        assert_eq!(manifest.content_scripts.len(), 1);
        assert_eq!(manifest.content_scripts[0].run_at, RunAt::DocumentStart);
        assert!(manifest.content_scripts[0].all_frames);

        let mut registry = ContentScriptRegistry::new();
        let ext = ExtensionId::new("ext_manifest").map_err(|e| e.to_string())?;
        manifest
            .register_content_scripts(&ext, &mut registry)
            .map_err(|e| e.to_string())?;
        assert_eq!(
            registry
                .plan("https://example.com/page", false, false)
                .len(),
            1
        );
        assert_eq!(
            registry.plan("https://example.com/admin/page", true, false),
            Vec::new()
        );
        Ok(())
    }

    #[test]
    fn invalid_manifests_and_mv2_scripts_are_validated() {
        let cases = [
            "not json",
            "[]",
            r#"{"manifest_version":1,"name":"x","version":"1"}"#,
            r#"{"manifest_version":3,"name":"","version":"1"}"#,
            r#"{"manifest_version":3,"name":"x","version":"1","permissions":"storage"}"#,
            r#"{"manifest_version":3,"name":"x","version":"1","host_permissions":["chrome://x/*"]}"#,
            r#"{"manifest_version":3,"name":"x","version":"1","background":{"scripts":["a.js"]}}"#,
            r#"{"manifest_version":3,"name":"x","version":"1","content_scripts":[{"matches":["*://*/*"],"js":[]}]}"#,
            r#"{"manifest_version":3,"name":"x","version":"1","content_scripts":[{"matches":["bad"],"js":["a.js"]}]}"#,
            r#"{"manifest_version":3,"name":"x","version":"1","content_scripts":[{"matches":["*://*/*"],"js":["a.js"],"run_at":"whenever"}]}"#,
        ];
        for json in cases {
            assert_eq!(
                parse_manifest(json),
                Err(ExtensionError::InvalidManifest),
                "accepted {json}"
            );
        }
        let mv2 = parse_manifest(
            r#"{"manifest_version":2,"name":"legacy","version":"0.1","permissions":["webRequest","webRequestBlocking","<all_urls>"]}"#,
        );
        assert!(mv2.is_ok_and(|m| m.host_permissions.len() == 1));
        let mv2 = parse_manifest(
            r#"{"manifest_version":2,"name":"legacy","version":"0.1","background":{"scripts":["bg.js"]},"permissions":["webRequest","webRequestBlocking","*://*/*"]}"#,
        );
        assert!(mv2.is_ok_and(|m| m.background_scripts == vec!["bg.js"]));
    }
}
