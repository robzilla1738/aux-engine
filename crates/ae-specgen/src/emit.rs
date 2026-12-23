//! Deterministic Rust source code emitters for HTML, CSS, `WebIDL`, and AAM spec tables.
//!
//! Spec: Aux Engine SPEC §7 (Spec-Driven Codegen).

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use ae_base::AtomTable;

use crate::json::{JsonError, JsonValue, parse_json, to_json_string_pretty};
use crate::sha256::sha256_hex;
use crate::webidl::{
    IdlInterfaceMember, WebIdlError, domjit_descriptor, exposed_targets, has_ce_reactions,
    has_legacy_unforgeable, has_same_object, parse_webidl,
};

/// Embedded canonical HTML5 element and character reference snapshot.
pub const EMBEDDED_HTML_SPEC: &str = include_str!("../specs/html-elements.json");
/// Embedded canonical W3C CSS property metadata snapshot.
pub const EMBEDDED_CSS_SPEC: &str = include_str!("../specs/css-properties.json");
/// Embedded canonical WHATWG core DOM `WebIDL` snapshot.
pub const EMBEDDED_WEBIDL_SPEC: &str = include_str!("../specs/core-dom.webidl");
/// Embedded canonical W3C HTML-AAM and Core-AAM mapping snapshot.
pub const EMBEDDED_AAM_SPEC: &str = include_str!("../specs/aam-mappings.json");

/// Single deterministically generated Rust source file with SHA-256 provenance digests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    /// Target output filename (for example `"html_tables.rs"`).
    pub filename: String,
    /// Authoritative specification citation embedded in the file header.
    pub spec_citation: String,
    /// Hex SHA-256 digest of the canonical input snapshot.
    pub input_sha256: String,
    /// Hex SHA-256 digest of the generated Rust source text.
    pub output_sha256: String,
    /// Generated valid Rust source code.
    pub source: String,
}

/// Errors produced during spec ingestion, validation, or Rust code emission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecGenError {
    /// JSON snapshot parse failure.
    Json(JsonError),
    /// `WebIDL` snapshot parse failure.
    WebIdl(WebIdlError),
    /// Snapshot schema mismatch or missing required field.
    Schema(String),
    /// Filesystem I/O failure.
    Io(String),
}

impl fmt::Display for SpecGenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(err) => write!(f, "spec JSON error: {err}"),
            Self::WebIdl(err) => write!(f, "spec WebIDL error: {err}"),
            Self::Schema(msg) => write!(f, "spec schema error: {msg}"),
            Self::Io(msg) => write!(f, "spec I/O error: {msg}"),
        }
    }
}

impl std::error::Error for SpecGenError {}

impl From<JsonError> for SpecGenError {
    fn from(err: JsonError) -> Self {
        Self::Json(err)
    }
}

impl From<WebIdlError> for SpecGenError {
    fn from(err: WebIdlError) -> Self {
        Self::WebIdl(err)
    }
}

