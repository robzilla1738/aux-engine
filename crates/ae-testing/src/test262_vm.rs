//! In-process Test262 execution on real `ae-js-vm` realms.
//!
//! The adapter implements the Test262 harness contract as far as the current JavaScript
//! engine honestly can: every non-raw test runs in a fresh realm after `assert.js`, `sta.js`,
//! and the test's declared includes; strict variants use the exact `"use strict";\n` prefix
//! required by Test262; and module, async, or missing-language capabilities are explicit
//! harness errors rather than passes. Spec: Test262 INTERPRETING.md (Test Execution, Strict
//! Mode, `includes`, and `flags`) and Aux Engine SPEC §24.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use ae_js_syntax::{
    Arg, Binding, BindingElement, BindingProp, Class, ClassElement, Expr, ForInit, ForLeft, Func,
    ObjProp, PropKey, Stmt, SwitchCase, TemplatePart, parse_script,
};
use ae_js_vm::{EvalOutcome, Realm, VmError};

use crate::test262::{
    JsCompletion, Test262Case, Test262ExecutionError, Test262Executor, Test262FrontMatter,
    Test262Tier, completion_satisfies_metadata,
};

const DEFAULT_INCLUDES: [&str; 2] = ["assert.js", "sta.js"];

/// Host-defined `print` communication channel required by Test262.
///
/// The hidden array is non-configurable and non-enumerable; `print` itself is
/// writable, configurable, and non-enumerable as INTERPRETING.md requires.
const PRINT_PRELUDE: &str = r#"(function(output) {
  Object.defineProperty(globalThis, "__test262Output", {
    value: output,
    writable: false,
    enumerable: false,
    configurable: false
  });
  var defineProperty = Object.defineProperty;
  var toString = String;
  Object.defineProperty(globalThis, "print", {
    value: function(message) {
      defineProperty(output, output.length, {
        value: toString(message),
        writable: true,
        enumerable: true,
        configurable: true
      });
    },
    writable: true,
    enumerable: false,
    configurable: true
  });
})([]);
"#;

/// In-process Test262 executor backed by real Tier 0 `ae-js-vm` realms.
///
/// A fresh realm is constructed for every required strictness variant. The executor does not
/// substitute Tier 0 for absent JIT tiers: tiers 1–3 return visible harness errors until those
/// execution engines exist and can be driven without changing script/harness state semantics.
pub struct AeJsVmTest262Executor {
    harness_dir: PathBuf,
    harness_files: BTreeMap<String, String>,
}

impl fmt::Debug for AeJsVmTest262Executor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AeJsVmTest262Executor")
            .field("harness_dir", &self.harness_dir)
            .field("harness_file_count", &self.harness_files.len())
            .finish()
    }
}

impl AeJsVmTest262Executor {
    /// Loads every `.js` file below the explicit Test262 harness directory.
    ///
    /// Includes are loaded once up front so corpus execution is deterministic and cannot be
    /// affected by concurrent harness-directory edits. Include lookup still uses the exact names
    /// requested by each test; no corpus or include path is guessed.
    ///
    /// # Errors
    /// Returns [`Test262ExecutionError`] when the harness directory or a harness file cannot be
    /// read, is not UTF-8, or has a non-Unicode relative path component.
    pub fn new(harness_dir: impl AsRef<Path>) -> Result<Self, Test262ExecutionError> {
        let harness_dir = harness_dir.as_ref().canonicalize().map_err(|err| {
            execution_error(format!(
                "canonicalize harness directory {}: {err}",
                harness_dir.as_ref().display()
            ))
        })?;
        if !harness_dir.is_dir() {
            return Err(execution_error(format!(
                "harness path {} is not a directory",
                harness_dir.display()
            )));
        }
        let mut harness_files = BTreeMap::new();
        load_harness_files(&harness_dir, &harness_dir, &mut harness_files)?;
        Ok(Self {
            harness_dir,
            harness_files,
        })
    }

    /// Explicit harness directory used by this executor.
    #[must_use]
    pub fn harness_dir(&self) -> &Path {
        &self.harness_dir
    }

    fn execute_tier0(&self, case: &Test262Case) -> Result<JsCompletion, Test262ExecutionError> {
        validate_mode_flags(case)?;
        if case.metadata.flags.contains("module") {
            return Err(execution_error(
                "module execution is unavailable: ae-js-vm has no module loader or linker",
            ));
        }
        if let Some((feature, reason)) = case
            .metadata
            .features
            .iter()
            .find_map(|feature| unsupported_feature(feature).map(|reason| (feature, reason)))
        {
            return Err(execution_error(format!(
                "feature '{feature}' is unavailable: {reason}"
            )));
        }
        if let Some(name) = unsupported_source_capability(case) {
            return Err(execution_error(format!(
                "host or engine capability '{name}' referenced by the test is unavailable"
            )));
        }

        let mut completions = Vec::new();
        for strict in strict_modes(&case.metadata) {
            completions.push(self.execute_variant(case, strict)?);
        }
        aggregate_mode_completions(&case.metadata, completions)
    }

