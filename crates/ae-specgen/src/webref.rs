//! Multi-file W3C `webref` `WebIDL` corpus ingestion and `[Exposed=Window]` coverage checks.
//!
//! Spec: Aux Engine SPEC §7 (spec-driven codegen), WHATWG Web IDL §3.2–§3.4, §3.10.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::emit::SpecGenError;
use crate::sha256::sha256_hex;
use crate::webidl::{
    ExtendedAttribute, IdlDocument, IdlInterface, IdlInterfaceMember, exposed_targets,
    merge_idl_documents, parse_webidl,
};

/// Upstream files shipped inside `webref/ed/idl/` that are not valid `WebIDL`:
/// `DOM-Style.idl` is OMG CORBA IDL (DOM Level 2 Style), and `svg-paths.idl` is
/// an abandoned draft missing `attribute` keywords and a trailing semicolon.
pub const LEGACY_NON_WEBIDL_FILES: &[&str] = &["DOM-Style.idl", "svg-paths.idl"];

/// Loaded and merged `webref/ed/idl/` corpus with deterministic provenance.
#[derive(Debug, Clone)]
pub struct WebRefCorpus {
    /// Merged document across all parsed `WebIDL` files.
    pub document: IdlDocument,
    /// SHA-256 over sorted `<filename>\t<file_sha256>` entries.
    pub corpus_sha256: String,
    /// Sorted list of parsed `.idl` filenames.
    pub parsed_files: Vec<String>,
    /// Sorted list of explicitly skipped legacy non-WebIDL filenames.
    pub skipped_files: Vec<String>,
    /// Source filename where each interface's non-partial declaration lives.
    pub interface_sources: BTreeMap<String, String>,
    /// Source filename where each namespace's non-partial declaration lives.
    pub namespace_sources: BTreeMap<String, String>,
    /// Source filename(s) contributing members to each interface (base + partials).
    pub interface_files: BTreeMap<String, BTreeSet<String>>,
}

impl WebRefCorpus {
    /// Returns every non-mixin interface exposed on `Window` (explicitly via
    /// `[Exposed=Window]`, `[Exposed=(..., Window, ...)]`, `[Exposed=*]`, or
    /// omitted `[Exposed]` per Web IDL §3.10).
    #[must_use]
    pub fn window_exposed_interfaces(&self) -> Vec<&IdlInterface> {
        self.document
            .interfaces
            .values()
            .filter(|iface| !iface.is_partial && is_window_exposed(&iface.ext_attrs))
            .collect()
    }

    /// Returns flattened members for `interface_name`, including all members
    /// contributed by `interface_name includes Mixin;` statements.
    #[must_use]
    pub fn flattened_members<'a>(
        &'a self,
        interface_name: &str,
    ) -> Vec<(Option<&'a str>, &'a IdlInterfaceMember)> {
        let mut out = Vec::new();
        let Some(iface) = self.document.interfaces.get(interface_name) else {
            return out;
        };
        for member in &iface.members {
            out.push((None, member));
        }
        let mut mixins: Vec<&str> = self
            .document
            .includes
            .iter()
            .filter(|inc| inc.target == interface_name)
            .map(|inc| inc.mixin.as_str())
            .collect();
        mixins.sort_unstable();
        mixins.dedup();
        for mixin_name in mixins {
            if let Some(mixin) = self.document.mixins.get(mixin_name) {
                for member in &mixin.members {
                    out.push((Some(mixin_name), member));
                }
            }
        }
        out
    }

    /// Returns sorted `[LegacyWindowAlias=...]` identifiers declared on `iface`.
    #[must_use]
    pub fn legacy_window_aliases(iface: &IdlInterface) -> Vec<String> {
        let mut aliases = Vec::new();
        for attr in &iface.ext_attrs {
            match attr {
                ExtendedAttribute::Ident { name, value } if name == "LegacyWindowAlias" => {
                    aliases.push(value.clone());
                }
                ExtendedAttribute::IdentList { name, values } if name == "LegacyWindowAlias" => {
                    aliases.extend(values.iter().cloned());
                }
                _ => {}
            }
        }
        aliases.sort();
        aliases.dedup();
        aliases
    }
}