/// Emits deterministic Rust tables for HTML5 element categories and named character references.
///
/// Spec: WHATWG HTML Living Standard §4, §13.1.2, §13.2.4.2, §13.5.
///
/// # Errors
/// Returns [`SpecGenError`] if the JSON snapshot is malformed or missing required keys.
pub fn emit_html_tables(spec_json: &str) -> Result<GeneratedFile, SpecGenError> {
    let root = parse_json(spec_json)?;
    let spec_citation = req_str(&root, "spec", "html root")?.to_owned();
    let elements = req_obj(&root, "elements", "html root")?;
    let entities = req_obj(&root, "entities", "html root")?;
    let input_sha256 = sha256_hex(spec_json.as_bytes());

    let mut atoms = AtomTable::new();
    let mut src = String::with_capacity(16 * 1024);
    write_header(&mut src, &spec_citation, &input_sha256);

    src.push_str(
        "/// Spec: WHATWG HTML Living Standard §4, §13.1.2, §13.2.4.2.\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq)]\n\
         pub struct HtmlElementSpec {\n\
             pub tag: &'static str,\n\
             pub interface: &'static str,\n\
             pub category: &'static str,\n\
             pub is_void: bool,\n\
             pub is_raw_text: bool,\n\
             pub is_rcdata: bool,\n\
             pub is_formatting: bool,\n\
             pub is_special: bool,\n\
         }\n\n\
         /// Spec: WHATWG HTML Living Standard §13.5 (Named character references).\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq)]\n\
         pub struct HtmlEntitySpec {\n\
             pub name: &'static str,\n\
             pub codepoints: &'static [u32],\n\
             pub semicolon_required: bool,\n\
         }\n\n\
         /// Deterministically sorted HTML5 element metadata table.\n\
         /// Spec: WHATWG HTML Living Standard §4, §13.1.2.\n\
         pub const HTML_ELEMENTS: &[HtmlElementSpec] = &[\n",
    );

    for (tag, entry) in elements {
        let _ = atoms
            .intern(tag)
            .map_err(|err| SpecGenError::Schema(err.to_string()))?;
        let interface = req_str(entry, "interface", tag)?;
        let category = req_str(entry, "category", tag)?;
        let is_void = req_bool(entry, "void", tag)?;
        let is_raw_text = req_bool(entry, "raw_text", tag)?;
        let is_rcdata = req_bool(entry, "rcdata", tag)?;
        let is_formatting = req_bool(entry, "formatting", tag)?;
        let is_special = req_bool(entry, "special", tag)?;
        let _ = writeln!(
            src,
            "    HtmlElementSpec {{ tag: {tag:?}, interface: {interface:?}, category: {category:?}, is_void: {is_void}, is_raw_text: {is_raw_text}, is_rcdata: {is_rcdata}, is_formatting: {is_formatting}, is_special: {is_special} }},"
        );
    }
    src.push_str("];\n\n");

    src.push_str(
        "/// Deterministically sorted HTML5 named character reference table.\n\
         /// Spec: WHATWG HTML Living Standard §13.5.\n\
         pub const HTML_ENTITIES: &[HtmlEntitySpec] = &[\n",
    );
    for (name, entry) in entities {
        let codepoints_val = entry
            .get("codepoints")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| SpecGenError::Schema(format!("entity '{name}' missing codepoints")))?;
        let mut cps = Vec::with_capacity(codepoints_val.len());
        for cp in codepoints_val {
            let num = cp
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| {
                    SpecGenError::Schema(format!("entity '{name}' invalid codepoint"))
                })?;
            cps.push(format!("0x{num:04X}"));
        }
        let semicolon_required = req_bool(entry, "semicolon_required", name)?;
        let _ = writeln!(
            src,
            "    HtmlEntitySpec {{ name: {name:?}, codepoints: &[{}], semicolon_required: {semicolon_required} }},",
            cps.join(", ")
        );
    }
    src.push_str(
        "];\n\n\
         /// Binary-searches [`HTML_ELEMENTS`] by lowercase ASCII tag name.\n\
         #[must_use]\n\
         pub fn lookup_html_element(tag: &str) -> Option<&'static HtmlElementSpec> {\n\
             HTML_ELEMENTS.binary_search_by_key(&tag, |e| e.tag).ok().map(|idx| &HTML_ELEMENTS[idx])\n\
         }\n\n\
         /// Binary-searches [`HTML_ENTITIES`] by character reference token (including leading `&`).\n\
         #[must_use]\n\
         pub fn lookup_html_entity(name: &str) -> Option<&'static HtmlEntitySpec> {\n\
             HTML_ENTITIES.binary_search_by_key(&name, |e| e.name).ok().map(|idx| &HTML_ENTITIES[idx])\n\
         }\n",
    );

    Ok(finish_file(
        "html_tables.rs",
        spec_citation,
        input_sha256,
        src,
    ))
}

