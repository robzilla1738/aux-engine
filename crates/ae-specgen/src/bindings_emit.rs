//! Deterministic WebIDL binding code generator consuming pinned W3C `webref`.
//!
//! Emits per-family descriptor tables (interface objects, inheritance, aliases,
//! constants, attributes, operation overloads, `[CEReactions]`, exposure,
//! `[Unscopable]`, iterables, coercions), per-interface dispatch traits, the
//! generated `webidl_required_args` lookup, a complete `[Exposed=Window]`
//! coverage manifest, and a SHA-256 `manifest.json` for `--check-bindings`.
//!
//! Spec: Aux Engine SPEC §7, WHATWG Web IDL §3.2–§3.7, §3.10.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::emit::{GeneratedFile, SpecGenError};
use crate::json::{JsonValue, parse_json, to_json_string_pretty};
use crate::sha256::sha256_hex;
use crate::webidl::{
    ExtendedAttribute, IdlArgument, IdlInterface, IdlInterfaceMember, IdlOperationSpecial,
    has_ce_reactions, has_legacy_unforgeable, has_same_object,
};
use crate::webref::{WebRefCorpus, is_no_interface_object, is_window_exposed};

/// The six `DOM-01` binding families mapped to their `webref/ed/idl/` source files.
pub const GENERATED_FAMILY_FILES: &[(&str, &str)] = &[
    ("dom", "dom.idl"),
    ("html", "html.idl"),
    ("cssom", "cssom.idl"),
    ("cssom", "cssom-view.idl"),
    ("uievents", "uievents.idl"),
    ("geometry", "geometry.idl"),
    ("selection", "selection-api.idl"),
];

/// Schema tag for the machine-readable `[Exposed=Window]` absent-interface manifest.
pub const ABSENT_MANIFEST_SCHEMA: &str = "aux-engine/webidl-window-absent/1";

/// Schema tag for the declarative `N_* -> (interface, member)` native-id map.
pub const NATIVE_MAP_SCHEMA: &str = "aux-engine/webidl-native-map/1";

/// Schema tag for the emitted `[Exposed=Window]` coverage manifest.
pub const COVERAGE_MANIFEST_SCHEMA: &str = "aux-engine/webidl-window-coverage/1";

/// One entry from `webidl-window-absent.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsentInterfaceEntry {
    /// Source `.idl` filename.
    pub spec: String,
    /// Owning roadmap packet or area.
    pub owner: String,
    /// Short factual reason the interface is absent.
    pub reason: String,
}

/// Parsed `webidl-window-absent.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsentManifest {
    /// Pinned `webref` git revision recorded in the manifest.
    pub webref_revision: String,
    /// Absent `[Exposed=Window]` interfaces sorted by interface name.
    pub absent: BTreeMap<String, AbsentInterfaceEntry>,
}

/// One mapping from an `ae-js-vm` native id constant path to a WebIDL member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMapEntry {
    /// Constant path inside `ae-js-vm` (e.g. `crate::native::N_DOM_APPEND_CHILD`).
    pub native_id: String,
    /// Owning WebIDL interface or namespace name.
    pub interface: String,
    /// Operation name, or `"constructor"`.
    pub member: String,
    /// Whether to look up a `static` operation on the interface.
    pub is_static: bool,
}

/// Parses `webidl-window-absent.json`.
///
/// # Errors
/// Returns [`SpecGenError`] on malformed JSON or missing required fields.
pub fn parse_absent_manifest(json_text: &str) -> Result<AbsentManifest, SpecGenError> {
    let root = parse_json(json_text)?;
    let schema = req_str(&root, "schema", "absent manifest")?;
    if schema != ABSENT_MANIFEST_SCHEMA {
        return Err(SpecGenError::Schema(format!(
            "absent manifest schema {schema:?} != {ABSENT_MANIFEST_SCHEMA:?}"
        )));
    }
    let webref_revision = req_str(&root, "webref_revision", "absent manifest")?.to_owned();
    let absent_obj = req_obj(&root, "absent", "absent manifest")?;
    let mut absent = BTreeMap::new();
    for (name, val) in absent_obj {
        absent.insert(
            name.clone(),
            AbsentInterfaceEntry {
                spec: req_str(val, "spec", name)?.to_owned(),
                owner: req_str(val, "owner", name)?.to_owned(),
                reason: req_str(val, "reason", name)?.to_owned(),
            },
        );
    }
    Ok(AbsentManifest {
        webref_revision,
        absent,
    })
}

/// Parses `webidl-native-map.json`.
///
/// # Errors
/// Returns [`SpecGenError`] on malformed JSON or invalid entries.
pub fn parse_native_map(json_text: &str) -> Result<Vec<NativeMapEntry>, SpecGenError> {
    let root = parse_json(json_text)?;
    let schema = req_str(&root, "schema", "native map")?;
    if schema != NATIVE_MAP_SCHEMA {
        return Err(SpecGenError::Schema(format!(
            "native map schema {schema:?} != {NATIVE_MAP_SCHEMA:?}"
        )));
    }
    let items = root
        .get("entries")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| SpecGenError::Schema("native map: missing array 'entries'".to_owned()))?;
    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let ctx = format!("native map entries[{idx}]");
        let is_static = item
            .get("is_static")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        out.push(NativeMapEntry {
            native_id: req_str(item, "native_id", &ctx)?.to_owned(),
            interface: req_str(item, "interface", &ctx)?.to_owned(),
            member: req_str(item, "member", &ctx)?.to_owned(),
            is_static,
        });
    }
    Ok(out)
}

