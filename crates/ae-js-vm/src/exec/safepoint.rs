//! Host-driven minor-GC safepoint inside one long eval.
//!
//! Spec: SPEC.md §9 (precise rooting at safepoints) and §14 (Tier 0 must make
//! progress on million-iteration evals). A single Test262 eval runs inside one
//! `GcHeap::mutate` epoch; without an in-eval safepoint the nursery keeps every
//! dead string alive until the eval returns, exhausts Trusted Space mark slots
//! (`GC heap out of memory requesting 8 bytes`), and the two
//! `S15.1.3.{1,2}_A2.5_T1` million-iteration `decodeURI` tests fail as host
//! OOMs. The safepoint publishes every live interpreter-stack capability to
//! the collector, scavenges, then rebuilds cached value words from the moved
//! capabilities.

use ae_gc::Gc;
use ae_gc::cage::CompressedPtr;

use super::exec_run::fail_gc;
use super::{Fail, Interp, Microtask, ModuleProgress, Pending, Val, VariableEnv, host};
use crate::cell::JsCell;
use crate::value;

/// A native local that survives a moving collection. Its index is valid
/// for the enclosing `with_native_roots` call. Only immediate values can
/// be reused directly across a callback.
#[derive(Clone, Copy)]
pub(crate) enum NativeRoot<'gc> {
    Immediate(Val<'gc>),
    Pinned(usize),
}

impl<'gc> NativeRoot<'gc> {
    pub(crate) fn get(self, vm: &Interp<'gc>) -> Val<'gc> {
        match self {
            Self::Immediate(value) => value,
            Self::Pinned(index) => Val::from_cell(vm.resume_pins[index]),
        }
    }
}

/// One immutable object handle that survives a moving collection inside the
/// enclosing `with_native_roots` call. Unlike [`NativeRoot`] the value is known
/// to be an object, so every read is a direct pin lookup rather than an
/// immediate branch.
#[derive(Clone, Copy)]
pub(crate) struct NativeCell(usize);

impl NativeCell {
    /// The current address of the cell this root names.
    pub(crate) fn get<'gc>(self, vm: &Interp<'gc>) -> Gc<'gc, JsCell> {
        vm.resume_pins[self.0]
    }
}

/// One mutable native local. Object values are exchanged through a pinned cell
/// slot so updating the local does not leak one resume pin per loop iteration;
/// immediate values are stored directly because collection never moves them.
#[derive(Clone, Copy)]
pub(crate) struct NativeSlot<'gc> {
    index: usize,
    immediate: Option<Val<'gc>>,
}

impl<'gc> NativeSlot<'gc> {
    pub(crate) fn get(self, vm: &Interp<'gc>) -> Val<'gc> {
        self.immediate
            .unwrap_or_else(|| Val::from_cell(vm.resume_pins[self.index]))
    }

    pub(crate) fn set(&mut self, vm: &mut Interp<'gc>, value: Val<'gc>) {
        if let Some(cell) = value.cell() {
            vm.resume_pins[self.index] = cell;
            self.immediate = None;
        } else {
            // Keep the pin itself valid while the slot names an immediate. The
            // global is already a root, so this placeholder retains nothing.
            vm.resume_pins[self.index] = vm.global;
            self.immediate = Some(value);
        }
    }
}

impl<'gc> Interp<'gc> {
    /// Spec: Aux Engine SPEC §9. Native calls can nest through accessors,
    /// proxies and callbacks. Release only this scope's roots on either exit.
    pub(crate) fn with_native_roots<T>(
        &mut self,
        body: impl FnOnce(&mut Self) -> Result<T, Fail<'gc>>,
    ) -> Result<T, Fail<'gc>> {
        let base = self.resume_pins.len();
        let outcome = body(self);
        self.resume_pins.truncate(base);
        outcome
    }