/// Emits deterministic Rust tables for CSS property metadata and initial values.
///
/// Spec: W3C `webref` CSS Properties & Values Snapshot.
///
/// # Errors
/// Returns [`SpecGenError`] if the JSON snapshot is malformed or missing required keys.
pub fn emit_css_tables(spec_json: &str) -> Result<GeneratedFile, SpecGenError> {
    let root = parse_json(spec_json)?;
    let spec_citation = req_str(&root, "spec", "css root")?.to_owned();
    let properties = req_obj(&root, "properties", "css root")?;
    let input_sha256 = sha256_hex(spec_json.as_bytes());

    let mut atoms = AtomTable::new();
    let mut src = String::with_capacity(16 * 1024);
    write_header(&mut src, &spec_citation, &input_sha256);

    src.push_str(
        "/// Spec: W3C CSS Cascading and Inheritance Level 5 / `webref` CSS property definitions.\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq)]\n\
         pub struct CssPropertySpec {\n\
             pub name: &'static str,\n\
             pub initial: &'static str,\n\
             pub inherited: bool,\n\
             pub animation_type: &'static str,\n\
             pub syntax: &'static str,\n\
             pub spec: &'static str,\n\
         }\n\n\
         /// Deterministically sorted CSS property metadata table.\n\
         /// Spec: W3C `webref` CSS property definitions.\n\
         pub const CSS_PROPERTIES: &[CssPropertySpec] = &[\n",
    );

    for (name, entry) in properties {
        let _ = atoms
            .intern(name)
            .map_err(|err| SpecGenError::Schema(err.to_string()))?;
        let initial = req_str(entry, "initial", name)?;
        let inherited = req_bool(entry, "inherited", name)?;
        let animation_type = req_str(entry, "animation_type", name)?;
        let syntax = req_str(entry, "syntax", name)?;
        let spec = req_str(entry, "spec", name)?;
        let _ = writeln!(
            src,
            "    CssPropertySpec {{ name: {name:?}, initial: {initial:?}, inherited: {inherited}, animation_type: {animation_type:?}, syntax: {syntax:?}, spec: {spec:?} }},"
        );
    }
    src.push_str(
        "];\n\n\
         /// Binary-searches [`CSS_PROPERTIES`] by canonical lowercase property name.\n\
         #[must_use]\n\
         pub fn lookup_css_property(name: &str) -> Option<&'static CssPropertySpec> {\n\
             CSS_PROPERTIES.binary_search_by_key(&name, |p| p.name).ok().map(|idx| &CSS_PROPERTIES[idx])\n\
         }\n",
    );

    Ok(finish_file(
        "css_tables.rs",
        spec_citation,
        input_sha256,
        src,
    ))
}

/// Emits deterministic Rust `WebIDL` interface, member, enum, dictionary, and `DOMJIT` tables.
///
/// Spec: WHATWG Web IDL Standard §2–§3 & Aux Engine SPEC §9, §14 (`DOMJIT`).
///
/// # Errors
/// Returns [`SpecGenError`] if `WebIDL` parsing fails.
pub fn emit_webidl_bindings(idl_source: &str) -> Result<GeneratedFile, SpecGenError> {
    let doc = parse_webidl(idl_source)?;
    let spec_citation =
        "WHATWG Web IDL Standard §2–§3 & Aux Engine DOMJIT Metadata (SPEC §9, §14)".to_owned();
    let input_sha256 = sha256_hex(idl_source.as_bytes());

    let mut mixin_by_target: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for inc in &doc.includes {
        mixin_by_target
            .entry(inc.target.clone())
            .or_default()
            .push(inc.mixin.clone());
    }
    for mixins in mixin_by_target.values_mut() {
        mixins.sort();
        mixins.dedup();
    }

    let mut flat_members: BTreeMap<(String, String, String), MemberRow> = BTreeMap::new();
    for (iface_name, iface) in &doc.interfaces {
        collect_members(iface_name, &iface.members, &mut flat_members);
        if let Some(mixins) = mixin_by_target.get(iface_name) {
            for mixin_name in mixins {
                if let Some(mixin) = doc.mixins.get(mixin_name) {
                    collect_members(iface_name, &mixin.members, &mut flat_members);
                }
            }
        }
    }

    let mut src = String::with_capacity(20 * 1024);
    write_header(&mut src, &spec_citation, &input_sha256);
    src.push_str(WEBIDL_STRUCT_PREAMBLE);
    write_webidl_tables(&mut src, &doc, &mixin_by_target, &flat_members);
    src.push_str(WEBIDL_LOOKUP_FOOTER);

    Ok(finish_file(
        "webidl_bindings.rs",
        spec_citation,
        input_sha256,
        src,
    ))
}

const WEBIDL_STRUCT_PREAMBLE: &str = "\
/// Spec: WHATWG Web IDL §3.2 (Interfaces).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebIdlInterfaceSpec {
    pub name: &'static str,
    pub inherits: Option<&'static str>,
    pub exposed: &'static [&'static str],
    pub mixins: &'static [&'static str],
}

