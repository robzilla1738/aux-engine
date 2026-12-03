//! `ae-wasm`-backed executor adapter for upstream `.wast` scripts.
//!
//! The adapter owns module definitions, instances, registration, the standard `spectest` host
//! module, and conversion between harness values and `ae-wasm` values. It never predicts or
//! fabricates outcomes: unsupported text/binary features are reported as
//! [`WasmExecutionErrorKind::Unsupported`] with a capability-bearing diagnostic.

#![allow(
    clippy::cognitive_complexity,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::missing_errors_doc,
    clippy::needless_pass_by_value,
    clippy::unnested_or_patterns,
    clippy::unused_self,
    clippy::unnecessary_wraps,
    clippy::match_same_arms,
    clippy::redundant_else
)]

use super::wat::{WatErrorKind, compile_wast_module};
use super::{
    WasmConst, WasmExecutionError, WasmExecutionErrorKind, WasmExecutor, WasmValue, WastDirective,
    WastModule, WastRunReport,
};
use ae_wasm::{
    AbstractHeap, Error as EngineError, HeapType, ImportValue, Instance, MemoryCoreHandle, Module,
    SharedMemory, SharedTable, Store, Trap, ValType, Value,
};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

struct InstanceEntry {
    instance: Instance,
    module: Module,
    exports: Vec<ae_wasm::Export>,
}

struct StoredModule {
    module: Module,
}

#[derive(Default)]
struct ExecutorState {
    store: Store,
    spectest_memory: Option<SharedMemory>,
    spectest_table: Option<SharedTable>,
    spectest_table64: Option<SharedTable>,
    instances: Vec<Rc<RefCell<InstanceEntry>>>,
    named_instances: BTreeMap<String, usize>,
    module_definitions: BTreeMap<String, StoredModule>,
    latest_module: Option<String>,
    latest_instance: Option<usize>,
    registry: BTreeMap<String, usize>,
    synthetic_keys: u64,
    /// Shared memory cores of parent-agent modules, keyed by module name then
    /// export name. Populated before an agent thread starts.
    shared_cores: BTreeMap<String, Vec<(String, MemoryCoreHandle)>>,
    /// Registration of an import module name to a shared parent module.
    shared_registry: BTreeMap<String, String>,
    /// Live agent threads keyed by thread name.
    threads: BTreeMap<String, std::thread::JoinHandle<super::WastRunReport>>,
}

/// Production WebAssembly executor backed by `ae-wasm`.
pub struct AeWasmExecutor {
    state: Rc<RefCell<ExecutorState>>,
}

impl std::fmt::Debug for AeWasmExecutor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("AeWasmExecutor")
    }
}

