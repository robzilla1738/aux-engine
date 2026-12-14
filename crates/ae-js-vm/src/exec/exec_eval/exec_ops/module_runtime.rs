//! Module environment installation and namespace objects.
//!
//! Spec: ECMA-262 §16.2.1.5–§16.2.1.6 (instantiation and evaluation) and
//! §10.4.6 (module namespace exotic objects).

use std::borrow::Cow;

use ae_gc::Gc;

use crate::cell::{
    BIND_IMPORT, JsCell, KIND_ENV, KIND_MODULE_NS, KIND_MODULE_SOURCE, KIND_ORDINARY,
};
use crate::exec::exec_run::fail_gc;
use crate::exec::{
    Fail, Interp, Microtask, ModuleProgress, NativeCell, OwnProperty, PKey, Val, host,
};

/// Export names that are canonical numeric indices are integer property keys.
///
/// Private names are not property keys. They never enter the namespace
/// exotic methods, so a brand check does not evaluate a deferred module.
pub(super) fn namespace_name(key: &PKey) -> Option<Cow<'_, str>> {
    match key {
        PKey::Str(name) if !crate::exec::compiled_private_key(name) => Some(Cow::Borrowed(name)),
        PKey::Index(index) => Some(Cow::Owned(index.to_string())),
        _ => None,
    }
}

const ST_LINKED: u8 = 0;
const ST_EVALUATING: u8 = 1;
const ST_EVALUATING_ASYNC: u8 = 2;
const ST_EVALUATED: u8 = 3;
use crate::module_rec::{
    ExportResolution, HOST_MODULE_SOURCE, SOURCE_BINDING, exported_names, resolve_export,
    resolved_import,
};
use crate::native::SYM_TO_STRING_TAG;

impl<'gc> Interp<'gc> {
    pub(crate) fn namespace_has(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<bool, Fail<'gc>> {
        if self.defer_symbol_like(cell, name)? {
            return Ok(false);
        }
        self.ensure_deferred_namespace(cell)?;
        let index = self.module_index(cell)?;
        Ok(exported_names(&self.module_graph, index)
            .iter()
            .any(|export| export == name))
    }

    pub(crate) fn namespace_get(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.defer_symbol_like(cell, name)? {
            return Ok(Val::undef());
        }
        self.ensure_deferred_namespace(cell)?;
        let index = self.module_index(cell)?;
        if !exported_names(&self.module_graph, index)
            .iter()
            .any(|export| export == name)
        {
            return Ok(Val::undef());
        }
        self.read_resolved_export(index, name)
    }