/// Spec: WHATWG Web IDL §3.2 & Aux Engine SPEC §9, §14 (`DOMJIT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebIdlMemberSpec {
    pub interface: &'static str,
    pub name: &'static str,
    pub kind: &'static str,
    pub idl_type: &'static str,
    pub signature: &'static str,
    pub readonly: bool,
    pub ce_reactions: bool,
    pub same_object: bool,
    pub legacy_unforgeable: bool,
    pub domjit_flags: &'static [&'static str],
}

/// Spec: WHATWG Web IDL §3.6 (Enumerations).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebIdlEnumSpec {
    pub name: &'static str,
    pub values: &'static [&'static str],
}

/// Spec: WHATWG Web IDL §3.5 (Dictionaries).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebIdlDictionarySpec {
    pub name: &'static str,
    pub inherits: Option<&'static str>,
    pub field_count: usize,
}

";

const WEBIDL_LOOKUP_FOOTER: &str = "\
/// Binary-searches [`WEBIDL_INTERFACES`] by interface name.
#[must_use]
pub fn lookup_webidl_interface(name: &str) -> Option<&'static WebIdlInterfaceSpec> {
    WEBIDL_INTERFACES.binary_search_by_key(&name, |i| i.name).ok().map(|idx| &WEBIDL_INTERFACES[idx])
}

/// Binary-searches [`WEBIDL_MEMBERS`] by `(interface, member_name)`.
#[must_use]
pub fn lookup_webidl_member(interface: &str, name: &str) -> Option<&'static WebIdlMemberSpec> {
    WEBIDL_MEMBERS.iter().find(|m| m.interface == interface && m.name == name)
}
";

fn write_webidl_tables(
    src: &mut String,
    doc: &crate::webidl::IdlDocument,
    mixin_by_target: &BTreeMap<String, Vec<String>>,
    flat_members: &BTreeMap<(String, String, String), MemberRow>,
) {
    src.push_str(
        "/// Deterministically sorted `WebIDL` interface registry.\n\
         pub const WEBIDL_INTERFACES: &[WebIdlInterfaceSpec] = &[\n",
    );
    for (name, iface) in &doc.interfaces {
        let exposed = exposed_targets(&iface.ext_attrs);
        let mixins = mixin_by_target.get(name).cloned().unwrap_or_default();
        let _ = writeln!(
            src,
            "    WebIdlInterfaceSpec {{ name: {name:?}, inherits: {:?}, exposed: &{exposed:?}, mixins: &{mixins:?} }},",
            iface.inherits.as_deref()
        );
    }

    src.push_str(
        "];\n\n/// Deterministically sorted `WebIDL` member & `DOMJIT` table.\n\
         pub const WEBIDL_MEMBERS: &[WebIdlMemberSpec] = &[\n",
    );
    for ((iface, member_name, signature), row) in flat_members {
        let _ = writeln!(
            src,
            "    WebIdlMemberSpec {{ interface: {iface:?}, name: {member_name:?}, kind: {:?}, idl_type: {:?}, signature: {signature:?}, readonly: {}, ce_reactions: {}, same_object: {}, legacy_unforgeable: {}, domjit_flags: &{:?} }},",
            row.kind,
            row.idl_type,
            row.has_flag(MEMBER_READONLY),
            row.has_flag(MEMBER_CE_REACTIONS),
            row.has_flag(MEMBER_SAME_OBJECT),
            row.has_flag(MEMBER_LEGACY_UNFORGEABLE),
            row.domjit_flags
        );
    }

    src.push_str(
        "];\n\n/// Deterministically sorted `WebIDL` enumerations.\n\
         pub const WEBIDL_ENUMS: &[WebIdlEnumSpec] = &[\n",
    );
    for (name, en) in &doc.enums {
        let _ = writeln!(
            src,
            "    WebIdlEnumSpec {{ name: {name:?}, values: &{:?} }},",
            en.values
        );
    }

    src.push_str(
        "];\n\n/// Deterministically sorted `WebIDL` dictionaries.\n\
         pub const WEBIDL_DICTIONARIES: &[WebIdlDictionarySpec] = &[\n",
    );
    for (name, dict) in &doc.dictionaries {
        let _ = writeln!(
            src,
            "    WebIdlDictionarySpec {{ name: {name:?}, inherits: {:?}, field_count: {} }},",
            dict.inherits.as_deref(),
            dict.members.len()
        );
    }
    src.push_str("];\n\n");
}

