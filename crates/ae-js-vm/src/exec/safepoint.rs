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
//!
//! Every collection step that moves cells rewrites the stack's roots: the
//! scavenge is the only such step that runs inside an eval.

use std::collections::VecDeque;

use ae_gc::cage::CompressedPtr;
use ae_gc::{Gc, GcScope};

use super::exec_run::fail_gc;
use super::{Fail, Frame, Interp, Microtask, ModuleProgress, Pending, Val, VariableEnv, host};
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
    /// The scavenge moves young cells only (`ae-gc` keeps old-space compaction
    /// for the time between evals), so every handle held here must be published
    /// before it and adopted after it.
    pub(crate) fn safepoint_collect(&mut self) -> Result<(), Fail<'gc>> {
        // One buffer serves every safepoint of a run. It is empty in between,
        // so the addresses in it are never read after a later collection.
        let mut ptrs = std::mem::take(&mut self.safepoint_roots);
        self.walk_roots(&mut RootPass::Publish(&mut ptrs))?;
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
        self.gc_epoch = self.scope.relocation_epoch();
        let mut adopt = RootPass::Adopt(ptrs.iter());
        self.walk_roots(&mut adopt)?;
        if matches!(adopt, RootPass::Adopt(rest) if rest.len() != 0) {
            return Err(host("safepoint root count mismatch"));
        }
        ptrs.clear();
        self.safepoint_roots = ptrs;
        Ok(())
    }

    /// Visits every heap handle the interpreter holds, in one fixed order.
    ///
    /// Invariant: a scavenge inside a running script is handed every one of them,
    /// and the interpreter continues with the rewritten addresses. The pattern
    /// below names each field of [`Interp`] without `..`, so a new field does not
    /// compile until it is listed, and publishing and adopting cannot disagree
    /// about the order. A field whose type has no `'gc` parameter cannot hold a
    /// handle. Rust locals of native code are invisible here: they are held
    /// through [`Interp::with_native_roots`].
    fn walk_roots(&mut self, pass: &mut RootPass<'_>) -> Result<(), Fail<'gc>> {
        walk_interp_roots! { self, pass;
            handles:
                global lexical object_proto function_proto async_function_proto
                generator_proto iterator_helper_proto generator_function_proto
                async_generator_proto async_generator_function_proto array_proto
                string_proto number_proto boolean_proto symbol_proto bigint_proto
                map_proto set_proto weak_map_proto weak_set_proto weak_ref_proto
                disposable_proto async_disposable_proto final_reg_proto
                array_buffer_proto shared_array_buffer_proto data_view_proto
                promise_proto promise_ctor date_proto aggregate_error_proto
                typed_protos error_proto type_error_proto reference_error_proto
                syntax_error_proto range_error_proto eval_error_proto
                uri_error_proto suppressed_error_proto regexp_proto iter_proto
                frames envs arg_stack native_callees resume_pins const_strings
                exception returned microtasks dom_active_traversers module_parent
                module_import_waiters module_envs module_progress
                module_entry_completion;
            // `slot_pool` keeps empty buffers only. The rest has no `'gc`.
            no_handles:
                slot_pool program symbols symbol_registry bigints regexp_statics
                regex_cache prng delegate_forward delegate_async buffer_registry
                safepoint_roots marks throw_floor closed_iters debugger_hits
                performance canvas2d web_storage_host fetch_host pending_fetches
                console_host dom_host dom_live_node_iterators ce_pending_roots
                module_loader module_byte_loader script_referrer import_map
                prefix_stop jit script_telemetry module_this module_graph
                module_mains module_eval_pcs module_async_counter module_entry fuel
                code_policy
                interrupt deadline_tick gc_epoch task_deadline eval_deadline
                last_observer_layout_rev has_animation_event_listeners
                document_ready_state allow_cross_origin_navigation
                pending_navigation dom_collection_cache timer_nesting idb
                script_tasks listener_errors;
        }
        Ok(())
    }
}

/// Destructures the whole interpreter and visits the listed handle holders.
macro_rules! walk_interp_roots {
    ($vm:ident, $pass:ident; handles: $($held:ident)+; no_handles: $($plain:ident)+;) => {
        let Interp { scope, $($held,)+ $($plain: _,)+ } = $vm;
        let mut walk = RootWalk { scope, pass: $pass };
        $( $held.walk_roots(&mut walk)?; )+
    };
}
use walk_interp_roots;

/// Which half of a safepoint a root walk serves.
enum RootPass<'a> {
    /// Collect the address of every handle for the collector.
    Publish(&'a mut Vec<CompressedPtr>),
    /// Replace every handle with the collector's rewritten address.
    Adopt(std::slice::Iter<'a, CompressedPtr>),
}

struct RootWalk<'a, 'p, 'gc> {
    scope: &'a GcScope<'gc>,
    pass: &'a mut RootPass<'p>,
}

impl<'gc> RootWalk<'_, '_, 'gc> {
    fn cell(&mut self, cell: &mut Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        match self.pass {
            RootPass::Publish(out) => out.push(cell.compressed()),
            RootPass::Adopt(ptrs) => {
                let Some(&ptr) = ptrs.next() else {
                    return Err(host("safepoint root count mismatch"));
                };
                *cell = self
                    .scope
                    .handle_from_live::<JsCell>(ptr)
                    .map_err(fail_gc)?;
            }
        }
        Ok(())
    }

    const fn adopting(&self) -> bool {
        matches!(self.pass, RootPass::Adopt(_))
    }
}

/// A place inside the interpreter that can hold heap handles.
trait HeapRoots<'gc> {
    fn walk_roots(&mut self, walk: &mut RootWalk<'_, '_, 'gc>) -> Result<(), Fail<'gc>>;
}