    pub(crate) fn root_native(&mut self, value: Val<'gc>) -> NativeRoot<'gc> {
        if let Some(cell) = value.cell() {
            let index = self.resume_pins.len();
            self.resume_pins.push(cell);
            NativeRoot::Pinned(index)
        } else {
            NativeRoot::Immediate(value)
        }
    }

    /// Publishes one object handle as a native root. Cheap enough to call for
    /// a receiver that a callback loop rereads after every call.
    pub(crate) fn root_cell(&mut self, cell: Gc<'gc, JsCell>) -> NativeCell {
        let index = self.resume_pins.len();
        self.resume_pins.push(cell);
        NativeCell(index)
    }

    /// Creates one mutable native local inside the enclosing root scope.
    pub(crate) fn native_slot(&mut self, initial: Val<'gc>) -> NativeSlot<'gc> {
        let index = self.resume_pins.len();
        self.resume_pins.push(self.global);
        let mut slot = NativeSlot {
            index,
            immediate: None,
        };
        slot.set(self, initial);
        slot
    }

    /// Polls the nursery trigger on bytecode backedges and in native loops
    /// after all live native values have been published to the collector.
    pub(crate) fn safepoint_poll(&mut self) -> Result<(), Fail<'gc>> {
        if self.scope.should_collect_minor() {
            self.safepoint_collect()?;
        }
        Ok(())
    }

    /// Full in-eval minor safepoint: publish stack roots, scavenge, refresh.
    ///
    /// Roots are gathered in a deterministic order, rewritten in place by the
    /// collector's forwarding table, then written back in the same order while
    /// rebuilding every cached NaN-box word via `Val::from_cell`.
    pub(crate) fn safepoint_collect(&mut self) -> Result<(), Fail<'gc>> {
        // One buffer serves every safepoint of a run. It is empty in between,
        // so the addresses in it are never read after a later collection.
        let mut ptrs = std::mem::take(&mut self.safepoint_roots);
        self.gather_stack_ptrs(&mut ptrs);
        self.scope
            .collect_minor_with_stack_roots(&mut ptrs)
            .map_err(fail_gc)?;
        let dead_buffers = self.scope.drain_finalization_registry(self.buffer_registry);
        for record in dead_buffers {
            if let Ok(raw) = u32::try_from(record.held_value) {
                let _removed = self.scope.remove_external::<crate::buffer::DataBlock>(
                    ae_gc::ExternalHandle::from_raw(raw),
                    ae_gc::ExternalTypeTag::BACKING_STORE,
                );
            }
        }
        self.gc_epoch = self.gc_epoch.saturating_add(1);
        self.apply_stack_ptrs(&ptrs)?;
        ptrs.clear();
        self.safepoint_roots = ptrs;
        Ok(())
    }