/// Generates all WebIDL binding modules, `required_args.rs`,
/// `window_coverage.json`, and `manifest.json` from `corpus`.
///
/// Fails closed if any `[Exposed=Window]` interface is neither generated nor
/// declared in `absent`, if `absent` contains stale/unknown entries, or if any
/// native-map entry cannot be resolved to a real WebIDL signature.
///
/// # Errors
/// Returns [`SpecGenError`] on coverage, native-map, or formatting errors.
pub fn generate_bindings(
    corpus: &WebRefCorpus,
    absent: &AbsentManifest,
    native_map: &[NativeMapEntry],
) -> Result<BTreeMap<String, GeneratedFile>, SpecGenError> {
    let file_to_family: BTreeMap<&str, &str> = GENERATED_FAMILY_FILES
        .iter()
        .map(|(fam, file)| (*file, *fam))
        .collect();

    let mut generated_ifaces: BTreeMap<String, (&str, &str)> = BTreeMap::new();
    let mut family_buckets: BTreeMap<&str, Vec<&IdlInterface>> = BTreeMap::new();
    for fam in [
        "dom",
        "html_core",
        "html_elements",
        "cssom",
        "uievents",
        "geometry",
        "selection",
    ] {
        family_buckets.insert(fam, Vec::new());
    }

    let window_exposed = corpus.window_exposed_interfaces();
    let window_names: BTreeSet<&str> = window_exposed.iter().map(|i| i.name.as_str()).collect();

    for iface in &window_exposed {
        if absent.absent.contains_key(&iface.name) {
            continue;
        }
        let Some(source_file) = corpus.interface_sources.get(&iface.name) else {
            continue;
        };
        let Some(&family) = file_to_family.get(source_file.as_str()) else {
            continue;
        };
        let module_name = if family == "html" {
            if is_html_element_interface(&iface.name) {
                "html_elements"
            } else {
                "html_core"
            }
        } else {
            family
        };
        generated_ifaces.insert(iface.name.clone(), (family, source_file.as_str()));
        family_buckets.entry(module_name).or_default().push(*iface);
    }

    // Strict coverage check: every [Exposed=Window] interface is generated OR absent.
    let mut missing = Vec::new();
    for name in &window_names {
        if !generated_ifaces.contains_key(*name) && !absent.absent.contains_key(*name) {
            missing.push((*name).to_owned());
        }
    }
    if !missing.is_empty() {
        return Err(SpecGenError::Schema(format!(
            "{} [Exposed=Window] interface(s) neither generated nor in absent manifest: {}",
            missing.len(),
            missing.into_iter().take(20).collect::<Vec<_>>().join(", ")
        )));
    }
    let mut stale = Vec::new();
    for name in absent.absent.keys() {
        if !window_names.contains(name.as_str()) {
            stale.push(format!("{name} (not [Exposed=Window] in webref)"));
        } else if generated_ifaces.contains_key(name) {
            stale.push(format!("{name} (already generated)"));
        }
    }
    if !stale.is_empty() {
        return Err(SpecGenError::Schema(format!(
            "stale absent manifest entries: {}",
            stale.into_iter().take(20).collect::<Vec<_>>().join(", ")
        )));
    }

    let mut files = BTreeMap::new();
    let mut all_const_refs = Vec::new();

    for (module_name, ifaces) in &family_buckets {
        let mut sorted = ifaces.clone();
        sorted.sort_by(|a, b| a.name.cmp(&b.name));
        let (file, refs) = emit_family_module(module_name, &sorted, corpus)?;
        all_const_refs.extend(refs);
        files.insert(file.filename.clone(), file);
    }
    all_const_refs.sort_by(|a, b| a.0.cmp(&b.0));

    let req_file = emit_required_args_module(corpus, native_map)?;
    files.insert(req_file.filename.clone(), req_file);

    let mod_file = emit_bindings_mod(corpus, &all_const_refs);
    files.insert(mod_file.filename.clone(), mod_file);

    let cov_file = emit_window_coverage_json(corpus, &generated_ifaces, absent);
    files.insert(cov_file.filename.clone(), cov_file);

    Ok(files)
}