/// Emits deterministic Rust tables for HTML-AAM and Core-AAM accessibility role mappings.
///
/// Spec: W3C HTML-AAM 1.0 & Core-AAM 1.2.
///
/// # Errors
/// Returns [`SpecGenError`] if the JSON snapshot is malformed or missing required keys.
pub fn emit_aam_tables(spec_json: &str) -> Result<GeneratedFile, SpecGenError> {
    let root = parse_json(spec_json)?;
    let spec_citation = req_str(&root, "spec", "aam root")?.to_owned();
    let html_aam = req_obj(&root, "html_aam", "aam root")?;
    let core_aam = req_obj(&root, "core_aam", "aam root")?;
    let input_sha256 = sha256_hex(spec_json.as_bytes());

    let mut src = String::with_capacity(12 * 1024);
    write_header(&mut src, &spec_citation, &input_sha256);

    src.push_str(
        "/// Spec: W3C HTML-AAM 1.0 §3.4 (HTML Element Role Mappings).\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq)]\n\
         pub struct HtmlAamMapping {\n\
             pub tag: &'static str,\n\
             pub role: &'static str,\n\
             pub condition: &'static str,\n\
             pub name_from: &'static str,\n\
             pub focusable: bool,\n\
             pub section: &'static str,\n\
         }\n\n\
         /// Spec: W3C Core-AAM 1.2 §5.4 (Role Mapping Table for `NSAccessibility` & `AT-SPI`).\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq)]\n\
         pub struct CoreAamRoleMapping {\n\
             pub role: &'static str,\n\
             pub superclass: &'static str,\n\
             pub macos_role: &'static str,\n\
             pub macos_subrole: &'static str,\n\
             pub atspi_role: &'static str,\n\
         }\n\n\
         /// Deterministically sorted HTML-AAM element-to-role mapping table.\n\
         pub const HTML_AAM_MAPPINGS: &[HtmlAamMapping] = &[\n",
    );

    for (tag, entry) in html_aam {
        let role = req_str(entry, "role", tag)?;
        let condition = req_str(entry, "condition", tag)?;
        let name_from = req_str(entry, "name_from", tag)?;
        let focusable = req_bool(entry, "focusable", tag)?;
        let section = req_str(entry, "section", tag)?;
        let _ = writeln!(
            src,
            "    HtmlAamMapping {{ tag: {tag:?}, role: {role:?}, condition: {condition:?}, name_from: {name_from:?}, focusable: {focusable}, section: {section:?} }},"
        );
    }

    src.push_str("];\n\n/// Deterministically sorted Core-AAM native platform role mapping table.\npub const CORE_AAM_ROLES: &[CoreAamRoleMapping] = &[\n");

    for (role, entry) in core_aam {
        let superclass = req_str(entry, "superclass", role)?;
        let macos_role = req_str(entry, "macos_role", role)?;
        let macos_subrole = req_str(entry, "macos_subrole", role)?;
        let atspi_role = req_str(entry, "atspi_role", role)?;
        let _ = writeln!(
            src,
            "    CoreAamRoleMapping {{ role: {role:?}, superclass: {superclass:?}, macos_role: {macos_role:?}, macos_subrole: {macos_subrole:?}, atspi_role: {atspi_role:?} }},"
        );
    }

    src.push_str(
        "];\n\n\
         /// Binary-searches [`HTML_AAM_MAPPINGS`] by HTML tag name.\n\
         #[must_use]\n\
         pub fn lookup_html_aam(tag: &str) -> Option<&'static HtmlAamMapping> {\n\
             HTML_AAM_MAPPINGS.binary_search_by_key(&tag, |m| m.tag).ok().map(|idx| &HTML_AAM_MAPPINGS[idx])\n\
         }\n\n\
         /// Binary-searches [`CORE_AAM_ROLES`] by ARIA role name.\n\
         #[must_use]\n\
         pub fn lookup_core_aam(role: &str) -> Option<&'static CoreAamRoleMapping> {\n\
             CORE_AAM_ROLES.binary_search_by_key(&role, |m| m.role).ok().map(|idx| &CORE_AAM_ROLES[idx])\n\
         }\n",
    );

    Ok(finish_file(
        "aam_tables.rs",
        spec_citation,
        input_sha256,
        src,
    ))
}