    fn execute_variant(
        &self,
        case: &Test262Case,
        strict: bool,
    ) -> Result<JsCompletion, Test262ExecutionError> {
        let mut realm = Realm::new().map_err(|err| {
            execution_error(format!(
                "create an ae-js-vm realm for {}: {err}",
                case.test_id
            ))
        })?;
        // A pathological or non-terminating program must not consume a worker
        // forever: one hundred million bytecode instructions is orders of
        // magnitude beyond any legitimate Test262 test and bounds the worst
        // case cooperatively. Fuel exhaustion surfaces as a host error and is
        // counted as a failure, never a pass.
        realm.set_instruction_fuel(100_000_000);
        if let Err(err) = realm.eval(PRINT_PRELUDE) {
            return Err(execution_error(format!(
                "host print prelude did not complete normally: {err}"
            )));
        }
        if !case.metadata.flags.contains("raw") {
            for include in harness_include_names(&case.metadata) {
                let key = normalize_include_name(include)?;
                let source = self.harness_files.get(&key).ok_or_else(|| {
                    execution_error(format!(
                        "harness include '{include}' was not found below {}",
                        self.harness_dir.display()
                    ))
                })?;
                if let Err(err) = realm.eval(source) {
                    return Err(execution_error(format!(
                        "harness include '{include}' did not complete normally: {err}"
                    )));
                }
            }
        }
        let strict_source;
        let source = if strict {
            strict_source = format!("\"use strict\";\n{}", case.source);
            strict_source.as_str()
        } else {
            case.source.as_str()
        };
        let completion = realm.eval(source);
        if case.metadata.flags.contains("async") {
            async_completion_from_vm(&mut realm, completion)
        } else {
            completion_from_vm(completion)
        }
    }
}

fn async_completion_from_vm(
    realm: &mut Realm,
    result: Result<EvalOutcome, VmError>,
) -> Result<JsCompletion, Test262ExecutionError> {
    if let completion @ Err(VmError::Exception { .. }) = result {
        return completion_from_vm(completion);
    }
    result.map_err(|err| {
        execution_error(format!(
            "async test host or parser failure before completion: {err}"
        ))
    })?;
    let output = realm
        .eval("__test262Output.length === 0 ? '' : __test262Output[0]")
        .map_err(|err| {
            execution_error(format!(
                "async completion observer did not complete normally: {err}"
            ))
        })?
        .value;
    if output == "Test262:AsyncTestComplete" {
        return Ok(JsCompletion::Normal);
    }
    if let Some(message) = output.strip_prefix("Test262:AsyncTestFailure:") {
        return Ok(JsCompletion::Throw {
            error_type: "Test262Error".to_owned(),
            message: Some(message.trim_start().to_owned()),
        });
    }
    Ok(JsCompletion::Throw {
        error_type: "Test262Error".to_owned(),
        message: Some(if output.is_empty() {
            "async test completed all available jobs without calling print".to_owned()
        } else {
            format!("async test produced unrecognized completion output: {output}")
        }),
    })
}

impl Test262Executor for AeJsVmTest262Executor {
    fn execute(
        &self,
        tier: Test262Tier,
        case: &Test262Case,
    ) -> Result<JsCompletion, Test262ExecutionError> {
        if tier != Test262Tier::Tier0Interpreter {
            return Err(execution_error(format!(
                "{} is unavailable: this adapter only executes the real ae-js-vm Tier 0 interpreter",
                tier.report_label()
            )));
        }
        self.execute_tier0(case)
    }
}

fn execution_error(message: impl Into<String>) -> Test262ExecutionError {
    Test262ExecutionError {
        message: message.into(),
    }
}

fn load_harness_files(
    root: &Path,
    directory: &Path,
    files: &mut BTreeMap<String, String>,
) -> Result<(), Test262ExecutionError> {
    let entries = fs::read_dir(directory).map_err(|err| {
        execution_error(format!(
            "list harness directory {}: {err}",
            directory.display()
        ))
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            execution_error(format!(
                "read harness directory entry in {}: {err}",
                directory.display()
            ))
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|err| {
            execution_error(format!("inspect harness path {}: {err}", path.display()))
        })?;
        if file_type.is_dir() {
            load_harness_files(root, &path, files)?;
        } else if file_type.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("js")
        {
            let key = harness_key(root, &path)?;
            let source = fs::read_to_string(&path).map_err(|err| {
                execution_error(format!("read harness file {}: {err}", path.display()))
            })?;
            files.insert(key, source);
        }
    }
    Ok(())
}

fn harness_key(root: &Path, path: &Path) -> Result<String, Test262ExecutionError> {
    let relative = path.strip_prefix(root).map_err(|_| {
        execution_error(format!(
            "harness file {} escaped harness root {}",
            path.display(),
            root.display()
        ))
    })?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_str().ok_or_else(|| {
                    execution_error(format!(
                        "harness path {} has a non-Unicode component",
                        path.display()
                    ))
                })?;
                parts.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(execution_error(format!(
                    "harness path {} has an invalid relative component",
                    path.display()
                )));
            }
        }
    }
    if parts.is_empty() {
        return Err(execution_error(format!(
            "harness file {} has an empty relative path",
            path.display()
        )));
    }
    Ok(parts.join("/"))
}

fn normalize_include_name(include: &str) -> Result<String, Test262ExecutionError> {
    let path = Path::new(include);
    if include.is_empty() || path.is_absolute() {
        return Err(execution_error(format!(
            "harness include '{include}' is empty or absolute"
        )));
    }
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_str().ok_or_else(|| {
                    execution_error(format!(
                        "harness include '{include}' has a non-Unicode component"
                    ))
                })?;
                parts.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(execution_error(format!(
                    "harness include '{include}' escapes the harness directory"
                )));
            }
        }
    }
    if parts.is_empty() {
        return Err(execution_error(format!(
            "harness include '{include}' does not name a file"
        )));
    }
    Ok(parts.join("/"))
}

