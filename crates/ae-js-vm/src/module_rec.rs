//! Module graph records and export resolution.
//!
//! Spec: ECMA-262 §16.2.1.6 (`ResolveExport`, `GetExportedNames`). The tables
//! are plain data so linking can fail with a resolution error before any
//! module body runs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};
use std::sync::Arc;

use ae_js_syntax::{ModuleItem, Script, Stmt};

use crate::import_map::ImportMap;

/// Indirect binding name for a source-phase import (`~source~`).
pub(crate) const SOURCE_BINDING: &str = "*source*";
/// Host module id that provides a `%AbstractModuleSource%` instance.
///
/// Test262 resolves the specifier `'<module source>'` to one shared module
/// record. Ordinary source-text modules do not expose a source phase.
pub(crate) const HOST_MODULE_SOURCE: &str = "<module source>";

/// One requested module edge after specifier resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ImportRec {
    /// Local binding. Empty for a side-effect import.
    pub local: String,
    /// `"*"` for a namespace import, otherwise the export name.
    pub import: String,
    /// Index of the requested module in the prepared graph.
    pub request: usize,
    /// Namespace import. The local binding holds the namespace object.
    pub namespace: bool,
    /// `import defer * as`. The namespace is deferred and does not evaluate the module.
    pub deferred: bool,
}

/// One export entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExportRec {
    /// A local binding exported under `name`.
    Local { name: String, local: String },
    /// `export { import as name } from`.
    Indirect {
        name: String,
        import: String,
        request: usize,
    },
    /// `export * from`.
    Star { request: usize },
    /// `export * as name from`, or a re-export of a namespace import.
    /// `deferred` is the `import defer * as` phase of that import.
    StarAs {
        name: String,
        request: usize,
        deferred: bool,
    },
}

/// A module after parsing, compilation is separate.
#[derive(Debug, Clone)]
pub(crate) struct PreparedModule {
    /// Stable id. Relative specifiers resolve against it.
    pub id: String,
    /// Parsed module (shared via `Arc` so extending the module graph on dynamic
    /// `import()` never deep-clones previously parsed ASTs).
    pub script: Arc<Script>,
    /// Import bindings.
    pub imports: Vec<ImportRec>,
    /// Export entries.
    pub exports: Vec<ExportRec>,
    /// Modules this one requests, in source order, without duplicates.
    pub deps: Vec<usize>,
    /// [[RequestedModules]] in source order. The bool is the defer phase.
    /// The same module may appear twice when it is both deferred and eager.
    pub edges: Vec<(usize, bool)>,
    /// Source of a JSON module. `None` unless this record is `type: "json"`.
    ///
    /// `ParseJSONModule` turns this text into the `default` export. The script
    /// is the synthetic `export default null` record that holds that binding.
    pub json: Option<String>,
    /// Source of a text module. `None` unless this record is `type: "text"`.
    ///
    /// `CreateTextModule` exports this string as `default`. The same path can
    /// also have a source-text record; the two are different modules.
    pub text: Option<String>,
    /// File bytes of a bytes module. `None` unless this record is
    /// `type: "bytes"`.
    ///
    /// `CreateBytesModule` copies these bytes into an immutable `ArrayBuffer`
    /// and exports a `Uint8Array` view over it as `default`. The same path can
    /// also have a source-text, text, or JSON record; each is a different
    /// module because the requested type is part of module identity.
    pub bytes: Option<Vec<u8>>,
}

/// Reads the raw bytes of a resolved `type: "bytes"` module id.
pub(crate) type ModuleBytesLoader = Box<dyn Fn(&str) -> Result<Vec<u8>, String> + Send>;

/// How a module record was requested. The path alone is not the identity:
/// one file may be both a JavaScript module and a text or JSON module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ModuleType {
    /// Source text. Parsed and evaluated as JavaScript.
    Source,
    /// `type: "json"`.
    Json,
    /// `type: "text"`.
    Text,
    /// `type: "bytes"`.
    Bytes,
}

