//! Module environment installation and namespace objects.
//!
//! Spec: ECMA-262 §16.2.1.5–§16.2.1.6 (instantiation and evaluation) and
//! §10.4.6 (module namespace exotic objects).

use std::borrow::Cow;

use ae_gc::Gc;

use crate::cell::{
    BIND_CONST, BIND_IMPORT, JsCell, KIND_ENV, KIND_MODULE_NS, KIND_MODULE_SOURCE, KIND_ORDINARY,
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
use crate::module_rec::{HOST_MODULE_SOURCE, SOURCE_BINDING, namespace_exports, resolved_import};
use crate::native::SYM_TO_STRING_TAG;

impl<'gc> Interp<'gc> {
    /// Spec: ECMA-262 §10.4.6.7–8. Resolve membership without reading a
    /// potentially uninitialized binding. Deferred access may run the module.
    fn namespace_slot(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<Option<usize>, Fail<'gc>> {
        if self.defer_symbol_like(cell, name)? {
            return Ok(None);
        }
        self.ensure_deferred_namespace(cell)?;
        self.find_binding(cell, name)
    }

    pub(crate) fn namespace_has(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<bool, Fail<'gc>> {
        Ok(self.namespace_slot(cell, name)?.is_some())
    }

    pub(crate) fn namespace_get(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        match self.namespace_slot(cell, name)? {
            Some(slot) => self.read_binding(cell, slot, true),
            None => Ok(Val::undef()),
        }
    }

    pub(crate) fn namespace_own_str(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<Option<OwnProperty<'gc>>, Fail<'gc>> {
        let Some(slot) = self.namespace_slot(cell, name)? else {
            return Ok(None);
        };
        Ok(Some(OwnProperty {
            value: self.read_binding(cell, slot, true)?,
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
        let object = self.scope.get(cell).map_err(fail_gc)?;
        let mut indexed = Vec::new();
        let mut named = Vec::new();
        for binding in object.bindings_slice() {
            match crate::exec::exec_run::parse_key(&binding.name) {
                PKey::Index(index) => indexed.push(index),
                _ => named.push(PKey::Str(binding.name.clone())),
            }
        }
        indexed.sort_unstable();
        let mut keys: Vec<PKey> = indexed.into_iter().map(PKey::Index).collect();
        keys.extend(named);
        keys.push(PKey::Sym(SYM_TO_STRING_TAG));
        Ok(keys)
    }

    fn module_index(&self, cell: Gc<'gc, JsCell>) -> Result<usize, Fail<'gc>> {
        let id = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        let index = usize::try_from(id).unwrap_or(usize::MAX);
        if index >= self.module_graph.len() {
            return Err(host("module namespace is outside the active graph"));
        }
        Ok(index)
    }

    pub(crate) fn install_module_envs(&mut self) -> Result<(), Fail<'gc>> {
        let count = self.module_graph.len();
        let parent = self.lexical;
        self.module_parent = Some(parent);
        self.module_envs.clear();
        for index in 0..count {
            let parent = self
                .module_parent
                .ok_or_else(|| host("module environment parent is missing"))?;
            self.push_module_env(parent, self.module_graph[index].id.clone())?;
        }
        Ok(())
    }

    fn push_module_env(&mut self, parent: Gc<'gc, JsCell>, id: String) -> Result<(), Fail<'gc>> {
        let env = self.alloc_env(Some(parent), true, false, None)?;
        // Keep the referrer with the closure, independent of subsequent graphs.
        self.scope
            .mutate_cell(env, |cell, _| {
                cell.set_primitive_id(1);
                cell.set_name(id);
            })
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
    fn gather_async(&self, root: usize, seen: &mut Vec<usize>, out: &mut Vec<usize>) {
        let mut stack = vec![root];
        while let Some(module) = stack.pop() {
            if seen.contains(&module) {
                continue;
            }
            seen.push(module);
            let Some(progress) = self.module_progress.get(module) else {
                continue;
            };
            if progress.status == ST_EVALUATING || self.scc_evaluated(module) {
                continue;
            }
            if progress.has_tla {
                if !out.contains(&module) {
                    out.push(module);
                }
                continue;
            }
            if let Some(record) = self.module_graph.get(module) {
                for (dep, _) in record.edges.iter().rev() {
                    stack.push(*dep);
                }
            }
        }
    }

    /// `ReadyForSyncExecution`. A module whose strongly connected component
    /// is still evaluating cannot be entered synchronously.
    fn ready_for_sync(&self, root: usize, seen: &mut Vec<usize>) -> bool {
        let mut stack = vec![root];
        while let Some(module) = stack.pop() {
            if seen.contains(&module) {
                continue;
            }
            seen.push(module);
            if self.scc_evaluated(module) {
                continue;
            }
            let Some(progress) = self.module_progress.get(module) else {
                return false;
            };
            if progress.status != ST_LINKED || progress.has_tla {
                return false;
            }
            if let Some(record) = self.module_graph.get(module) {
                for (dep, _) in record.edges.iter().rev() {
                    stack.push(*dep);
                }
            }
        }
        true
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
        Ok(object.kind() == KIND_MODULE_NS && object.arrow())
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
        self.module_entry = entry;
        self.module_entry_completion = None;
        for index in self.module_progress.len()..count {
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
        entry: usize,
        dfs: &mut u32,
        scc_stack: &mut Vec<usize>,
    ) -> Result<(), Fail<'gc>> {
        struct Frame {
            index: usize,
            module_index: u32,
            deps: Vec<usize>,
            next_dep: usize,
            last_dep: Option<usize>,
        }

        let mut frames: Vec<Frame> = Vec::new();
        let entry_status = self.module_progress[entry].status;
        if entry_status == ST_EVALUATING_ASYNC || entry_status == ST_EVALUATED {
            if let Some(error) = self.module_progress[entry].error {
                return Err(Fail::Throw(error));
            }
            return Ok(());
        }
        if entry_status == ST_EVALUATING {
            return Ok(());
        }
        let push_frame =
            |this: &mut Self, index: usize, dfs: &mut u32, scc_stack: &mut Vec<usize>| -> Frame {
                this.module_progress[index].status = ST_EVALUATING;
                let module_index = *dfs;
                this.module_progress[index].dfs_ancestor = module_index;
                this.module_progress[index].pending = 0;
                *dfs += 1;
                scc_stack.push(index);
                let deps = this.evaluation_list(index);
                Frame {
                    index,
                    module_index,
                    deps,
                    next_dep: 0,
                    last_dep: None,
                }
            };
        frames.push(push_frame(self, entry, dfs, scc_stack));

        let result: Result<(), Fail<'gc>> = loop {
            let Some(frame) = frames.last_mut() else {
                break Ok(());
            };
            if let Some(dep) = frame.last_dep.take() {
                let index = frame.index;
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
                        break Err(Fail::Throw(error));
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
            if frame.next_dep < frame.deps.len() {
                let dep = frame.deps[frame.next_dep];
                frame.next_dep += 1;
                frame.last_dep = Some(dep);
                let dep_status = self.module_progress[dep].status;
                if dep_status == ST_EVALUATING_ASYNC || dep_status == ST_EVALUATED {
                    if let Some(error) = self.module_progress[dep].error {
                        break Err(Fail::Throw(error));
                    }
                    continue;
                }
                if dep_status == ST_EVALUATING {
                    continue;
                }
                frames.push(push_frame(self, dep, dfs, scc_stack));
                continue;
            }
            let Some(frame) = frames.pop() else {
                break Ok(());
            };
            let index = frame.index;
            let pending = self.module_progress[index].pending;
            let has_tla = self.module_progress[index].has_tla;
            let exec_res = if has_tla || pending > 0 {
                let order = self.module_async_counter;
                self.module_async_counter += 1;
                self.module_progress[index].order = Some(order);
                if pending == 0 {
                    self.execute_async_module(index)
                } else {
                    Ok(())
                }
            } else {
                self.execute_sync_module(index)
            };
            if let Err(err) = exec_res {
                frames.push(frame);
                break Err(err);
            }
            if self.module_progress[index].dfs_ancestor == frame.module_index {
                while let Some(required) = scc_stack.pop() {
                    if self.module_progress[required].order.is_none() {
                        self.module_progress[required].status = ST_EVALUATED;
                        if let Err(err) = self.finish_import_waiters(required) {
                            frames.push(frame);
                            return Err(err);
                        }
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
        };
        if let Err(Fail::Throw(error)) = &result {
            for frame in frames.into_iter().rev() {
                let index = frame.index;
                if self.module_progress[index].status != ST_EVALUATED {
                    self.module_progress[index].error = Some(*error);
                    self.module_progress[index].status = ST_EVALUATED;
                    self.module_progress[index].done = true;
                    let _ = self.finish_import_waiters(index);
                }
            }
        }
        result
    }

    fn execute_sync_module(&mut self, index: usize) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let envs_snapshot = vm.envs.clone();
            let saved_env_roots: Vec<_> =
                envs_snapshot.into_iter().map(|c| vm.root_cell(c)).collect();
            let saved_lexical_root = vm.root_cell(vm.lexical);
            let saved_returned_root = vm.returned.map(|val| vm.root_native(val));
            let saved_module_this = vm.module_this;
            vm.lexical = vm.module_env(index)?;
            let main = vm.module_mains[index];
            let start = vm.module_eval_pcs[index];
            vm.module_this = true;
            let ran = vm.run_span(main, start, None);
            let produced_root = vm.returned.map(|val| vm.root_native(val));
            vm.module_this = saved_module_this;
            vm.envs = saved_env_roots.into_iter().map(|r| r.get(vm)).collect();
            vm.lexical = saved_lexical_root.get(vm);
            vm.returned = saved_returned_root.as_ref().map(|r| r.get(vm));
            ran?;
            if index == vm.module_entry {
                vm.module_entry_completion = produced_root.as_ref().map(|r| r.get(vm));
            }
            vm.install_json_export(index)?;
            vm.install_text_export(index)?;
            vm.install_bytes_export(index)?;
            Ok(())
        })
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
        self.with_native_roots(|vm| {
            let envs_snapshot = vm.envs.clone();
            let saved_env_roots: Vec<_> =
                envs_snapshot.into_iter().map(|c| vm.root_cell(c)).collect();
            let saved_lexical_root = vm.root_cell(vm.lexical);
            let saved_module_this = vm.module_this;
            vm.lexical = vm.module_env(index)?;
            let main = vm.module_mains[index];
            let start = vm.module_eval_pcs[index];
            vm.module_this = true;
            let ran = vm.run_span(main, start, None);
            vm.module_this = saved_module_this;
            vm.envs = saved_env_roots.into_iter().map(|r| r.get(vm)).collect();
            vm.lexical = saved_lexical_root.get(vm);
            let promise = ran?.ok_or_else(|| host("top-level await module produced no promise"))?;
            vm.module_progress[index].body = Some(promise);
            let module = u32::try_from(index).unwrap_or(u32::MAX);
            vm.watch_module_evaluation(module, promise)
        })
    }

    pub(crate) fn module_reaction_index(&mut self, callee: Val<'gc>) -> Result<usize, Fail<'gc>> {
        let Some(cell) = callee.cell() else {
            return Err(host("module reaction is not a function"));
        };
        let id = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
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
        entry: usize,
        error: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let mut stack = vec![entry];
        while let Some(index) = stack.pop() {
            if self.module_progress[index].status == ST_EVALUATED {
                continue;
            }
            self.module_progress[index].error = Some(error);
            self.module_progress[index].status = ST_EVALUATED;
            self.module_progress[index].done = true;
            self.finish_import_waiters(index)?;
            let parents = self.module_progress[index].parents.clone();
            for parent in parents.into_iter().rev() {
                stack.push(usize::try_from(parent).unwrap_or(usize::MAX));
            }
        }
        Ok(())
    }

    fn gather_available_ancestors(
        &mut self,
        entry: usize,
        ready: &mut Vec<usize>,
    ) -> Result<(), Fail<'gc>> {
        let mut stack = vec![entry];
        while let Some(index) = stack.pop() {
            let parents = self.module_progress[index].parents.clone();
            for parent_id in parents.into_iter().rev() {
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
                        stack.push(ancestor);
                    }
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
                self.alias_export(env, slot, resolved.module, &resolved.local)?;
            }
        }
        Ok(())
    }

    fn alias_export(
        &mut self,
        cell: Gc<'gc, JsCell>,
        slot: usize,
        module: usize,
        local: &str,
    ) -> Result<(), Fail<'gc>> {
        let target = self.module_env(module)?;
        let Some(index) = self.find_binding(target, local)? else {
            return Err(self.syntax_error(&format!("exported binding '{local}' is missing")));
        };
        let index = u32::try_from(index).map_err(|_| host("module binding index overflow"))?;
        self.scope
            .mutate_cell(cell, |object, token| {
                let binding = object
                    .bindings_slice_mut()
                    .get_mut(slot)
                    .ok_or_else(|| host("missing import binding"))?;
                binding.kind = BIND_IMPORT;
                binding.mutable = false;
                binding.initialized = true;
                binding.alias_env = token.field(target);
                binding.alias_index = index;
                Ok(())
            })
            .map_err(fail_gc)?
    }

    fn namespace_object(&mut self, module: usize) -> Result<Val<'gc>, Fail<'gc>> {
        self.module_namespace(module, false)
    }

    fn deferred_namespace_object(&mut self, module: usize) -> Result<Val<'gc>, Fail<'gc>> {
        self.module_namespace(module, true)
    }

    /// Spec: ECMA-262 §10.4.6.11. Keep live aliases in the GC heap so
    /// they survive the linking graph, later evaluations and snapshots.
    fn module_namespace(&mut self, module: usize, deferred: bool) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            // Cache before traversing namespace re-exports to handle cycles.
            let mut pending: Vec<(usize, NativeCell)> = Vec::new();
            let namespace = vm.cache_namespace(module, deferred, &mut pending)?;
            let ns_root = vm.root_native(namespace);
            while let Some((index, cell_root)) = pending.pop() {
                let exports =
                    namespace_exports(&vm.module_graph, index).map_err(|err| host(err.message))?;
                for (slot, (name, binding)) in exports.into_iter().enumerate() {
                    let cell = cell_root.get(vm);
                    vm.add_binding(cell, &name, BIND_CONST, false, false, false)?;
                    let value = match binding.local.as_str() {
                        "*namespace*" | "*deferred-namespace*" => vm.cache_namespace(
                            binding.module,
                            binding.local == "*deferred-namespace*",
                            &mut pending,
                        )?,
                        SOURCE_BINDING => {
                            // Unavailable sources stay uninitialized until Get raises ReferenceError.
                            if vm.module_graph[binding.module].id != HOST_MODULE_SOURCE {
                                continue;
                            }
                            vm.module_source_object(binding.module, true)?
                        }
                        local => {
                            let cell = cell_root.get(vm);
                            vm.alias_export(cell, slot, binding.module, local)?;
                            continue;
                        }
                    };
                    let cell = cell_root.get(vm);
                    vm.write_binding(cell, slot, value, true)?;
                }
            }
            Ok(ns_root.get(vm))
        })
    }

    fn cache_namespace(
        &mut self,
        module: usize,
        deferred: bool,
        pending: &mut Vec<(usize, NativeCell)>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let env = self.module_env(module)?;
        let cache = if deferred {
            "*deferred-namespace*"
        } else {
            "*namespace-object*"
        };
        if let Some(index) = self.find_binding(env, cache)? {
            return self.read_binding(env, index, false);
        }
        let id = u32::try_from(module).unwrap_or(u32::MAX);
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_MODULE_NS);
            object.set_primitive_id(id);
            object.set_env(token.field(env));
            // `arrow` marks a deferred namespace. Namespaces are not functions.
            object.set_arrow(deferred);
            object
        })?;
        let cell_root = self.root_cell(cell);
        let tag = self.new_string(if deferred {
            "Deferred Module"
        } else {
            "Module"
        })?;
        let cell = cell_root.get(self);
        self.def_val(
            cell,
            &PKey::Sym(SYM_TO_STRING_TAG),
            tag,
            false,
            false,
            false,
        )?;
        let cell = cell_root.get(self);
        self.scope
            .mutate_cell(cell, |object, _| {
                object.set_extensible(false);
            })
            .map_err(fail_gc)?;
        let env = self.module_env(module)?;
        self.add_binding(env, cache, BIND_CONST, false, false, false)?;
        let env = self.module_env(module)?;
        let Some(slot) = self.find_binding(env, cache)? else {
            return Err(host("namespace cache binding is missing"));
        };
        let object = Val::from_cell(cell_root.get(self));
        self.write_binding(env, slot, object, true)?;
        pending.push((module, cell_root));
        Ok(Val::from_cell(cell_root.get(self)))
    }

    fn module_env(&self, index: usize) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.module_envs
            .get(index)
            .copied()
            .ok_or_else(|| host("module environment is missing"))
    }

    /// `import.meta` (ECMA-262 `ImportMeta`, WHATWG HTML §8.1.6.7.2). One
    /// ordinary null-prototype object per module, cached on that module's
    /// environment, exposing `url` and `resolve(specifier)`.
    pub(crate) fn op_load_import_meta(&mut self, dst: u32) -> Result<(), Fail<'gc>> {
        let Some(env) = self.active_module_env()? else {
            return Err(self.syntax_error("import.meta is only valid in a module"));
        };
        if let Some(slot) = self.find_binding(env, "*import-meta*")? {
            let value = self.read_binding(env, slot, false)?;
            return self.store_result(dst, value);
        }
        let value = self.with_native_roots(|vm| {
            let env_root = vm.root_cell(env);
            let object = vm.alloc_with(|_token| JsCell::blank(KIND_ORDINARY))?;
            let obj_root = vm.root_cell(object);
            let value = Val::from_cell(object);
            vm.add_binding(
                env_root.get(vm),
                "*import-meta*",
                BIND_CONST,
                false,
                false,
                false,
            )?;
            let Some(slot) = vm.find_binding(env_root.get(vm), "*import-meta*")? else {
                return Err(host("import.meta cache binding is missing"));
            };
            vm.write_binding(
                env_root.get(vm),
                slot,
                Val::from_cell(obj_root.get(vm)),
                true,
            )?;
            let id = vm
                .scope
                .get(env_root.get(vm))
                .map_err(fail_gc)?
                .name()
                .to_owned();
            let url = vm.new_string(&id)?;
            vm.def_val(
                obj_root.get(vm),
                &PKey::Str("url".into()),
                url,
                true,
                true,
                true,
            )?;
            let func_proto = vm.function_proto;
            let resolve_fn = vm
                .scope
                .alloc_with(|token| {
                    let mut cell = JsCell::blank(crate::cell::KIND_FUNCTION);
                    cell.set_proto(token.field(func_proto));
                    cell.set_native_id(crate::native::N_IMPORT_META_RESOLVE);
                    cell.set_length(1.0);
                    cell.assign_name("resolve");
                    cell.assign_text(&id);
                    cell
                })
                .map_err(fail_gc)?;
            vm.def_val(
                obj_root.get(vm),
                &PKey::Str("resolve".into()),
                Val::from_cell(resolve_fn),
                true,
                true,
                true,
            )?;
            let _ = value;
            Ok(Val::from_cell(obj_root.get(vm)))
        })?;
        self.store_result(dst, value)
    }

    /// `import.meta.resolve(specifier)` (WHATWG HTML §8.1.6.7.2).
    pub(crate) fn import_meta_resolve(
        &mut self,
        callee: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(callee_cell) = callee.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let base = self
            .scope
            .get(callee_cell)
            .map_err(fail_gc)?
            .text()
            .to_owned();
        let specifier = self.to_string(args.first().copied().unwrap_or_else(Val::undef))?;
        let resolved = crate::module_rec::resolve_specifier_with_map(
            &base,
            &specifier,
            Some(&self.import_map),
        )
        .map_err(|err| self.type_error(&err.message))?;
        self.new_string(&resolved)
    }

    fn active_module_env(&self) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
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
            let object = self.scope.get(cell).map_err(fail_gc)?;
            if object.kind() == KIND_ENV && object.primitive_id() != 0 {
                return Ok(Some(cell));
            }
            env = self
                .scope
                .read_field(cell, |object| object.parent())
                .map_err(fail_gc)?;
        }
        Ok(None)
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
        let promise_root = self.root_native(Val::from_cell(promise));
        let specifier = match self.to_string(specifier_value) {
            Ok(text) => text,
            Err(Fail::Throw(error)) => {
                let promise = promise_root
                    .get(self)
                    .cell()
                    .ok_or_else(|| host("dynamic import promise missing"))?;
                self.reject_promise(promise, error)?;
                return self.store_result(dst, Val::from_cell(promise));
            }
            Err(fail) => return Err(fail),
        };
        let attributes = match self.import_attribute_entries(options_value) {
            Ok(attributes) => attributes,
            Err(Fail::Throw(error)) => {
                let promise = promise_root
                    .get(self)
                    .cell()
                    .ok_or_else(|| host("dynamic import promise missing"))?;
                self.reject_promise(promise, error)?;
                return self.store_result(dst, Val::from_cell(promise));
            }
            Err(fail) => return Err(fail),
        };
        let kind = crate::module_rec::module_type(&attributes);
        let referrer = self.import_referrer()?;
        let promise = promise_root
            .get(self)
            .cell()
            .ok_or_else(|| host("dynamic import promise missing"))?;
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
        let name = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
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
            cell.set_proto(token.field(class_proto_cell));
            cell.assign_name("ModuleSource");
            cell
        })?;
        let object = Val::from_cell(instance);
        self.scope
            .mutate_cell(env, |cell, _| {
                cell.push_binding(crate::cell::Binding {
                    name: "*module-source*".into(),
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
        let slots = self
            .scope
            .read_field(global, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("realm global lacks its intrinsic table"))?;
        let proto = self.get_str(Val::from_cell(slots), "ams_proto")?;
        proto
            .cell()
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

    pub(crate) fn import_referrer(&self) -> Result<String, Fail<'gc>> {
        match self.active_module_env()? {
            Some(env) => Ok(self.scope.get(env).map_err(fail_gc)?.name().to_owned()),
            None => Ok(self.script_referrer.clone()),
        }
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
        let resolved = crate::module_rec::resolve_specifier_with_map(
            referrer,
            specifier,
            Some(&self.import_map),
        )
        .map_err(|err| self.type_error(&err.message))?;
        if let Some(index) = self
            .module_graph
            .iter()
            .position(|module| module.id == resolved && module_record_type(module) == kind)
        {
            return self.namespace_after_evaluation(index, promise, phase);
        }
        let loaded = self.collect_new_sources(&resolved, kind, None)?;
        let prepared = crate::module_rec::extend_graph_with_map(
            &self.module_graph,
            &loaded,
            Some(&self.import_map),
        )
        .map_err(|err| self.syntax_error(&err.message))?;
        let start = self.module_graph.len();
        for module in &prepared {
            let parent = self
                .module_parent
                .ok_or_else(|| host("module environment parent is missing"))?;
            let compiled = ae_js_bytecode::compile_module(&module.script)
                .map_err(|err| self.source_error(err.is_stack_exhausted(), &err.to_string()))?;
            let main =
                crate::exec::link(std::rc::Rc::make_mut(&mut self.program), compiled.program)
                    .map_err(|err| host(err.to_string()))?;
            self.module_mains.push(main);
            self.module_eval_pcs.push(compiled.eval_pc);
            self.push_module_env(parent, module.id.clone())?;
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
        inline_root: Option<&str>,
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
                    script: None,
                });
                continue;
            }
            let (source, bytes) = if kind == ModuleType::Source
                && id == root
                && let Some(inline_src) = inline_root
            {
                (inline_src.to_owned(), None)
            } else if kind == ModuleType::Bytes {
                let Some(loader) = self.module_byte_loader.as_ref() else {
                    return Err(self.type_error("dynamic import has no module byte loader"));
                };
                let io_start = std::time::Instant::now();
                let loaded = loader(&id);
                let io_elapsed = io_start.elapsed();
                if let Some(deadline) = self.eval_deadline.as_mut() {
                    *deadline += io_elapsed;
                }
                if let Some(deadline) = self.task_deadline.as_mut() {
                    *deadline += io_elapsed;
                }
                let bytes = loaded.map_err(|message| self.type_error(&message))?;
                (String::new(), Some(bytes))
            } else {
                let Some(loader) = self.module_loader.as_ref() else {
                    return Err(self.type_error("dynamic import has no module loader"));
                };
                let io_start = std::time::Instant::now();
                let loaded = loader(&id);
                let io_elapsed = io_start.elapsed();
                if let Some(deadline) = self.eval_deadline.as_mut() {
                    *deadline += io_elapsed;
                }
                if let Some(deadline) = self.task_deadline.as_mut() {
                    *deadline += io_elapsed;
                }
                (loaded.map_err(|message| self.type_error(&message))?, None)
            };
            if kind == ModuleType::Json && !crate::native::json_source_is_valid(&source) {
                return Err(self.syntax_error("invalid JSON module"));
            }
            let parsed_script = if kind == ModuleType::Source {
                let script =
                    std::sync::Arc::new(ae_js_syntax::parse_module(&source).map_err(|err| {
                        self.source_error(err.is_stack_exhausted(), &err.to_string())
                    })?);
                let requests = crate::module_rec::typed_requests_with_map(
                    &script,
                    &id,
                    Some(&self.import_map),
                )
                .map_err(|err| self.type_error(&err.message))?;
                pending.extend(requests);
                Some(script)
            } else {
                None
            };
            loaded.push(crate::module_rec::NewModule {
                id,
                source,
                bytes,
                kind,
                script: parsed_script,
            });
        }
        Ok(loaded)
    }

    fn finish_import_waiters(&mut self, index: usize) -> Result<(), Fail<'gc>> {
        let pending = std::mem::take(&mut self.module_import_waiters);
        let mut rooted_pending = Vec::with_capacity(pending.len());
        for (watch, promise, phase, result) in pending {
            rooted_pending.push((
                watch,
                self.root_native(Val::from_cell(promise)),
                phase,
                result,
            ));
        }
        let mut keep = Vec::new();
        for (watch, promise_root, phase, result) in rooted_pending {
            let promise = promise_root
                .get(self)
                .cell()
                .ok_or_else(|| host("import waiter promise missing"))?;
            if watch != index {
                keep.push(promise_root);
                // Re-attach using keep_meta after loop so every unvisited waiter stays rooted.
                self.module_import_waiters
                    .push((watch, promise, phase, result));
                continue;
            }
            let _ = keep.len();
            if let Some(error) = self
                .module_progress
                .get(index)
                .and_then(|module| module.error)
            {
                self.reject_promise(promise, error)?;
            } else if phase == 1 {
                match self.module_source_object(result, false) {
                    Ok(object) => {
                        let promise = promise_root
                            .get(self)
                            .cell()
                            .ok_or_else(|| host("import waiter promise missing"))?;
                        self.resolve_promise(promise, object)?;
                    }
                    Err(Fail::Throw(error)) => {
                        let promise = promise_root
                            .get(self)
                            .cell()
                            .ok_or_else(|| host("import waiter promise missing"))?;
                        self.reject_promise(promise, error)?;
                    }
                    Err(fail) => return Err(fail),
                }
            } else if phase == 2 {
                match self.deferred_namespace_object(result) {
                    Ok(object) => {
                        let promise = promise_root
                            .get(self)
                            .cell()
                            .ok_or_else(|| host("import waiter promise missing"))?;
                        self.resolve_promise(promise, object)?;
                    }
                    Err(Fail::Throw(error)) => {
                        let promise = promise_root
                            .get(self)
                            .cell()
                            .ok_or_else(|| host("import waiter promise missing"))?;
                        self.reject_promise(promise, error)?;
                    }
                    Err(fail) => return Err(fail),
                }
            } else {
                let namespace = self.namespace_object(result)?;
                let promise = promise_root
                    .get(self)
                    .cell()
                    .ok_or_else(|| host("import waiter promise missing"))?;
                self.resolve_promise(promise, namespace)?;
            }
        }
        Ok(())
    }

    pub(crate) fn run_page_module(
        &mut self,
        entry_id: &str,
        inline_source: Option<&str>,
    ) -> Result<crate::exec::EvalOutcome, crate::exec::VmError> {
        use crate::module_rec::{ModuleType, extend_graph_with_map, module_record_type};
        let ran: Result<(), Fail<'gc>> = (|| {
            if let Some(existing) = self
                .module_graph
                .iter()
                .position(|m| m.id == entry_id && module_record_type(m) == ModuleType::Source)
            {
                self.module_entry = existing;
                self.module_entry_completion = None;
                self.evaluate_module(existing)?;
                self.drain_microtasks()?;
                return Ok(());
            }
            let loaded = self.collect_new_sources(entry_id, ModuleType::Source, inline_source)?;
            let prepared =
                extend_graph_with_map(&self.module_graph, &loaded, Some(&self.import_map))
                    .map_err(|err| self.syntax_error(&err.message))?;
            let start = self.module_graph.len();
            for module in &prepared {
                let parent = self
                    .module_parent
                    .ok_or_else(|| host("module environment parent is missing"))?;
                let compiled = ae_js_bytecode::compile_module(&module.script)
                    .map_err(|err| self.source_error(err.is_stack_exhausted(), &err.to_string()))?;
                let main =
                    crate::exec::link(std::rc::Rc::make_mut(&mut self.program), compiled.program)
                        .map_err(|err| host(err.to_string()))?;
                self.module_mains.push(main);
                self.module_eval_pcs.push(compiled.eval_pc);
                self.push_module_env(parent, module.id.clone())?;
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
            let entry_index = self
                .module_graph
                .iter()
                .position(|m| m.id == entry_id && module_record_type(m) == ModuleType::Source)
                .ok_or_else(|| host("page module entry was not linked"))?;
            self.module_entry = entry_index;
            self.module_entry_completion = None;
            self.evaluate_module(entry_index)?;
            self.drain_microtasks()?;
            Ok(())
        })();
        match ran {
            Ok(()) => self.page_module_outcome(),
            Err(fail) => Err(self.fail_to_vm(fail)),
        }
    }
}