/// Generates all four canonical spec tables from the embedded pinned snapshots.
///
/// # Errors
/// Returns [`SpecGenError`] if any embedded spec snapshot fails parsing or validation.
pub fn generate_embedded_all() -> Result<BTreeMap<String, GeneratedFile>, SpecGenError> {
    generate_from_sources(
        EMBEDDED_HTML_SPEC,
        EMBEDDED_CSS_SPEC,
        EMBEDDED_WEBIDL_SPEC,
        EMBEDDED_AAM_SPEC,
    )
}

/// Generates all four canonical spec tables from snapshot files in `specs_dir`.
///
/// Expected filenames: `html-elements.json`, `css-properties.json`, `core-dom.webidl`,
/// and `aam-mappings.json`.
///
/// # Errors
/// Returns [`SpecGenError`] if any file cannot be read or fails parsing/validation.
pub fn generate_all_from_dir(
    specs_dir: &Path,
) -> Result<BTreeMap<String, GeneratedFile>, SpecGenError> {
    let html = read_spec_file(&specs_dir.join("html-elements.json"))?;
    let css = read_spec_file(&specs_dir.join("css-properties.json"))?;
    let webidl = read_spec_file(&specs_dir.join("core-dom.webidl"))?;
    let aam = read_spec_file(&specs_dir.join("aam-mappings.json"))?;
    generate_from_sources(&html, &css, &webidl, &aam)
}