/// One module discovered by dynamic `import()`.
pub(crate) struct NewModule {
    /// Resolved module id.
    pub id: String,
    /// File source. Empty for a bytes module.
    pub source: String,
    /// File bytes. `None` unless `kind` is [`ModuleType::Bytes`].
    pub bytes: Option<Vec<u8>>,
    /// Requested module type.
    pub kind: ModuleType,
    /// Pre-parsed AST when `kind == ModuleType::Source`, avoiding a second parse
    /// when `collect_new_sources` already parsed the module to discover imports.
    pub script: Option<Arc<Script>>,
}

/// Where an import reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedBinding {
    /// Module that owns the local binding.
    pub module: usize,
    /// Local binding name in that module.
    pub local: String,
}

/// Failure while linking the graph. Test262 reports this as `resolution`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolveError {
    /// Diagnostic.
    pub message: String,
}

/// A module whose record was discovered but not yet linked.
struct DiscoveredModule {
    id: String,
    script: Script,
    json: Option<String>,
    text: Option<String>,
    bytes: Option<Vec<u8>>,
    kind: ModuleType,
}

impl DiscoveredModule {
    fn into_prepared(
        self,
        imports: Vec<ImportRec>,
        exports: Vec<ExportRec>,
        deps: Vec<usize>,
        edges: Vec<(usize, bool)>,
    ) -> PreparedModule {
        PreparedModule {
            id: self.id,
            script: Arc::new(self.script),
            imports,
            exports,
            deps,
            edges,
            json: self.json,
            text: self.text,
            bytes: self.bytes,
        }
    }
}

/// Parses `units` and resolves every specifier against `entry`.
///
/// `byte_loader` supplies the raw file bytes of `type: "bytes"` modules; text
/// modules cannot carry them because the bytes need not be valid UTF-8.
///
/// # Errors
/// A missing module, a parse error, or a failed export resolution.
pub(crate) fn prepare_graph(
    units: &[(String, String)],
    entry: &str,
    byte_loader: Option<&ModuleBytesLoader>,
) -> Result<Vec<PreparedModule>, ResolveError> {
    let mut pending = vec![(entry.to_owned(), ModuleType::Source)];
    let mut order = Vec::new();
    let mut seen = BTreeSet::new();
    while let Some((id, kind)) = pending.pop() {
        if !seen.insert((id.clone(), kind)) {
            continue;
        }
        let discovered = match kind {
            ModuleType::Json => {
                let source = provided_source(units, &id)?;
                if !crate::native::json_source_is_valid(&source) {
                    return Err(ResolveError {
                        message: format!("{id}: invalid JSON"),
                    });
                }
                DiscoveredModule {
                    id,
                    script: synthetic_default_script()?,
                    json: Some(source),
                    text: None,
                    bytes: None,
                    kind,
                }
            }
            ModuleType::Text => {
                let source = provided_source(units, &id)?;
                DiscoveredModule {
                    id,
                    script: synthetic_default_script()?,
                    json: None,
                    text: Some(source),
                    bytes: None,
                    kind,
                }
            }
            ModuleType::Bytes => {
                let loader = byte_loader.ok_or_else(|| ResolveError {
                    message: format!("module '{id}' needs a byte loader"),
                })?;
                let bytes = loader(&id).map_err(|message| ResolveError { message })?;
                DiscoveredModule {
                    id,
                    script: synthetic_default_script()?,
                    json: None,
                    text: None,
                    bytes: Some(bytes),
                    kind,
                }
            }
            ModuleType::Source => {
                let source = provided_source(units, &id)?;
                let script = ae_js_syntax::parse_module(&source).map_err(|err| ResolveError {
                    message: format!("{id}: {err}"),
                })?;
                for (request, request_kind) in typed_requests_with_map(&script, &id, None)? {
                    pending.push((request, request_kind));
                }
                DiscoveredModule {
                    id,
                    script,
                    json: None,
                    text: None,
                    bytes: None,
                    kind,
                }
            }
        };
        order.push(discovered);
    }
    let ids: Vec<String> = order.iter().map(|module| module.id.clone()).collect();
    let kinds: Vec<ModuleType> = order.iter().map(|module| module.kind).collect();
    let mut prepared = Vec::new();
    for module in order {
        let (imports, exports) = link_entries(&module.script, &module.id, &ids, &kinds, None)?;
        let RequestEdges { deps, edges } =
            request_edges(&module.script, &module.id, &ids, &kinds, None)?;
        prepared.push(module.into_prepared(imports, exports, deps, edges));
    }
    resolve_imports(&prepared)?;
    Ok(prepared)
}