/// Emits `manifest.json` covering every generated bindings file.
#[must_use]
pub fn emit_bindings_manifest_json(files: &BTreeMap<String, GeneratedFile>) -> String {
    let mut entries = BTreeMap::new();
    for (name, file) in files {
        let mut obj = BTreeMap::new();
        obj.insert(
            "input_sha256".to_owned(),
            JsonValue::String(file.input_sha256.clone()),
        );
        obj.insert(
            "output_sha256".to_owned(),
            JsonValue::String(file.output_sha256.clone()),
        );
        entries.insert(name.clone(), JsonValue::Object(obj));
    }
    let mut root = BTreeMap::new();
    root.insert(
        "generator".to_owned(),
        JsonValue::String("ae-specgen".to_owned()),
    );
    root.insert("files".to_owned(), JsonValue::Object(entries));
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

/// Writes all generated binding files and `manifest.json` into `out_dir`,
/// removing any stale files not in the emitted set.
///
/// # Errors
/// Returns [`SpecGenError`] on I/O failure.
pub fn write_bindings_dir(
    out_dir: &Path,
    files: &BTreeMap<String, GeneratedFile>,
) -> Result<(), SpecGenError> {
    fs::create_dir_all(out_dir)
        .map_err(|err| SpecGenError::Io(format!("create {}: {err}", out_dir.display())))?;
    let mut expected: BTreeSet<String> = files.keys().cloned().collect();
    expected.insert("manifest.json".to_owned());

    for (name, file) in files {
        let path = out_dir.join(name);
        fs::write(&path, &file.source)
            .map_err(|err| SpecGenError::Io(format!("write {}: {err}", path.display())))?;
    }
    let manifest_path = out_dir.join("manifest.json");
    fs::write(&manifest_path, emit_bindings_manifest_json(files))
        .map_err(|err| SpecGenError::Io(format!("write {}: {err}", manifest_path.display())))?;

    for entry in fs::read_dir(out_dir)
        .map_err(|err| SpecGenError::Io(format!("read {}: {err}", out_dir.display())))?
    {
        let entry = entry
            .map_err(|err| SpecGenError::Io(format!("entry in {}: {err}", out_dir.display())))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_file() && !expected.contains(&name) {
            fs::remove_file(entry.path())
                .map_err(|err| SpecGenError::Io(format!("remove stale {}: {err}", name)))?;
        }
    }
    Ok(())
}

/// Verifies `out_dir` matches `files` and `manifest.json` byte-for-byte with
/// zero extra files.
///
/// # Errors
/// Returns [`SpecGenError`] describing every drift item.
pub fn check_bindings_dir(
    out_dir: &Path,
    files: &BTreeMap<String, GeneratedFile>,
) -> Result<(), SpecGenError> {
    let mut drift = Vec::new();
    let mut expected: BTreeSet<String> = files.keys().cloned().collect();
    expected.insert("manifest.json".to_owned());

    for (name, file) in files {
        let path = out_dir.join(name);
        match fs::read_to_string(&path) {
            Ok(existing) if existing == file.source => {}
            Ok(_) => drift.push(format!("{name}: differs from generated output")),
            Err(err) => drift.push(format!("{name}: unreadable ({err})")),
        }
    }
    let expected_manifest = emit_bindings_manifest_json(files);
    let manifest_path = out_dir.join("manifest.json");
    match fs::read_to_string(&manifest_path) {
        Ok(existing) if existing == expected_manifest => {}
        Ok(_) => drift.push("manifest.json: differs from generated manifest".to_owned()),
        Err(err) => drift.push(format!("manifest.json: unreadable ({err})")),
    }
    if let Ok(entries) = fs::read_dir(out_dir) {
        let mut extras = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().is_file() && !expected.contains(&name) {
                extras.push(name);
            }
        }
        extras.sort();
        for extra in extras {
            drift.push(format!("{extra}: unexpected stale file in bindings dir"));
        }
    }
    if drift.is_empty() {
        Ok(())
    } else {
        Err(SpecGenError::Schema(drift.join("; ")))
    }
}

fn is_html_element_interface(name: &str) -> bool {
    name.starts_with("HTML") && name.ends_with("Element")
}

fn upper_snake(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len() + 8);
    for (i, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() && i > 0 {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_lower)
            {
                out.push('_');
            }
        }
        out.push(ch.to_ascii_uppercase());
    }
    out
}

fn rust_ident(name: &str) -> String {
    match name {
        "type" | "match" | "ref" | "move" | "loop" | "in" | "as" | "use" | "fn" | "mod" | "pub"
        | "mut" | "let" | "if" | "else" | "for" | "while" | "return" | "break" | "continue"
        | "self" | "Self" | "super" | "crate" | "const" | "static" | "struct" | "enum"
        | "trait" | "impl" | "where" | "async" | "await" | "dyn" | "unsafe" | "extern" | "true"
        | "false" => {
            format!("r#{name}")
        }
        other => other.replace('-', "_"),
    }
}

fn coercion_for_type(idl_type: &str, legacy_null_to_empty: bool) -> &'static str {
    let trimmed = idl_type.trim();
    let nullable = trimmed.ends_with('?');
    let base = trimmed.strip_suffix('?').unwrap_or(trimmed).trim();
    if legacy_null_to_empty && matches!(base, "DOMString" | "USVString" | "CSSOMString") {
        return "CoercionKind::LegacyNullToEmptyString";
    }
    match base {
        "DOMString" | "CSSOMString" if nullable => "CoercionKind::NullableDomString",
        "DOMString" | "CSSOMString" => "CoercionKind::DomString",
        "USVString" if nullable => "CoercionKind::NullableUsvString",
        "USVString" => "CoercionKind::UsvString",
        "ByteString" => "CoercionKind::ByteString",
        "boolean" if nullable => "CoercionKind::NullableBoolean",
        "boolean" => "CoercionKind::Boolean",
        "long" | "short" | "byte" | "long long" => "CoercionKind::Long",
        "unsigned long" | "unsigned short" | "octet" | "unsigned long long" => {
            "CoercionKind::UnsignedLong"
        }
        "double" | "float" => "CoercionKind::Double",
        "unrestricted double" | "unrestricted float" => "CoercionKind::UnrestrictedDouble",
        "any" => "CoercionKind::Any",
        "object" => "CoercionKind::Object",
        "undefined" | "void" => "CoercionKind::Undefined",
        _ => "CoercionKind::InterfaceOrUnion",
    }
}

fn has_no_args_attr(attrs: &[ExtendedAttribute], target: &str) -> bool {
    attrs
        .iter()
        .any(|a| matches!(a, ExtendedAttribute::NoArgs(name) if name == target))
}