    fn gather_stack_ptrs(&self, out: &mut Vec<CompressedPtr>) {
        out.push(self.global.compressed());
        out.push(self.lexical.compressed());
        out.push(self.object_proto.compressed());
        out.push(self.function_proto.compressed());
        out.push(self.async_function_proto.compressed());
        out.push(self.generator_proto.compressed());
        out.push(self.iterator_helper_proto.compressed());
        out.push(self.generator_function_proto.compressed());
        out.push(self.async_generator_proto.compressed());
        out.push(self.async_generator_function_proto.compressed());
        out.push(self.array_proto.compressed());
        out.push(self.string_proto.compressed());
        out.push(self.number_proto.compressed());
        out.push(self.boolean_proto.compressed());
        out.push(self.symbol_proto.compressed());
        out.push(self.bigint_proto.compressed());
        out.push(self.map_proto.compressed());
        out.push(self.set_proto.compressed());
        out.push(self.weak_map_proto.compressed());
        out.push(self.weak_set_proto.compressed());
        out.push(self.weak_ref_proto.compressed());
        out.push(self.disposable_proto.compressed());
        out.push(self.async_disposable_proto.compressed());
        out.push(self.final_reg_proto.compressed());
        out.push(self.array_buffer_proto.compressed());
        out.push(self.shared_array_buffer_proto.compressed());
        out.push(self.data_view_proto.compressed());
        out.push(self.promise_proto.compressed());
        out.push(self.promise_ctor.compressed());
        out.push(self.date_proto.compressed());
        out.push(self.aggregate_error_proto.compressed());
        for proto in &self.typed_protos {
            out.push(proto.compressed());
        }
        out.push(self.error_proto.compressed());
        out.push(self.type_error_proto.compressed());
        out.push(self.reference_error_proto.compressed());
        out.push(self.syntax_error_proto.compressed());
        out.push(self.range_error_proto.compressed());
        out.push(self.eval_error_proto.compressed());
        out.push(self.uri_error_proto.compressed());
        out.push(self.suppressed_error_proto.compressed());
        out.push(self.regexp_proto.compressed());
        out.push(self.iter_proto.compressed());

        for frame in &self.frames {
            for val in frame.regs.slots() {
                if let Some(cell) = val.cell() {
                    out.push(cell.compressed());
                }
            }
            if let Some(cell) = frame.this_cell {
                out.push(cell.compressed());
            }
            if let Some(cell) = frame.new_target.cell() {
                out.push(cell.compressed());
            }
            if let Some(cell) = frame.callee.cell() {
                out.push(cell.compressed());
            }
            if let Some(cell) = frame.captured_env {
                out.push(cell.compressed());
            }
            match &frame.pending {
                Pending::Throw(v) | Pending::Return(v) => {
                    if let Some(cell) = v.cell() {
                        out.push(cell.compressed());
                    }
                }
                Pending::None | Pending::Normal | Pending::Unwind { .. } => {}
            }
            if let Some(cell) = frame.completion.cell() {
                out.push(cell.compressed());
            }
            for val in &frame.args {
                if let Some(cell) = val.cell() {
                    out.push(cell.compressed());
                }
            }
            if let VariableEnv::Declarative(env) = frame.var_env {
                out.push(env.compressed());
            }
            if let Some(cell) = frame.async_promise {
                out.push(cell.compressed());
            }
            if let Some(cell) = frame.generator {
                out.push(cell.compressed());
            }
        }

        for env in &self.envs {
            out.push(env.compressed());
        }
        for val in &self.arg_stack {
            if let Some(cell) = val.cell() {
                out.push(cell.compressed());
            }
        }
        for cell in &self.native_callees {
            out.push(cell.compressed());
        }
        for cell in &self.resume_pins {
            out.push(cell.compressed());
        }
        for cached in &self.const_strings {
            if let Some(val) = cached
                && let Some(cell) = val.cell()
            {
                out.push(cell.compressed());
            }
        }
        if let Some(val) = &self.exception
            && let Some(cell) = val.cell()
        {
            out.push(cell.compressed());
        }
        if let Some(val) = &self.returned
            && let Some(cell) = val.cell()
        {
            out.push(cell.compressed());
        }
        for task in &self.microtasks {
            match task {
                Microtask::Reaction {
                    handler,
                    capability,
                    argument,
                    ..
                } => {
                    if let Some(cell) = handler.cell() {
                        out.push(cell.compressed());
                    }
                    out.push(capability.compressed());
                    if let Some(cell) = argument.cell() {
                        out.push(cell.compressed());
                    }
                }
                Microtask::Thenable {
                    promise,
                    thenable,
                    then,
                } => {
                    out.push(promise.compressed());
                    if let Some(cell) = thenable.cell() {
                        out.push(cell.compressed());
                    }
                    if let Some(cell) = then.cell() {
                        out.push(cell.compressed());
                    }
                }
                Microtask::MutationObservers | Microtask::LayoutObservers => {}
                Microtask::DynamicImport { promise, .. } => {
                    out.push(promise.compressed());
                }
                Microtask::Callback { callback } => {
                    if let Some(cell) = callback.cell() {
                        out.push(cell.compressed());
                    }
                }
            }
        }
        for cell in &self.dom_active_traversers {
            out.push(cell.compressed());
        }
        if let Some(cell) = self.module_parent {
            out.push(cell.compressed());
        }
        for (_, promise, _, _) in &self.module_import_waiters {
            out.push(promise.compressed());
        }
        for env in &self.module_envs {
            out.push(env.compressed());
        }
        for progress in &self.module_progress {
            Self::gather_progress(progress, out);
        }
        if let Some(val) = &self.module_entry_completion
            && let Some(cell) = val.cell()
        {
            out.push(cell.compressed());
        }
    }

    fn gather_progress(progress: &ModuleProgress<'gc>, out: &mut Vec<CompressedPtr>) {
        if let Some(cell) = progress.body {
            out.push(cell.compressed());
        }
        if let Some(val) = &progress.error
            && let Some(cell) = val.cell()
        {
            out.push(cell.compressed());
        }
    }

    #[allow(clippy::too_many_lines)]
    fn apply_stack_ptrs(&mut self, ptrs: &[CompressedPtr]) -> Result<(), Fail<'gc>> {
        let mut idx = 0usize;
        // Fixed prototypes: same order as gather.
        self.global = take_cell(&self.scope, ptrs, &mut idx)?;
        self.lexical = take_cell(&self.scope, ptrs, &mut idx)?;
        self.object_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.function_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.async_function_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.generator_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.iterator_helper_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.generator_function_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.async_generator_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.async_generator_function_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.array_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.string_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.number_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.boolean_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.symbol_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.bigint_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.map_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.set_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.weak_map_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.weak_set_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.weak_ref_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.disposable_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.async_disposable_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.final_reg_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.array_buffer_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.shared_array_buffer_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.data_view_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.promise_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.promise_ctor = take_cell(&self.scope, ptrs, &mut idx)?;
        self.date_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.aggregate_error_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        for i in 0..self.typed_protos.len() {
            let cell = take_cell(&self.scope, ptrs, &mut idx)?;
            self.typed_protos[i] = cell;
        }
        self.error_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.type_error_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.reference_error_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.syntax_error_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.range_error_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.eval_error_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.uri_error_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.suppressed_error_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.regexp_proto = take_cell(&self.scope, ptrs, &mut idx)?;
        self.iter_proto = take_cell(&self.scope, ptrs, &mut idx)?;