/// Links `new_sources` onto `existing` using `import_map` for specifier
/// resolution. Modules already in `existing` keep their records.
///
/// # Errors
/// A parse error, an unresolvable specifier, or a failed export resolution.
pub(crate) fn extend_graph_with_map(
    existing: &[PreparedModule],
    new_modules: &[NewModule],
    import_map: Option<&ImportMap>,
) -> Result<Vec<PreparedModule>, ResolveError> {
    let mut graph = existing.to_vec();
    let base = graph.len();
    for module in new_modules {
        let (script, json_source, text_source, byte_source) = match module.kind {
            ModuleType::Json => {
                if !crate::native::json_source_is_valid(&module.source) {
                    return Err(ResolveError {
                        message: format!("{}: invalid JSON", module.id),
                    });
                }
                (
                    Arc::new(synthetic_default_script()?),
                    Some(module.source.clone()),
                    None,
                    None,
                )
            }
            ModuleType::Text => (
                Arc::new(synthetic_default_script()?),
                None,
                Some(module.source.clone()),
                None,
            ),
            ModuleType::Bytes => {
                let Some(bytes) = module.bytes.clone() else {
                    return Err(ResolveError {
                        message: format!("{}: byte loader returned no bytes", module.id),
                    });
                };
                (
                    Arc::new(synthetic_default_script()?),
                    None,
                    None,
                    Some(bytes),
                )
            }
            ModuleType::Source => {
                let script = if let Some(parsed) = &module.script {
                    Arc::clone(parsed)
                } else {
                    Arc::new(ae_js_syntax::parse_module(&module.source).map_err(|err| {
                        ResolveError {
                            message: format!("{}: {err}", module.id),
                        }
                    })?)
                };
                (script, None, None, None)
            }
        };
        graph.push(PreparedModule {
            id: module.id.clone(),
            script,
            imports: Vec::new(),
            exports: Vec::new(),
            deps: Vec::new(),
            edges: Vec::new(),
            json: json_source,
            text: text_source,
            bytes: byte_source,
        });
    }
    let ids: Vec<String> = graph.iter().map(|module| module.id.clone()).collect();
    let kinds: Vec<ModuleType> = graph.iter().map(module_record_type).collect();
    for index in base..graph.len() {
        let id = graph[index].id.clone();
        let (imports, exports) = link_entries(&graph[index].script, &id, &ids, &kinds, import_map)?;
        let RequestEdges { deps, edges } =
            request_edges(&graph[index].script, &id, &ids, &kinds, import_map)?;
        graph[index].imports = imports;
        graph[index].exports = exports;
        graph[index].deps = deps;
        graph[index].edges = edges;
    }
    resolve_imports(&graph)?;
    Ok(graph.split_off(base))
}

/// `export default null` record that holds a synthetic module's `default` export.
fn synthetic_default_script() -> Result<Script, ResolveError> {
    ae_js_syntax::parse_module("export default null;").map_err(|err| ResolveError {
        message: format!("synthetic module shell: {err}"),
    })
}

pub(crate) fn module_record_type(module: &PreparedModule) -> ModuleType {
    if module.json.is_some() {
        ModuleType::Json
    } else if module.text.is_some() {
        ModuleType::Text
    } else if module.bytes.is_some() {
        ModuleType::Bytes
    } else {
        ModuleType::Source
    }
}