fn ident_attr_value<'a>(attrs: &'a [ExtendedAttribute], target: &str) -> Option<&'a str> {
    attrs.iter().find_map(|a| match a {
        ExtendedAttribute::Ident { name, value } if name == target => Some(value.as_str()),
        _ => None,
    })
}

fn has_legacy_null_to_empty(attrs: &[ExtendedAttribute]) -> bool {
    has_no_args_attr(attrs, "LegacyNullToEmptyString")
}

fn required_arg_count(args: &[IdlArgument]) -> usize {
    let mut count = 0usize;
    for arg in args {
        if arg.optional || arg.variadic {
            break;
        }
        count += 1;
    }
    count
}

fn parse_const_number(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16).ok().map(|v| v as f64);
    }
    if s == "true" {
        return Some(1.0);
    }
    if s == "false" {
        return Some(0.0);
    }
    s.parse::<f64>().ok()
}

fn format_f64_literal(value: f64) -> String {
    if value.fract() == 0.0 && value.is_finite() {
        format!("{value:.1}")
    } else {
        format!("{value:?}")
    }
}

struct OpAccumulator<'a> {
    is_static: bool,
    name: &'a str,
    overloads: Vec<&'a [IdlArgument]>,
    return_type: &'a str,
    ce_reactions: bool,
    unscopable: bool,
}