fn harness_include_names(metadata: &Test262FrontMatter) -> impl Iterator<Item = &str> {
    DEFAULT_INCLUDES
        .iter()
        .copied()
        .chain(
            metadata
                .flags
                .contains("async")
                .then_some("doneprintHandle.js"),
        )
        .chain(metadata.includes.iter().map(String::as_str))
}

fn validate_mode_flags(case: &Test262Case) -> Result<(), Test262ExecutionError> {
    let raw = case.metadata.flags.contains("raw");
    let no_strict = case.metadata.flags.contains("noStrict");
    let only_strict = case.metadata.flags.contains("onlyStrict");
    if no_strict && only_strict {
        return Err(execution_error(
            "metadata contains contradictory noStrict and onlyStrict flags",
        ));
    }
    if raw && (no_strict || only_strict) {
        return Err(execution_error(
            "metadata contains contradictory raw and strictness flags",
        ));
    }
    Ok(())
}

fn strict_modes(metadata: &Test262FrontMatter) -> Vec<bool> {
    if metadata.flags.contains("raw") || metadata.flags.contains("noStrict") {
        vec![false]
    } else if metadata.flags.contains("onlyStrict") {
        vec![true]
    } else {
        vec![false, true]
    }
}

fn completion_from_vm(
    result: Result<EvalOutcome, VmError>,
) -> Result<JsCompletion, Test262ExecutionError> {
    match result {
        Ok(_) => Ok(JsCompletion::Normal),
        Err(VmError::Exception { name, message }) => Ok(JsCompletion::Throw {
            error_type: name,
            message: (!message.is_empty()).then_some(message),
        }),
        Err(VmError::Syntax(message)) => parse_completion(message, "syntax"),
        Err(VmError::Compile(message)) => parse_completion(message, "compile"),
        Err(VmError::Host(message)) => Err(execution_error(format!(
            "ae-js-vm host failure during test evaluation: {message}"
        ))),
    }
}

fn parse_completion(message: String, stage: &str) -> Result<JsCompletion, Test262ExecutionError> {
    if is_capability_diagnostic(&message) {
        Err(execution_error(format!(
            "ae-js-vm {stage} capability is unavailable: {message}"
        )))
    } else {
        Ok(JsCompletion::ParseError {
            error_type: "SyntaxError".to_owned(),
            message: Some(message),
        })
    }
}

fn is_capability_diagnostic(message: &str) -> bool {
    message.contains("not implemented")
        || message.contains("not supported")
        || message.contains("not available")
        || message.contains("overflow")
        || message.contains("exceeds")
}

/// Combines the required sloppy and strict variant outcomes into one conservative case outcome.
///
/// Test262 requires both variants to satisfy the same metadata. If either does not, the first
/// non-satisfying completion is reported so the case fails. If both satisfy it but differ only in
/// diagnostic text, the shared error type is retained and the diagnostic is omitted because a
/// single matrix cell cannot truthfully represent two distinct messages.
fn aggregate_mode_completions(
    metadata: &Test262FrontMatter,
    completions: Vec<JsCompletion>,
) -> Result<JsCompletion, Test262ExecutionError> {
    let mut iter = completions.into_iter();
    let Some(first) = iter.next() else {
        return Err(execution_error(
            "test metadata produced no executable strictness variant",
        ));
    };
    let mut all = vec![first];
    all.extend(iter);
    if all.len() == 1 {
        return all.into_iter().next().ok_or_else(|| {
            execution_error("test metadata produced no executable strictness variant")
        });
    }
    if let Some(failing) = all
        .iter()
        .find(|completion| !completion_satisfies_metadata(metadata, completion))
    {
        return Ok(failing.clone());
    }
    let Some(first) = all.first() else {
        return Err(execution_error(
            "test metadata produced no executable strictness variant",
        ));
    };
    if all.iter().all(|completion| completion == first) {
        return Ok(first.clone());
    }
    Ok(canonical_successful_completion(first))
}

fn canonical_successful_completion(completion: &JsCompletion) -> JsCompletion {
    match completion {
        JsCompletion::Normal => JsCompletion::Normal,
        JsCompletion::Throw { error_type, .. } => JsCompletion::Throw {
            error_type: error_type.clone(),
            message: None,
        },
        JsCompletion::ParseError { error_type, .. } => JsCompletion::ParseError {
            error_type: error_type.clone(),
            message: None,
        },
        JsCompletion::ResolutionError { error_type, .. } => JsCompletion::ResolutionError {
            error_type: error_type.clone(),
            message: None,
        },
    }
}

/// Current engine feature boundaries that cannot be discovered reliably from metadata alone.
///
/// This is a capability declaration, not a corpus exclusion list. Positive tests in these
/// families must not accidentally pass because an unrelated error happened to match negative
/// metadata, and negative parse tests must not pass merely because the parser rejects an entire
/// unimplemented production.
fn unsupported_feature(feature: &str) -> Option<&'static str> {
    // `Intl.Era-monthcode` names the non-ISO calendar era/monthCode semantics of Temporal. They
    // are carried by `temporal_rs` and need no `Intl` object, so the feature is available.
    if feature == "Intl.Era-monthcode" {
        return None;
    }
    if feature.starts_with("Intl.") || feature == "intl-normative-optional" {
        return Some("ECMA-402 Intl is absent from ae-js-vm");
    }
    if feature.starts_with("source-phase-imports")
        || feature.starts_with("import-")
        || feature.starts_with("export-")
    {
        return Some("module loading and import/export evaluation are absent from ae-js-vm");
    }
    unsupported_feature_exact(feature)
}