impl Default for AeWasmExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl AeWasmExecutor {
    /// Creates an empty executor with no registered instances.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Rc::new(RefCell::new(ExecutorState::default())),
        }
    }

    fn compile(&self, module: &WastModule) -> Result<Vec<u8>, WasmExecutionError> {
        compile_wast_module(module).map_err(|err| {
            let kind = match err.kind {
                WatErrorKind::Malformed => WasmExecutionErrorKind::Malformed,
                WatErrorKind::Invalid => WasmExecutionErrorKind::Invalid,
                WatErrorKind::Unsupported => WasmExecutionErrorKind::Unsupported,
            };
            let message = if err.kind == WatErrorKind::Unsupported {
                format!(
                    "unimplemented WebAssembly capability {}: {}",
                    err.capability.unwrap_or("unknown"),
                    err.message
                )
            } else {
                err.message
            };
            WasmExecutionError { kind, message }
        })
    }

    fn parse(&self, bytes: &[u8]) -> Result<Module, WasmExecutionError> {
        Module::parse(bytes).map_err(|err| engine_error(err, Phase::Module))
    }

    fn instantiate_stored(
        &self,
        stored: &StoredModule,
    ) -> Result<Rc<RefCell<InstanceEntry>>, WasmExecutionError> {
        let imports = self.build_imports(&stored.module)?;
        let exports = stored.module.export_entries().to_vec();
        let store = self.state.borrow().store.clone();
        let instance = Instance::instantiate_in_store(&stored.module, imports, &store)
            .map_err(|err| engine_error(err, Phase::Instantiation))?;
        Ok(Rc::new(RefCell::new(InstanceEntry {
            instance,
            module: stored.module.clone(),
            exports,
        })))
    }

    fn build_imports(&self, module: &Module) -> Result<Vec<ImportValue>, WasmExecutionError> {
        let descriptors = module.import_entries().to_vec();
        let mut imports = Vec::with_capacity(descriptors.len());
        for import in descriptors {
            if import.module == "spectest" {
                spectest_import_compatible(module, &import)?;
                let value = {
                    let mut state = self.state.borrow_mut();
                    spectest_import(&mut state, &import.name, import.kind).ok_or_else(|| {
                        WasmExecutionError {
                            kind: WasmExecutionErrorKind::Unlinkable,
                            message: "incompatible import type".to_string(),
                        }
                    })?
                };
                imports.push(value?);
                continue;
            }
            // Agent threads resolve imports of shared parent modules to
            // fresh wrappers around the same memory cores.
            if import.kind == ae_wasm::ImportKind::Memory {
                let core = {
                    let state = self.state.borrow();
                    state
                        .shared_registry
                        .get(&import.module)
                        .and_then(|module| state.shared_cores.get(module))
                        .and_then(|exports| {
                            exports
                                .iter()
                                .find(|(export, _)| export == &import.name)
                                .map(|(_, core)| core.clone())
                        })
                };
                if let Some(core) = core {
                    imports.push(ImportValue::SharedMemory(SharedMemory::from_core_handle(
                        &core,
                    )));
                    continue;
                }
            }
            let instance_index = {
                let state = self.state.borrow();
                state.registry.get(&import.module).copied()
            };
            let Some(instance_index) = instance_index else {
                return Err(WasmExecutionError {
                    kind: WasmExecutionErrorKind::Unlinkable,
                    message: "unknown import".to_string(),
                });
            };
            let entry = {
                let state = self.state.borrow();
                state.instances.get(instance_index).cloned()
            };
            let Some(entry) = entry else {
                return Err(WasmExecutionError::harness(
                    "registry instance index missing",
                ));
            };
            imports.push(registered_import(&entry, module, &import)?);
        }
        Ok(imports)
    }

    fn adopt_instance(
        &self,
        entry: Rc<RefCell<InstanceEntry>>,
        name: Option<&str>,
    ) -> Result<(), WasmExecutionError> {
        let mut state = self.state.borrow_mut();
        let index = state.instances.len();
        state.instances.push(entry);
        state.latest_instance = Some(index);
        if let Some(name) = name {
            state.named_instances.insert(name.to_string(), index);
        }
        Ok(())
    }

    fn resolve_instance(
        &self,
        module: Option<&str>,
    ) -> Result<Rc<RefCell<InstanceEntry>>, WasmExecutionError> {
        let state = self.state.borrow();
        let index = match module {
            Some(name) => state.named_instances.get(name).copied(),
            None => state.latest_instance,
        };
        index
            .and_then(|at| state.instances.get(at).cloned())
            .ok_or_else(|| WasmExecutionError::harness("no such module instance"))
    }

    fn instantiate_by_name(
        &self,
        instance_name: Option<&str>,
        module_name: Option<&str>,
    ) -> Result<(), WasmExecutionError> {
        let key = {
            let state = self.state.borrow();
            match module_name {
                Some(name) => Some(name.to_string()),
                None => state.latest_module.clone(),
            }
        };
        let Some(key) = key else {
            return Err(WasmExecutionError::harness(
                "no module definition to instantiate",
            ));
        };
        let stored = {
            let state = self.state.borrow();
            state
                .module_definitions
                .get(&key)
                .map(|stored| StoredModule {
                    module: stored.module.clone(),
                })
        };
        let Some(stored) = stored else {
            return Err(WasmExecutionError::harness("unknown module definition"));
        };
        let entry = self.instantiate_stored(&stored)?;
        self.adopt_instance(entry, instance_name.or(module_name))
    }
}