fn emit_family_module(
    module_name: &str,
    ifaces: &[&IdlInterface],
    corpus: &WebRefCorpus,
) -> Result<(GeneratedFile, Vec<(String, String)>), SpecGenError> {
    let mut out = String::with_capacity(ifaces.len() * 1024);
    let _ = writeln!(out, "// @generated by ae-specgen — DO NOT EDIT.");
    let _ = writeln!(
        out,
        "//! Spec: WHATWG Web IDL bindings for `{module_name}` (pinned `webref`)."
    );
    let _ = writeln!(out, "//! Input SHA-256: {}", corpus.corpus_sha256);
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "#[allow(unused_imports)]\nuse super::{{AttrSpec, CoercionKind, ConstSpec, InterfaceSpec, IterableKind, OpSpec}};"
    );
    let _ = writeln!(out);

    let mut refs = Vec::new();
    for iface in ifaces {
        let const_name = format!("{}_SPEC", upper_snake(&iface.name));
        let source_idl = corpus
            .interface_sources
            .get(&iface.name)
            .map_or("unknown.idl", String::as_str);
        let inherits = iface.inherits.as_deref();
        let exposed_window = is_window_exposed(&iface.ext_attrs);
        let no_iface_obj = is_no_interface_object(&iface.ext_attrs);
        let aliases = WebRefCorpus::legacy_window_aliases(iface);

        let flattened = corpus.flattened_members(&iface.name);

        let mut ctor_min: Option<usize> = None;
        let mut consts: BTreeMap<&str, f64> = BTreeMap::new();
        let mut attrs: BTreeMap<(bool, &str), (&str, bool, bool, bool, bool, bool, Option<&str>)> =
            BTreeMap::new();
        let mut ops: BTreeMap<(bool, &str), OpAccumulator<'_>> = BTreeMap::new();
        let mut unscopables: BTreeSet<&str> = BTreeSet::new();
        let mut iterable = "None";

        for (_from_mixin, member) in &flattened {
            match member {
                IdlInterfaceMember::Constructor { arguments, .. } => {
                    let req = required_arg_count(arguments);
                    ctor_min = Some(ctor_min.map_or(req, |prev| prev.min(req)));
                }
                IdlInterfaceMember::Const { name, value, .. } => {
                    if let Some(num) = parse_const_number(value) {
                        consts.entry(name.as_str()).or_insert(num);
                    }
                }
                IdlInterfaceMember::Attribute {
                    name,
                    idl_type,
                    readonly,
                    is_static,
                    ext_attrs,
                } => {
                    if has_no_args_attr(ext_attrs, "Unscopable") {
                        unscopables.insert(name.as_str());
                    }
                    attrs.entry((*is_static, name.as_str())).or_insert((
                        idl_type.as_str(),
                        *readonly,
                        has_ce_reactions(ext_attrs),
                        has_same_object(ext_attrs),
                        has_legacy_unforgeable(ext_attrs),
                        has_legacy_null_to_empty(ext_attrs),
                        ident_attr_value(ext_attrs, "PutForwards"),
                    ));
                }
                IdlInterfaceMember::Operation {
                    name,
                    return_type,
                    arguments,
                    special,
                    is_static,
                    ext_attrs,
                } => {
                    if name.is_empty() || *special != IdlOperationSpecial::None {
                        if *special == IdlOperationSpecial::Stringifier && !name.is_empty() {
                            // Named stringifier also exposes an ordinary method.
                        } else {
                            continue;
                        }
                    }
                    if has_no_args_attr(ext_attrs, "Unscopable") {
                        unscopables.insert(name.as_str());
                    }
                    let entry =
                        ops.entry((*is_static, name.as_str()))
                            .or_insert_with(|| OpAccumulator {
                                is_static: *is_static,
                                name: name.as_str(),
                                overloads: Vec::new(),
                                return_type: return_type.as_str(),
                                ce_reactions: false,
                                unscopable: false,
                            });
                    entry.overloads.push(arguments.as_slice());
                    entry.ce_reactions |= has_ce_reactions(ext_attrs);
                    entry.unscopable |= has_no_args_attr(ext_attrs, "Unscopable");
                }
                IdlInterfaceMember::Iterable { key_type, .. } => {
                    iterable = if key_type.is_some() {
                        "Some(IterableKind::Pair)"
                    } else {
                        "Some(IterableKind::Value)"
                    };
                }
                IdlInterfaceMember::AsyncIterable { .. }
                | IdlInterfaceMember::Maplike { .. }
                | IdlInterfaceMember::Setlike { .. } => {}
            }
        }
        // WebIDL §3.7.2: `constructor` attribute `length` is 0 when non-constructible
        // or no constructor overload requires arguments.
        let ctor_length = ctor_min.unwrap_or(0);

        let _ = writeln!(out, "/// Spec: `{source_idl}` interface `{}`.", iface.name);
        let _ = writeln!(
            out,
            "pub(crate) const {const_name}: InterfaceSpec = InterfaceSpec {{"
        );
        let _ = writeln!(out, "    name: {:?},", iface.name);
        let _ = writeln!(out, "    source_idl: {source_idl:?},");
        let _ = writeln!(out, "    inherits: {inherits:?},");
        let _ = writeln!(
            out,
            "    is_callback_interface: {},",
            iface.is_callback_interface
        );
        let _ = writeln!(out, "    constructable: {},", ctor_min.is_some());
        let _ = writeln!(out, "    ctor_length: {ctor_length},");
        let _ = writeln!(out, "    exposed_window: {exposed_window},");
        let _ = writeln!(out, "    no_interface_object: {no_iface_obj},");
        let _ = writeln!(out, "    legacy_window_aliases: &{aliases:?},");

        let _ = writeln!(out, "    consts: &[");
        for (name, val) in &consts {
            let _ = writeln!(
                out,
                "        ConstSpec {{ name: {name:?}, value: {} }},",
                format_f64_literal(*val)
            );
        }
        let _ = writeln!(out, "    ],");

        let _ = writeln!(out, "    attributes: &[");
        for ((is_static, name), (ty, readonly, ce, same_obj, unforge, null_empty, put_fwds)) in
            &attrs
        {
            let coercion = coercion_for_type(ty, *null_empty);
            let _ = writeln!(
                out,
                "        AttrSpec {{ name: {name:?}, is_static: {is_static}, readonly: {readonly}, ce_reactions: {ce}, same_object: {same_obj}, legacy_unforgeable: {unforge}, put_forwards: {put_fwds:?}, coercion: {coercion} }},"
            );
        }
        let _ = writeln!(out, "    ],");

        let _ = writeln!(out, "    operations: &[");
        for op in ops.values() {
            let min_args = op
                .overloads
                .iter()
                .map(|args| required_arg_count(args))
                .min()
                .unwrap_or(0);
            let ret_coercion = coercion_for_type(op.return_type, false);
            let _ = writeln!(
                out,
                "        OpSpec {{ name: {:?}, is_static: {}, length: {min_args}, min_args: {min_args}, overload_count: {}, ce_reactions: {}, unscopable: {}, return_coercion: {ret_coercion} }},",
                op.name,
                op.is_static,
                op.overloads.len(),
                op.ce_reactions,
                op.unscopable,
            );
        }
        let _ = writeln!(out, "    ],");

        let unscop_vec: Vec<&str> = unscopables.into_iter().collect();
        let _ = writeln!(out, "    unscopables: &{unscop_vec:?},");
        let _ = writeln!(out, "    iterable: {iterable},");
        let _ = writeln!(out, "}};");
        let _ = writeln!(out);

        // Emit per-interface binding trait whose default methods call hand logic.
        let trait_name = format!("{}WebIdlBindings", iface.name);
        let _ = writeln!(
            out,
            "/// Per-interface binding contract for `{}`.",
            iface.name
        );
        let _ = writeln!(out, "#[allow(dead_code, non_snake_case)]");
        let _ = writeln!(out, "pub(crate) trait {trait_name} {{");
        let _ = writeln!(
            out,
            "    /// Descriptor specification emitted from `{source_idl}`."
        );
        let _ = writeln!(
            out,
            "    const SPEC: &'static InterfaceSpec = &{const_name};"
        );
        for op in ops.values() {
            if op.is_static {
                continue;
            }
            let min_args = op
                .overloads
                .iter()
                .map(|args| required_arg_count(args))
                .min()
                .unwrap_or(0);
            let method_ident = rust_ident(&format!("op_{}", op.name));
            let _ = writeln!(
                out,
                "    /// `{}.{}` (min_args={min_args}, overloads={}, ce_reactions={}).",
                iface.name,
                op.name,
                op.overloads.len(),
                op.ce_reactions
            );
            let _ = writeln!(
                out,
                "    fn {method_ident}<'gc>(&mut self, vm: &mut crate::exec::Interp<'gc>, this: crate::exec::Val<'gc>, args: &[crate::exec::Val<'gc>]) -> Result<crate::exec::Val<'gc>, crate::exec::Fail<'gc>>;"
            );
        }
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);

        refs.push((iface.name.clone(), format!("{module_name}::{const_name}")));
    }

    let filename = format!("{module_name}.rs");
    let output_sha256 = sha256_hex(out.as_bytes());
    Ok((
        GeneratedFile {
            filename,
            spec_citation: format!("WHATWG Web IDL (`{module_name}` family)"),
            input_sha256: corpus.corpus_sha256.clone(),
            output_sha256,
            source: out,
        },
        refs,
    ))
}