        for frame_index in 0..self.frames.len() {
            // Registers.
            let slot_count = self.frames[frame_index].regs.slots().len();
            let mut fresh = Vec::with_capacity(slot_count);
            for slot_index in 0..slot_count {
                let val = self.frames[frame_index].regs.slots()[slot_index];
                if val.cell().is_some() {
                    let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                    fresh.push(super::Val::from_cell(cell));
                } else {
                    fresh.push(val);
                }
            }
            self.frames[frame_index].regs = crate::frame::Registers::from_slots(fresh);
            // this.
            if self.frames[frame_index].this_cell.is_some() {
                let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                let raw = cell.compressed().raw();
                self.frames[frame_index].this_cell = Some(cell);
                self.frames[frame_index].this_bits = value::heap_bits(raw);
            }
            if self.frames[frame_index].new_target.cell().is_some() {
                let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                self.frames[frame_index].new_target = super::Val::from_cell(cell);
            }
            if self.frames[frame_index].callee.cell().is_some() {
                let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                self.frames[frame_index].callee = super::Val::from_cell(cell);
            }
            if self.frames[frame_index].captured_env.is_some() {
                let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                self.frames[frame_index].captured_env = Some(cell);
            }
            let needs_pending = matches!(
                &self.frames[frame_index].pending,
                Pending::Throw(v) | Pending::Return(v) if v.cell().is_some()
            );
            if needs_pending {
                let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                let val = super::Val::from_cell(cell);
                match self.frames[frame_index].pending {
                    Pending::Throw(_) => {
                        self.frames[frame_index].pending = Pending::Throw(val);
                    }
                    _ => {
                        self.frames[frame_index].pending = Pending::Return(val);
                    }
                }
            }
            if self.frames[frame_index].completion.cell().is_some() {
                let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                self.frames[frame_index].completion = super::Val::from_cell(cell);
            }
            let arg_len = self.frames[frame_index].args.len();
            for arg_index in 0..arg_len {
                if self.frames[frame_index].args[arg_index].cell().is_some() {
                    let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                    self.frames[frame_index].args[arg_index] = super::Val::from_cell(cell);
                }
            }
            if matches!(
                self.frames[frame_index].var_env,
                VariableEnv::Declarative(_)
            ) {
                let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                self.frames[frame_index].var_env = VariableEnv::Declarative(cell);
            }
            if self.frames[frame_index].async_promise.is_some() {
                let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                self.frames[frame_index].async_promise = Some(cell);
            }
            if self.frames[frame_index].generator.is_some() {
                let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                self.frames[frame_index].generator = Some(cell);
            }
        }