/// Emits a deterministic JSON manifest recording SHA-256 digests of every generated artifact.
#[must_use]
pub fn emit_manifest_json(files: &BTreeMap<String, GeneratedFile>) -> String {
    let mut entries = BTreeMap::new();
    for (filename, file) in files {
        let mut obj = BTreeMap::new();
        obj.insert(
            "spec".to_owned(),
            JsonValue::String(file.spec_citation.clone()),
        );
        obj.insert(
            "input_sha256".to_owned(),
            JsonValue::String(file.input_sha256.clone()),
        );
        obj.insert(
            "output_sha256".to_owned(),
            JsonValue::String(file.output_sha256.clone()),
        );
        entries.insert(filename.clone(), JsonValue::Object(obj));
    }
    let mut root = BTreeMap::new();
    root.insert(
        "generator".to_owned(),
        JsonValue::String("ae-specgen".to_owned()),
    );
    root.insert("files".to_owned(), JsonValue::Object(entries));
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

const MEMBER_READONLY: u8 = 1 << 0;
const MEMBER_CE_REACTIONS: u8 = 1 << 1;
const MEMBER_SAME_OBJECT: u8 = 1 << 2;
const MEMBER_LEGACY_UNFORGEABLE: u8 = 1 << 3;

struct MemberRow {
    kind: &'static str,
    idl_type: String,
    flags: u8,
    domjit_flags: Vec<String>,
}

impl MemberRow {
    const fn has_flag(&self, bit: u8) -> bool {
        (self.flags & bit) != 0
    }
}

fn collect_members(
    iface_name: &str,
    members: &[IdlInterfaceMember],
    out: &mut BTreeMap<(String, String, String), MemberRow>,
) {
    for member in members {
        match member {
            IdlInterfaceMember::Const {
                name,
                idl_type,
                ext_attrs,
                ..
            } => {
                out.insert(
                    (iface_name.to_owned(), name.clone(), String::new()),
                    build_member_row("const", idl_type, true, ext_attrs),
                );
            }
            IdlInterfaceMember::Attribute {
                name,
                idl_type,
                readonly,
                ext_attrs,
                ..
            } => {
                out.insert(
                    (iface_name.to_owned(), name.clone(), String::new()),
                    build_member_row("attribute", idl_type, *readonly, ext_attrs),
                );
            }
            IdlInterfaceMember::Operation {
                name,
                return_type,
                arguments,
                ext_attrs,
                ..
            } if !name.is_empty() => {
                out.insert(
                    (
                        iface_name.to_owned(),
                        name.clone(),
                        operation_signature(arguments),
                    ),
                    build_member_row("operation", return_type, false, ext_attrs),
                );
            }
            IdlInterfaceMember::Constructor {
                arguments,
                ext_attrs,
                ..
            } => {
                out.insert(
                    (
                        iface_name.to_owned(),
                        "constructor".to_owned(),
                        operation_signature(arguments),
                    ),
                    build_member_row("constructor", iface_name, false, ext_attrs),
                );
            }
            IdlInterfaceMember::Iterable { .. }
            | IdlInterfaceMember::AsyncIterable { .. }
            | IdlInterfaceMember::Maplike { .. }
            | IdlInterfaceMember::Setlike { .. } => {
                collect_iteration_member(iface_name, member, out);
            }
            IdlInterfaceMember::Operation { .. } => {}
        }
    }
}

/// The iterable/async-iterable/maplike/setlike rows of [`collect_members`].
fn collect_iteration_member(
    iface_name: &str,
    member: &IdlInterfaceMember,
    out: &mut BTreeMap<(String, String, String), MemberRow>,
) {
    match member {
        IdlInterfaceMember::Iterable {
            key_type,
            value_type,
            ext_attrs,
        } => {
            let name = if key_type.is_some() {
                "pair-iterable"
            } else {
                "iterable"
            }
            .to_owned();
            let idl_type = key_type
                .as_ref()
                .map_or_else(|| value_type.clone(), |key| format!("{key}, {value_type}"));
            out.insert(
                (iface_name.to_owned(), name, idl_type.clone()),
                build_member_row("iterable", &idl_type, false, ext_attrs),
            );
        }
        IdlInterfaceMember::AsyncIterable {
            key_type,
            value_type,
            ext_attrs,
            ..
        } => {
            let idl_type = key_type
                .as_ref()
                .map_or_else(|| value_type.clone(), |key| format!("{key}, {value_type}"));
            out.insert(
                (
                    iface_name.to_owned(),
                    "async-iterable".to_owned(),
                    idl_type.clone(),
                ),
                build_member_row("async_iterable", &idl_type, false, ext_attrs),
            );
        }
        IdlInterfaceMember::Maplike {
            key_type,
            value_type,
            readonly,
            ext_attrs,
        } => {
            let idl_type = format!("{key_type}, {value_type}");
            out.insert(
                (
                    iface_name.to_owned(),
                    "maplike".to_owned(),
                    idl_type.clone(),
                ),
                build_member_row("maplike", &idl_type, *readonly, ext_attrs),
            );
        }
        IdlInterfaceMember::Setlike {
            value_type,
            readonly,
            ext_attrs,
        } => {
            out.insert(
                (
                    iface_name.to_owned(),
                    "setlike".to_owned(),
                    value_type.clone(),
                ),
                build_member_row("setlike", value_type, *readonly, ext_attrs),
            );
        }
        _ => {}
    }
}

fn operation_signature(arguments: &[crate::webidl::IdlArgument]) -> String {
    arguments
        .iter()
        .map(|arg| {
            format!(
                "{}:{}:{}{}{}:{}",
                arg.name,
                arg.idl_type,
                if arg.optional { "optional" } else { "required" },
                if arg.variadic { ":variadic" } else { "" },
                if arg.default_value.is_some() {
                    ":default"
                } else {
                    ""
                },
                arg.default_value.as_deref().unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn build_member_row(
    kind: &'static str,
    idl_type: &str,
    readonly: bool,
    ext_attrs: &[crate::webidl::ExtendedAttribute],
) -> MemberRow {
    let domjit_flags = domjit_descriptor(ext_attrs).map_or_else(Vec::new, |d| d.flags);
    let mut flags = 0u8;
    if readonly {
        flags |= MEMBER_READONLY;
    }
    if has_ce_reactions(ext_attrs) {
        flags |= MEMBER_CE_REACTIONS;
    }
    if has_same_object(ext_attrs) {
        flags |= MEMBER_SAME_OBJECT;
    }
    if has_legacy_unforgeable(ext_attrs) {
        flags |= MEMBER_LEGACY_UNFORGEABLE;
    }
    MemberRow {
        kind,
        idl_type: idl_type.to_owned(),
        flags,
        domjit_flags,
    }
}

fn generate_from_sources(
    html_src: &str,
    css_src: &str,
    webidl_src: &str,
    aam_src: &str,
) -> Result<BTreeMap<String, GeneratedFile>, SpecGenError> {
    let mut map = BTreeMap::new();
    for file in [
        emit_html_tables(html_src)?,
        emit_css_tables(css_src)?,
        emit_webidl_bindings(webidl_src)?,
        emit_aam_tables(aam_src)?,
    ] {
        map.insert(file.filename.clone(), file);
    }
    Ok(map)
}

fn read_spec_file(path: &Path) -> Result<String, SpecGenError> {
    fs::read_to_string(path)
        .map_err(|err| SpecGenError::Io(format!("failed to read {}: {err}", path.display())))
}

fn write_header(out: &mut String, spec_citation: &str, input_sha256: &str) {
    let _ = writeln!(out, "// @generated by ae-specgen — DO NOT EDIT.");
    let _ = writeln!(out, "//! Spec: {spec_citation}");
    let _ = writeln!(out, "//! Input SHA-256: {input_sha256}");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "/// SHA-256 fingerprint of the canonical spec snapshot."
    );
    let _ = writeln!(out, "pub const SPEC_INPUT_SHA256: &str = {input_sha256:?};");
    let _ = writeln!(out);
}

fn finish_file(
    filename: &str,
    spec_citation: String,
    input_sha256: String,
    source: String,
) -> GeneratedFile {
    let output_sha256 = sha256_hex(source.as_bytes());
    GeneratedFile {
        filename: filename.to_owned(),
        spec_citation,
        input_sha256,
        output_sha256,
        source,
    }
}

fn req_str<'a>(val: &'a JsonValue, key: &str, ctx: &str) -> Result<&'a str, SpecGenError> {
    val.get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| SpecGenError::Schema(format!("{ctx}: missing string field '{key}'")))
}

fn req_bool(val: &JsonValue, key: &str, ctx: &str) -> Result<bool, SpecGenError> {
    val.get(key)
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| SpecGenError::Schema(format!("{ctx}: missing bool field '{key}'")))
}