/// Whether `ext_attrs` exposes a definition on `Window`.
#[must_use]
pub fn is_window_exposed(ext_attrs: &[ExtendedAttribute]) -> bool {
    let targets = exposed_targets(ext_attrs);
    targets.is_empty()
        || targets
            .iter()
            .any(|target| target == "Window" || target == "*")
}

/// Whether `ext_attrs` declares `[LegacyNoInterfaceObject]`.
#[must_use]
pub fn is_no_interface_object(ext_attrs: &[ExtendedAttribute]) -> bool {
    ext_attrs.iter().any(
        |attr| matches!(attr, ExtendedAttribute::NoArgs(name) if name == "LegacyNoInterfaceObject"),
    )
}

/// Loads and parses every `.idl` file in `idl_dir` (e.g. `webref/ed/idl`).
///
/// Fails closed if `idl_dir` is unreadable, empty, or contains any `WebIDL` syntax
/// error outside [`LEGACY_NON_WEBIDL_FILES`].
///
/// # Errors
/// Returns [`SpecGenError`] on I/O or `WebIDL` parse errors.
pub fn load_webref_idl_dir(idl_dir: &Path) -> Result<WebRefCorpus, SpecGenError> {
    let entries = fs::read_dir(idl_dir)
        .map_err(|err| SpecGenError::Io(format!("read {}: {err}", idl_dir.display())))?;
    let mut filenames = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| {
            SpecGenError::Io(format!("read entry in {}: {err}", idl_dir.display()))
        })?;
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("idl") {
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| SpecGenError::Io("non-UTF-8 IDL filename".to_owned()))?;
            filenames.push(name);
        }
    }
    filenames.sort();
    if filenames.is_empty() {
        return Err(SpecGenError::Schema(format!(
            "no .idl files found in {}",
            idl_dir.display()
        )));
    }

    let mut document = IdlDocument::default();
    let mut parsed_files = Vec::new();
    let mut skipped_files = Vec::new();
    let mut interface_sources = BTreeMap::new();
    let mut namespace_sources = BTreeMap::new();
    let mut interface_files: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut digest_lines = Vec::new();

    for name in filenames {
        if LEGACY_NON_WEBIDL_FILES.contains(&name.as_str()) {
            skipped_files.push(name);
            continue;
        }
        let path = idl_dir.join(&name);
        let source = fs::read_to_string(&path)
            .map_err(|err| SpecGenError::Io(format!("read {}: {err}", path.display())))?;
        let file_hash = sha256_hex(source.as_bytes());
        digest_lines.push(format!("{name}\t{file_hash}"));
        let parsed = parse_webidl(&source).map_err(|err| {
            SpecGenError::WebIdl(crate::webidl::WebIdlError {
                line: err.line,
                message: format!("{name}: {}", err.message),
            })
        })?;
        for (iface_name, iface) in &parsed.interfaces {
            interface_files
                .entry(iface_name.clone())
                .or_default()
                .insert(name.clone());
            if !iface.is_partial {
                interface_sources
                    .entry(iface_name.clone())
                    .or_insert_with(|| name.clone());
            }
        }
        for (ns_name, ns) in &parsed.namespaces {
            if !ns.is_partial {
                namespace_sources
                    .entry(ns_name.clone())
                    .or_insert_with(|| name.clone());
            }
        }
        merge_idl_documents(&mut document, parsed);
        parsed_files.push(name);
    }

    let corpus_sha256 = sha256_hex(digest_lines.join("\n").as_bytes());
    Ok(WebRefCorpus {
        document,
        corpus_sha256,
        parsed_files,
        skipped_files,
        interface_sources,
        namespace_sources,
        interface_files,
    })
}