impl WasmExecutor for AeWasmExecutor {
    fn define_module(&self, module: &WastModule) -> Result<(), WasmExecutionError> {
        let bytes = self.compile(module)?;
        let parsed = self.parse(&bytes)?;
        let key = module.name.clone().unwrap_or_else(|| {
            let mut state = self.state.borrow_mut();
            state.synthetic_keys += 1;
            format!("$anonymous-module-{}", state.synthetic_keys)
        });
        {
            let mut state = self.state.borrow_mut();
            state.latest_module = Some(key.clone());
            state.module_definitions.insert(
                key,
                StoredModule {
                    module: parsed.clone(),
                },
            );
        }
        if module.definition_only {
            return Ok(());
        }
        let stored = StoredModule { module: parsed };
        let entry = self.instantiate_stored(&stored)?;
        self.adopt_instance(entry, module.name.as_deref())
    }

    fn instantiate_module(
        &self,
        instance_name: Option<&str>,
        module_name: Option<&str>,
    ) -> Result<(), WasmExecutionError> {
        self.instantiate_by_name(instance_name, module_name)
    }

    fn register_module(
        &self,
        import_name: &str,
        module: Option<&str>,
    ) -> Result<(), WasmExecutionError> {
        let index = {
            let state = self.state.borrow();
            match module {
                Some(name) => state.named_instances.get(name).copied(),
                None => state.latest_instance,
            }
        };
        if let Some(index) = index {
            self.state
                .borrow_mut()
                .registry
                .insert(import_name.to_string(), index);
            return Ok(());
        }
        // Inside an agent thread the name can denote a shared module
        // of the parent agent; registration links its memory cores.
        let shared = {
            let state = self.state.borrow();
            module.and_then(|name| {
                if state.shared_cores.contains_key(name) {
                    Some(name.to_string())
                } else {
                    None
                }
            })
        };
        let Some(shared) = shared else {
            return Err(WasmExecutionError::harness(
                "no module instance to register",
            ));
        };
        self.state
            .borrow_mut()
            .shared_registry
            .insert(import_name.to_string(), shared);
        Ok(())
    }

    fn invoke(
        &self,
        module: Option<&str>,
        export: &str,
        args: &[WasmConst],
    ) -> Result<Vec<WasmValue>, WasmExecutionError> {
        let entry = self.resolve_instance(module)?;
        let values = args
            .iter()
            .map(const_to_value)
            .collect::<Result<Vec<_>, _>>()?;
        let mut entry = entry
            .try_borrow_mut()
            .map_err(|_| WasmExecutionError::harness("reentrant invocation of one instance"))?;
        entry
            .instance
            .invoke(export, &values)
            .map(|values| values.iter().map(|value| wasm_value(*value)).collect())
            .map_err(|err| engine_error(err, Phase::Action))
    }

    fn get_global(
        &self,
        module: Option<&str>,
        export: &str,
    ) -> Result<Vec<WasmValue>, WasmExecutionError> {
        let entry = self.resolve_instance(module)?;
        let entry = entry
            .try_borrow()
            .map_err(|_| WasmExecutionError::harness("reentrant global access"))?;
        entry
            .instance
            .global(export)
            .map(|value| vec![wasm_value(value)])
            .map_err(|err| engine_error(err, Phase::Action))
    }

    fn spawn_thread(
        &self,
        name: &str,
        shared: &[String],
        body: Vec<WastDirective>,
    ) -> Result<(), WasmExecutionError> {
        let mut shared_cores: BTreeMap<String, Vec<(String, MemoryCoreHandle)>> = BTreeMap::new();
        for module_name in shared {
            // Nested agents re-share cores that were shared with their own
            // agent; only a top-level agent resolves actual instances.
            let inherited = {
                let state = self.state.borrow();
                state.shared_cores.get(module_name).cloned()
            };
            if let Some(cores) = inherited {
                shared_cores.insert(module_name.clone(), cores);
                continue;
            }
            let entry = {
                let state = self.state.borrow();
                state
                    .named_instances
                    .get(module_name)
                    .and_then(|index| state.instances.get(*index).cloned())
            };
            let Some(entry) = entry else {
                return Err(WasmExecutionError::harness(
                    "shared module instance not found",
                ));
            };
            let mut exports = Vec::new();
            let export_names: Vec<String> = {
                let borrowed = entry
                    .try_borrow()
                    .map_err(|_| WasmExecutionError::harness("reentrant shared inspection"))?;
                borrowed
                    .exports
                    .iter()
                    .filter(|export| export.kind == ae_wasm::ExportKind::Memory)
                    .map(|export| export.name.clone())
                    .collect()
            };
            for export_name in export_names {
                let memory = {
                    let borrowed = entry
                        .try_borrow()
                        .map_err(|_| WasmExecutionError::harness("reentrant shared memory"))?;
                    borrowed
                        .instance
                        .shared_memory(&export_name)
                        .map_err(|err| engine_error(err, Phase::Instantiation))?
                };
                exports.push((export_name, memory.core_handle()));
            }
            shared_cores.insert(module_name.clone(), exports);
        }
        let handle = std::thread::spawn(move || {
            let executor = AeWasmExecutor::new();
            executor.state.borrow_mut().shared_cores = shared_cores;
            super::run_wast_directives(&body, &executor)
        });
        self.state
            .borrow_mut()
            .threads
            .insert(name.to_string(), handle);
        Ok(())
    }