fn resolve_required_args(
    corpus: &WebRefCorpus,
    entry: &NativeMapEntry,
) -> Result<usize, SpecGenError> {
    if let Some(ns) = corpus.document.namespaces.get(&entry.interface) {
        let mins: Vec<usize> = ns
            .members
            .iter()
            .filter_map(|m| match m {
                IdlInterfaceMember::Operation {
                    name, arguments, ..
                } if name == &entry.member => Some(required_arg_count(arguments)),
                _ => None,
            })
            .collect();
        if let Some(min) = mins.into_iter().min() {
            return Ok(min);
        }
    }
    let mut current = Some(entry.interface.as_str());
    let mut seen = BTreeSet::new();
    while let Some(iface_name) = current {
        if !seen.insert(iface_name) {
            break;
        }
        let members = corpus.flattened_members(iface_name);
        let mins: Vec<usize> = if entry.member == "constructor" {
            members
                .iter()
                .filter_map(|(_, m)| match m {
                    IdlInterfaceMember::Constructor { arguments, .. } => {
                        Some(required_arg_count(arguments))
                    }
                    _ => None,
                })
                .collect()
        } else {
            members
                .iter()
                .filter_map(|(_, m)| match m {
                    IdlInterfaceMember::Operation {
                        name,
                        arguments,
                        is_static,
                        ..
                    } if name == &entry.member && *is_static == entry.is_static => {
                        Some(required_arg_count(arguments))
                    }
                    _ => None,
                })
                .collect()
        };
        if let Some(min) = mins.into_iter().min() {
            return Ok(min);
        }
        // Also check LegacyFactoryFunction named constructor on interface ext_attrs.
        if entry.member == "constructor"
            && let Some(iface) = corpus.document.interfaces.get(iface_name)
        {
            for attr in &iface.ext_attrs {
                if let ExtendedAttribute::NamedArgList {
                    name, arguments, ..
                } = attr
                    && name == "LegacyFactoryFunction"
                {
                    return Ok(required_arg_count(arguments));
                }
            }
        }
        current = corpus
            .document
            .interfaces
            .get(iface_name)
            .and_then(|iface| iface.inherits.as_deref());
    }
    Err(SpecGenError::Schema(format!(
        "native map entry {}: cannot find {}{}::{}",
        entry.native_id,
        if entry.is_static { "static " } else { "" },
        entry.interface,
        entry.member
    )))
}

fn emit_required_args_module(
    corpus: &WebRefCorpus,
    native_map: &[NativeMapEntry],
) -> Result<GeneratedFile, SpecGenError> {
    let mut by_count: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
    for entry in native_map {
        let min_args = resolve_required_args(corpus, entry)?;
        if min_args > 0 {
            by_count
                .entry(min_args)
                .or_default()
                .push(entry.native_id.as_str());
        }
    }

    let mut out = String::with_capacity(8 * 1024);
    let _ = writeln!(out, "// @generated by ae-specgen — DO NOT EDIT.");
    let _ = writeln!(
        out,
        "//! Generated WebIDL §3.7.4 required-argument counts derived from pinned `webref`."
    );
    let _ = writeln!(out, "//! Input SHA-256: {}", corpus.corpus_sha256);
    let _ = writeln!(out);
    let _ = writeln!(out, "use crate::native::*;");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "/// Returns the shortest effective-overload required argument count for `id`."
    );
    let _ = writeln!(
        out,
        "pub(crate) fn webidl_required_args(id: u32) -> Option<usize> {{"
    );
    let _ = writeln!(out, "    match id {{");
    for (count, mut ids) in by_count {
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            continue;
        }
        for (i, id) in ids.iter().enumerate() {
            if i == 0 {
                let _ = write!(out, "        {id}");
            } else {
                let _ = write!(out, "\n        | {id}");
            }
        }
        let _ = writeln!(out, " => Some({count}),");
    }
    let _ = writeln!(out, "        _ => None,");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");

    let output_sha256 = sha256_hex(out.as_bytes());
    Ok(GeneratedFile {
        filename: "required_args.rs".to_owned(),
        spec_citation: "WHATWG Web IDL §3.7.4 (required argument counts)".to_owned(),
        input_sha256: corpus.corpus_sha256.clone(),
        output_sha256,
        source: out,
    })
}