fn unsupported_feature_exact(feature: &str) -> Option<&'static str> {
    match feature {
        "top-level-await" => Some("top-level await is absent from ae-js-vm"),
        "ShadowRealm" => Some("ShadowRealm is unavailable"),
        "decorators" => Some("decorators are not implemented by ae-js-syntax"),
        "dynamic-import" | "import.meta" | "json-modules" | "arbitrary-module-namespace-names" => {
            Some("module evaluation is absent from ae-js-vm")
        }
        "host-gc-required" => Some("a host-exposed GC hook is absent"),

        "regexp-duplicate-named-groups" => {
            Some("duplicate named capture groups are not implemented by ae-regex")
        }
        _ => None,
    }
}

/// Maps the name of a non-computed member access (`object.name`) to the absent capability it
/// denotes for the case being scanned.
type MemberCapability = fn(&str) -> Option<&'static str>;

fn unsupported_source_capability(case: &Test262Case) -> Option<&'static str> {
    let script = parse_script(&case.source).ok()?;
    let members: MemberCapability = if requires_ecma402_temporal_formatting(case) {
        ecma402_temporal_formatting_member
    } else {
        |_| None
    };
    script
        .body
        .iter()
        .find_map(|statement| unsupported_in_stmt(members, statement))
}

/// Whether `case` belongs to the ECMA-402 suite (`test/intl402`, see Test262 `INTERPRETING.md`)
/// and exercises Temporal.
///
/// The Temporal proposal's amendments to ECMA-402 redefine every `Temporal.*.prototype.toLocaleString` in terms of
/// `Intl.DateTimeFormat` (`Intl.DurationFormat` for durations). ae-js-vm implements the
/// ECMA-262 definitions, which return the `toString` form, so ECMA-402 expectations for those
/// methods measure an absent formatter rather than Temporal itself. The ECMA-262 suite's
/// `toLocaleString` tests are unaffected and keep running.
fn requires_ecma402_temporal_formatting(case: &Test262Case) -> bool {
    case.metadata.features.contains("Temporal")
        && case
            .path
            .components()
            .any(|component| component.as_os_str() == "intl402")
}

fn ecma402_temporal_formatting_member(name: &str) -> Option<&'static str> {
    match name {
        "toLocaleString" | "toLocaleDateString" | "toLocaleTimeString" => {
            Some("ECMA-402 Temporal locale-sensitive formatting (Intl.DateTimeFormat)")
        }
        _ => None,
    }
}

fn unsupported_global(name: &str) -> Option<&'static str> {
    match name {
        "Intl" => Some("Intl"),
        "ShadowRealm" => Some("ShadowRealm"),
        _ => None,
    }
}

fn first_capability(
    candidates: impl IntoIterator<Item = Option<&'static str>>,
) -> Option<&'static str> {
    candidates.into_iter().flatten().next()
}

fn unsupported_in_stmts(members: MemberCapability, statements: &[Stmt]) -> Option<&'static str> {
    statements
        .iter()
        .find_map(|node| unsupported_in_stmt(members, node))
}

fn unsupported_in_exprs(members: MemberCapability, expressions: &[Expr]) -> Option<&'static str> {
    expressions
        .iter()
        .find_map(|node| unsupported_in_expr(members, node))
}

fn unsupported_in_optional_expr(
    members: MemberCapability,
    expression: Option<&Expr>,
) -> Option<&'static str> {
    expression.and_then(|node| unsupported_in_expr(members, node))
}

fn unsupported_in_stmt(members: MemberCapability, statement: &Stmt) -> Option<&'static str> {
    match statement {
        Stmt::Empty | Stmt::Continue(_) | Stmt::Break(_) | Stmt::Debugger => None,
        Stmt::Block(body) => unsupported_in_stmts(members, body),
        Stmt::Expr(expression) | Stmt::Throw(expression) => {
            unsupported_in_expr(members, expression)
        }
        Stmt::Var { decls, .. } => decls.iter().find_map(|decl| {
            first_capability([
                unsupported_in_binding(members, &decl.binding),
                unsupported_in_optional_expr(members, decl.init.as_ref()),
            ])
        }),
        Stmt::If {
            test,
            consequent,
            alternate,
        } => first_capability([
            unsupported_in_expr(members, test),
            unsupported_in_stmt(members, consequent),
            alternate
                .as_deref()
                .and_then(|node| unsupported_in_stmt(members, node)),
        ]),
        Stmt::While { test, body } => first_capability([
            unsupported_in_expr(members, test),
            unsupported_in_stmt(members, body),
        ]),
        Stmt::Do { body, test } => first_capability([
            unsupported_in_stmt(members, body),
            unsupported_in_expr(members, test),
        ]),
        Stmt::For {
            init,
            test,
            update,
            body,
        } => first_capability([
            init.as_ref()
                .and_then(|node| unsupported_in_for_init(members, node)),
            unsupported_in_optional_expr(members, test.as_ref()),
            unsupported_in_optional_expr(members, update.as_ref()),
            unsupported_in_stmt(members, body),
        ]),
        Stmt::ForIn { left, right, body }
        | Stmt::ForOf {
            left, right, body, ..
        } => first_capability([
            unsupported_in_for_left(members, left),
            unsupported_in_expr(members, right),
            unsupported_in_stmt(members, body),
        ]),
        Stmt::Return(expression) => unsupported_in_optional_expr(members, expression.as_ref()),
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => first_capability([
            unsupported_in_stmts(members, block),
            handler.as_ref().and_then(|catch| {
                first_capability([
                    catch
                        .param
                        .as_ref()
                        .and_then(|node| unsupported_in_binding(members, node)),
                    unsupported_in_stmts(members, &catch.body),
                ])
            }),
            finalizer
                .as_deref()
                .and_then(|node| unsupported_in_stmts(members, node)),
        ]),
        Stmt::Function { func, .. } => unsupported_in_func(members, func),
        Stmt::Class(class) => unsupported_in_class(members, class),
        Stmt::Switch {
            discriminant,
            cases,
        } => first_capability([
            unsupported_in_expr(members, discriminant),
            cases
                .iter()
                .find_map(|node| unsupported_in_switch_case(members, node)),
        ]),
        Stmt::Label { body, .. } => unsupported_in_stmt(members, body),
        Stmt::With { object, body } => first_capability([
            unsupported_in_expr(members, object),
            unsupported_in_stmt(members, body),
        ]),
    }
}