impl<'gc> HeapRoots<'gc> for Gc<'gc, JsCell> {
    fn walk_roots(&mut self, walk: &mut RootWalk<'_, '_, 'gc>) -> Result<(), Fail<'gc>> {
        walk.cell(self)
    }
}

impl<'gc> HeapRoots<'gc> for Val<'gc> {
    fn walk_roots(&mut self, walk: &mut RootWalk<'_, '_, 'gc>) -> Result<(), Fail<'gc>> {
        if let Some(mut cell) = self.cell() {
            walk.cell(&mut cell)?;
            if walk.adopting() {
                // The cached value word spells the address too.
                *self = Val::from_cell(cell);
            }
        }
        Ok(())
    }
}

impl<'gc, T: HeapRoots<'gc>> HeapRoots<'gc> for Option<T> {
    fn walk_roots(&mut self, walk: &mut RootWalk<'_, '_, 'gc>) -> Result<(), Fail<'gc>> {
        self.iter_mut().try_for_each(|held| held.walk_roots(walk))
    }
}

impl<'gc, T: HeapRoots<'gc>> HeapRoots<'gc> for Vec<T> {
    fn walk_roots(&mut self, walk: &mut RootWalk<'_, '_, 'gc>) -> Result<(), Fail<'gc>> {
        self.iter_mut().try_for_each(|held| held.walk_roots(walk))
    }
}

impl<'gc, T: HeapRoots<'gc>> HeapRoots<'gc> for VecDeque<T> {
    fn walk_roots(&mut self, walk: &mut RootWalk<'_, '_, 'gc>) -> Result<(), Fail<'gc>> {
        self.iter_mut().try_for_each(|held| held.walk_roots(walk))
    }
}

impl<'gc, T: HeapRoots<'gc>, const N: usize> HeapRoots<'gc> for [T; N] {
    fn walk_roots(&mut self, walk: &mut RootWalk<'_, '_, 'gc>) -> Result<(), Fail<'gc>> {
        self.iter_mut().try_for_each(|held| held.walk_roots(walk))
    }
}

/// A pending dynamic `import()`: `(watch, promise, phase, result module)`.
impl<'gc> HeapRoots<'gc> for (usize, Gc<'gc, JsCell>, u8, usize) {
    fn walk_roots(&mut self, walk: &mut RootWalk<'_, '_, 'gc>) -> Result<(), Fail<'gc>> {
        walk.cell(&mut self.1)
    }
}

impl<'gc> HeapRoots<'gc> for Frame<'gc> {
    fn walk_roots(&mut self, walk: &mut RootWalk<'_, '_, 'gc>) -> Result<(), Fail<'gc>> {
        // Exhaustive for the same reason as `Interp::walk_roots`.
        let Frame {
            regs,
            this_cell,
            this_bits,
            new_target,
            callee,
            captured_env,
            pending,
            completion,
            args,
            var_env,
            async_promise,
            generator,
            func: _,
            pc: _,
            env_base: _,
            entry_envs: _,
            this_uninit: _,
            first_env_done: _,
            return_dst: _,
            tries: _,
            strict: _,
            derived: _,
            constructing: _,
            param_phase: _,
            eval_frame: _,
            classic_script: _,
            this_owner: _,
            in_function: _,
            super_property: _,
            super_call: _,
            async_suspended: _,
            arg_base: _,
            mark_base: _,
            native_depth: _,
            slots_below: _,
        } = self;
        for slot in regs.slots_mut() {
            slot.walk_roots(walk)?;
        }
        if let Some(cell) = this_cell {
            walk.cell(cell)?;
            if walk.adopting() {
                *this_bits = value::heap_bits(cell.compressed().raw());
            }
        }
        new_target.walk_roots(walk)?;
        callee.walk_roots(walk)?;
        captured_env.walk_roots(walk)?;
        match pending {
            Pending::Throw(held) | Pending::Return(held) => held.walk_roots(walk)?,
            Pending::None | Pending::Normal | Pending::Unwind { .. } => {}
        }
        completion.walk_roots(walk)?;
        args.walk_roots(walk)?;
        match var_env {
            VariableEnv::Declarative(env) => walk.cell(env)?,
            VariableEnv::Global => {}
        }
        async_promise.walk_roots(walk)?;
        generator.walk_roots(walk)
    }
}

impl<'gc> HeapRoots<'gc> for Microtask<'gc> {
    fn walk_roots(&mut self, walk: &mut RootWalk<'_, '_, 'gc>) -> Result<(), Fail<'gc>> {
        match self {
            Self::Reaction {
                handler,
                capability,
                argument,
                rejection: _,
            } => {
                handler.walk_roots(walk)?;
                walk.cell(capability)?;
                argument.walk_roots(walk)
            }
            Self::Thenable {
                promise,
                thenable,
                then,
            } => {
                walk.cell(promise)?;
                thenable.walk_roots(walk)?;
                then.walk_roots(walk)
            }
            Self::DynamicImport {
                promise,
                referrer: _,
                specifier: _,
                phase: _,
                kind: _,
            } => walk.cell(promise),
            Self::Callback { callback } => callback.walk_roots(walk),
            Self::MutationObservers | Self::LayoutObservers => Ok(()),
        }
    }
}

impl<'gc> HeapRoots<'gc> for ModuleProgress<'gc> {
    fn walk_roots(&mut self, walk: &mut RootWalk<'_, '_, 'gc>) -> Result<(), Fail<'gc>> {
        let ModuleProgress {
            body,
            error,
            status: _,
            dfs_ancestor: _,
            pending: _,
            cycle_root: _,
            parents: _,
            order: _,
            done: _,
            has_tla: _,
        } = self;
        body.walk_roots(walk)?;
        error.walk_roots(walk)
    }
}