/// The module type a request selects with its `type` attribute.
pub(crate) fn module_type(attributes: &[(String, String)]) -> ModuleType {
    match attributes
        .iter()
        .find(|(key, _)| key == "type")
        .map(|(_, value)| value.as_str())
    {
        Some("json") => ModuleType::Json,
        Some("text") => ModuleType::Text,
        Some("bytes") => ModuleType::Bytes,
        _ => ModuleType::Source,
    }
}

/// Every module this script requests, with the type selected by its attributes.
pub(crate) fn typed_requests_with_map(
    script: &Script,
    id: &str,
    import_map: Option<&ImportMap>,
) -> Result<Vec<(String, ModuleType)>, ResolveError> {
    let mut requests = Vec::new();
    for stmt in &script.body {
        let Stmt::Module(item) = stmt else {
            continue;
        };
        let (specifier, attributes) = match item {
            ModuleItem::Import {
                specifier,
                attributes,
                ..
            }
            | ModuleItem::ExportAll {
                specifier,
                attributes,
                ..
            } => (specifier, attributes),
            ModuleItem::ExportNames {
                from: Some(specifier),
                attributes,
                ..
            } => (specifier, attributes),
            _ => continue,
        };
        requests.push((
            resolve_specifier_with_map(id, specifier, import_map)?,
            module_type(attributes),
        ));
    }
    Ok(requests)
}

struct ImportedName {
    specifier: String,
    import: String,
    kind: ModuleType,
}