fn unsupported_in_for_init(members: MemberCapability, init: &ForInit) -> Option<&'static str> {
    match init {
        ForInit::Decl { decls, .. } => decls.iter().find_map(|decl| {
            first_capability([
                unsupported_in_binding(members, &decl.binding),
                unsupported_in_optional_expr(members, decl.init.as_ref()),
            ])
        }),
        ForInit::Expr(expression) => unsupported_in_expr(members, expression),
    }
}

fn unsupported_in_for_left(members: MemberCapability, left: &ForLeft) -> Option<&'static str> {
    match left {
        ForLeft::Decl { binding, .. } => unsupported_in_binding(members, binding),
        ForLeft::Expr(expression) => unsupported_in_expr(members, expression),
    }
}

fn unsupported_in_switch_case(
    members: MemberCapability,
    case: &SwitchCase,
) -> Option<&'static str> {
    first_capability([
        unsupported_in_optional_expr(members, case.test.as_ref()),
        unsupported_in_stmts(members, &case.body),
    ])
}

fn unsupported_in_binding_element(
    members: MemberCapability,
    element: &BindingElement,
) -> Option<&'static str> {
    first_capability([
        unsupported_in_binding(members, &element.binding),
        unsupported_in_optional_expr(members, element.default.as_ref()),
    ])
}

fn unsupported_in_binding_prop(
    members: MemberCapability,
    prop: &BindingProp,
) -> Option<&'static str> {
    first_capability([
        unsupported_in_prop_key(members, &prop.key),
        unsupported_in_binding(members, &prop.binding),
        unsupported_in_optional_expr(members, prop.default.as_ref()),
    ])
}

fn unsupported_in_binding(members: MemberCapability, binding: &Binding) -> Option<&'static str> {
    match binding {
        Binding::Ident(_) => None,
        Binding::Array { elements, rest } => first_capability([
            elements
                .iter()
                .flatten()
                .find_map(|node| unsupported_in_binding_element(members, node)),
            rest.as_deref()
                .and_then(|node| unsupported_in_binding(members, node)),
        ]),
        Binding::Object { props, rest } => first_capability([
            props
                .iter()
                .find_map(|node| unsupported_in_binding_prop(members, node)),
            rest.as_deref()
                .and_then(|node| unsupported_in_binding(members, node)),
        ]),
    }
}

fn unsupported_in_prop_key(members: MemberCapability, key: &PropKey) -> Option<&'static str> {
    match key {
        PropKey::Computed(expression) => unsupported_in_expr(members, expression),
        PropKey::Ident(_) | PropKey::String(_) | PropKey::Number(_) | PropKey::Private(_) => None,
    }
}

fn unsupported_in_func(members: MemberCapability, func: &Func) -> Option<&'static str> {
    first_capability([
        func.params
            .iter()
            .find_map(|node| unsupported_in_binding_element(members, node)),
        func.rest
            .as_deref()
            .and_then(|node| unsupported_in_binding(members, node)),
        unsupported_in_stmts(members, &func.body),
        func.expression
            .as_deref()
            .and_then(|node| unsupported_in_expr(members, node)),
    ])
}

fn unsupported_in_class(members: MemberCapability, class: &Class) -> Option<&'static str> {
    first_capability([
        class
            .super_class
            .as_deref()
            .and_then(|node| unsupported_in_expr(members, node)),
        class.elements.iter().find_map(|element| match element {
            ClassElement::Method { key, func, .. } => first_capability([
                unsupported_in_prop_key(members, key),
                unsupported_in_func(members, func),
            ]),
            ClassElement::Field { key, init, .. } => first_capability([
                unsupported_in_prop_key(members, key),
                unsupported_in_optional_expr(members, init.as_ref()),
            ]),
            ClassElement::StaticBlock { body } => body
                .iter()
                .find_map(|node| unsupported_in_stmt(members, node)),
        }),
    ])
}