    fn wait_thread(&self, name: &str) -> Result<(), WasmExecutionError> {
        let handle = self.state.borrow_mut().threads.remove(name);
        let Some(handle) = handle else {
            return Err(WasmExecutionError::harness("unknown agent thread"));
        };
        let report: WastRunReport = handle
            .join()
            .map_err(|_| WasmExecutionError::harness("agent thread panicked"))?;
        if report.failures.is_empty() {
            Ok(())
        } else {
            Err(WasmExecutionError::harness(
                "agent thread assertions failed",
            ))
        }
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Module,
    Instantiation,
    Action,
}

fn engine_error(err: EngineError, phase: Phase) -> WasmExecutionError {
    match err {
        EngineError::Malformed { detail, .. } => WasmExecutionError {
            kind: WasmExecutionErrorKind::Malformed,
            message: malformed_message(&detail).to_string(),
        },
        EngineError::Invalid { detail } => WasmExecutionError {
            kind: WasmExecutionErrorKind::Invalid,
            message: invalid_message(detail).to_string(),
        },
        EngineError::InvalidIndexed { detail, index } => WasmExecutionError {
            kind: WasmExecutionErrorKind::Invalid,
            message: format!("{} {index}", invalid_message(detail)),
        },
        EngineError::InvalidOwned { detail } => WasmExecutionError {
            kind: WasmExecutionErrorKind::Invalid,
            message: detail,
        },
        EngineError::Unsupported { detail } => WasmExecutionError {
            kind: WasmExecutionErrorKind::Unsupported,
            message: format!("unimplemented WebAssembly capability in ae-wasm: {detail}"),
        },
        EngineError::Link { detail } => WasmExecutionError {
            kind: WasmExecutionErrorKind::Unlinkable,
            message: link_message(detail).to_string(),
        },
        EngineError::Resource { detail } => WasmExecutionError {
            kind: WasmExecutionErrorKind::Exhaustion,
            message: resource_message(detail).to_string(),
        },
        EngineError::Trap(trap) => {
            let message = trap.to_string();
            let kind = if matches!(trap, Trap::UncaughtException) && matches!(phase, Phase::Action)
            {
                WasmExecutionErrorKind::Exception
            } else {
                WasmExecutionErrorKind::Trap
            };
            WasmExecutionError { kind, message }
        }
        EngineError::Gc(detail) => WasmExecutionError {
            kind: WasmExecutionErrorKind::Harness,
            message: detail,
        },
        EngineError::Broken { detail } => WasmExecutionError {
            kind: WasmExecutionErrorKind::Harness,
            message: detail.to_string(),
        },
    }
}

fn malformed_message(detail: &str) -> &str {
    match detail {
        "magic" => "magic header not detected",
        "version" => "unknown binary version",
        "section id" => "malformed section id",
        "section size" => "section size mismatch",
        "section order" => "unexpected content after last section",
        "integer representation too long" => "integer representation too long",
        "integer too large" => "integer too large",
        "unexpected end" => "unexpected end",
        "length out of bounds" => "length out of bounds",
        "function body count" => "function and code section have inconsistent lengths",
        "data count" => "data count and data section have inconsistent lengths",
        "UTF-8" | "utf8" | "name utf8" | "name is not utf-8" => "malformed UTF-8 encoding",
        "malformed memop flags" => "malformed memop flags",
        "import kind" => "malformed import kind",
        "export kind" => "malformed export kind",
        "tag attribute" => "malformed tag attribute",
        other => other,
    }
}

fn invalid_message(detail: &str) -> &str {
    match detail {
        "type index" | "function type" => "unknown type",
        "function index" | "unknown function" => "unknown function",
        "table index" | "missing table" => "unknown table",
        "memory index" | "missing memory" | "data memory" => "unknown memory",
        "global index" | "unknown global" => "unknown global",
        "local index" | "unknown local" => "unknown local",
        "label index" | "unknown label" => "unknown label",
        "tag index" => "unknown tag",
        "elem index" => "unknown elem segment",
        "data index" => "unknown data segment",
        "memory maximum" | "memory size" => "memory size",
        "memory minimum" => "size minimum must not be greater than maximum",
        "offset out of range" => "offset out of range",
        "table maximum" | "table size" => "table size",
        "table minimum" => "size minimum must not be greater than maximum",
        "alignment" => "alignment must not be larger than natural",
        "atomic alignment" => "atomic alignment must be natural",
        "lane index" => "invalid lane index",
        "memory offset" => "offset out of range",
        "duplicate export" => "duplicate export name",
        "argument count" | "argument type" | "export" => "undefined export",
        "start" => "start function",
        other => other,
    }
}

fn link_message(detail: &str) -> &str {
    match detail {
        "import count" | "import kind" | "unknown import" => "unknown import",
        "global type" | "memory type" | "table type" | "tag type" | "memory import"
        | "table import" | "function type" => "incompatible import type",
        other => other,
    }
}

fn resource_message(detail: &str) -> &str {
    match detail {
        "call depth" | "stack" => "call stack exhausted",
        other => other,
    }
}

fn spectest_import_compatible(
    importing_module: &Module,
    import: &ae_wasm::Import,
) -> Result<(), WasmExecutionError> {
    let unknown = || WasmExecutionError {
        kind: WasmExecutionErrorKind::Unlinkable,
        message: "unknown import".to_string(),
    };
    let incompatible = || WasmExecutionError {
        kind: WasmExecutionErrorKind::Unlinkable,
        message: "incompatible import type".to_string(),
    };
    let expected_kind = match import.name.as_str() {
        "print" | "print_i32" | "print_i64" | "print_f32" | "print_f64" | "print_i32_f32"
        | "print_f64_f64" => ae_wasm::ImportKind::Func,
        "global_i32" | "global_i64" | "global_f32" | "global_f64" => ae_wasm::ImportKind::Global,
        "memory" => ae_wasm::ImportKind::Memory,
        "table" | "table64" => ae_wasm::ImportKind::Table,
        _ => return Err(unknown()),
    };
    if import.kind != expected_kind {
        return Err(incompatible());
    }
    let matches = match import.kind {
        ae_wasm::ImportKind::Func => {
            let Some((params, results)) = importing_module.imported_func_type(import) else {
                return Err(incompatible());
            };
            let expected: (&[ValType], &[ValType]) = match import.name.as_str() {
                "print" => (&[], &[]),
                "print_i32" => (&[ValType::I32], &[]),
                "print_i64" => (&[ValType::I64], &[]),
                "print_f32" => (&[ValType::F32], &[]),
                "print_f64" => (&[ValType::F64], &[]),
                "print_i32_f32" => (&[ValType::I32, ValType::F32], &[]),
                "print_f64_f64" => (&[ValType::F64, ValType::F64], &[]),
                _ => return Err(unknown()),
            };
            params == expected.0 && results == expected.1
        }
        ae_wasm::ImportKind::Global => {
            let Some(actual) = importing_module.imported_global_type(import) else {
                return Err(incompatible());
            };
            let expected = match import.name.as_str() {
                "global_i32" => ValType::I32,
                "global_i64" => ValType::I64,
                "global_f32" => ValType::F32,
                "global_f64" => ValType::F64,
                _ => return Err(unknown()),
            };
            !actual.mutable && actual.ty == expected
        }
        ae_wasm::ImportKind::Memory => {
            let Some(required) = importing_module.imported_memory_limits(import) else {
                return Err(incompatible());
            };
            limits_match(required, (1, Some(2)))
        }
        ae_wasm::ImportKind::Table => {
            let Some((minimum, maximum, element, table64)) =
                importing_module.imported_table_type(import)
            else {
                return Err(incompatible());
            };
            let width_matches = match import.name.as_str() {
                "table" => !table64,
                "table64" => table64,
                _ => false,
            };
            width_matches
                && limits_match((minimum, maximum), (10, Some(20)))
                && element
                    == ValType::Ref(ae_wasm::RefType {
                        nullable: true,
                        heap: HeapType::Abstract(AbstractHeap::Func),
                    })
        }
        ae_wasm::ImportKind::Tag => false,
    };
    if matches { Ok(()) } else { Err(incompatible()) }
}

fn limits_match(required: (u64, Option<u64>), actual: (u64, Option<u64>)) -> bool {
    actual.0 >= required.0
        && match required.1 {
            None => true,
            Some(required_max) => {
                matches!(actual.1, Some(actual_max) if actual_max <= required_max)
            }
        }
}

fn spectest_import(
    state: &mut ExecutorState,
    name: &str,
    kind: ae_wasm::ImportKind,
) -> Option<Result<ImportValue, WasmExecutionError>> {
    match (name, kind) {
        ("print", ae_wasm::ImportKind::Func)
        | ("print_i32", ae_wasm::ImportKind::Func)
        | ("print_i64", ae_wasm::ImportKind::Func)
        | ("print_f32", ae_wasm::ImportKind::Func)
        | ("print_f64", ae_wasm::ImportKind::Func)
        | ("print_i32_f32", ae_wasm::ImportKind::Func)
        | ("print_f64_f64", ae_wasm::ImportKind::Func) => {
            Some(Ok(ImportValue::Func(Box::new(|_args| Ok(Vec::new())))))
        }
        ("global_i32", ae_wasm::ImportKind::Global) => {
            Some(Ok(ImportValue::Global(Value::I32(666))))
        }
        ("global_i64", ae_wasm::ImportKind::Global) => {
            Some(Ok(ImportValue::Global(Value::I64(666))))
        }
        ("global_f32", ae_wasm::ImportKind::Global) => {
            Some(Ok(ImportValue::Global(Value::F32(666.6f32.to_bits()))))
        }
        ("global_f64", ae_wasm::ImportKind::Global) => {
            Some(Ok(ImportValue::Global(Value::F64(666.6f64.to_bits()))))
        }
        ("memory", ae_wasm::ImportKind::Memory) => {
            if state.spectest_memory.is_none() {
                let created = state
                    .store
                    .clone()
                    .new_memory(vec![0; 65_536], Some(2))
                    .map_err(|err| engine_error(err, Phase::Instantiation));
                match created {
                    Ok(memory) => state.spectest_memory = Some(memory),
                    Err(err) => return Some(Err(err)),
                }
            }
            Some(Ok(ImportValue::SharedMemory(
                state.spectest_memory.as_ref()?.clone(),
            )))
        }
        ("table", ae_wasm::ImportKind::Table) => {
            if state.spectest_table.is_none() {
                let created = state
                    .store
                    .clone()
                    .new_funcref_table(10, Some(20))
                    .map_err(|err| engine_error(err, Phase::Instantiation));
                match created {
                    Ok(table) => state.spectest_table = Some(table),
                    Err(err) => return Some(Err(err)),
                }
            }
            Some(Ok(ImportValue::SharedTable(
                state.spectest_table.as_ref()?.clone(),
            )))
        }
        ("table64", ae_wasm::ImportKind::Table) => {
            if state.spectest_table64.is_none() {
                let created = state
                    .store
                    .clone()
                    .new_funcref_table64(10, Some(20))
                    .map_err(|err| engine_error(err, Phase::Instantiation));
                match created {
                    Ok(table) => state.spectest_table64 = Some(table),
                    Err(err) => return Some(Err(err)),
                }
            }
            Some(Ok(ImportValue::SharedTable(
                state.spectest_table64.as_ref()?.clone(),
            )))
        }
        _ => None,
    }
}

fn registered_import(
    entry: &Rc<RefCell<InstanceEntry>>,
    importing_module: &Module,
    import: &ae_wasm::Import,
) -> Result<ImportValue, WasmExecutionError> {
    let name = import.name.as_str();
    let kind = import.kind;
    let incompatible = || WasmExecutionError {
        kind: WasmExecutionErrorKind::Unlinkable,
        message: "incompatible import type".to_string(),
    };
    let export = {
        let borrowed = entry
            .try_borrow()
            .map_err(|_| WasmExecutionError::harness("reentrant export inspection"))?;
        borrowed
            .exports
            .iter()
            .find(|export| export.name == name)
            .cloned()
    };
    let Some(export) = export else {
        return Err(WasmExecutionError {
            kind: WasmExecutionErrorKind::Unlinkable,
            message: "unknown import".to_string(),
        });
    };
    if export.kind != export_kind_for_import(kind) {
        return Err(incompatible());
    }
    let type_matches = entry
        .try_borrow()
        .map_err(|_| WasmExecutionError::harness("reentrant module inspection"))?
        .module
        .export_satisfies_import(importing_module, import);
    if !type_matches {
        return Err(incompatible());
    }
    match kind {
        ae_wasm::ImportKind::Global => {
            let value = entry
                .try_borrow()
                .map_err(|_| WasmExecutionError::harness("reentrant global import"))?
                .instance
                .shared_global(name)
                .map_err(|err| engine_error(err, Phase::Action))?;
            Ok(ImportValue::SharedGlobal(value))
        }
        ae_wasm::ImportKind::Memory => {
            let memory = entry
                .try_borrow()
                .map_err(|_| WasmExecutionError::harness("reentrant memory import"))?
                .instance
                .shared_memory(name)
                .map_err(|err| engine_error(err, Phase::Action))?;
            Ok(ImportValue::SharedMemory(memory))
        }
        ae_wasm::ImportKind::Table => {
            let table = entry
                .try_borrow()
                .map_err(|_| WasmExecutionError::harness("reentrant table import"))?
                .instance
                .shared_table(name)
                .map_err(|err| engine_error(err, Phase::Action))?;
            Ok(ImportValue::SharedTable(table))
        }
        ae_wasm::ImportKind::Func => {
            let func = entry
                .try_borrow()
                .map_err(|_| WasmExecutionError::harness("reentrant function import"))?
                .instance
                .shared_func(name)
                .map_err(|err| engine_error(err, Phase::Action))?;
            Ok(ImportValue::SharedFunc(func))
        }
        ae_wasm::ImportKind::Tag => {
            let identity = entry
                .try_borrow()
                .map_err(|_| WasmExecutionError::harness("reentrant tag import"))?
                .instance
                .shared_tag(name)
                .map_err(|err| engine_error(err, Phase::Action))?;
            Ok(ImportValue::SharedTag(identity))
        }
    }
}

fn export_kind_for_import(kind: ae_wasm::ImportKind) -> ae_wasm::ExportKind {
    match kind {
        ae_wasm::ImportKind::Func => ae_wasm::ExportKind::Func,
        ae_wasm::ImportKind::Table => ae_wasm::ExportKind::Table,
        ae_wasm::ImportKind::Memory => ae_wasm::ExportKind::Memory,
        ae_wasm::ImportKind::Global => ae_wasm::ExportKind::Global,
        ae_wasm::ImportKind::Tag => ae_wasm::ExportKind::Tag,
    }
}

fn const_to_value(value: &WasmConst) -> Result<Value, WasmExecutionError> {
    match value {
        WasmConst::I32(value) => Ok(Value::I32((*value).cast_unsigned())),
        WasmConst::I64(value) => Ok(Value::I64((*value).cast_unsigned())),
        WasmConst::F32Bits(bits) => Ok(Value::F32(*bits)),
        WasmConst::F64Bits(bits) => Ok(Value::F64(*bits)),
        WasmConst::RefExtern(identity) => Ok(Value::ExternRef(Some(u64::from(*identity)))),
        WasmConst::RefHost(identity) => Ok(Value::ExternRef(Some(u64::from(*identity)))),
        WasmConst::RefNull(heap) => match heap.as_deref() {
            Some("extern") | None => Ok(Value::ExternRef(None)),
            Some("func") => Ok(Value::FuncRef(None)),
            Some("exn") => Ok(Value::ExnRef(None)),
            Some("any") => Ok(Value::NullRef(AbstractHeap::Any)),
            Some("eq") => Ok(Value::NullRef(AbstractHeap::Eq)),
            Some("i31") => Ok(Value::NullRef(AbstractHeap::I31)),
            Some("struct") => Ok(Value::NullRef(AbstractHeap::Struct)),
            Some("array") => Ok(Value::NullRef(AbstractHeap::Array)),
            Some("none") => Ok(Value::NullRef(AbstractHeap::None)),
            Some("nofunc") => Ok(Value::NullRef(AbstractHeap::NoFunc)),
            Some("noextern") => Ok(Value::NullRef(AbstractHeap::NoExtern)),
            Some("noexn") => Ok(Value::NullRef(AbstractHeap::NoExn)),
            Some(other) => Err(WasmExecutionError {
                kind: WasmExecutionErrorKind::Unsupported,
                message: format!(
                    "unimplemented WebAssembly capability null reference type {other}"
                ),
            }),
        },
        WasmConst::V128(bytes) => Ok(Value::V128(*bytes)),
        WasmConst::RefI31(bits) => Ok(Value::I31Ref(*bits)),
        WasmConst::V128Lanes(_) => Err(WasmExecutionError {
            kind: WasmExecutionErrorKind::Unsupported,
            message: "lane-pattern SIMD constants are assertion expectations, not concrete inputs"
                .to_string(),
        }),
        WasmConst::RefNonNull(heap) if heap == "extern" => Ok(Value::ExternRef(Some(0))),
        WasmConst::RefFunc
        | WasmConst::RefNonNull(_)
        | WasmConst::Either(_)
        | WasmConst::F32CanonicalNan
        | WasmConst::F32ArithmeticNan
        | WasmConst::F64CanonicalNan
        | WasmConst::F64ArithmeticNan => Err(WasmExecutionError {
            kind: WasmExecutionErrorKind::Unsupported,
            message: format!(
                "unimplemented WebAssembly capability host-created constant {value:?}"
            ),
        }),
    }
}

fn wasm_value(value: Value) -> WasmValue {
    match value {
        Value::I32(bits) => WasmValue::I32(bits.cast_signed()),
        Value::I64(bits) => WasmValue::I64(bits.cast_signed()),
        Value::F32(bits) => WasmValue::F32Bits(bits),
        Value::F64(bits) => WasmValue::F64Bits(bits),
        Value::FuncRef(Some(_)) => WasmValue::RefFunc,
        Value::FuncRef(None) => WasmValue::RefNull("func".to_string()),
        Value::ExnRef(Some(index)) => WasmValue::RefHost(index),
        Value::ExnRef(None) => WasmValue::RefNull("exn".to_string()),
        Value::ExternRef(Some(identity)) => {
            WasmValue::RefExtern(u32::try_from(identity).unwrap_or(u32::MAX))
        }
        Value::ExternRef(None) => WasmValue::RefNull("extern".to_string()),
        Value::I31Ref(bits) => WasmValue::RefI31(bits),
        Value::StructRef(index) => WasmValue::RefStruct(index),
        Value::ArrayRef(index) => WasmValue::RefArray(index),
        Value::NullRef(heap) => WasmValue::RefNull(
            match heap {
                AbstractHeap::Any => "any",
                AbstractHeap::Eq => "eq",
                AbstractHeap::I31 => "i31",
                AbstractHeap::Struct => "struct",
                AbstractHeap::Array => "array",
                AbstractHeap::Extern => "extern",
                AbstractHeap::Func => "func",
                AbstractHeap::None => "none",
                AbstractHeap::NoExtern => "noextern",
                AbstractHeap::NoFunc => "nofunc",
                AbstractHeap::NoExn => "noexn",
                AbstractHeap::Exn => "exn",
                AbstractHeap::Cont => "cont",
                AbstractHeap::NoCont => "nocont",
            }
            .to_string(),
        ),
        Value::ContRef(Some(_)) => WasmValue::RefNull("cont".to_string()),
        Value::ContRef(None) => WasmValue::RefNull("nocont".to_string()),
        Value::V128(bytes) => WasmValue::V128(bytes),
    }
}