fn emit_bindings_mod(corpus: &WebRefCorpus, all_const_refs: &[(String, String)]) -> GeneratedFile {
    let mut out = String::with_capacity(8 * 1024);
    let _ = writeln!(out, "// @generated by ae-specgen — DO NOT EDIT.");
    let _ = writeln!(
        out,
        "//! Generated WebIDL interface descriptors and dispatch traits from pinned `webref`."
    );
    let _ = writeln!(out, "//! Input SHA-256: {}", corpus.corpus_sha256);
    let _ = writeln!(out);
    let _ = writeln!(out, "pub(crate) mod cssom;");
    let _ = writeln!(out, "pub(crate) mod dom;");
    let _ = writeln!(out, "pub(crate) mod geometry;");
    let _ = writeln!(out, "pub(crate) mod html_core;");
    let _ = writeln!(out, "pub(crate) mod html_elements;");
    let _ = writeln!(out, "pub(crate) mod required_args;");
    let _ = writeln!(out, "pub(crate) mod selection;");
    let _ = writeln!(out, "pub(crate) mod uievents;");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "pub(crate) use self::required_args::webidl_required_args;"
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "/// SHA-256 digest over the sorted pinned `webref/ed/idl/*.idl` inputs."
    );
    let _ = writeln!(
        out,
        "#[allow(dead_code)]\npub(crate) const WEBREF_CORPUS_SHA256: &str = {:?};",
        corpus.corpus_sha256
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "/// WebIDL argument/attribute coercion category.\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq)]\n\
         #[allow(dead_code)]\n\
         pub(crate) enum CoercionKind {{\n\
             DomString,\n\
             NullableDomString,\n\
             LegacyNullToEmptyString,\n\
             UsvString,\n\
             NullableUsvString,\n\
             ByteString,\n\
             Boolean,\n\
             NullableBoolean,\n\
             Long,\n\
             UnsignedLong,\n\
             Double,\n\
             UnrestrictedDouble,\n\
             Any,\n\
             Object,\n\
             Undefined,\n\
             InterfaceOrUnion,\n\
         }}\n\n\
         /// WebIDL `iterable` shape.\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq)]\n\
         #[allow(dead_code)]\n\
         pub(crate) enum IterableKind {{\n\
             Value,\n\
             Pair,\n\
         }}\n\n\
         /// WebIDL interface constant descriptor.\n\
         #[derive(Debug, Clone, Copy, PartialEq)]\n\
         pub(crate) struct ConstSpec {{\n\
             pub(crate) name: &'static str,\n\
             pub(crate) value: f64,\n\
         }}\n\n\
         /// WebIDL attribute descriptor.\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq)]\n\
         #[allow(dead_code)]\n\
         pub(crate) struct AttrSpec {{\n\
             pub(crate) name: &'static str,\n\
             pub(crate) is_static: bool,\n\
             pub(crate) readonly: bool,\n\
             pub(crate) ce_reactions: bool,\n\
             pub(crate) same_object: bool,\n\
             pub(crate) legacy_unforgeable: bool,\n\
             pub(crate) put_forwards: Option<&'static str>,\n\
             pub(crate) coercion: CoercionKind,\n\
         }}\n\n\
         /// WebIDL operation descriptor (overloads merged).\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq)]\n\
         #[allow(dead_code)]\n\
         pub(crate) struct OpSpec {{\n\
             pub(crate) name: &'static str,\n\
             pub(crate) is_static: bool,\n\
             pub(crate) length: usize,\n\
             pub(crate) min_args: usize,\n\
             pub(crate) overload_count: usize,\n\
             pub(crate) ce_reactions: bool,\n\
             pub(crate) unscopable: bool,\n\
             pub(crate) return_coercion: CoercionKind,\n\
         }}\n\n\
         /// Complete generated WebIDL interface descriptor.\n\
         #[derive(Debug, Clone, Copy)]\n\
         #[allow(dead_code)]\n\
         pub(crate) struct InterfaceSpec {{\n\
             pub(crate) name: &'static str,\n\
             pub(crate) source_idl: &'static str,\n\
             pub(crate) inherits: Option<&'static str>,\n\
             pub(crate) is_callback_interface: bool,\n\
             pub(crate) constructable: bool,\n\
             pub(crate) ctor_length: usize,\n\
             pub(crate) exposed_window: bool,\n\
             pub(crate) no_interface_object: bool,\n\
             pub(crate) legacy_window_aliases: &'static [&'static str],\n\
             pub(crate) consts: &'static [ConstSpec],\n\
             pub(crate) attributes: &'static [AttrSpec],\n\
             pub(crate) operations: &'static [OpSpec],\n\
             pub(crate) unscopables: &'static [&'static str],\n\
             pub(crate) iterable: Option<IterableKind>,\n\
         }}\n"
    );
    let _ = writeln!(
        out,
        "/// Sorted table of every generated WebIDL interface descriptor."
    );
    let _ = writeln!(
        out,
        "#[allow(dead_code)]\npub(crate) const ALL_INTERFACES: &[&InterfaceSpec] = &["
    );
    for (_name, path) in all_const_refs {
        let _ = writeln!(out, "    &{path},");
    }
    let _ = writeln!(out, "];");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "/// Binary-searches [`ALL_INTERFACES`] by interface name.\n\
         #[allow(dead_code)]\n\
         pub(crate) fn lookup_interface(name: &str) -> Option<&'static InterfaceSpec> {{\n\
             ALL_INTERFACES\n\
                 .binary_search_by_key(&name, |spec| spec.name)\n\
                 .ok()\n\
                 .map(|idx| ALL_INTERFACES[idx])\n\
         }}"
    );

    let output_sha256 = sha256_hex(out.as_bytes());
    GeneratedFile {
        filename: "mod.rs".to_owned(),
        spec_citation: "WHATWG Web IDL generated bindings index".to_owned(),
        input_sha256: corpus.corpus_sha256.clone(),
        output_sha256,
        source: out,
    }
}