fn unsupported_in_obj_prop(members: MemberCapability, prop: &ObjProp) -> Option<&'static str> {
    match prop {
        ObjProp::Value { key, value, .. } => first_capability([
            unsupported_in_prop_key(members, key),
            unsupported_in_expr(members, value),
        ]),
        ObjProp::Method { key, func, .. } => first_capability([
            unsupported_in_prop_key(members, key),
            unsupported_in_func(members, func),
        ]),
        ObjProp::Spread(expression) => unsupported_in_expr(members, expression),
    }
}

fn unsupported_in_arg(members: MemberCapability, argument: &Arg) -> Option<&'static str> {
    match argument {
        Arg::Expr(expression) | Arg::Spread(expression) => unsupported_in_expr(members, expression),
    }
}

fn unsupported_in_expr(members: MemberCapability, expression: &Expr) -> Option<&'static str> {
    match expression {
        Expr::Ident(name) => unsupported_global(name),
        Expr::This
        | Expr::Super
        | Expr::NewTarget
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Regex { .. }
        | Expr::PrivateName(_) => None,
        Expr::Array(items) => items
            .iter()
            .flatten()
            .find_map(|node| unsupported_in_expr(members, node)),
        Expr::Object(props) => props
            .iter()
            .find_map(|node| unsupported_in_obj_prop(members, node)),
        Expr::Await(inner) | Expr::Paren(inner) | Expr::Spread(inner) => {
            unsupported_in_expr(members, inner)
        }
        Expr::Yield { value, .. } => value
            .as_deref()
            .and_then(|node| unsupported_in_expr(members, node)),
        Expr::Function(func) | Expr::Arrow(func) => unsupported_in_func(members, func),
        Expr::Class(class) => unsupported_in_class(members, class),
        Expr::Unary { argument, .. } | Expr::Update { argument, .. } => {
            unsupported_in_expr(members, argument)
        }
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => first_capability([
            unsupported_in_expr(members, left),
            unsupported_in_expr(members, right),
        ]),
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => first_capability([
            unsupported_in_expr(members, test),
            unsupported_in_expr(members, consequent),
            unsupported_in_expr(members, alternate),
        ]),
        Expr::Call {
            callee, arguments, ..
        }
        | Expr::New {
            callee, arguments, ..
        } => first_capability([
            unsupported_in_expr(members, callee),
            arguments
                .iter()
                .find_map(|node| unsupported_in_arg(members, node)),
        ]),
        Expr::Member {
            object,
            property,
            computed,
            ..
        } => first_capability([
            unsupported_in_expr(members, object),
            match (computed, property.as_ref()) {
                (false, Expr::String { value, .. }) => members(value),
                _ => unsupported_in_expr(members, property),
            },
        ]),
        Expr::Sequence(expressions) => unsupported_in_exprs(members, expressions),
        Expr::Template(parts) => parts.iter().find_map(|part| match part {
            TemplatePart::Text { .. } => None,
            TemplatePart::Expr(expression) => unsupported_in_expr(members, expression),
        }),
        Expr::TaggedTemplate { tag, parts } => unsupported_in_expr(members, tag).or_else(|| {
            parts.iter().find_map(|part| match part {
                TemplatePart::Text { .. } => None,
                TemplatePart::Expr(expression) => unsupported_in_expr(members, expression),
            })
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::test262::{Test262Error, parse_test262_frontmatter};

    static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> io::Result<Self> {
            let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "ae-testing-test262-vm-{name}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(root.join("harness"))?;
            fs::create_dir_all(root.join("test"))?;
            let fixture = Self { root };
            fixture.write(
                "harness/assert.js",
                "function assert(value, message) {\n\
                 \x20 if (value !== true) throw new Test262Error(message || 'assert');\n\
                 }\n\
                 assert.sameValue = function(actual, expected, message) {\n\
                 \x20 if (actual !== expected) throw new Test262Error(message || 'not same');\n\
                 };\n",
            )?;
            fixture.write(
                "harness/sta.js",
                "function Test262Error(message) {\n\
                 \x20 if (!(this instanceof Test262Error)) return new Test262Error(message);\n\
                 \x20 this.message = message || '';\n\
                 }\n",
            )?;
            fixture.write(
                "harness/doneprintHandle.js",
                "function $DONE(error) {\n\
                 \x20 if (error) {\n\
                 \x20   print('Test262:AsyncTestFailure:Test262Error: ' + String(error));\n\
                 \x20 } else {\n\
                 \x20   print('Test262:AsyncTestComplete');\n\
                 \x20 }\n\
                 }\n",
            )?;
            Ok(fixture)
        }

        fn write(&self, relative: &str, source: &str) -> io::Result<()> {
            let path = self.root.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, source)
        }

        fn harness(&self) -> PathBuf {
            self.root.join("harness")
        }

        fn executor(&self) -> Result<AeJsVmTest262Executor, Test262ExecutionError> {
            AeJsVmTest262Executor::new(self.harness())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn case(source: &str) -> Result<Test262Case, Test262Error> {
        Ok(Test262Case {
            test_id: "synthetic/case.js".to_owned(),
            path: PathBuf::from("synthetic/case.js"),
            source: source.to_owned(),
            metadata: parse_test262_frontmatter(source)?,
        })
    }

    fn execute(
        executor: &AeJsVmTest262Executor,
        source: &str,
    ) -> Result<Result<JsCompletion, Test262ExecutionError>, Test262Error> {
        let case = case(source)?;
        Ok(executor.execute(Test262Tier::Tier0Interpreter, &case))
    }

    #[test]
    fn executes_positive_test_in_real_tier0_realm() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("positive")?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            "/*---\ndescription: positive synthetic\n---*/\nassert.sameValue(1 + 2, 3);\n",
        )??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn evaluates_default_and_declared_harness_includes_in_order()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("includes")?;
        fixture.write(
            "harness/first.js",
            "function firstInclude() { return 40; }\n",
        )?;
        fixture.write(
            "harness/second.js",
            "function secondInclude() { return firstInclude() + 2; }\n",
        )?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            "/*---\ndescription: include ordering\nincludes: [first.js, second.js]\n---*/\nassert.sameValue(secondInclude(), 42);\n",
        )??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn raw_tests_receive_no_harness_or_strict_transformation()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("raw")?;
        fixture.write(
            "harness/extra.js",
            "function extraInclude() { return true; }\n",
        )?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            "/*---\ndescription: raw synthetic\nflags: [raw]\nincludes: [extra.js]\n---*/\nif (typeof extraInclude !== 'undefined') throw 'include leaked';\nif (typeof assert !== 'undefined') throw 'default include leaked';\nsloppyRawBinding = 1;\n",
        )??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn strictness_flags_select_real_execution_modes() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("strictness")?;
        let executor = fixture.executor()?;
        let sloppy = execute(
            &executor,
            "/*---\ndescription: sloppy synthetic\nflags: [noStrict]\n---*/\nsloppyTestBinding = 1;\n",
        )??;
        assert_eq!(sloppy, JsCompletion::Normal);

        let strict = execute(
            &executor,
            "/*---\ndescription: strict synthetic\nflags: [onlyStrict]\n---*/\nstrictTestBinding = 1;\n",
        )??;
        assert!(matches!(
            strict,
            JsCompletion::Throw { ref error_type, .. } if error_type == "ReferenceError"
        ));

        let both = execute(
            &executor,
            "/*---\ndescription: both modes synthetic\n---*/\nbothModeBinding = 1;\n",
        )??;
        assert!(matches!(
            both,
            JsCompletion::Throw { ref error_type, .. } if error_type == "ReferenceError"
        ));
        Ok(())
    }

    #[test]
    fn negative_runtime_and_parse_expectations_use_structured_completions()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("negative")?;
        let executor = fixture.executor()?;
        let runtime = execute(
            &executor,
            "/*---\ndescription: negative runtime\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\nthrow new TypeError('expected');\n",
        )??;
        assert!(matches!(
            runtime,
            JsCompletion::Throw { ref error_type, .. } if error_type == "TypeError"
        ));
        let runtime_case = case(
            "/*---\ndescription: negative runtime\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\nthrow new TypeError('expected');\n",
        )?;
        assert!(completion_satisfies_metadata(
            &runtime_case.metadata,
            &runtime
        ));

        let parse = execute(
            &executor,
            "/*---\ndescription: negative parse\nnegative:\n  phase: parse\n  type: SyntaxError\n---*/\nvar 1bad;\n",
        )??;
        assert!(matches!(
            parse,
            JsCompletion::ParseError { ref error_type, .. } if error_type == "SyntaxError"
        ));
        Ok(())
    }

    #[test]
    fn unsupported_syntax_is_a_capability_error_not_a_negative_pass()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("unsupported-syntax")?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            "/*---\ndescription: unsupported import declaration\nnegative:\n  phase: parse\n  type: SyntaxError\n---*/\nimport 'unsupported';\n",
        )?;
        let Err(error) = outcome else {
            return Err("unsupported generator became a JavaScript completion".into());
        };
        assert!(error.message.contains("capability") || error.message.contains("unavailable"));
        Ok(())
    }

    #[test]
    fn module_async_features_and_missing_host_capabilities_are_visible()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("capabilities")?;
        let executor = fixture.executor()?;
        {
            let (source, expected) = (
                "/*---\ndescription: module\nflags: [module]\n---*/\n1;\n",
                "module execution is unavailable",
            );
            let outcome = execute(&executor, source)?;
            let Err(error) = outcome else {
                return Err(
                    format!("capability-limited case unexpectedly completed: {expected}").into(),
                );
            };
            assert!(
                error.message.contains(expected),
                "{} did not contain {expected:?}",
                error.message
            );
        }
        Ok(())
    }

    #[test]
    fn ecma402_temporal_locale_formatting_is_a_capability_error_only_in_intl402()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("temporal-locale-formatting")?;
        let executor = fixture.executor()?;
        let source = "/*---\ndescription: temporal formatting\nfeatures: [Temporal]\n---*/\nvar text = new Temporal.PlainDate(2024, 1, 15).toLocaleString();\nif (text !== '2024-01-15') { throw new Test262Error(text); }\n";
        let at = |path: &str| -> Result<Test262Case, Test262Error> {
            Ok(Test262Case {
                test_id: path.to_owned(),
                path: PathBuf::from(path),
                ..case(source)?
            })
        };

        // ECMA-262 defines toLocaleString without Intl, so the 262 suite runs it.
        let ecma262 = at("test/built-ins/Temporal/PlainDate/prototype/toLocaleString/case.js")?;
        assert_eq!(
            executor.execute(Test262Tier::Tier0Interpreter, &ecma262)?,
            JsCompletion::Normal
        );

        // The ECMA-402 suite expects Intl.DateTimeFormat output from the same call.
        let ecma402 = at("test/intl402/Temporal/PlainDate/prototype/toLocaleString/case.js")?;
        let Err(error) = executor.execute(Test262Tier::Tier0Interpreter, &ecma402) else {
            return Err("ECMA-402 Temporal formatting unexpectedly completed".into());
        };
        assert!(
            error
                .message
                .contains("Temporal locale-sensitive formatting"),
            "{}",
            error.message
        );

        // Other ECMA-402 Temporal behaviour is carried by temporal_rs and still executes.
        let non_formatting = Test262Case {
            test_id: "test/intl402/Temporal/PlainDate/from/case.js".to_owned(),
            path: PathBuf::from("test/intl402/Temporal/PlainDate/from/case.js"),
            ..case(
                "/*---\ndescription: temporal calendar\nfeatures: [Temporal, Intl.Era-monthcode]\n---*/\nvar date = Temporal.PlainDate.from({ year: 2024, monthCode: 'M01', day: 15, calendar: 'gregory' });\nif (date.era !== 'ce') { throw new Test262Error(String(date.era)); }\n",
            )?
        };
        assert_eq!(
            executor.execute(Test262Tier::Tier0Interpreter, &non_formatting)?,
            JsCompletion::Normal
        );
        Ok(())
    }

    #[test]
    fn reflect_features_execute_instead_of_capability_errors()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("reflect-capability")?;
        let executor = fixture.executor()?;
        for feature in ["Reflect", "Reflect.construct", "Reflect.set"] {
            let source = format!(
                "/*---\ndescription: reflect capability\nfeatures: [{feature}]\n---*/\nvar reflected = Reflect.construct(function() {{ this.x = 1; }}, []);\nif (reflected.x !== 1) {{ throw new Test262Error('bad Reflect.construct result'); }}\n"
            );
            let outcome = execute(&executor, &source)??;
            assert_eq!(outcome, JsCompletion::Normal, "{feature}");
        }
        Ok(())
    }

    #[test]
    fn eval_references_execute_in_a_real_tier0_realm() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("eval-capability")?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            "/*---