    pub(crate) fn namespace_own_str(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<Option<OwnProperty<'gc>>, Fail<'gc>> {
        if self.defer_symbol_like(cell, name)? {
            return Ok(None);
        }
        self.ensure_deferred_namespace(cell)?;
        let index = self.module_index(cell)?;
        if !exported_names(&self.module_graph, index)
            .iter()
            .any(|export| export == name)
        {
            return Ok(None);
        }
        Ok(Some(OwnProperty {
            value: self.read_resolved_export(index, name)?,
            getter: None,
            setter: None,
            writable: true,
            enumerable: true,
            configurable: false,
            accessor: false,
        }))
    }

    pub(crate) fn namespace_keys(&mut self, cell: Gc<'gc, JsCell>) -> Result<Vec<PKey>, Fail<'gc>> {
        self.ensure_deferred_namespace(cell)?;
        let index = self.module_index(cell)?;
        let mut indexed = Vec::new();
        let mut named = Vec::new();
        for export in exported_names(&self.module_graph, index) {
            match crate::exec::exec_run::parse_key(&export) {
                PKey::Index(index) => indexed.push(index),
                _ => named.push(PKey::Str(export)),
            }
        }
        indexed.sort_unstable();
        let mut keys: Vec<PKey> = indexed.into_iter().map(PKey::Index).collect();
        keys.extend(named);
        keys.push(PKey::Sym(SYM_TO_STRING_TAG));
        Ok(keys)
    }

    fn module_index(&self, cell: Gc<'gc, JsCell>) -> Result<usize, Fail<'gc>> {
        let id = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
        let index = usize::try_from(id).unwrap_or(usize::MAX);
        if index >= self.module_graph.len() {
            return Err(host("module namespace is outside the active graph"));
        }
        Ok(index)
    }

    fn read_resolved_export(&mut self, module: usize, name: &str) -> Result<Val<'gc>, Fail<'gc>> {
        match resolve_export(&self.module_graph, module, name, &mut Vec::new())
            .map_err(|err| host(err.message))?
        {
            ExportResolution::Found(binding) if binding.local == "*namespace*" => {
                self.namespace_object(binding.module)
            }
            ExportResolution::Found(binding) if binding.local == "*deferred-namespace*" => {
                self.deferred_namespace_object(binding.module)
            }
            ExportResolution::Found(binding) if binding.local == SOURCE_BINDING => {
                self.module_source_object(binding.module, true)
            }
            ExportResolution::Found(binding) => {
                let env = self.module_env(binding.module)?;
                let Some(index) = self.find_binding(env, &binding.local)? else {
                    return Err(host(format!(
                        "export binding '{}' is missing",
                        binding.local
                    )));
                };
                self.read_binding(env, index, true)
            }
            ExportResolution::Missing => Ok(Val::undef()),
            ExportResolution::Ambiguous => Err(self.syntax_error("ambiguous module export")),
        }
    }

    pub(crate) fn install_module_envs(&mut self) -> Result<(), Fail<'gc>> {
        let count = self.module_graph.len();
        let parent = self.lexical;
        self.module_parent = Some(parent);
        self.module_envs.clear();
        for index in 0..count {
            self.push_module_env(parent, index)?;
        }
        Ok(())
    }

    fn push_module_env(&mut self, parent: Gc<'gc, JsCell>, index: usize) -> Result<(), Fail<'gc>> {
        let env = self.alloc_env(Some(parent), true, false, None)?;
        let id = u32::try_from(index).unwrap_or(u32::MAX).saturating_add(1);
        self.scope
            .mutate_cell(env, |cell, _| cell.primitive_id = id)
            .map_err(fail_gc)?;
        self.module_envs.push(env);
        Ok(())
    }

    pub(crate) fn instantiate_modules(&mut self) -> Result<(), Fail<'gc>> {
        let count = self.module_graph.len();
        self.module_this = true;
        for index in 0..count {
            self.lexical = self.module_env(index)?;
            let main = self.module_mains[index];
            let stop = self.module_eval_pcs[index];
            self.run_span(main, 0, Some(stop))?;
        }
        self.module_this = false;
        self.link_module_imports()?;
        Ok(())
    }

    /// Modules this one evaluates now. Deferred sync dependencies wait until
    /// their namespace is touched. Deferred async dependencies still run.
    fn evaluation_list(&self, index: usize) -> Vec<usize> {
        let mut list = Vec::new();
        let edges = self
            .module_graph
            .get(index)
            .map(|module| module.edges.clone())
            .unwrap_or_default();
        for (dep, deferred) in edges {
            if deferred {
                let mut seen = Vec::new();
                let mut extra = Vec::new();
                self.gather_async(dep, &mut seen, &mut extra);
                for module in extra {
                    if !list.contains(&module) {
                        list.push(module);
                    }
                }
            } else if !list.contains(&dep) {
                list.push(dep);
            }
        }
        list
    }

    /// `IsModuleSCCEvaluated`. A participant whose cycle root is still
    /// evaluating-async is not finished, even when its own body has run.
    fn scc_evaluated(&self, module: usize) -> bool {
        let Some(progress) = self.module_progress.get(module) else {
            return false;
        };
        if progress.cycle_root != u32::MAX {
            let root = usize::try_from(progress.cycle_root).unwrap_or(module);
            return self
                .module_progress
                .get(root)
                .is_some_and(|cycle| cycle.status == ST_EVALUATED);
        }
        progress.status == ST_EVALUATED
    }

    /// `GatherAsynchronousTransitiveDependencies`. An evaluated body whose
    /// cycle root is still open is walked, so a deferred importer waits for
    /// the whole cycle and not only the participant it names.
    fn gather_async(&self, module: usize, seen: &mut Vec<usize>, out: &mut Vec<usize>) {
        if seen.contains(&module) {
            return;
        }
        seen.push(module);
        let Some(progress) = self.module_progress.get(module) else {
            return;
        };
        if progress.status == ST_EVALUATING || self.scc_evaluated(module) {
            return;
        }
        if progress.has_tla {
            if !out.contains(&module) {
                out.push(module);
            }
            return;
        }
        let edges = self
            .module_graph
            .get(module)
            .map(|record| record.edges.clone())
            .unwrap_or_default();
        for (dep, _) in edges {
            self.gather_async(dep, seen, out);
        }
    }

    /// `ReadyForSyncExecution`. A module whose strongly connected component
    /// is still evaluating cannot be entered synchronously.
    fn ready_for_sync(&self, module: usize, seen: &mut Vec<usize>) -> bool {
        if seen.contains(&module) {
            return true;
        }
        seen.push(module);
        if self.scc_evaluated(module) {
            return true;
        }
        let Some(progress) = self.module_progress.get(module) else {
            return false;
        };
        if progress.status != ST_LINKED || progress.has_tla {
            return false;
        }
        let edges = self
            .module_graph
            .get(module)
            .map(|record| record.edges.clone())
            .unwrap_or_default();
        edges.iter().all(|(dep, _)| self.ready_for_sync(*dep, seen))
    }

    fn ensure_module_sync(&mut self, index: usize) -> Result<(), Fail<'gc>> {
        if let Some(progress) = self.module_progress.get(index) {
            if progress.status == ST_EVALUATED {
                if let Some(error) = progress.error {
                    return Err(Fail::Throw(error));
                }
                return Ok(());
            }
        } else {
            return Err(host("module progress is missing"));
        }
        if !self.ready_for_sync(index, &mut Vec::new()) {
            return Err(self.type_error("deferred module cannot be evaluated synchronously"));
        }
        let mut dfs = 0u32;
        let mut stack = Vec::new();
        self.inner_module_evaluation(index, &mut dfs, &mut stack)
    }

    fn namespace_is_deferred(&self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        let object = self.scope.get(cell).map_err(fail_gc)?;
        Ok(object.kind == KIND_MODULE_NS && object.arrow)
    }

    fn defer_symbol_like(&self, cell: Gc<'gc, JsCell>, name: &str) -> Result<bool, Fail<'gc>> {
        Ok(self.namespace_is_deferred(cell)? && name == "then")
    }

    fn ensure_deferred_namespace(&mut self, cell: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        if !self.namespace_is_deferred(cell)? {
            return Ok(());
        }
        let index = self.module_index(cell)?;
        self.ensure_module_sync(index)
    }

    /// `Evaluate` / `InnerModuleEvaluation` for the active graph (ECMA-262
    /// §16.2.1.6.1.3.1). Async modules suspend; their parents run from the
    /// fulfillment reaction during the host's microtask drain.
    pub(crate) fn evaluate_module(&mut self, entry: usize) -> Result<(), Fail<'gc>> {
        let count = self.module_graph.len();
        self.module_progress.clear();
        self.module_async_counter = 0;
        self.module_entry = entry;
        self.module_entry_completion = None;
        for index in 0..count {
            let has_tla = self.meta(self.module_mains[index])?.is_async;
            self.module_progress.push(ModuleProgress {
                status: ST_LINKED,
                dfs_ancestor: 0,
                pending: 0,
                cycle_root: u32::MAX,
                parents: Vec::new(),
                order: None,
                done: false,
                has_tla,
                body: None,
                error: None,
            });
        }
        let mut dfs = 0u32;
        let mut stack = Vec::new();
        self.inner_module_evaluation(entry, &mut dfs, &mut stack)
    }

    fn inner_module_evaluation(
        &mut self,
        index: usize,
        dfs: &mut u32,
        stack: &mut Vec<usize>,
    ) -> Result<(), Fail<'gc>> {
        let status = self.module_progress[index].status;
        if status == ST_EVALUATING_ASYNC || status == ST_EVALUATED {
            if let Some(error) = self.module_progress[index].error {
                return Err(Fail::Throw(error));
            }
            return Ok(());
        }
        if status == ST_EVALUATING {
            return Ok(());
        }
        self.module_progress[index].status = ST_EVALUATING;
        let evaluated = self.inner_module_evaluation_body(index, dfs, stack);
        if let Err(Fail::Throw(error)) = &evaluated
            && self.module_progress[index].status != ST_EVALUATED
        {
            self.module_progress[index].error = Some(*error);
            self.module_progress[index].status = ST_EVALUATED;
            self.module_progress[index].done = true;
            self.finish_import_waiters(index)?;
        }
        evaluated
    }