fn emit_window_coverage_json(
    corpus: &WebRefCorpus,
    generated: &BTreeMap<String, (&str, &str)>,
    absent: &AbsentManifest,
) -> GeneratedFile {
    let mut gen_obj = BTreeMap::new();
    for (name, (family, spec)) in generated {
        let mut row = BTreeMap::new();
        row.insert("family".to_owned(), JsonValue::String((*family).to_owned()));
        row.insert("spec".to_owned(), JsonValue::String((*spec).to_owned()));
        gen_obj.insert(name.clone(), JsonValue::Object(row));
    }
    let mut abs_obj = BTreeMap::new();
    for (name, entry) in &absent.absent {
        let mut row = BTreeMap::new();
        row.insert("owner".to_owned(), JsonValue::String(entry.owner.clone()));
        row.insert("reason".to_owned(), JsonValue::String(entry.reason.clone()));
        row.insert("spec".to_owned(), JsonValue::String(entry.spec.clone()));
        abs_obj.insert(name.clone(), JsonValue::Object(row));
    }
    let mut root = BTreeMap::new();
    root.insert(
        "schema".to_owned(),
        JsonValue::String(COVERAGE_MANIFEST_SCHEMA.to_owned()),
    );
    root.insert(
        "webref_revision".to_owned(),
        JsonValue::String(absent.webref_revision.clone()),
    );
    root.insert(
        "webref_corpus_sha256".to_owned(),
        JsonValue::String(corpus.corpus_sha256.clone()),
    );
    root.insert(
        "generated_count".to_owned(),
        JsonValue::Number(generated.len() as f64),
    );
    root.insert(
        "absent_count".to_owned(),
        JsonValue::Number(absent.absent.len() as f64),
    );
    root.insert(
        "total_window_exposed".to_owned(),
        JsonValue::Number((generated.len() + absent.absent.len()) as f64),
    );
    root.insert("generated".to_owned(), JsonValue::Object(gen_obj));
    root.insert("absent".to_owned(), JsonValue::Object(abs_obj));
    let source = format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)));
    let output_sha256 = sha256_hex(source.as_bytes());
    GeneratedFile {
        filename: "window_coverage.json".to_owned(),
        spec_citation: "WHATWG Web IDL [Exposed=Window] coverage manifest".to_owned(),
        input_sha256: corpus.corpus_sha256.clone(),
        output_sha256,
        source,
    }
}

fn req_str<'a>(val: &'a JsonValue, key: &str, ctx: &str) -> Result<&'a str, SpecGenError> {
    val.get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| SpecGenError::Schema(format!("{ctx}: missing string field '{key}'")))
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
    use crate::webidl::{merge_idl_documents, parse_webidl};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn sample_corpus() -> WebRefCorpus {
        let dom = parse_webidl(
            "[Exposed=Window] interface Node { const unsigned short ELEMENT_NODE = 1; }; \
             [Exposed=Window] interface Element : Node { [CEReactions] undefined remove(); };",
        )
        .expect("parse dom");
        let extra = parse_webidl(
            "[Exposed=Window] interface FutureApi {}; \
             [Exposed=Worker] interface WorkerOnly {};",
        )
        .expect("parse extra");
        let mut doc = dom;
        merge_idl_documents(&mut doc, extra);
        let mut interface_sources = BTreeMap::new();
        interface_sources.insert("Node".to_owned(), "dom.idl".to_owned());
        interface_sources.insert("Element".to_owned(), "dom.idl".to_owned());
        interface_sources.insert("FutureApi".to_owned(), "future.idl".to_owned());
        interface_sources.insert("WorkerOnly".to_owned(), "worker.idl".to_owned());
        WebRefCorpus {
            document: doc,
            corpus_sha256: "0".repeat(64),
            parsed_files: vec!["dom.idl".to_owned(), "future.idl".to_owned()],
            skipped_files: Vec::new(),
            interface_sources,
            namespace_sources: BTreeMap::new(),
            interface_files: BTreeMap::new(),
        }
    }

    fn sample_absent() -> AbsentManifest {
        let mut absent = BTreeMap::new();
        absent.insert(
            "FutureApi".to_owned(),
            AbsentInterfaceEntry {
                spec: "future.idl".to_owned(),
                owner: "DOM-12".to_owned(),
                reason: "not ported".to_owned(),
            },
        );
        AbsentManifest {
            webref_revision: "rev".to_owned(),
            absent,
        }
    }

    #[test]
    fn bindings_coverage_and_check_dir_fail_closed() {
        let corpus = sample_corpus();
        let absent = sample_absent();
        let files = generate_bindings(&corpus, &absent, &[]).expect("generate");
        assert!(files.contains_key("dom.rs"));
        assert!(files["dom.rs"].source.contains("ce_reactions: true"));
        assert!(files["window_coverage.json"].source.contains("FutureApi"));

        // Missing [Exposed=Window] interface fails closed.
        let empty_absent = AbsentManifest {
            webref_revision: "rev".to_owned(),
            absent: BTreeMap::new(),
        };
        assert!(generate_bindings(&corpus, &empty_absent, &[]).is_err());

        // Stale absent entry for a non-[Exposed=Window] interface fails closed.
        let mut stale_absent = sample_absent();
        stale_absent.absent.insert(
            "WorkerOnly".to_owned(),
            AbsentInterfaceEntry {
                spec: "worker.idl".to_owned(),
                owner: "JS-23".to_owned(),
                reason: "stale".to_owned(),
            },
        );
        assert!(generate_bindings(&corpus, &stale_absent, &[]).is_err());

        // Unresolvable native map entry fails closed.
        let bad_map = [NativeMapEntry {
            native_id: "N_NO_SUCH".to_owned(),
            interface: "Node".to_owned(),
            member: "nope".to_owned(),
            is_static: false,
        }];
        assert!(generate_bindings(&corpus, &absent, &bad_map).is_err());

        // Round-trip write/check and negative controls on tampered/extra files.
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ae-specgen-dom01-{nonce}"));
        write_bindings_dir(&dir, &files).expect("write");
        check_bindings_dir(&dir, &files).expect("clean check");

        fs::write(dir.join("dom.rs"), "// tampered\n").expect("tamper");
        assert!(check_bindings_dir(&dir, &files).is_err());
        write_bindings_dir(&dir, &files).expect("restore");
        fs::write(dir.join("stray.rs"), "// stale\n").expect("stray");
        assert!(check_bindings_dir(&dir, &files).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