fn link_entries(
    script: &Script,
    id: &str,
    ids: &[String],
    kinds: &[ModuleType],
    import_map: Option<&ImportMap>,
) -> Result<(Vec<ImportRec>, Vec<ExportRec>), ResolveError> {
    let mut imports = Vec::new();
    let mut exports = Vec::new();
    // Local name of an import, and the module plus import name it resolves through.
    // `import` is `"*"` for a namespace import. Re-exporting that local name is an
    // indirect export of the original binding, not a new local one (ECMA-262
    // §16.2.1.7.1 step 10.1.ii).
    let mut imported: BTreeMap<String, ImportedName> = BTreeMap::new();
    for stmt in &script.body {
        let Stmt::Module(ModuleItem::Import {
            default_bind,
            names,
            namespace,
            specifier,
            attributes,
            source_phase,
            deferred,
            ..
        }) = stmt
        else {
            continue;
        };
        let _ = source_phase;
        let resolved = resolve_specifier_with_map(id, specifier, import_map)?;
        let kind = module_type(attributes);
        let record = |import: String| ImportedName {
            specifier: resolved.clone(),
            import,
            kind,
        };
        if *source_phase {
            if let Some(local) = default_bind {
                imported.insert(local.clone(), record(SOURCE_BINDING.to_owned()));
            }
            continue;
        }
        if let Some(local) = default_bind {
            imported.insert(local.clone(), record("default".to_owned()));
        }
        for (import, local) in names {
            imported.insert(local.clone(), record(import.clone()));
        }
        if let Some(local) = namespace {
            // Re-exporting the local is an indirect namespace export. The
            // defer phase selects [[DeferredNamespace]] rather than [[Namespace]].
            let import_name = if *deferred { "*defer*" } else { "*" };
            imported.insert(local.clone(), record(import_name.to_owned()));
        }
    }
    for stmt in &script.body {
        let Stmt::Module(item) = stmt else {
            continue;
        };
        match item {
            ModuleItem::Import {
                default_bind,
                names,
                namespace,
                specifier,
                attributes,
                source_phase,
                deferred,
                ..
            } => {
                let request = index_of_kind(
                    ids,
                    kinds,
                    &resolve_specifier_with_map(id, specifier, import_map)?,
                    module_type(attributes),
                )?;
                if *source_phase {
                    if let Some(local) = default_bind {
                        imports.push(ImportRec {
                            local: local.clone(),
                            import: SOURCE_BINDING.to_owned(),
                            request,
                            namespace: false,
                            deferred: false,
                        });
                    }
                    continue;
                }
                if let Some(local) = default_bind {
                    imports.push(ImportRec {
                        local: local.clone(),
                        import: "default".to_owned(),
                        request,
                        namespace: false,
                        deferred: false,
                    });
                }
                for (imported, local) in names {
                    imports.push(ImportRec {
                        local: local.clone(),
                        import: imported.clone(),
                        request,
                        namespace: false,
                        deferred: false,
                    });
                }
                if let Some(local) = namespace {
                    imports.push(ImportRec {
                        local: local.clone(),
                        import: "*".to_owned(),
                        request,
                        namespace: true,
                        deferred: *deferred,
                    });
                }
                if default_bind.is_none() && names.is_empty() && namespace.is_none() {
                    imports.push(ImportRec {
                        local: String::new(),
                        import: String::new(),
                        request,
                        namespace: false,
                        deferred: false,
                    });
                }
            }
            ModuleItem::ExportDecl(inner) => push_decl_exports(inner, &mut exports),
            ModuleItem::ExportNames {
                names,
                from,
                attributes,
                ..
            } => {
                if let Some(specifier) = from {
                    let request = index_of_kind(
                        ids,
                        kinds,
                        &resolve_specifier_with_map(id, specifier, import_map)?,
                        module_type(attributes),
                    )?;
                    for (imported, exported) in names {
                        exports.push(ExportRec::Indirect {
                            name: exported.clone(),
                            import: imported.clone(),
                            request,
                        });
                    }
                } else {
                    for (local, exported) in names {
                        if let Some(binding) = imported.get(local) {
                            let request =
                                index_of_kind(ids, kinds, &binding.specifier, binding.kind)?;
                            let import = &binding.import;
                            if import == "*" || import == "*defer*" {
                                exports.push(ExportRec::StarAs {
                                    name: exported.clone(),
                                    request,
                                    deferred: import == "*defer*",
                                });
                            } else {
                                exports.push(ExportRec::Indirect {
                                    name: exported.clone(),
                                    import: import.clone(),
                                    request,
                                });
                            }
                        } else {
                            exports.push(ExportRec::Local {
                                name: exported.clone(),
                                local: local.clone(),
                            });
                        }
                    }
                }
            }
            ModuleItem::ExportAll {
                specifier,
                namespace,
                attributes,
                ..
            } => {
                let request = index_of_kind(
                    ids,
                    kinds,
                    &resolve_specifier_with_map(id, specifier, import_map)?,
                    module_type(attributes),
                )?;
                if let Some(name) = namespace {
                    exports.push(ExportRec::StarAs {
                        name: name.clone(),
                        request,
                        deferred: false,
                    });
                } else {
                    exports.push(ExportRec::Star { request });
                }
            }
            ModuleItem::ExportDefault { decl, .. } => {
                exports.push(ExportRec::Local {
                    name: "default".to_owned(),
                    local: default_local(decl.as_deref()),
                });
            }
        }
    }
    Ok((imports, exports))
}

fn default_local(decl: Option<&Stmt>) -> String {
    if let Some(Stmt::Function { func, .. }) = decl
        && let Some(name) = &func.name
    {
        return name.clone();
    }
    "*default*".to_owned()
}

fn push_decl_exports(stmt: &Stmt, exports: &mut Vec<ExportRec>) {
    let mut names = Vec::new();
    match stmt {
        Stmt::Function { func, .. } => {
            if let Some(name) = &func.name {
                names.push(name.clone());
            }
        }
        Stmt::Class(class) => {
            if let Some(name) = &class.name {
                names.push(name.clone());
            }
        }
        Stmt::Var { decls, .. } => {
            for decl in decls {
                bound(decl, &mut names);
            }
        }
        _ => {}
    }
    for name in names {
        exports.push(ExportRec::Local {
            name: name.clone(),
            local: name,
        });
    }
}