        for env_index in 0..self.envs.len() {
            let cell = take_cell(&self.scope, ptrs, &mut idx)?;
            self.envs[env_index] = cell;
        }
        for arg_index in 0..self.arg_stack.len() {
            if self.arg_stack[arg_index].cell().is_some() {
                let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                self.arg_stack[arg_index] = super::Val::from_cell(cell);
            }
        }
        for callee_index in 0..self.native_callees.len() {
            let cell = take_cell(&self.scope, ptrs, &mut idx)?;
            self.native_callees[callee_index] = cell;
        }
        for pin_index in 0..self.resume_pins.len() {
            let cell = take_cell(&self.scope, ptrs, &mut idx)?;
            self.resume_pins[pin_index] = cell;
        }
        for slot in &mut self.const_strings {
            if slot.as_ref().is_some_and(|val| val.cell().is_some()) {
                let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                *slot = Some(super::Val::from_cell(cell));
            }
        }
        if self.exception.as_ref().is_some_and(|v| v.cell().is_some()) {
            let cell = take_cell(&self.scope, ptrs, &mut idx)?;
            self.exception = Some(super::Val::from_cell(cell));
        }
        if self.returned.as_ref().is_some_and(|v| v.cell().is_some()) {
            let cell = take_cell(&self.scope, ptrs, &mut idx)?;
            self.returned = Some(super::Val::from_cell(cell));
        }
        for task_index in 0..self.microtasks.len() {
            match self.microtasks[task_index] {
                Microtask::Reaction { .. } => {
                    let need_handler = matches!(
                        &self.microtasks[task_index],
                        Microtask::Reaction { handler, .. } if handler.cell().is_some()
                    );
                    let need_argument = matches!(
                        &self.microtasks[task_index],
                        Microtask::Reaction { argument, .. } if argument.cell().is_some()
                    );
                    if need_handler {
                        let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                        if let Microtask::Reaction { handler, .. } =
                            &mut self.microtasks[task_index]
                        {
                            *handler = super::Val::from_cell(cell);
                        }
                    }
                    {
                        let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                        if let Microtask::Reaction { capability, .. } =
                            &mut self.microtasks[task_index]
                        {
                            *capability = cell;
                        }
                    }
                    if need_argument {
                        let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                        if let Microtask::Reaction { argument, .. } =
                            &mut self.microtasks[task_index]
                        {
                            *argument = super::Val::from_cell(cell);
                        }
                    }
                }
                Microtask::Thenable { .. } => {
                    let need_thenable = matches!(
                        &self.microtasks[task_index],
                        Microtask::Thenable { thenable, .. } if thenable.cell().is_some()
                    );
                    let need_then = matches!(
                        &self.microtasks[task_index],
                        Microtask::Thenable { then, .. } if then.cell().is_some()
                    );
                    {
                        let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                        if let Microtask::Thenable { promise, .. } =
                            &mut self.microtasks[task_index]
                        {
                            *promise = cell;
                        }
                    }
                    if need_thenable {
                        let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                        if let Microtask::Thenable { thenable, .. } =
                            &mut self.microtasks[task_index]
                        {
                            *thenable = super::Val::from_cell(cell);
                        }
                    }
                    if need_then {
                        let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                        if let Microtask::Thenable { then, .. } = &mut self.microtasks[task_index] {
                            *then = super::Val::from_cell(cell);
                        }
                    }
                }
                Microtask::MutationObservers | Microtask::LayoutObservers => {}
                Microtask::DynamicImport { .. } => {
                    let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                    if let Microtask::DynamicImport { promise, .. } =
                        &mut self.microtasks[task_index]
                    {
                        *promise = cell;
                    }
                }
                Microtask::Callback { .. } => {
                    let need_callback = matches!(
                        &self.microtasks[task_index],
                        Microtask::Callback { callback } if callback.cell().is_some()
                    );
                    if need_callback {
                        let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                        if let Microtask::Callback { callback } = &mut self.microtasks[task_index] {
                            *callback = super::Val::from_cell(cell);
                        }
                    }
                }
            }
        }
        for traverser_index in 0..self.dom_active_traversers.len() {
            let cell = take_cell(&self.scope, ptrs, &mut idx)?;
            self.dom_active_traversers[traverser_index] = cell;
        }
        if self.module_parent.is_some() {
            let cell = take_cell(&self.scope, ptrs, &mut idx)?;
            self.module_parent = Some(cell);
        }
        for waiter_index in 0..self.module_import_waiters.len() {
            let cell = take_cell(&self.scope, ptrs, &mut idx)?;
            self.module_import_waiters[waiter_index].1 = cell;
        }
        for env_index in 0..self.module_envs.len() {
            let cell = take_cell(&self.scope, ptrs, &mut idx)?;
            self.module_envs[env_index] = cell;
        }
        for progress_index in 0..self.module_progress.len() {
            if self.module_progress[progress_index].body.is_some() {
                let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                self.module_progress[progress_index].body = Some(cell);
            }
            if self.module_progress[progress_index]
                .error
                .as_ref()
                .is_some_and(|v| v.cell().is_some())
            {
                let cell = take_cell(&self.scope, ptrs, &mut idx)?;
                self.module_progress[progress_index].error = Some(super::Val::from_cell(cell));
            }
        }
        if self
            .module_entry_completion
            .as_ref()
            .is_some_and(|v| v.cell().is_some())
        {
            let cell = take_cell(&self.scope, ptrs, &mut idx)?;
            self.module_entry_completion = Some(super::Val::from_cell(cell));
        }

        if idx != ptrs.len() {
            return Err(host("safepoint root count mismatch"));
        }
        Ok(())
    }
}

fn take_cell<'gc>(
    scope: &ae_gc::GcScope<'gc>,
    ptrs: &[CompressedPtr],
    idx: &mut usize,
) -> Result<ae_gc::Gc<'gc, JsCell>, Fail<'gc>> {
    let Some(&ptr) = ptrs.get(*idx) else {
        return Err(host("safepoint root count mismatch"));
    };
    *idx += 1;
    scope.handle_from_live::<JsCell>(ptr).map_err(fail_gc)
}