    fn inner_module_evaluation_body(
        &mut self,
        index: usize,
        dfs: &mut u32,
        stack: &mut Vec<usize>,
    ) -> Result<(), Fail<'gc>> {
        let module_index = *dfs;
        self.module_progress[index].dfs_ancestor = module_index;
        self.module_progress[index].pending = 0;
        *dfs += 1;
        stack.push(index);
        let deps = self.evaluation_list(index);
        for dep in deps {
            self.inner_module_evaluation(dep, dfs, stack)?;
            let dep_status = self.module_progress[dep].status;
            let required = if dep_status == ST_EVALUATING {
                let ancestor = self.module_progress[dep].dfs_ancestor;
                let mine = self.module_progress[index].dfs_ancestor;
                self.module_progress[index].dfs_ancestor = mine.min(ancestor);
                dep
            } else {
                let root_id = self.module_progress[dep].cycle_root;
                let root = if root_id == u32::MAX {
                    dep
                } else {
                    usize::try_from(root_id).unwrap_or(dep)
                };
                if let Some(error) = self.module_progress[root].error {
                    return Err(Fail::Throw(error));
                }
                root
            };
            let waits = self.module_progress[required].order.is_some()
                && !self.module_progress[required].done;
            if waits {
                self.module_progress[index].pending += 1;
                let parent = u32::try_from(index).unwrap_or(u32::MAX);
                self.module_progress[required].parents.push(parent);
            }
        }
        let pending = self.module_progress[index].pending;
        let has_tla = self.module_progress[index].has_tla;
        if has_tla || pending > 0 {
            let order = self.module_async_counter;
            self.module_async_counter += 1;
            self.module_progress[index].order = Some(order);
            if pending == 0 {
                self.execute_async_module(index)?;
            }
        } else {
            self.execute_sync_module(index)?;
        }
        if self.module_progress[index].dfs_ancestor == module_index {
            loop {
                let required = stack
                    .pop()
                    .ok_or_else(|| host("module cycle stack underflow"))?;
                if self.module_progress[required].order.is_none() {
                    self.module_progress[required].status = ST_EVALUATED;
                    self.finish_import_waiters(required)?;
                } else {
                    self.module_progress[required].status = ST_EVALUATING_ASYNC;
                }
                self.module_progress[required].cycle_root =
                    u32::try_from(index).unwrap_or(u32::MAX);
                if required == index {
                    break;
                }
            }
        }
        Ok(())
    }

    fn execute_sync_module(&mut self, index: usize) -> Result<(), Fail<'gc>> {
        let saved_envs = self.envs.clone();
        let saved_lexical = self.lexical;
        let saved_returned = self.returned;
        let saved_module_this = self.module_this;
        self.lexical = self.module_env(index)?;
        let main = self.module_mains[index];
        let start = self.module_eval_pcs[index];
        self.module_this = true;
        let ran = self.run_span(main, start, None);
        let produced = self.returned;
        self.module_this = saved_module_this;
        self.envs = saved_envs;
        self.lexical = saved_lexical;
        self.returned = saved_returned;
        ran?;
        if index == self.module_entry {
            self.module_entry_completion = produced;
        }
        self.install_json_export(index)?;
        self.install_text_export(index)?;
        self.install_bytes_export(index)?;
        Ok(())
    }

    /// `ParseJSONModule`: the synthetic module's `default` binding becomes the
    /// one value `JSON.parse` produced for this module record.
    fn install_json_export(&mut self, index: usize) -> Result<(), Fail<'gc>> {
        let Some(source) = self
            .module_graph
            .get(index)
            .and_then(|module| module.json.clone())
        else {
            return Ok(());
        };
        let value = crate::native::parse_json_value(self, &source)?;
        let env = self.module_env(index)?;
        let Some(slot) = self.find_binding(env, "*default*")? else {
            return Err(host("JSON module default binding is missing"));
        };
        self.write_binding(env, slot, value, true)
    }

    /// `CreateTextModule`: the synthetic module's `default` export is the
    /// source text itself, not a JavaScript evaluation of that text.
    fn install_text_export(&mut self, index: usize) -> Result<(), Fail<'gc>> {
        let Some(source) = self
            .module_graph
            .get(index)
            .and_then(|module| module.text.clone())
        else {
            return Ok(());
        };
        let value = self.new_string(&source)?;
        let env = self.module_env(index)?;
        let Some(slot) = self.find_binding(env, "*default*")? else {
            return Err(host("text module default binding is missing"));
        };
        self.write_binding(env, slot, value, true)
    }

    /// `CreateBytesModule`: the synthetic module's `default` export is a
    /// `Uint8Array` over an immutable `ArrayBuffer` holding the file bytes.
    fn install_bytes_export(&mut self, index: usize) -> Result<(), Fail<'gc>> {
        let Some(bytes) = self
            .module_graph
            .get(index)
            .and_then(|module| module.bytes.clone())
        else {
            return Ok(());
        };
        let value = self.immutable_uint8_array(bytes)?;
        let env = self.module_env(index)?;
        let Some(slot) = self.find_binding(env, "*default*")? else {
            return Err(host("bytes module default binding is missing"));
        };
        self.write_binding(env, slot, value, true)
    }

    fn execute_async_module(&mut self, index: usize) -> Result<(), Fail<'gc>> {
        self.lexical = self.module_env(index)?;
        let main = self.module_mains[index];
        let start = self.module_eval_pcs[index];
        self.module_this = true;
        let ran = self.run_span(main, start, None);
        self.module_this = false;
        let promise = ran?.ok_or_else(|| host("top-level await module produced no promise"))?;
        self.module_progress[index].body = Some(promise);
        let module = u32::try_from(index).unwrap_or(u32::MAX);
        self.watch_module_evaluation(module, promise)
    }

    pub(crate) fn module_reaction_index(&mut self, callee: Val<'gc>) -> Result<usize, Fail<'gc>> {
        let Some(cell) = callee.cell() else {
            return Err(host("module reaction is not a function"));
        };
        let id = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
        let index = usize::try_from(id).unwrap_or(usize::MAX);
        if index >= self.module_progress.len() {
            return Err(host("module reaction index is outside the graph"));
        }
        Ok(index)
    }

    pub(crate) fn async_module_fulfilled(&mut self, index: usize) -> Result<(), Fail<'gc>> {
        if self.module_progress[index].status == ST_EVALUATED {
            if self.module_progress[index].error.is_none() {
                return Err(host("fulfilled module is evaluated without an error"));
            }
            return Ok(());
        }
        if self.module_progress[index].status != ST_EVALUATING_ASYNC
            || self.module_progress[index].order.is_none()
            || self.module_progress[index].done
            || self.module_progress[index].error.is_some()
        {
            return Err(host("async module fulfilled in the wrong state"));
        }
        self.module_progress[index].done = true;
        self.module_progress[index].status = ST_EVALUATED;
        self.finish_import_waiters(index)?;
        let mut ready = Vec::new();
        self.gather_available_ancestors(index, &mut ready)?;
        ready.sort_by_key(|&module| self.module_progress[module].order.unwrap_or(u32::MAX));
        for ancestor in ready {
            if self.module_progress[ancestor].status == ST_EVALUATED {
                continue;
            }
            if self.module_progress[ancestor].has_tla {
                self.execute_async_module(ancestor)?;
                continue;
            }
            match self.execute_sync_module(ancestor) {
                Ok(()) => {
                    self.module_progress[ancestor].done = true;
                    self.module_progress[ancestor].status = ST_EVALUATED;
                    self.finish_import_waiters(ancestor)?;
                }
                Err(Fail::Throw(error)) => self.async_module_rejected(ancestor, error)?,
                Err(fail) => return Err(fail),
            }
        }
        Ok(())
    }

    pub(crate) fn async_module_rejected(
        &mut self,
        index: usize,
        error: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        if self.module_progress[index].status == ST_EVALUATED {
            return Ok(());
        }
        self.module_progress[index].error = Some(error);
        self.module_progress[index].status = ST_EVALUATED;
        self.module_progress[index].done = true;
        self.finish_import_waiters(index)?;
        let parents = self.module_progress[index].parents.clone();
        for parent in parents {
            let parent = usize::try_from(parent).unwrap_or(usize::MAX);
            self.async_module_rejected(parent, error)?;
        }
        Ok(())
    }

    fn gather_available_ancestors(
        &mut self,
        index: usize,
        ready: &mut Vec<usize>,
    ) -> Result<(), Fail<'gc>> {
        let parents = self.module_progress[index].parents.clone();
        for parent_id in parents {
            let ancestor = usize::try_from(parent_id).unwrap_or(usize::MAX);
            if ancestor >= self.module_progress.len() || ready.contains(&ancestor) {
                continue;
            }
            let root_id = self.module_progress[ancestor].cycle_root;
            let root = if root_id == u32::MAX {
                ancestor
            } else {
                usize::try_from(root_id).unwrap_or(ancestor)
            };
            if self
                .module_progress
                .get(root)
                .and_then(|module| module.error)
                .is_some()
            {
                continue;
            }
            if self.module_progress[ancestor].pending == 0 {
                return Err(host("async parent has no pending dependency"));
            }
            self.module_progress[ancestor].pending -= 1;
            if self.module_progress[ancestor].pending == 0 {
                ready.push(ancestor);
                if !self.module_progress[ancestor].has_tla {
                    self.gather_available_ancestors(ancestor, ready)?;
                }
            }
        }
        Ok(())
    }

    fn link_module_imports(&mut self) -> Result<(), Fail<'gc>> {
        self.link_module_imports_from(0)
    }

    fn link_module_imports_from(&mut self, start: usize) -> Result<(), Fail<'gc>> {
        let count = self.module_graph.len();
        for index in start..count {
            let imports = self.module_graph[index].imports.clone();
            for import in imports {
                if import.local.is_empty() {
                    continue;
                }
                let env = self.module_env(index)?;
                let Some(slot) = self.find_binding(env, &import.local)? else {
                    return Err(self.syntax_error(&format!(
                        "import binding '{}' was not instantiated",
                        import.local
                    )));
                };
                if import.namespace {
                    let namespace = if import.deferred {
                        self.deferred_namespace_object(import.request)?
                    } else {
                        self.namespace_object(import.request)?
                    };
                    self.write_binding(env, slot, namespace, true)?;
                    continue;
                }
                if import.import == SOURCE_BINDING {
                    let source = self.module_source_object(import.request, false)?;
                    self.write_binding(env, slot, source, true)?;
                    continue;
                }
                let resolved = resolved_import(&self.module_graph, &import)
                    .map_err(|err| self.syntax_error(&err.message))?;
                if resolved.local == SOURCE_BINDING {
                    let source = self.module_source_object(resolved.module, false)?;
                    self.write_binding(env, slot, source, true)?;
                    continue;
                }
                if resolved.local == "*namespace*" || resolved.local == "*deferred-namespace*" {
                    let namespace = if resolved.local == "*deferred-namespace*" {
                        self.deferred_namespace_object(resolved.module)?
                    } else {
                        self.namespace_object(resolved.module)?
                    };
                    self.write_binding(env, slot, namespace, true)?;
                    continue;
                }
                let target_env = self.module_env(resolved.module)?;
                let Some(target_index) = self.find_binding(target_env, &resolved.local)? else {
                    return Err(self.syntax_error(&format!(
                        "exported binding '{}' is missing",
                        resolved.local
                    )));
                };
                let target_index = u32::try_from(target_index).unwrap_or(u32::MAX);
                self.scope
                    .mutate_cell(env, |cell, token| {
                        let Some(binding) = cell.bindings.get_mut(slot) else {
                            return;
                        };
                        binding.kind = BIND_IMPORT;
                        binding.mutable = false;
                        binding.initialized = true;
                        binding.alias_env = token.field(target_env);
                        binding.alias_index = target_index;
                    })
                    .map_err(fail_gc)?;
            }
        }
        Ok(())
    }

    fn namespace_object(&mut self, module: usize) -> Result<Val<'gc>, Fail<'gc>> {
        self.module_namespace(module, false)
    }

    fn deferred_namespace_object(&mut self, module: usize) -> Result<Val<'gc>, Fail<'gc>> {
        self.module_namespace(module, true)
    }

    fn module_namespace(&mut self, module: usize, deferred: bool) -> Result<Val<'gc>, Fail<'gc>> {
        let env = self.module_env(module)?;
        let cache = if deferred {
            "*deferred-namespace*"
        } else {
            "*namespace-object*"
        };
        if let Some(index) = self.find_binding(env, cache)? {
            return self.read_binding(env, index, false);
        }
        let names = exported_names(&self.module_graph, module);
        let id = u32::try_from(module).unwrap_or(u32::MAX);
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_MODULE_NS);
            object.primitive_id = id;
            object.keys = names;
            object.env = token.field(env);
            // `arrow` marks a deferred namespace. Namespaces are not functions.
            object.arrow = deferred;
            object
        })?;
        let object = Val::from_cell(cell);
        let tag = self.new_string(if deferred {
            "Deferred Module"
        } else {
            "Module"
        })?;
        self.def_val(
            cell,
            &PKey::Sym(SYM_TO_STRING_TAG),
            tag,
            false,
            false,
            false,
        )?;
        self.scope
            .mutate_cell(cell, |object, _| {
                object.extensible = false;
            })
            .map_err(fail_gc)?;
        self.scope
            .mutate_cell(env, |cell, _| {
                cell.bindings.push(crate::cell::Binding {
                    name: cache.to_owned(),
                    kind: crate::cell::BIND_CONST,
                    mutable: false,
                    initialized: true,
                    deletable: false,
                    slot: crate::cell::Slot::undef(),
                    alias_env: ae_gc::GcField::null(),
                    alias_index: 0,
                });
            })
            .map_err(fail_gc)?;
        let Some(slot) = self.find_binding(env, cache)? else {
            return Err(host("namespace cache binding is missing"));
        };
        self.write_binding(env, slot, object, true)?;
        Ok(object)
    }

    fn module_env(&self, index: usize) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.module_envs
            .get(index)
            .copied()
            .ok_or_else(|| host("module environment is missing"))
    }

    /// `import.meta` (ECMA-262 `ImportMeta`). One ordinary null-prototype
    /// object per module, cached on that module's environment.
    pub(crate) fn op_load_import_meta(&mut self, dst: u32) -> Result<(), Fail<'gc>> {
        let module = self.active_module_index()?;
        let env = self.module_env(module)?;
        if let Some(slot) = self.find_binding(env, "*import-meta*")? {
            let value = self.read_binding(env, slot, false)?;
            return self.store_result(dst, value);
        }
        let object = self.alloc_with(|_token| JsCell::blank(KIND_ORDINARY))?;
        let value = Val::from_cell(object);
        self.scope
            .mutate_cell(env, |cell, _| {
                cell.bindings.push(crate::cell::Binding {
                    name: "*import-meta*".to_owned(),
                    kind: crate::cell::BIND_CONST,
                    mutable: false,
                    initialized: true,
                    deletable: false,
                    slot: crate::cell::Slot::undef(),
                    alias_env: ae_gc::GcField::null(),
                    alias_index: 0,
                });
            })
            .map_err(fail_gc)?;
        let Some(slot) = self.find_binding(env, "*import-meta*")? else {
            return Err(host("import.meta cache binding is missing"));
        };
        self.write_binding(env, slot, value, true)?;
        let id = self
            .module_graph
            .get(module)
            .map(|record| record.id.clone())
            .unwrap_or_default();
        let url = self.new_string(&id)?;
        self.def_val(object, &PKey::Str("url".to_owned()), url, true, true, true)?;
        self.store_result(dst, value)
    }

    fn active_module_index(&mut self) -> Result<usize, Fail<'gc>> {
        // The active environment is the top of the env stack. `lexical` is the
        // realm's outer environment and stays on the caller while a nested
        // function runs, so a function's `import.meta` must follow its own
        // [[Environment]] back to the module that defined it.
        let mut env = self.envs.last().copied().or(Some(self.lexical));
        let mut seen = Vec::new();
        while let Some(cell) = env {
            let raw = cell.compressed().raw();
            if seen.contains(&raw) {
                break;
            }
            seen.push(raw);
            if self.kind(cell)? == KIND_ENV {
                let id = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
                if id > 0 {
                    let index = usize::try_from(id - 1).unwrap_or(usize::MAX);
                    if index < self.module_graph.len() {
                        return Ok(index);
                    }
                }
            }
            env = self
                .scope
                .read_field(cell, |object| &object.parent)
                .map_err(fail_gc)?;
        }
        Err(self.syntax_error("import.meta is only valid in a module"))
    }

    pub(crate) fn op_dynamic_import(
        &mut self,
        dst: u32,
        src: u32,
        options: u32,
        source: u32,
    ) -> Result<(), Fail<'gc>> {
        let specifier_value = self.read_reg(src)?;
        let options_value = if options == u32::MAX {
            Val::undef()
        } else {
            self.read_reg(options)?
        };
        let promise = self.new_async_promise()?;
        let specifier = match self.to_string(specifier_value) {
            Ok(text) => text,
            Err(Fail::Throw(error)) => {
                self.reject_promise(promise, error)?;
                return self.store_result(dst, Val::from_cell(promise));
            }
            Err(fail) => return Err(fail),
        };
        let attributes = match self.import_attribute_entries(options_value) {
            Ok(attributes) => attributes,
            Err(Fail::Throw(error)) => {
                self.reject_promise(promise, error)?;
                return self.store_result(dst, Val::from_cell(promise));
            }
            Err(fail) => return Err(fail),
        };
        let kind = crate::module_rec::module_type(&attributes);
        let referrer = self.import_referrer()?;
        self.microtasks.push_back(Microtask::DynamicImport {
            promise,
            referrer,
            specifier,
            phase: u8::try_from(source).unwrap_or(0),
            kind,
        });
        self.store_result(dst, Val::from_cell(promise))
    }

    /// `GetModuleAttributes` / options checks of `EvaluateImportCall`.
    /// Each entry is read once. `type` selects a JSON or text module.
    fn import_attribute_entries(
        &mut self,
        options: Val<'gc>,
    ) -> Result<Vec<(String, String)>, Fail<'gc>> {
        if self.is_undefined(options) {
            return Ok(Vec::new());
        }
        if !self.is_object(options)? {
            return Err(self.type_error("import options must be an object"));
        }
        let with_obj = self.get_str(options, "with")?;
        if self.is_undefined(with_obj) {
            return Ok(Vec::new());
        }
        if !self.is_object(with_obj)? {
            return Err(self.type_error("import attributes must be an object"));
        }
        let keys = self.own_keys(with_obj, true)?;
        let mut entries = Vec::new();
        for key in keys {
            let value = self.get_str(with_obj, &key)?;
            let Some(text) = self.primitive_string(value)? else {
                return Err(self.type_error("import attribute value must be a string"));
            };
            entries.push((key, text));
        }
        Ok(entries)
    }

    pub(crate) fn module_source_to_string_tag(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Ok(Val::undef());
        };
        if self.kind(cell)? != KIND_MODULE_SOURCE {
            return Ok(Val::undef());
        }
        let name = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        if name.is_empty() {
            return Ok(Val::undef());
        }
        self.new_string(&name)
    }

    /// [[ModuleSource]] of `module`. Ordinary source text has none.
    /// Namespace [[Get]] reports that with a ReferenceError; instantiation
    /// reports a SyntaxError.
    fn module_source_object(
        &mut self,
        module: usize,
        namespace_get: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let id = self
            .module_graph
            .get(module)
            .map(|record| record.id.as_str())
            .unwrap_or("");
        if id != HOST_MODULE_SOURCE {
            return Err(if namespace_get {
                self.reference_error("module source is not available")
            } else {
                self.syntax_error("module source is not available")
            });
        }
        let env = self.module_env(module)?;
        if let Some(slot) = self.find_binding(env, "*module-source*")? {
            return self.read_binding(env, slot, false);
        }
        let abstract_proto = self.abstract_module_source_proto()?;
        let class_proto = self.alloc_ordinary(abstract_proto)?;
        let Some(class_proto_cell) = class_proto.cell else {
            return Err(host("module source prototype is missing"));
        };
        let instance = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_MODULE_SOURCE);
            cell.proto = token.field(class_proto_cell);
            "ModuleSource".clone_into(&mut cell.name);
            cell
        })?;
        let object = Val::from_cell(instance);
        self.scope
            .mutate_cell(env, |cell, _| {
                cell.bindings.push(crate::cell::Binding {
                    name: "*module-source*".to_owned(),
                    kind: crate::cell::BIND_CONST,
                    mutable: false,
                    initialized: true,
                    deletable: false,
                    slot: crate::cell::Slot::undef(),
                    alias_env: ae_gc::GcField::null(),
                    alias_index: 0,
                });
            })
            .map_err(fail_gc)?;
        let Some(slot) = self.find_binding(env, "*module-source*")? else {
            return Err(host("module source cache binding is missing"));
        };
        self.write_binding(env, slot, object, true)?;
        Ok(object)
    }

    fn abstract_module_source_proto(&mut self) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let global = self.active_realm_global()?;
        let host_262 = self.get_str(Val::from_cell(global), "$262")?;
        let ctor = self.get_str(host_262, "AbstractModuleSource")?;
        let proto = self.get_str(ctor, "prototype")?;
        proto
            .cell
            .ok_or_else(|| host("%AbstractModuleSource%.prototype is missing"))
    }

    pub(crate) fn run_dynamic_import(
        &mut self,
        promise: Gc<'gc, JsCell>,
        referrer: &str,
        specifier: &str,
        phase: u8,
        kind: crate::module_rec::ModuleType,
    ) -> Result<(), Fail<'gc>> {
        // Module evaluation runs page script (top-level await, module bodies)
        // and can reach a safepoint that relocates this job's promise, so the
        // handle is a native root and every later settle rereads it through
        // the pin (SPEC.md §9).
        self.with_native_roots(|vm| {
            let promise = vm.root_cell(promise);
            match vm.finish_dynamic_import(promise, referrer, specifier, phase, kind) {
                Ok(Some(namespace)) => vm.resolve_promise(promise.get(vm), namespace),
                Ok(None) => Ok(()),
                Err(Fail::Throw(error)) => vm.reject_promise(promise.get(vm), error),
                Err(fail) => Err(fail),
            }
        })
    }

    pub(crate) fn import_referrer(&mut self) -> Result<String, Fail<'gc>> {
        let mut env = Some(self.lexical);
        let mut seen = Vec::new();
        while let Some(cell) = env {
            let raw = cell.compressed().raw();
            if seen.contains(&raw) {
                break;
            }
            seen.push(raw);
            if self.kind(cell)? == crate::cell::KIND_ENV {
                let id = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
                if id > 0 {
                    let index = usize::try_from(id - 1).unwrap_or(usize::MAX);
                    if let Some(module) = self.module_graph.get(index) {
                        return Ok(module.id.clone());
                    }
                }
            }
            env = self
                .scope
                .read_field(cell, |object| &object.parent)
                .map_err(fail_gc)?;
        }
        Ok(self.script_referrer.clone())
    }

    /// Loads `specifier`, evaluates it once, and returns the namespace.
    /// `None` means a waiter will resolve the caller's promise later.
    fn finish_dynamic_import(
        &mut self,
        promise: NativeCell,
        referrer: &str,
        specifier: &str,
        phase: u8,
        kind: crate::module_rec::ModuleType,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        use crate::module_rec::module_record_type;
        let resolved = crate::module_rec::resolve_specifier(referrer, specifier)
            .map_err(|err| self.type_error(&err.message))?;
        if let Some(index) = self
            .module_graph
            .iter()
            .position(|module| module.id == resolved && module_record_type(module) == kind)
        {
            return self.namespace_after_evaluation(index, promise, phase);
        }
        let loaded = self.collect_new_sources(&resolved, kind)?;
        let prepared = crate::module_rec::extend_graph(&self.module_graph, &loaded)
            .map_err(|err| self.syntax_error(&err.message))?;
        let parent = self
            .module_parent
            .ok_or_else(|| host("module environment parent is missing"))?;
        let start = self.module_graph.len();
        for module in &prepared {
            let compiled = ae_js_bytecode::compile_module(&module.script)
                .map_err(|err| self.syntax_error(&err.to_string()))?;
            let main = crate::exec::link(&mut self.program, compiled.program)
                .map_err(|err| host(err.to_string()))?;
            self.module_mains.push(main);
            self.module_eval_pcs.push(compiled.eval_pc);
            let index = self.module_envs.len();
            self.push_module_env(parent, index)?;
            let has_tla = self.meta(main)?.is_async;
            self.module_progress.push(ModuleProgress {
                status: ST_LINKED,
                dfs_ancestor: 0,
                pending: 0,
                cycle_root: u32::MAX,
                parents: Vec::new(),
                order: None,
                done: false,
                has_tla,
                body: None,
                error: None,
            });
        }
        self.module_graph.extend(prepared);
        self.module_this = true;
        for index in start..self.module_graph.len() {
            self.lexical = self.module_env(index)?;
            let main = self.module_mains[index];
            let stop = self.module_eval_pcs[index];
            self.run_span(main, 0, Some(stop))?;
        }
        self.module_this = false;
        self.link_module_imports_from(start)?;
        let entry = self
            .module_graph
            .iter()
            .position(|module| {
                module.id == resolved && crate::module_rec::module_record_type(module) == kind
            })
            .ok_or_else(|| host("dynamic import entry was not linked"))?;
        if phase == 2 {
            return self.finish_deferred_import(entry, promise);
        }
        let mut dfs = 0u32;
        let mut stack = Vec::new();
        self.inner_module_evaluation(entry, &mut dfs, &mut stack)?;
        self.namespace_after_evaluation(entry, promise, phase)
    }

    fn finish_deferred_import(
        &mut self,
        entry: usize,
        promise: NativeCell,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let mut seen = Vec::new();
        let mut extra = Vec::new();
        self.gather_async(entry, &mut seen, &mut extra);
        let mut dfs = 0u32;
        let mut stack = Vec::new();
        for dep in extra.clone() {
            self.inner_module_evaluation(dep, &mut dfs, &mut stack)?;
        }
        for dep in extra {
            let pending = self
                .module_progress
                .get(dep)
                .is_some_and(|module| module.status != ST_EVALUATED);
            if pending {
                self.module_import_waiters
                    .push((dep, promise.get(self), 2, entry));
                return Ok(None);
            }
        }
        Ok(Some(self.deferred_namespace_object(entry)?))
    }

    fn namespace_after_evaluation(
        &mut self,
        index: usize,
        promise: NativeCell,
        phase: u8,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if phase == 2 {
            return self.finish_deferred_import(index, promise);
        }
        // A module that was only linked, for example as a deferred dependency
        // of the entry, still has to be evaluated when `import()` asks for it.
        let status = self
            .module_progress
            .get(index)
            .map(|module| module.status)
            .unwrap_or(ST_LINKED);
        if status == ST_LINKED {
            let mut dfs = 0u32;
            let mut stack = Vec::new();
            self.inner_module_evaluation(index, &mut dfs, &mut stack)?;
        }
        let status = self
            .module_progress
            .get(index)
            .map(|module| module.status)
            .unwrap_or(ST_LINKED);
        if status == ST_EVALUATED {
            let root_id = self.module_progress[index].cycle_root;
            let root = if root_id == u32::MAX {
                index
            } else {
                usize::try_from(root_id).unwrap_or(index)
            };
            if let Some(error) = self
                .module_progress
                .get(root)
                .and_then(|module| module.error)
            {
                return Err(Fail::Throw(error));
            }
            if let Some(error) = self.module_progress[index].error {
                return Err(Fail::Throw(error));
            }
            if phase == 1 {
                return Ok(Some(self.module_source_object(index, false)?));
            }
            return Ok(Some(self.namespace_object(index)?));
        }
        self.module_import_waiters
            .push((index, promise.get(self), phase, index));
        Ok(None)
    }

    fn collect_new_sources(
        &mut self,
        root: &str,
        root_kind: crate::module_rec::ModuleType,
    ) -> Result<Vec<crate::module_rec::NewModule>, Fail<'gc>> {
        use crate::module_rec::{ModuleType, module_record_type};
        let mut pending = vec![(root.to_owned(), root_kind)];
        let mut seen: std::collections::BTreeSet<(String, ModuleType)> = self
            .module_graph
            .iter()
            .map(|module| (module.id.clone(), module_record_type(module)))
            .collect();
        let mut loaded = Vec::new();
        while let Some((id, kind)) = pending.pop() {
            if !seen.insert((id.clone(), kind)) {
                continue;
            }
            if id == HOST_MODULE_SOURCE {
                loaded.push(crate::module_rec::NewModule {
                    id,
                    source: String::new(),
                    bytes: None,
                    kind: ModuleType::Source,
                });
                continue;
            }
            let (source, bytes) = if kind == ModuleType::Bytes {
                let Some(loader) = self.module_byte_loader.as_ref() else {
                    return Err(self.type_error("dynamic import has no module byte loader"));
                };
                let bytes = loader(&id).map_err(|message| self.type_error(&message))?;
                (String::new(), Some(bytes))
            } else {
                let Some(loader) = self.module_loader.as_ref() else {
                    return Err(self.type_error("dynamic import has no module loader"));
                };
                (
                    loader(&id).map_err(|message| self.type_error(&message))?,
                    None,
                )
            };
            if kind == ModuleType::Json && !crate::native::json_source_is_valid(&source) {
                return Err(self.syntax_error("invalid JSON module"));
            }
            if kind == ModuleType::Source {
                let script = ae_js_syntax::parse_module(&source)
                    .map_err(|err| self.syntax_error(&err.to_string()))?;
                let requests = crate::module_rec::typed_requests(&script, &id)
                    .map_err(|err| self.type_error(&err.message))?;
                pending.extend(requests);
            }
            loaded.push(crate::module_rec::NewModule {
                id,
                source,
                bytes,
                kind,
            });
        }
        Ok(loaded)
    }

    fn finish_import_waiters(&mut self, index: usize) -> Result<(), Fail<'gc>> {
        let pending = std::mem::take(&mut self.module_import_waiters);
        let mut keep = Vec::new();
        for (watch, promise, phase, result) in pending {
            if watch != index {
                keep.push((watch, promise, phase, result));
                continue;
            }
            if let Some(error) = self
                .module_progress
                .get(index)
                .and_then(|module| module.error)
            {
                self.reject_promise(promise, error)?;
            } else if phase == 1 {
                match self.module_source_object(result, false) {
                    Ok(object) => self.resolve_promise(promise, object)?,
                    Err(Fail::Throw(error)) => self.reject_promise(promise, error)?,
                    Err(fail) => return Err(fail),
                }
            } else if phase == 2 {
                match self.deferred_namespace_object(result) {
                    Ok(object) => self.resolve_promise(promise, object)?,
                    Err(Fail::Throw(error)) => self.reject_promise(promise, error)?,
                    Err(fail) => return Err(fail),
                }
            } else {
                let namespace = self.namespace_object(result)?;
                self.resolve_promise(promise, namespace)?;
            }
        }
        self.module_import_waiters = keep;
        Ok(())
    }
}