fn bound(decl: &ae_js_syntax::VarDecl, names: &mut Vec<String>) {
    let mut stack = vec![&decl.binding];
    while let Some(binding) = stack.pop() {
        match binding {
            ae_js_syntax::Binding::Ident(name) => names.push(name.clone()),
            ae_js_syntax::Binding::Array { elements, rest } => {
                if let Some(rest) = rest {
                    stack.push(rest);
                }
                for element in elements.iter().rev().flatten() {
                    stack.push(&element.binding);
                }
            }
            ae_js_syntax::Binding::Object { props, rest } => {
                if let Some(rest) = rest {
                    stack.push(rest);
                }
                for prop in props.iter().rev() {
                    stack.push(&prop.binding);
                }
            }
        }
    }
}

struct RequestEdges {
    deps: Vec<usize>,
    edges: Vec<(usize, bool)>,
}

/// [[RequestedModules]] with the defer phase, deduped by `(module, phase)`.
fn request_edges(
    script: &Script,
    id: &str,
    ids: &[String],
    kinds: &[ModuleType],
    import_map: Option<&ImportMap>,
) -> Result<RequestEdges, ResolveError> {
    let mut edges = Vec::new();
    for stmt in &script.body {
        let Stmt::Module(item) = stmt else {
            continue;
        };
        let (specifier, deferred, attributes) = match item {
            ModuleItem::Import {
                specifier,
                deferred,
                attributes,
                ..
            } => (specifier, *deferred, attributes),
            ModuleItem::ExportAll {
                specifier,
                attributes,
                ..
            } => (specifier, false, attributes),
            ModuleItem::ExportNames {
                from: Some(specifier),
                attributes,
                ..
            } => (specifier, false, attributes),
            _ => continue,
        };
        let request = index_of_kind(
            ids,
            kinds,
            &resolve_specifier_with_map(id, specifier, import_map)?,
            module_type(attributes),
        )?;
        let edge = (request, deferred);
        if !edges.contains(&edge) {
            edges.push(edge);
        }
    }
    let mut deps = Vec::new();
    for (request, _) in &edges {
        if !deps.contains(request) {
            deps.push(*request);
        }
    }
    Ok(RequestEdges { deps, edges })
}

fn provided_source(units: &[(String, String)], id: &str) -> Result<String, ResolveError> {
    if id == HOST_MODULE_SOURCE {
        return Ok(String::new());
    }
    units
        .iter()
        .find(|(unit_id, _)| unit_id == id)
        .map(|(_, source)| source.clone())
        .ok_or_else(|| ResolveError {
            message: format!("module '{id}' was not provided"),
        })
}

fn index_of_kind(
    ids: &[String],
    kinds: &[ModuleType],
    id: &str,
    kind: ModuleType,
) -> Result<usize, ResolveError> {
    ids.iter()
        .zip(kinds)
        .position(|(found, module_kind)| found == id && *module_kind == kind)
        .ok_or_else(|| ResolveError {
            message: format!("module '{id}' was not loaded"),
        })
}

/// Resolves `spec` against `base` without an import map.
///
/// # Errors
/// The specifier is a bare specifier or invalid URL/path.
pub(crate) fn resolve_specifier(base: &str, spec: &str) -> Result<String, ResolveError> {
    resolve_specifier_with_map(base, spec, None)
}