description: eval executes
---*/
assert.sameValue(eval('1 + 2'), 3);
",
        )??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn async_tests_use_the_print_completion_protocol() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("async-protocol")?;
        let executor = fixture.executor()?;
        let pass = execute(
            &executor,
            "/*---\ndescription: async pass\nflags: [async]\n---*/\nPromise.resolve().then(function() { $DONE(); });\n",
        )??;
        assert_eq!(pass, JsCompletion::Normal);
        let fail = execute(
            &executor,
            "/*---\ndescription: async fail\nflags: [async]\n---*/\nPromise.resolve().then(function() { $DONE('bad'); });\n",
        )??;
        assert!(matches!(
            fail,
            JsCompletion::Throw { ref error_type, .. } if error_type == "Test262Error"
        ));
        Ok(())
    }

    #[test]
    fn harness_include_failures_are_harness_errors() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("harness-failure")?;
        fixture.write("harness/bad.js", "throw new Error('harness failure');\n")?;
        let executor = fixture.executor()?;
        let missing = execute(
            &executor,
            "/*---\ndescription: missing include\nincludes: [missing.js]\n---*/\n1;\n",
        )?;
        assert!(matches!(missing, Err(ref error) if error.message.contains("missing.js")));
        let throwing = execute(
            &executor,
            "/*---\ndescription: throwing include\nincludes: [bad.js]\n---*/\n1;\n",
        )?;
        assert!(matches!(
            throwing,
            Err(ref error) if error.message.contains("did not complete normally")
        ));
        Ok(())
    }

    #[test]
    fn unsupported_tiers_are_not_substituted_with_tier0() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = Fixture::new("tiers")?;
        let executor = fixture.executor()?;
        let test = case("/*---\ndescription: tiers\n---*/\n1;\n")?;
        for tier in [
            Test262Tier::Tier1BaselineJit,
            Test262Tier::Tier2FastOptimizingJit,
            Test262Tier::Tier3PeakOptimizingCompiler,
        ] {
            assert!(executor.execute(tier, &test).is_err());
        }
        Ok(())
    }

    #[test]
    fn upstream_derived_representative_fixture_executes_inline()
    -> Result<(), Box<dyn std::error::Error>> {
        // Copied inline from upstream Test262 (Sputnik addition evaluation-order coverage),
        // including its license/header and metadata; there is no file dependency.
        let source = r"// Copyright 2009 the Sputnik authors.  All rights reserved.
// This code is governed by the BSD license found in the LICENSE file.

/*---
info: First expression is evaluated first, and then second expression
es5id: 11.6.1_A2.4_T4
description: Checking with undeclarated variables
flags: [noStrict]
---*/

//CHECK#1
if ((y = 1) + y !== 2) {
  throw new Test262Error('#1: (y = 1) + y === 2. Actual: ' + ((y = 1) + y));
}
";
        let fixture = Fixture::new("upstream-inline")?;
        let executor = fixture.executor()?;
        let outcome = execute(&executor, source)??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn include_paths_cannot_escape_harness() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("include-escape")?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            "/*---\ndescription: escaping include\nincludes: [../outside.js]\n---*/\n1;\n",
        )?;
        assert!(matches!(
            outcome,
            Err(ref error) if error.message.contains("escapes the harness")
        ));
        assert!(!Path::new("../outside.js").is_absolute());
        Ok(())
    }
}