fn req_obj<'a>(
    val: &'a JsonValue,
    key: &str,
    ctx: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, SpecGenError> {
    val.get(key)
        .and_then(JsonValue::as_object)
        .ok_or_else(|| SpecGenError::Schema(format!("{ctx}: missing object field '{key}'")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_bit_for_bit_deterministic_spec_tables() -> Result<(), SpecGenError> {
        let first = generate_embedded_all()?;
        let second = generate_embedded_all()?;
        assert_eq!(first, second);
        assert_eq!(first.len(), 4);

        let html = first
            .get("html_tables.rs")
            .ok_or_else(|| SpecGenError::Schema("missing html_tables.rs".to_owned()))?;
        assert!(html.source.contains("/// Spec: WHATWG HTML"));
        assert!(html.source.contains(&html.input_sha256));
        assert!(html.source.contains("tag: \"div\""));
        assert!(html.source.contains("name: \"&amp;\""));

        let css = first
            .get("css_tables.rs")
            .ok_or_else(|| SpecGenError::Schema("missing css_tables.rs".to_owned()))?;
        assert!(css.source.contains("name: \"break-inside\""));
        assert!(css.source.contains("name: \"display\""));

        let webidl = first
            .get("webidl_bindings.rs")
            .ok_or_else(|| SpecGenError::Schema("missing webidl_bindings.rs".to_owned()))?;
        assert!(
            webidl
                .source
                .contains("interface: \"Element\", name: \"firstElementChild\"")
        );
        assert!(
            webidl
                .source
                .contains("domjit_flags: &[\"Getter\", \"SoaSlot\"]")
        );
        assert!(webidl.source.contains("ce_reactions: true"));
        assert!(webidl.source.contains("legacy_unforgeable: true"));
        assert!(webidl.source.contains("same_object: true"));

        let aam = first
            .get("aam_tables.rs")
            .ok_or_else(|| SpecGenError::Schema("missing aam_tables.rs".to_owned()))?;
        assert!(aam.source.contains("macos_role: \"AXButton\""));
        assert!(aam.source.contains("atspi_role: \"ROLE_PUSH_BUTTON\""));

        let manifest_a = emit_manifest_json(&first);
        let manifest_b = emit_manifest_json(&second);
        assert_eq!(manifest_a, manifest_b);
        Ok(())
    }

    #[test]
    fn emitter_preserves_overload_member_identity() -> Result<(), SpecGenError> {
        let file = emit_webidl_bindings(
            "interface X { undefined scan(); undefined scan(unsigned long limit); getter DOMString? key(unsigned long index); iterable<Node>; };",
        )?;
        assert!(file.source.contains("name: \"scan\""));
        assert!(file.source.contains("signature: \"\""));
        assert!(file.source.contains("limit:unsigned long:required"));
        assert!(file.source.contains("kind: \"iterable\""));
        Ok(())
    }
}