/// Resolves `spec` against `base` (either a WHATWG URL or a module path),
/// consulting `import_map` first when present.
///
/// Spec: WHATWG HTML §8.1.6.7 ("resolve a module specifier") when `base` parses
/// as a URL; otherwise ECMA-262 / Test262 path resolution relative to `base`.
///
/// # Errors
/// The specifier is a bare specifier, blocked by a `null` import map entry, or
/// an invalid URL/path.
pub(crate) fn resolve_specifier_with_map(
    base: &str,
    spec: &str,
    import_map: Option<&ImportMap>,
) -> Result<String, ResolveError> {
    if spec == HOST_MODULE_SOURCE {
        return Ok(HOST_MODULE_SOURCE.to_owned());
    }
    if let Some(map) = import_map
        && let Some(mapped) = map
            .resolve(base, spec)
            .map_err(|message| ResolveError { message })?
    {
        return Ok(mapped);
    }
    if let Ok(base_url) = ae_url::Url::parse(base) {
        if spec.starts_with('/')
            || spec.starts_with("./")
            || spec.starts_with("../")
            || spec == "."
            || spec == ".."
            || ae_url::Url::parse(spec).is_ok()
        {
            return ae_url::Url::parse_with_base(spec, Some(&base_url))
                .map(|url| url.href())
                .map_err(|err| ResolveError {
                    message: format!("cannot resolve module specifier '{spec}': {err}"),
                });
        }
        return Err(ResolveError {
            message: format!("cannot resolve module specifier '{spec}'"),
        });
    }
    if let Ok(url) = ae_url::Url::parse(spec) {
        return Ok(url.href());
    }
    if !(spec.starts_with('.') || spec.starts_with('/')) {
        return Err(ResolveError {
            message: format!("cannot resolve module specifier '{spec}'"),
        });
    }
    let base_path = Path::new(base);
    let joined = if spec.starts_with('/') {
        Path::new(spec).to_path_buf()
    } else {
        base_path
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join(spec)
    };
    Ok(normalize_path(&joined))
}

fn normalize_path(path: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut absolute = false;
    for component in path.components() {
        match component {
            Component::RootDir => {
                absolute = true;
                parts.clear();
            }
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::Prefix(_) => {}
        }
    }
    if absolute {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

fn resolve_imports(modules: &[PreparedModule]) -> Result<(), ResolveError> {
    for (index, module) in modules.iter().enumerate() {
        for import in &module.imports {
            if import.local.is_empty() || import.namespace || import.import == SOURCE_BINDING {
                continue;
            }
            match resolve_export(modules, import.request, &import.import) {
                ExportResolution::Found(_) => {}
                ExportResolution::Ambiguous => {
                    return Err(ResolveError {
                        message: format!(
                            "ambiguous export '{}' imported by '{}'",
                            import.import, module.id
                        ),
                    });
                }
                ExportResolution::Missing => {
                    return Err(ResolveError {
                        message: format!(
                            "module '{}' has no export '{}' required by '{}'",
                            modules[import.request].id, import.import, module.id
                        ),
                    });
                }
            }
        }
        for export in &module.exports {
            let ExportRec::Indirect {
                import, request, ..
            } = export
            else {
                continue;
            };
            if import == SOURCE_BINDING {
                let _ = request;
                continue;
            }
            match resolve_export(modules, *request, import) {
                ExportResolution::Found(_) => {}
                ExportResolution::Ambiguous => {
                    return Err(ResolveError {
                        message: format!("ambiguous export '{import}'"),
                    });
                }
                ExportResolution::Missing => {
                    return Err(ResolveError {
                        message: format!(
                            "module '{}' has no export '{import}'",
                            modules[*request].id
                        ),
                    });
                }
            }
        }
        let _ = index;
    }
    Ok(())
}

#[derive(Clone, PartialEq, Eq)]
enum ExportResolution {
    Found(ResolvedBinding),
    Missing,
    Ambiguous,
}

/// Resolves `name` exported by `module` iteratively so deep re-export chains
/// cannot overflow the call stack.
fn resolve_export(
    modules: &[PreparedModule],
    start_module: usize,
    start_name: &str,
) -> ExportResolution {
    let mut visited = BTreeSet::new();
    let mut work = vec![(start_module, start_name.to_owned())];
    let mut found: Option<ResolvedBinding> = None;
    let mut root_phase = true;

    while let Some((mut module, mut name)) = work.pop() {
        let matched = loop {
            if !visited.insert((module, name.clone())) {
                break None;
            }
            let record = &modules[module];
            let mut next_indirect = None;
            let mut direct = None;
            for export in &record.exports {
                match export {
                    ExportRec::Local {
                        name: exported,
                        local,
                    } if exported == &name => {
                        direct = Some(ResolvedBinding {
                            module,
                            local: local.clone(),
                        });
                        break;
                    }
                    ExportRec::Indirect {
                        name: exported,
                        import,
                        request,
                    } if exported == &name => {
                        if import == SOURCE_BINDING {
                            direct = Some(ResolvedBinding {
                                module: *request,
                                local: SOURCE_BINDING.to_owned(),
                            });
                        } else {
                            next_indirect = Some((*request, import.clone()));
                        }
                        break;
                    }
                    ExportRec::StarAs {
                        name: exported,
                        request,
                        deferred,
                    } if exported == &name => {
                        direct = Some(ResolvedBinding {
                            module: *request,
                            local: if *deferred {
                                "*deferred-namespace*".to_owned()
                            } else {
                                "*namespace*".to_owned()
                            },
                        });
                        break;
                    }
                    _ => {}
                }
            }
            if let Some(binding) = direct {
                break Some(binding);
            }
            if let Some((next_module, next_name)) = next_indirect {
                module = next_module;
                name = next_name;
                continue;
            }
            if name != "default" {
                for export in &record.exports {
                    if let ExportRec::Star { request } = export {
                        work.push((*request, name.clone()));
                    }
                }
            }
            break None;
        };
        if let Some(binding) = matched {
            if root_phase {
                return ExportResolution::Found(binding);
            }
            if let Some(previous) = &found
                && (previous.module != binding.module || previous.local != binding.local)
            {
                return ExportResolution::Ambiguous;
            }
            found = Some(binding);
        }
        root_phase = false;
    }
    found.map_or(ExportResolution::Missing, ExportResolution::Found)
}

/// Spec: ECMA-262 §10.4.6.11, GetModuleNamespace. Exclude ambiguous
/// star exports and sort the remaining names by UTF-16 code unit.
pub(crate) fn namespace_exports(
    modules: &[PreparedModule],
    module: usize,
) -> Result<Vec<(String, ResolvedBinding)>, ResolveError> {
    let mut names = BTreeSet::new();
    collect_exported_names(modules, module, &mut names);
    let mut exports = Vec::with_capacity(names.len());
    for name in names {
        if let ExportResolution::Found(binding) = resolve_export(modules, module, &name) {
            exports.push((name, binding));
        }
    }
    exports.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
    Ok(exports)
}

fn collect_exported_names(modules: &[PreparedModule], root: usize, names: &mut BTreeSet<String>) {
    let mut visited = BTreeSet::new();
    let mut stack = vec![(root, false)];
    while let Some((module, via_star)) = stack.pop() {
        if !visited.insert((module, via_star)) {
            continue;
        }
        for export in &modules[module].exports {
            match export {
                ExportRec::Local { name, .. }
                | ExportRec::Indirect { name, .. }
                | ExportRec::StarAs { name, .. } => {
                    if !via_star || name != "default" {
                        names.insert(name.clone());
                    }
                }
                ExportRec::Star { request } => {
                    stack.push((*request, true));
                }
            }
        }
    }
}

/// The resolved target of a named import. Namespace imports are not included.
///
/// # Errors
/// The export is missing or ambiguous. [`prepare_graph`] already rejects those.
pub(crate) fn resolved_import(
    modules: &[PreparedModule],
    import: &ImportRec,
) -> Result<ResolvedBinding, ResolveError> {
    match resolve_export(modules, import.request, &import.import) {
        ExportResolution::Found(binding) => Ok(binding),
        ExportResolution::Ambiguous => Err(ResolveError {
            message: format!("ambiguous export '{}'", import.import),
        }),
        ExportResolution::Missing => Err(ResolveError {
            message: format!("missing export '{}'", import.import),
        }),
    }
}
