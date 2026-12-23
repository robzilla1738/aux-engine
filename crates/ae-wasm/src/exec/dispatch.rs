use super::*;

enum LinkStep {
    Continue,
    Yield(CallStep),
}

enum LinkKind {
    Host,
    HostSlot(u64),
    Wasm(usize, usize),
}

impl StoreInner {
    /// Wasm frames live on `activations`, not the Rust call stack, so a deep
    /// guest recursion traps instead of aborting the process.
    pub(super) fn call(&mut self, index: u32, args: Vec<Value>) -> Result<Vec<Value>, Error> {
        let step = self.start_session(index, args)?;
        match step {
            CallStep::Done(values) => Ok(values),
            CallStep::Uncaught { .. } => Err(Trap::UncaughtException.into()),
            CallStep::HostCall { .. } => Err(Error::broken("host slot requires stepped call")),
        }
    }

    pub(super) fn start_session(
        &mut self,
        index: u32,
        args: Vec<Value>,
    ) -> Result<CallStep, Error> {
        let mut activations = Vec::new();
        let boundaries = Vec::new();
        match self.link_step(&mut activations, &boundaries, index, args)? {
            LinkStep::Yield(step) => Ok(step),
            LinkStep::Continue => self.drive_session(CallSession {
                activations,
                boundaries,
            }),
        }
    }

    pub(super) fn resume_session(
        &mut self,
        mut session: CallSession,
        expected_results: &[ValType],
        outcome: Result<Vec<Value>, HostAbort>,
    ) -> Result<CallStep, Error> {
        match outcome {
            Ok(results) => {
                if results.len() != expected_results.len()
                    || results
                        .iter()
                        .zip(expected_results)
                        .any(|(value, ty)| !fits(&[], *value, *ty))
                {
                    return Err(Trap::HostSignature.into());
                }
                match session.activations.last_mut() {
                    None => Ok(CallStep::Done(results)),
                    Some(frame) => {
                        frame.stack.extend(results);
                        self.drive_session(session)
                    }
                }
            }
            Err(HostAbort::Trap(trap)) => Err(trap.into()),
            Err(HostAbort::Exception { tag, args }) => {
                self.pending_exception = Some((tag, args, None));
                if let Some(uncaught) =
                    self.unwind_pending(&mut session.activations, &mut session.boundaries)?
                {
                    return Ok(uncaught);
                }
                self.drive_session(session)
            }
        }
    }

    fn unwind_pending(
        &mut self,
        activations: &mut Vec<Activation>,
        boundaries: &mut Vec<ResumeBoundary>,
    ) -> Result<Option<CallStep>, Error> {
        loop {
            let Some(parent) = activations.last_mut() else {
                return match self.pending_exception.take() {
                    Some((tag, args, exn_id)) => Ok(Some(CallStep::Uncaught { tag, args, exn_id })),
                    None => Err(Trap::UncaughtException.into()),
                };
            };
            let Some((tag, args, exn)) = self.pending_exception.take() else {
                return Err(Trap::UncaughtException.into());
            };
            let penv = parent.env;
            let pfunc = parent.func;
            match self.dispatch_exception(
                penv,
                pfunc,
                tag,
                args,
                exn,
                &mut parent.pc,
                &mut parent.stack,
                &mut parent.ctrls,
            ) {
                Ok(()) => return Ok(None),
                Err(Error::Trap(Trap::UncaughtException)) => {
                    activations.pop();
                    if boundaries
                        .last()
                        .is_some_and(|b| b.base == activations.len())
                    {
                        boundaries.pop();
                    }
                }
                Err(other) => {
                    self.pending_exception = None;
                    return Err(other);
                }
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn drive_session(&mut self, session: CallSession) -> Result<CallStep, Error> {
        let mut activations = session.activations;
        let mut boundaries = session.boundaries;
        loop {
            if self.try_osr_step(&mut activations) {
                continue;
            }
            let flow = {
                let frame = activations.last_mut().ok_or(Error::broken("call"))?;
                let env = frame.env;
                let func = frame.func;
                let op = self.op_at(env, func, frame.pc)?;
                frame.pc += 1;
                match self.step(
                    env,
                    func,
                    op,
                    &mut frame.pc,
                    &mut frame.stack,
                    &mut frame.ctrls,
                    &mut frame.locals,
                ) {
                    Ok(flow) => flow,
                    Err(Error::Trap(Trap::UncaughtException)) => {
                        activations.pop();
                        if boundaries
                            .last()
                            .is_some_and(|b| b.base == activations.len())
                        {
                            boundaries.pop();
                        }
                        if let Some(uncaught) =
                            self.unwind_pending(&mut activations, &mut boundaries)?
                        {
                            return Ok(uncaught);
                        }
                        Flow::Next
                    }
                    Err(error) => return Err(error),
                }
            };
            let tail = matches!(flow, Flow::ReturnCall(_, _));
            let (throw_payload, throw_resolved) = match &flow {
                Flow::ResumeThrow {
                    tag,
                    args,
                    resolved,
                    ..
                } => (Some((*tag, args.clone())), *resolved),
                _ => (None, false),
            };
            match flow {
                Flow::Next => {}
                Flow::Done(values) => {
                    activations.pop();
                    if boundaries
                        .last()
                        .is_some_and(|b| b.base == activations.len())
                    {
                        boundaries.pop();
                    }
                    match activations.last_mut() {
                        None => return Ok(CallStep::Done(values)),
                        Some(parent) => parent.stack.extend(values),
                    }
                }
                Flow::Call(callee, callee_args) | Flow::ReturnCall(callee, callee_args) => {
                    if tail {
                        activations.pop().ok_or(Error::broken("call"))?;
                    }
                    if let LinkStep::Yield(step) =
                        self.link_step(&mut activations, &boundaries, callee, callee_args)?
                    {
                        return Ok(step);
                    }
                }
                Flow::Resume {
                    cont,
                    args: resume_args,
                    handler_start,
                    handler_len,
                }
                | Flow::ResumeThrow {
                    cont,
                    args: resume_args,
                    handler_start,
                    handler_len,
                    ..
                } => {
                    let Value::ContRef(Some(cont_id)) = cont else {
                        return Err(Trap::NullContinuation.into());
                    };
                    let frame_env = activations
                        .last()
                        .map(|a| (a.env, a.func))
                        .ok_or(Error::broken("resume"))?;
                    let body = self.body(frame_env.0, frame_env.1)?;
                    let start = to_index(handler_start)?;
                    let end = start
                        .checked_add(to_index(handler_len)?)
                        .ok_or(Error::broken("resume handlers"))?;
                    let handlers = body
                        .resume_handlers
                        .get(start..end)
                        .ok_or(Error::broken("resume handlers"))?
                        .iter()
                        .map(|handler| {
                            let resolve = |tag| self.tag_identity(frame_env.0, tag);
                            match *handler {
                                crate::validate::ResumeHandler::Tag { tag, label } => {
                                    Ok(crate::validate::ResumeHandler::Tag {
                                        tag: resolve(tag)?,
                                        label,
                                    })
                                }
                                crate::validate::ResumeHandler::Switch { tag } => {
                                    Ok(crate::validate::ResumeHandler::Switch {
                                        tag: resolve(tag)?,
                                    })
                                }
                            }
                        })
                        .collect::<Result<Vec<_>, Error>>()?;
                    let cont_obj = self
                        .conts
                        .get_mut(to_index(cont_id)?)
                        .ok_or(Error::broken("continuation"))?;
                    if cont_obj.frames.is_empty() && cont_obj.fresh.is_none() {
                        return Err(Trap::ContinuationConsumed.into());
                    }
                    let captured = std::mem::take(&mut cont_obj.frames);
                    let fresh = cont_obj.fresh.take();
                    let bound = std::mem::take(&mut cont_obj.bound);
                    let captured_boundaries = std::mem::take(&mut cont_obj.boundaries);
                    boundaries.push(ResumeBoundary {
                        base: activations.len(),
                        handlers,
                    });
                    if let Some((func_addr, _)) = fresh {
                        // For `resume_throw` the operand values form the
                        // exception payload, never function arguments; the
                        // frame's parameters are immaterial because injection
                        // preempts the first instruction.
                        let all_args = if throw_payload.is_some() {
                            Vec::new()
                        } else {
                            let mut all_args = bound;
                            all_args.extend(resume_args);
                            all_args
                        };
                        let depth_before = activations.len();
                        if let LinkStep::Yield(step) =
                            self.link_step(&mut activations, &boundaries, func_addr, all_args)?
                        {
                            return Ok(step);
                        }
                        if activations.len() == depth_before {
                            // A host-function continuation completes
                            // synchronously: it can never suspend, so its
                            // boundary is inert and must not misroute later
                            // suspensions.
                            boundaries.pop();
                        }
                    } else {
                        let frame_base = activations.len();
                        for frame in captured {
                            activations.push(frame);
                        }
                        for (offset, handlers) in captured_boundaries {
                            boundaries.push(ResumeBoundary {
                                base: frame_base + offset,
                                handlers,
                            });
                        }
                        boundaries.sort_by_key(|b| b.base);
                        let top = activations.last_mut().ok_or(Error::broken("resume"))?;
                        if throw_payload.is_none() {
                            for value in bound {
                                top.stack.push(value);
                            }
                            top.stack.extend(resume_args);
                        }
                    }
                    if let Some((tag, payload)) = throw_payload {
                        // Inject the exception as though the continuation's
                        // innermost frame threw it, then unwind across frames
                        // and resume boundaries exactly like a natural throw.
                        let tag = if throw_resolved {
                            tag
                        } else {
                            self.tag_identity(frame_env.0, tag)?
                        };
                        let mut caught = false;
                        let innermost = activations
                            .last_mut()
                            .ok_or(Error::broken("resume throw"))?;
                        let env = innermost.env;
                        let func = innermost.func;
                        if self
                            .dispatch_exception(
                                env,
                                func,
                                tag,
                                payload.clone(),
                                None,
                                &mut innermost.pc,
                                &mut innermost.stack,
                                &mut innermost.ctrls,
                            )
                            .is_ok()
                        {
                            caught = true;
                        }
                        while !caught {
                            activations.pop();
                            if boundaries
                                .last()
                                .is_some_and(|b| b.base == activations.len())
                            {
                                boundaries.pop();
                            }
                            let Some(parent) = activations.last_mut() else {
                                self.pending_exception = None;
                                return Err(Trap::UncaughtException.into());
                            };
                            self.pending_exception = Some((tag, payload.clone(), None));
                            let Some((ptag, pargs, pexn)) = self.pending_exception.take() else {
                                return Err(Trap::UncaughtException.into());
                            };
                            let penv = parent.env;
                            let pfunc = parent.func;
                            if self
                                .dispatch_exception(
                                    penv,
                                    pfunc,
                                    ptag,
                                    pargs,
                                    pexn,
                                    &mut parent.pc,
                                    &mut parent.stack,
                                    &mut parent.ctrls,
                                )
                                .is_ok()
                            {
                                caught = true;
                            }
                        }
                        self.pending_exception = None;
                    }
                }
                Flow::Suspend {
                    tag,
                    args: sus_args,
                } => {
                    // Find the innermost boundary handling this tag with an
                    // on-label handler. Switch handlers do not catch plain
                    // suspensions; unmatched boundaries are captured into the
                    // continuation along with their frames.
                    let mut handling = None;
                    for (position, boundary) in boundaries.iter().enumerate().rev() {
                        if boundary
                            .handlers
                            .iter()
                            .any(|h| matches!(h, crate::validate::ResumeHandler::Tag { tag: t, .. } if *t == tag))
                        {
                            handling = Some(position);
                            break;
                        }
                    }
                    let Some(position) = handling else {
                        return Err(Trap::UnhandledSuspension.into());
                    };
                    let base = boundaries[position].base;
                    // Capture every frame above the boundary into a fresh
                    // continuation object.
                    let mut captured = Vec::new();
                    while activations.len() > base {
                        captured.push(activations.pop().ok_or(Error::broken("suspend"))?);
                    }
                    captured.reverse();
                    let inner_boundaries = boundaries[position + 1..]
                        .iter()
                        .map(|b| (b.base - base, b.handlers.clone()))
                        .collect();
                    self.conts.push(Continuation {
                        frames: captured,
                        fresh: None,
                        bound: Vec::new(),
                        boundaries: inner_boundaries,
                    });
                    let new_cont = u32::try_from(self.conts.len() - 1).unwrap_or(u32::MAX);
                    let handler = boundaries[position]
                        .handlers
                        .iter()
                        .find(|h| matches!(h, crate::validate::ResumeHandler::Tag { tag: t, .. } if *t == tag))
                        .copied()
                        .ok_or(Error::broken("suspend handler"))?;
                    boundaries.truncate(position + 1);
                    boundaries.pop();
                    match handler {
                        crate::validate::ResumeHandler::Tag { label, .. } => {
                            let parent = activations.last_mut().ok_or(Error::broken("suspend"))?;
                            parent.stack.extend(sus_args);
                            parent.stack.push(Value::ContRef(Some(new_cont)));
                            jump(label, &mut parent.stack, &mut parent.ctrls, &mut parent.pc)?;
                        }
                        crate::validate::ResumeHandler::Switch { .. } => {
                            return Err(Trap::UnhandledSuspension.into());
                        }
                    }
                }
                Flow::Switch {
                    cont,
                    tag,
                    args: mut switch_args,
                } => {
                    // Tail-transfer. A switch suspension travels outward like
                    // a plain suspension but is caught only by on-switch
                    // handlers. At the handling boundary the switching
                    // computation's frames are captured and passed to the
                    // target, which resumes under the same prompt — the
                    // boundary is not consumed.
                    let Value::ContRef(Some(target_id)) = cont else {
                        return Err(Trap::NullContinuation.into());
                    };
                    let mut handling = None;
                    for (position, boundary) in boundaries.iter().enumerate().rev() {
                        if boundary
                            .handlers
                            .iter()
                            .any(|h| matches!(h, crate::validate::ResumeHandler::Switch { tag: t } if *t == tag))
                        {
                            handling = Some(position);
                            break;
                        }
                    }
                    let Some(position) = handling else {
                        return Err(Trap::UnhandledSuspension.into());
                    };
                    let base = boundaries[position].base;
                    let mut captured = Vec::new();
                    while activations.len() > base {
                        captured.push(activations.pop().ok_or(Error::broken("switch"))?);
                    }
                    captured.reverse();
                    let inner_boundaries: Vec<(usize, Vec<crate::validate::ResumeHandler>)> =
                        boundaries[position + 1..]
                            .iter()
                            .map(|b| (b.base - base, b.handlers.clone()))
                            .collect();
                    self.conts.push(Continuation {
                        frames: captured,
                        fresh: None,
                        bound: Vec::new(),
                        boundaries: inner_boundaries,
                    });
                    let captured_id = u32::try_from(self.conts.len() - 1).unwrap_or(u32::MAX);
                    // The captured continuation is the final argument: the
                    // last parameter slot of the target's type.
                    switch_args.push(Value::ContRef(Some(captured_id)));
                    // Boundaries deeper than the handling one leave the live
                    // stack with the captured frames; the handling boundary
                    // itself stays live because the target resumes under the
                    // same prompt.
                    boundaries.truncate(position + 1);
                    let cont_obj = self
                        .conts
                        .get_mut(to_index(target_id)?)
                        .ok_or(Error::broken("continuation"))?;
                    if cont_obj.frames.is_empty() && cont_obj.fresh.is_none() {
                        return Err(Trap::ContinuationConsumed.into());
                    }
                    let captured_frames = std::mem::take(&mut cont_obj.frames);
                    let fresh = cont_obj.fresh.take();
                    let bound = std::mem::take(&mut cont_obj.bound);
                    let captured_boundaries = std::mem::take(&mut cont_obj.boundaries);
                    if let Some((func_addr, _)) = fresh {
                        let mut all_args = bound;
                        all_args.extend(switch_args);
                        if let LinkStep::Yield(step) =
                            self.link_step(&mut activations, &boundaries, func_addr, all_args)?
                        {
                            return Ok(step);
                        }
                    } else {
                        let frame_base = activations.len();
                        for frame in captured_frames {
                            activations.push(frame);
                        }
                        for (offset, handlers) in captured_boundaries {
                            boundaries.push(ResumeBoundary {
                                base: frame_base + offset,
                                handlers,
                            });
                        }
                        boundaries.sort_by_key(|b| b.base);
                        let top = activations.last_mut().ok_or(Error::broken("switch"))?;
                        for value in bound {
                            top.stack.push(value);
                        }
                        top.stack.extend(switch_args);
                    }
                }
            }
        }
    }

    fn link_step(
        &mut self,
        activations: &mut Vec<Activation>,
        boundaries: &[ResumeBoundary],
        index: u32,
        args: Vec<Value>,
    ) -> Result<LinkStep, Error> {
        if activations.len() >= MAX_WASM_ACTIVATIONS {
            return Err(Error::resource("call depth"));
        }
        let at = to_index(index)?;
        let kind = match self.funcs.get(at).ok_or(Error::broken("function"))?.kind {
            FuncInstKind::Host(_) => LinkKind::Host,
            FuncInstKind::HostSlot(slot) => LinkKind::HostSlot(slot),
            FuncInstKind::Wasm { env, index } => LinkKind::Wasm(env, index),
        };
        match kind {
            LinkKind::Wasm(env, wasm_index) => {
                let mode = self.jit_mode;
                if let Some(env_entry) = self.instances.get_mut(env)
                    && let Some(results) = env_entry.jit.try_call(mode, wasm_index, &args)
                {
                    return match activations.last_mut() {
                        Some(frame) => {
                            frame.stack.extend(results);
                            Ok(LinkStep::Continue)
                        }
                        None => Ok(LinkStep::Yield(CallStep::Done(results))),
                    };
                }
                activations.push(self.activation(env, wasm_index, args)?);
                Ok(LinkStep::Continue)
            }
            LinkKind::HostSlot(slot) => {
                let results = self
                    .funcs
                    .get(at)
                    .ok_or(Error::broken("host"))?
                    .ty
                    .results
                    .clone();
                let saved_boundaries = boundaries
                    .iter()
                    .map(|b| ResumeBoundary {
                        base: b.base,
                        handlers: b.handlers.clone(),
                    })
                    .collect();
                Ok(LinkStep::Yield(CallStep::HostCall {
                    slot,
                    args,
                    results,
                    session: CallSession {
                        activations: std::mem::take(activations),
                        boundaries: saved_boundaries,
                    },
                }))
            }
            LinkKind::Host => {
                let results = self.call_host(at, &args)?;
                match activations.last_mut() {
                    Some(frame) => {
                        frame.stack.extend(results);
                        Ok(LinkStep::Continue)
                    }
                    None => Ok(LinkStep::Yield(CallStep::Done(results))),
                }
            }
        }
    }

    pub(super) fn activation(
        &self,
        env: usize,
        index: usize,
        args: Vec<Value>,
    ) -> Result<Activation, Error> {
        let sig = self.signature(env, index)?;
        let body = self.body(env, index)?;
        let locals = materialize(&self.env(env)?.module.types, &sig, &body.locals, &args)?;
        let end = body
            .ops
            .len()
            .checked_sub(1)
            .ok_or(Error::broken("function"))?;
        let results = u32::try_from(sig.results.len()).map_err(|_| Error::broken("results"))?;
        Ok(Activation {
            env,
            func: index,
            locals,
            stack: Vec::new(),
            ctrls: vec![Frame {
                base: 0,
                branch: results,
                results,
                end,
                restart: None,
                catches: None,
            }],
            pc: 0,
            loop_hits: BTreeMap::new(),
        })
    }

    fn try_osr_step(&mut self, activations: &mut [Activation]) -> bool {
        if self.jit_mode == crate::jit::WasmJitMode::Interpreted {
            return false;
        }
        let Some(frame) = activations.last_mut() else {
            return false;
        };
        let Some(top_ctrl) = frame.ctrls.last() else {
            return false;
        };
        if top_ctrl.restart != Some(frame.pc) || frame.stack.len() != top_ctrl.base {
            return false;
        }
        let Some(env_entry) = self.instances.get_mut(frame.env) else {
            return false;
        };
        if !env_entry.jit.has_loops_in_func(frame.func)
            || !env_entry.jit.is_loop_entry(frame.func, frame.pc)
        {
            return false;
        }
        let hits = frame.loop_hits.entry(frame.pc).or_insert(0);
        if *hits == u32::MAX {
            return false;
        }
        *hits += 1;
        if *hits <= crate::jit::OSR_WARMUP_ITERATIONS {
            return false;
        }
        match env_entry
            .jit
            .run_loop_osr(self.jit_mode, frame.func, frame.pc, &mut frame.locals)
        {
            crate::jit::LoopOsrOutcome::Completed { end_pc } => {
                frame.pc = end_pc;
                true
            }
            crate::jit::LoopOsrOutcome::GuardExit => {
                *hits = u32::MAX;
                false
            }
            crate::jit::LoopOsrOutcome::NotCompiled
            | crate::jit::LoopOsrOutcome::YieldedToInterpreter => false,
        }
    }

    fn call_host(&mut self, index: usize, args: &[Value]) -> Result<Vec<Value>, Error> {
        let sig = self
            .funcs
            .get(index)
            .ok_or(Error::broken("host"))?
            .ty
            .clone();
        let host = match &mut self.funcs.get_mut(index).ok_or(Error::broken("host"))?.kind {
            FuncInstKind::Host(host) => host,
            FuncInstKind::HostSlot(_) | FuncInstKind::Wasm { .. } => {
                return Err(Error::broken("host"));
            }
        };
        let results = (host.0)(args)?;
        // Host results have no owning instance whose types could resolve
        // indexed composite kinds, so indexed types stay conservative here.
        if results.len() != sig.results.len()
            || results
                .iter()
                .zip(&sig.results)
                .any(|(value, ty)| !fits(&[], *value, *ty))
        {
            return Err(Trap::HostSignature.into());
        }
        Ok(results)
    }

    /// Number of leading arguments `cont.bind` consumes for these types.
    fn cont_bind_arity(&self, env: usize, source: u32, target: u32) -> Result<usize, Error> {
        let module_types = &self.env(env)?.module.types;
        let source_func = module_types
            .get(to_index(source)?)
            .and_then(|ty| match &ty.composite {
                crate::types::Composite::Cont(func) => Some(*func),
                _ => None,
            })
            .and_then(|func| module_types.get(to_index(func).ok()?))
            .and_then(|ty| match &ty.composite {
                crate::types::Composite::Func(func) => Some(func.params.len()),
                _ => None,
            })
            .ok_or(Error::broken("cont type"))?;
        let target_func = module_types
            .get(to_index(target)?)
            .and_then(|ty| match &ty.composite {
                crate::types::Composite::Cont(func) => Some(*func),
                _ => None,
            })
            .and_then(|func| module_types.get(to_index(func).ok()?))
            .and_then(|ty| match &ty.composite {
                crate::types::Composite::Func(func) => Some(func.params.len()),
                _ => None,
            })
            .ok_or(Error::broken("cont type"))?;
        Ok(source_func.saturating_sub(target_func))
    }

    /// Parameter count of the function type wrapped by continuation type `cont`.
    fn cont_params_len(&self, env: usize, cont: u32) -> Result<usize, Error> {
        let module_types = &self.env(env)?.module.types;
        module_types
            .get(to_index(cont)?)
            .and_then(|ty| match &ty.composite {
                crate::types::Composite::Cont(func) => Some(*func),
                _ => None,
            })
            .and_then(|func| module_types.get(to_index(func).ok()?))
            .and_then(|ty| match &ty.composite {
                crate::types::Composite::Func(func) => Some(func.params.len()),
                _ => None,
            })
            .ok_or(Error::broken("cont type"))
    }

    pub(super) fn step(
        &mut self,
        env: usize,
        func_index: usize,
        op: Op,
        pc: &mut usize,
        stack: &mut Vec<Value>,
        ctrls: &mut Vec<Frame>,
        locals: &mut [Value],
    ) -> Result<Flow, Error> {
        match op {
            Op::ContNew(type_index) => {
                let func = match pop(stack)? {
                    Value::FuncRef(func) => func,
                    _ => return Err(Error::broken("funcref operand")),
                };
                let Some(func) = func else {
                    return Err(Trap::NullFunctionReference.into());
                };
                let _ = type_index;
                self.conts.push(Continuation {
                    frames: Vec::new(),
                    fresh: Some((func, Vec::new())),
                    bound: Vec::new(),
                    boundaries: Vec::new(),
                });
                let index = u32::try_from(self.conts.len() - 1).unwrap_or(u32::MAX);
                stack.push(Value::ContRef(Some(index)));
                return Ok(Flow::Next);
            }
            Op::ContBind(source, target) => {
                let params = self.cont_bind_arity(env, source, target)?;
                let cont = pop_contref(stack)?;
                let bind_args = pop_args(stack, params)?;
                let Some(cont) = cont else {
                    return Err(Trap::NullContinuation.into());
                };
                let (frames, fresh, mut prior, prior_boundaries) = {
                    let cont_obj = self
                        .conts
                        .get_mut(to_index(cont)?)
                        .ok_or(Error::broken("continuation"))?;
                    if cont_obj.frames.is_empty() && cont_obj.fresh.is_none() {
                        return Err(Trap::ContinuationConsumed.into());
                    }
                    (
                        std::mem::take(&mut cont_obj.frames),
                        cont_obj.fresh.take(),
                        std::mem::take(&mut cont_obj.bound),
                        std::mem::take(&mut cont_obj.boundaries),
                    )
                };
                prior.extend(bind_args);
                self.conts.push(Continuation {
                    frames,
                    fresh,
                    bound: prior,
                    boundaries: prior_boundaries,
                });
                let index = u32::try_from(self.conts.len() - 1).unwrap_or(u32::MAX);
                stack.push(Value::ContRef(Some(index)));
                return Ok(Flow::Next);
            }
            Op::Suspend(tag) => {
                let type_index = self
                    .env(env)?
                    .module
                    .tags
                    .get(to_index(tag)?)
                    .copied()
                    .ok_or(Error::broken("tag"))?;
                let sig = self
                    .func_type_at(env, type_index)
                    .map_err(|_| Error::broken("tag"))?;
                let args = pop_args(stack, sig.params.len())?;
                let tag = self.tag_identity(env, tag)?;
                return Ok(Flow::Suspend { tag, args });
            }
            Op::Resume {
                cont,
                handler_start,
                handler_len,
            } => {
                let params = self.cont_params_len(env, cont)?;
                let reference = pop_contref(stack)?;
                let args = pop_args(stack, params)?;
                return Ok(Flow::Resume {
                    cont: Value::ContRef(reference),
                    args,
                    handler_start,
                    handler_len,
                });
            }
            Op::ResumeThrow {
                cont,
                tag,
                handler_start,
                handler_len,
            } => {
                let type_index = self
                    .env(env)?
                    .module
                    .tags
                    .get(to_index(tag)?)
                    .copied()
                    .ok_or(Error::broken("tag"))?;
                let sig = self
                    .func_type_at(env, type_index)
                    .map_err(|_| Error::broken("tag"))?;
                let reference = pop_contref(stack)?;
                let args = pop_args(stack, sig.params.len())?;
                let _ = cont;
                return Ok(Flow::ResumeThrow {
                    cont: Value::ContRef(reference),
                    tag,
                    args,
                    handler_start,
                    handler_len,
                    resolved: false,
                });
            }
            Op::ResumeThrowRef {
                cont,
                handler_start,
                handler_len,
            } => {
                let reference = pop_contref(stack)?;
                let exn = pop_exnref(stack)?;
                let Some(exn) = exn else {
                    return Err(Trap::NullReference.into());
                };
                let exception =
                    &self.exceptions[to_index(exn).map_err(|_| Error::broken("exnref"))?];
                let tag = exception.tag;
                let args = exception.payload.clone();
                let _ = cont;
                return Ok(Flow::ResumeThrow {
                    cont: Value::ContRef(reference),
                    tag,
                    args,
                    handler_start,
                    handler_len,
                    resolved: true,
                });
            }
            Op::Switch(cont, tag) => {
                // The final parameter slot is filled implicitly by the
                // captured current continuation; explicit operands are the
                // leading arguments only.
                let params = self.cont_params_len(env, cont)?.saturating_sub(1);
                let reference = pop_contref(stack)?;
                let args = pop_args(stack, params)?;
                let tag = self.tag_identity(env, tag)?;
                return Ok(Flow::Switch {
                    cont: Value::ContRef(reference),
                    tag,
                    args,
                });
            }
            Op::Unreachable => return Err(Trap::Unreachable.into()),
            Op::Throw(index) => {
                let type_index = self
                    .env(env)?
                    .module
                    .tags
                    .get(to_index(index)?)
                    .copied()
                    .ok_or(Error::broken("tag"))?;
                let sig = self
                    .func_type_at(env, type_index)
                    .map_err(|_| Error::broken("tag"))?;
                let args = pop_args(stack, sig.params.len())?;
                if args
                    .iter()
                    .zip(&sig.params)
                    .any(|(value, ty)| !self.fits_env(env, *value, *ty))
                {
                    return Err(Error::broken("throw"));
                }
                let tag = self.tag_identity(env, index)?;
                self.dispatch_exception(env, func_index, tag, args, None, pc, stack, ctrls)?;
            }
            Op::ThrowRef => {
                let Some(exn) = pop_exnref(stack)? else {
                    return Err(Trap::NullReference.into());
                };
                let (tag, args) = {
                    let exception = self
                        .exceptions
                        .get(to_index(exn)?)
                        .ok_or(Error::broken("exception"))?;
                    (exception.tag, exception.payload.clone())
                };
                self.dispatch_exception(env, func_index, tag, args, Some(exn), pc, stack, ctrls)?;
            }
            Op::Nop | Op::Else => {
                if matches!(op, Op::Else) {
                    let end = ctrls.last().ok_or(Error::broken("control"))?.end;
                    *pc = end;
                }
            }
            Op::Block {
                params,
                results,
                end,
            } => enter(stack, ctrls, params, results, end, None, None)?,
            Op::Loop {
                params,
                results,
                end,
            } => {
                enter(stack, ctrls, params, results, end, Some(*pc), None)?;
            }
            Op::If {
                params,
                results,
                else_at,
                end,
                has_else,
            } => {
                let cond = pop_i32(stack)?;
                enter(stack, ctrls, params, results, end, None, None)?;
                if cond == 0 {
                    *pc = if has_else {
                        to_index(else_at)?.saturating_add(1)
                    } else {
                        to_index(end)?
                    };
                }
            }
            Op::TryTable {
                params,
                results,
                end,
                catch_start,
                catch_len,
            } => enter(
                stack,
                ctrls,
                params,
                results,
                end,
                None,
                Some((catch_start, catch_len)),
            )?,
            Op::End => {
                return Ok(match end_frame(stack, ctrls)? {
                    Some(values) => Flow::Done(values),
                    None => Flow::Next,
                });
            }
            Op::Br(label) => jump(label, stack, ctrls, pc)?,
            Op::BrIf(label) => {
                if pop_i32(stack)? != 0 {
                    jump(label, stack, ctrls, pc)?;
                }
            }
            Op::BrOnCast {
                label,
                rt2_nullable,
                rt2_heap,
                fail,
            } => {
                // The reference stays on the stack in both outcomes: taken
                // branches carry it as the final label operand, and the
                // fallthrough keeps it for the narrowed continuation.
                let value = *stack.last().ok_or(Error::broken("stack"))?;
                let is_null = matches!(
                    value,
                    Value::NullRef(_)
                        | Value::ExternRef(None)
                        | Value::FuncRef(None)
                        | Value::ExnRef(None)
                );
                let matches_target =
                    self.ref_type_matches(env, &value, rt2_heap)? || (rt2_nullable && is_null);
                if matches_target != fail {
                    jump(label, stack, ctrls, pc)?;
                }
            }
            Op::BrOnNull(label) => match pop_heap_ref(stack)? {
                HeapRef::Func(None)
                | HeapRef::Exn(None)
                | HeapRef::Extern(None)
                | HeapRef::Null(_) => jump(label, stack, ctrls, pc)?,
                other => push_heap_ref(stack, other),
            },
            Op::BrOnNonNull(label) => match pop_heap_ref(stack)? {
                HeapRef::Func(None)
                | HeapRef::Exn(None)
                | HeapRef::Extern(None)
                | HeapRef::Null(_) => {}
                other => {
                    push_heap_ref(stack, other);
                    jump(label, stack, ctrls, pc)?;
                }
            },
            Op::BrTable {
                start,
                len,
                default,
            } => {
                let index = pop_i32(stack)?;
                let label = self.branch_label(env, func_index, start, len, default, index)?;
                jump(label, stack, ctrls, pc)?;
            }
            Op::Return => {
                let depth = u32::try_from(ctrls.len().saturating_sub(1))
                    .map_err(|_| Error::broken("return"))?;
                jump(depth, stack, ctrls, pc)?;
            }
            Op::Call(index) => {
                let sig = self.signature(env, to_index(index)?)?;
                let args = pop_args(stack, sig.params.len())?;
                if args
                    .iter()
                    .zip(&sig.params)
                    .any(|(value, ty)| !self.fits_env(env, *value, *ty))
                {
                    return Err(Error::broken("call"));
                }
                let func = *self
                    .env(env)?
                    .funcs
                    .get(to_index(index)?)
                    .ok_or(Error::broken("function"))?;
                return Ok(Flow::Call(func, args));
            }
            Op::ReturnCall(index) => {
                let sig = self.signature(env, to_index(index)?)?;
                let args = pop_args(stack, sig.params.len())?;
                if args
                    .iter()
                    .zip(&sig.params)
                    .any(|(value, ty)| !self.fits_env(env, *value, *ty))
                {
                    return Err(Error::broken("call"));
                }
                let func = *self
                    .env(env)?
                    .funcs
                    .get(to_index(index)?)
                    .ok_or(Error::broken("function"))?;
                return Ok(Flow::ReturnCall(func, args));
            }
            Op::CallIndirect {
                type_index,
                table_index,
            } => {
                let index = pop_addr(stack)?;
                let expected = self.func_type_at(env, type_index)?;
                let args = pop_args(stack, expected.params.len())?;
                if args
                    .iter()
                    .zip(&expected.params)
                    .any(|(value, ty)| !self.fits_env(env, *value, *ty))
                {
                    return Err(Error::broken("call"));
                }
                let func = self.table_func(env, table_index, index)?;
                if !self.canon_key_subtype(func, env, type_index)? {
                    return Err(Trap::IndirectCallTypeMismatch.into());
                }
                return Ok(Flow::Call(func, args));
            }
            Op::ReturnCallIndirect {
                type_index,
                table_index,
            } => {
                let index = pop_addr(stack)?;
                let expected = self.func_type_at(env, type_index)?;
                let args = pop_args(stack, expected.params.len())?;
                if args
                    .iter()
                    .zip(&expected.params)
                    .any(|(value, ty)| !self.fits_env(env, *value, *ty))
                {
                    return Err(Error::broken("call"));
                }
                let func = self.table_func(env, table_index, index)?;
                if self.func_canon_key(func)? != self.type_canon_key(env, type_index)? {
                    return Err(Trap::IndirectCallTypeMismatch.into());
                }
                return Ok(Flow::ReturnCall(func, args));
            }
            Op::CallRef { type_index } => {
                let (func, args) = self.resolve_call_ref(env, stack, type_index)?;
                return Ok(Flow::Call(func, args));
            }
            Op::ReturnCallRef { type_index } => {
                let (func, args) = self.resolve_call_ref(env, stack, type_index)?;
                return Ok(Flow::ReturnCall(func, args));
            }
            Op::TableSize(table) => {
                let shared = self.table_instance(env, table)?;
                let table_ref = shared.borrow();
                let len = u64::try_from(table_ref.len()).map_err(|_| Error::broken("table"))?;
                if table_ref.table64 {
                    stack.push(Value::I64(len));
                } else {
                    stack.push(Value::I32(
                        u32::try_from(len).map_err(|_| Error::broken("table"))?,
                    ));
                }
            }
            Op::TableInit { elem, table } => self.table_init(env, stack, elem, table)?,
            Op::TableCopy { dst, src } => self.table_copy(env, stack, dst, src)?,
            Op::TableGrow(table) => self.table_grow(env, stack, table)?,
            Op::TableFill(table) => self.table_fill(env, stack, table)?,
            Op::TableGet(table) => {
                let index = pop_addr(stack)?;
                stack.push(self.table_get(env, table, index)?);
            }
            Op::TableSet(table) => {
                let nullable = self.table_nullable(env, table)?;
                let kind = self.table_instance(env, table)?.borrow().kind();
                match kind {
                    ElemKind::Func => {
                        let value = pop_funcref(stack)?;
                        reject_null_write(nullable, value.is_some())?;
                        let index = pop_addr(stack)?;
                        self.write_func(env, table, index, value)?;
                    }
                    ElemKind::Extern => {
                        let value = pop_externref(stack)?;
                        reject_null_write(nullable, value.is_some())?;
                        let index = pop_addr(stack)?;
                        self.write_extern(env, table, index, value)?;
                    }
                    ElemKind::Refs => {
                        let value = pop(stack)?;
                        if !matches!(
                            value,
                            Value::NullRef(_)
                                | Value::I31Ref(_)
                                | Value::StructRef(_)
                                | Value::ArrayRef(_)
                                | Value::ExnRef(_)
                                | Value::ContRef(_)
                                | Value::ExternRef(_)
                                | Value::FuncRef(_)
                        ) {
                            return Err(Error::broken("table"));
                        }
                        reject_null_write(nullable, !ref_is_null(&value))?;
                        let index = pop_addr(stack)?;
                        self.write_refs(env, table, index, value)?;
                    }
                }
            }
            Op::RefNull => stack.push(Value::FuncRef(None)),
            Op::RefNullExn => stack.push(Value::ExnRef(None)),
            Op::RefNullExtern => stack.push(Value::ExternRef(None)),
            Op::RefNullTyped(heap) => stack.push(Value::NullRef(heap)),
            Op::RefIsNull => {
                let null = match pop_heap_ref(stack)? {
                    HeapRef::Func(func) => func.is_none(),
                    HeapRef::Exn(exn) => exn.is_none(),
                    HeapRef::Extern(reference) => reference.is_none(),
                    HeapRef::Null(_) => true,
                    HeapRef::I31(_) | HeapRef::Struct(_) | HeapRef::Array(_) => false,
                };
                stack.push(Value::I32(u32::from(null)));
            }
            Op::RefAsNonNull => match pop_heap_ref(stack)? {
                HeapRef::Func(None)
                | HeapRef::Exn(None)
                | HeapRef::Extern(None)
                | HeapRef::Null(_) => {
                    return Err(Trap::NullReference.into());
                }
                other => push_heap_ref(stack, other),
            },
            Op::RefI31 => {
                let bits = pop_i32(stack)?;
                stack.push(Value::I31Ref(bits & 0x7FFF_FFFF));
            }
            Op::I31Get { signed } => match pop_heap_ref(stack)? {
                HeapRef::I31(bits) => {
                    let value = if signed {
                        ((bits << 1).cast_signed() >> 1).cast_unsigned()
                    } else {
                        bits
                    };
                    stack.push(Value::I32(value));
                }
                HeapRef::Func(_)
                | HeapRef::Exn(_)
                | HeapRef::Extern(_)
                | HeapRef::Struct(_)
                | HeapRef::Array(_) => {
                    return Err(Error::broken("i31 operand"));
                }
                HeapRef::Null(_) => return Err(Trap::NullI31Reference.into()),
            },
            Op::StructNew(type_index) => {
                let fields = self.struct_field_types(env, type_index)?;
                let mut values = Vec::with_capacity(fields.len());
                for _ in &fields {
                    values.push(pop(stack)?);
                }
                values.reverse();
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_struct(key, values)?;
                stack.push(Value::StructRef(index));
            }
            Op::StructNewDefault(type_index) => {
                let fields = self.struct_field_types(env, type_index)?;
                let values = fields
                    .iter()
                    .map(|field| default_storage_value(field.storage))
                    .collect();
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_struct(key, values)?;
                stack.push(Value::StructRef(index));
            }
            Op::StructGet {
                type_index,
                field,
                sign,
            } => {
                let fields = self.struct_field_types(env, type_index)?;
                let index = match pop_heap_ref(stack)? {
                    HeapRef::Struct(index) => index,
                    HeapRef::Null(_) => return Err(Trap::NullStructReference.into()),
                    _ => return Err(Error::broken("struct operand")),
                };
                let storage = fields
                    .get(to_index(field)?)
                    .ok_or(Error::broken("struct field"))?
                    .storage;
                let value = self.struct_field(index, to_index(field)?)?;
                let value = match (sign, storage) {
                    (Some(true), crate::types::StorageType::I8) => unpacked_packed(value, 8, true)?,
                    (Some(false), crate::types::StorageType::I8) => {
                        unpacked_packed(value, 8, false)?
                    }
                    (Some(true), crate::types::StorageType::I16) => {
                        unpacked_packed(value, 16, true)?
                    }
                    (Some(false), crate::types::StorageType::I16) => {
                        unpacked_packed(value, 16, false)?
                    }
                    _ => value,
                };
                stack.push(value);
            }
            Op::StructSet { type_index, field } => {
                let fields = self.struct_field_types(env, type_index)?;
                let storage = fields
                    .get(to_index(field)?)
                    .ok_or(Error::broken("struct field"))?
                    .storage;
                let value = pop(stack)?;
                let _ = storage;
                let index = match pop_heap_ref(stack)? {
                    HeapRef::Struct(index) => index,
                    HeapRef::Null(_) => return Err(Trap::NullStructReference.into()),
                    _ => return Err(Error::broken("struct operand")),
                };
                self.set_struct_field(index, to_index(field)?, value)?;
            }
            Op::ArrayNew(type_index) => {
                let _ = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let init = pop(stack)?;
                let elements = vec![init; to_index(length)?];
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_array(key, elements)?;
                stack.push(Value::ArrayRef(index));
            }
            Op::ArrayNewDefault(type_index) => {
                let storage = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let elements = vec![default_storage_value(storage); to_index(length)?];
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_array(key, elements)?;
                stack.push(Value::ArrayRef(index));
            }
            Op::ArrayNewFixed { type_index, count } => {
                let _ = self.array_elem_storage(env, type_index)?;
                let mut elements = Vec::with_capacity(to_index(count)?);
                for _ in 0..count {
                    elements.push(pop(stack)?);
                }
                elements.reverse();
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_array(key, elements)?;
                stack.push(Value::ArrayRef(index));
            }
            Op::ArrayGet { type_index, sign } => {
                let storage = self.array_elem_storage(env, type_index)?;
                let index = pop_i32(stack)?;
                let array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let length = self.array_len(array)?;
                if index >= length {
                    return Err(Trap::OutOfBoundsArray.into());
                }
                let value = self.array_elem(array, to_index(index)?)?;
                let value = match (sign, storage) {
                    (Some(true), crate::types::StorageType::I8) => unpacked_packed(value, 8, true)?,
                    (Some(false), crate::types::StorageType::I8) => {
                        unpacked_packed(value, 8, false)?
                    }
                    (Some(true), crate::types::StorageType::I16) => {
                        unpacked_packed(value, 16, true)?
                    }
                    (Some(false), crate::types::StorageType::I16) => {
                        unpacked_packed(value, 16, false)?
                    }
                    _ => value,
                };
                stack.push(value);
            }
            Op::ArraySet(type_index) => {
                let _ = self.array_elem_storage(env, type_index)?;
                let value = pop(stack)?;
                let index = pop_i32(stack)?;
                let array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let length = self.array_len(array)?;
                if index >= length {
                    return Err(Trap::OutOfBoundsArray.into());
                }
                self.set_array_elem(array, to_index(index)?, value)?;
            }
            Op::ArrayLen => {
                let array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let length = self.array_len(array)?;
                stack.push(Value::I32(length));
            }
            Op::ArrayNewData { type_index, data } => {
                let storage = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let offset = pop_i32(stack)?;
                let values = self.read_data_elements(env, data, offset, length, storage)?;
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_array(key, values)?;
                stack.push(Value::ArrayRef(index));
            }
            Op::ArrayNewElem { type_index, elem } => {
                let _ = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let offset = pop_i32(stack)?;
                let seg_len = self.elem_segment_len(env, elem)?;
                let end = u64::from(offset) + u64::from(length);
                if end > u64::try_from(seg_len).map_err(|_| Error::broken("element"))? {
                    return Err(Trap::OutOfBoundsTable.into());
                }
                let mut values = Vec::with_capacity(to_index(length)?);
                for item in 0..length {
                    values.push(self.elem_segment_value(env, elem, offset + item)?);
                }
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_array(key, values)?;
                stack.push(Value::ArrayRef(index));
            }
            Op::ArrayFill(type_index) => {
                let _ = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let value = pop(stack)?;
                let start = pop_i32(stack)?;
                let array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let len = self.array_len(array)?;
                let end = u64::from(start) + u64::from(length);
                if end > u64::from(len) {
                    return Err(Trap::OutOfBoundsArray.into());
                }
                for slot in start..start + length {
                    self.set_array_elem(array, to_index(slot)?, value)?;
                }
            }
            Op::ArrayCopy { dst, src: _ } => {
                let _ = self.array_elem_storage(env, dst)?;
                let length = pop_i32(stack)?;
                let src_index = pop_i32(stack)?;
                let src_array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let dst_index = pop_i32(stack)?;
                let dst_array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let src_len = self.array_len(src_array)?;
                let dst_len = self.array_len(dst_array)?;
                let src_end = u64::from(src_index) + u64::from(length);
                let dst_end = u64::from(dst_index) + u64::from(length);
                if src_end > u64::from(src_len) || dst_end > u64::from(dst_len) {
                    return Err(Trap::OutOfBoundsArray.into());
                }
                // Snapshot the source range first so overlapping copies behave
                // exactly like upstream's element-wise ordered copy.
                let mut snapshot = Vec::with_capacity(to_index(length)?);
                for item in 0..length {
                    snapshot.push(self.array_elem(src_array, to_index(src_index + item)?)?);
                }
                for (offset, value) in snapshot.into_iter().enumerate() {
                    self.set_array_elem(dst_array, to_index(dst_index)? + offset, value)?;
                }
            }
            Op::ArrayInitData { type_index, data } => {
                let storage = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let offset = pop_i32(stack)?;
                let start = pop_i32(stack)?;
                let array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let len = self.array_len(array)?;
                let end = u64::from(start) + u64::from(length);
                if end > u64::from(len) {
                    return Err(Trap::OutOfBoundsArray.into());
                }
                let values = self.read_data_elements(env, data, offset, length, storage)?;
                for (slot, value) in values.into_iter().enumerate() {
                    self.set_array_elem(array, to_index(start)? + slot, value)?;
                }
            }
            Op::ArrayInitElem { type_index, elem } => {
                let _ = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let offset = pop_i32(stack)?;
                let start = pop_i32(stack)?;
                let array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let len = self.array_len(array)?;
                let end = u64::from(start) + u64::from(length);
                if end > u64::from(len) {
                    return Err(Trap::OutOfBoundsArray.into());
                }
                let seg_len = self.elem_segment_len(env, elem)?;
                let seg_end = u64::from(offset) + u64::from(length);
                if seg_end > u64::try_from(seg_len).map_err(|_| Error::broken("element"))? {
                    return Err(Trap::OutOfBoundsTable.into());
                }
                for item in 0..length {
                    let value = self.elem_segment_value(env, elem, offset + item)?;
                    self.set_array_elem(array, to_index(start + item)?, value)?;
                }
            }
            // Non-null values carry one uniform reference representation across
            // the extern and any hierarchies, but nulls are hierarchy-tagged,
            // so the conversions re-tag only null representations.
            Op::AnyConvertExtern => {
                // Interned identities restore their original object, so a
                // round trip through the extern hierarchy preserves identity.
                let restore = match stack.last() {
                    Some(Value::ExternRef(None)) => {
                        Some(Value::NullRef(crate::types::AbstractHeap::None))
                    }
                    Some(Value::ExternRef(Some(id))) => match self.extern_object(*id) {
                        Some(InternedObject::Struct(index)) => Some(Value::StructRef(index)),
                        Some(InternedObject::Array(index)) => Some(Value::ArrayRef(index)),
                        Some(InternedObject::I31(bits)) => Some(Value::I31Ref(bits)),
                        None => None,
                    },
                    _ => None,
                };
                if let Some(value) = restore {
                    *stack.last_mut().ok_or(Error::broken("convert"))? = value;
                }
            }
            Op::ExternConvertAny => {
                let convert = match stack.last() {
                    Some(Value::NullRef(_)) => Some(Value::ExternRef(None)),
                    Some(Value::StructRef(index)) => Some(Value::ExternRef(Some(
                        self.intern_extern(InternedObject::Struct(*index))?,
                    ))),
                    Some(Value::ArrayRef(index)) => Some(Value::ExternRef(Some(
                        self.intern_extern(InternedObject::Array(*index))?,
                    ))),
                    Some(Value::I31Ref(bits)) => Some(Value::ExternRef(Some(
                        self.intern_extern(InternedObject::I31(*bits))?,
                    ))),
                    _ => None,
                };
                if let Some(value) = convert {
                    *stack.last_mut().ok_or(Error::broken("convert"))? = value;
                }
            }
            Op::RefTest { nullable, heap } => {
                let value = pop(stack)?;
                let is_null = matches!(
                    value,
                    Value::NullRef(_)
                        | Value::ExternRef(None)
                        | Value::FuncRef(None)
                        | Value::ExnRef(None)
                );
                let result = self.ref_type_matches(env, &value, heap)? || (nullable && is_null);
                stack.push(Value::I32(u32::from(result)));
            }
            Op::RefCast { nullable, heap } => {
                let value = pop(stack)?;
                let is_null = matches!(
                    value,
                    Value::NullRef(_)
                        | Value::ExternRef(None)
                        | Value::FuncRef(None)
                        | Value::ExnRef(None)
                );
                let result = self.ref_type_matches(env, &value, heap)? || (nullable && is_null);
                if result {
                    stack.push(value);
                } else {
                    return Err(Trap::CastFailure.into());
                }
            }
            Op::RefEq => {
                let right = pop_heap_ref(stack)?;
                let left = pop_heap_ref(stack)?;
                let nonnull = |reference: &HeapRef| match reference {
                    HeapRef::Func(Some(_))
                    | HeapRef::Exn(Some(_))
                    | HeapRef::Extern(Some(_))
                    | HeapRef::I31(_)
                    | HeapRef::Struct(_)
                    | HeapRef::Array(_) => true,
                    HeapRef::Func(None)
                    | HeapRef::Exn(None)
                    | HeapRef::Extern(None)
                    | HeapRef::Null(_) => false,
                };
                let equal = match (&left, &right) {
                    (HeapRef::I31(a), HeapRef::I31(b)) => a == b,
                    (HeapRef::Struct(a), HeapRef::Struct(b)) => a == b,
                    (HeapRef::Array(a), HeapRef::Array(b)) => a == b,
                    _ => !nonnull(&left) && !nonnull(&right),
                };
                stack.push(Value::I32(u32::from(equal)));
            }
            Op::RefFunc(index) => {
                let func = *self
                    .env(env)?
                    .funcs
                    .get(to_index(index)?)
                    .ok_or(Error::broken("function"))?;
                stack.push(Value::FuncRef(Some(func)));
            }
            Op::Drop => {
                pop(stack)?;
            }
            Op::Select => {
                let cond = pop_i32(stack)?;
                let second = pop(stack)?;
                let first = pop(stack)?;
                stack.push(if cond == 0 { second } else { first });
            }
            Op::LocalGet(index) => {
                stack.push(*locals.get(to_index(index)?).ok_or(Error::broken("local"))?)
            }
            Op::LocalSet(index) => {
                let value = pop(stack)?;
                let slot = locals
                    .get_mut(to_index(index)?)
                    .ok_or(Error::broken("local"))?;
                *slot = value;
            }
            Op::LocalTee(index) => {
                let value = *stack.last().ok_or(Error::broken("local"))?;
                let slot = locals
                    .get_mut(to_index(index)?)
                    .ok_or(Error::broken("local"))?;
                *slot = value;
            }
            Op::GlobalGet(index) => {
                stack.push(
                    self.env(env)?
                        .globals
                        .get(to_index(index)?)
                        .ok_or(Error::broken("global"))?
                        .get(),
                );
            }
            Op::GlobalSet(index) => {
                let value = pop(stack)?;
                self.set_global(env, index, value)?;
            }
            Op::Mem { op, mem, offset } => self.memory_op(env, stack, op, mem, offset)?,
            Op::AtomicMem { op, mem, offset } => {
                self.atomic_memory_op(env, stack, op, mem, offset)?
            }
            Op::AtomicWait32 { mem, offset } => self.atomic_wait(env, stack, mem, offset, false)?,
            Op::AtomicWait64 { mem, offset } => self.atomic_wait(env, stack, mem, offset, true)?,
            Op::AtomicNotify { mem, offset } => self.atomic_notify(env, stack, mem, offset)?,
            Op::AtomicFence => {}
            Op::Wide(op) => Self::wide_op(stack, op)?,
            Op::MemorySize(index) => {
                let memory = self
                    .env(env)?
                    .memories
                    .get(to_index(index)?)
                    .ok_or(Error::broken("memory"))?
                    .borrow()
                    .clone();
                if memory.is_memory64() {
                    stack.push(Value::I64(memory.pages()));
                } else {
                    let pages =
                        u32::try_from(memory.pages()).map_err(|_| Error::broken("memory"))?;
                    stack.push(Value::I32(pages));
                }
            }
            Op::MemoryGrow(index) => {
                let memory = self
                    .env(env)?
                    .memories
                    .get(to_index(index)?)
                    .ok_or(Error::broken("memory"))?;
                let memory = memory.borrow();
                let delta = pop_addr(stack)?;
                let result = memory.grow_pages(delta).unwrap_or(u64::MAX);
                if memory.is_memory64() {
                    stack.push(Value::I64(result));
                } else {
                    // Successful growth of an i32 memory never exceeds the
                    // i32 page bound; the u64::MAX failure sentinel truncates
                    // to the u32::MAX failure sentinel exactly.
                    stack.push(Value::I32(u32::try_from(result).unwrap_or(u32::MAX)));
                }
            }
            Op::MemoryFill(index) => self.memory_fill(env, stack, index)?,
            Op::MemoryCopy { dst, src } => self.memory_copy(env, stack, dst, src)?,
            Op::MemoryInit { data, mem } => self.memory_init(env, stack, data, mem)?,
            Op::DataDrop { data } => self.data_drop(env, data)?,
            Op::ElemDrop { elem } => self.elem_drop(env, elem)?,
            Op::I32Const(bits) => stack.push(Value::I32(bits)),
            Op::I64Const(bits) => stack.push(Value::I64(bits)),
            Op::F32Const(bits) => stack.push(Value::F32(bits)),
            Op::F64Const(bits) => stack.push(Value::F64(bits)),
            Op::Unary(width, op) => {
                let value = pop(stack)?;
                stack.push(unary(width, op, value)?);
            }
            Op::Binary(width, op) => {
                let right = pop(stack)?;
                let left = pop(stack)?;
                stack.push(binary(width, op, left, right)?);
            }
            Op::Compare(width, op) => {
                let right = pop(stack)?;
                let left = pop(stack)?;
                stack.push(Value::I32(compare(width, op, left, right)?));
            }
            Op::FloatUnary(width, op) => {
                let value = pop(stack)?;
                stack.push(float_unary(width, op, value)?);
            }
            Op::FloatBinary(width, op) => {
                let right = pop(stack)?;
                let left = pop(stack)?;
                stack.push(float_binary(width, op, left, right)?);
            }
            Op::FloatCompare(width, op) => {
                let right = pop(stack)?;
                let left = pop(stack)?;
                stack.push(Value::I32(float_compare(width, op, left, right)?));
            }
            Op::Convert(op) => {
                let value = pop(stack)?;
                stack.push(convert(op, value)?);
            }
            Op::Simd(op) => self.simd_op(env, stack, op)?,
        }
        Ok(Flow::Next)
    }

    /// Branch to the first handler for `tag` with payload `args`.
    ///
    /// `exn` is the exception a `throw_ref` rethrows. A `catch_ref` or
    /// `catch_all_ref` handler then receives that same exnref. `throw`
    /// passes `None`, and such a handler allocates one exception instead.
    /// A `catch` or `catch_all` allocates nothing. No handler traps.
    fn dispatch_exception(
        &mut self,
        env: usize,
        func_index: usize,
        tag: u32,
        args: Vec<Value>,
        exn: Option<u32>,
        pc: &mut usize,
        stack: &mut Vec<Value>,
        ctrls: &mut Vec<Frame>,
    ) -> Result<(), Error> {
        match self.catch_depth(env, func_index, tag, ctrls)? {
            Some(Caught::Tag(depth)) => {
                stack.extend(args);
                jump(depth, stack, ctrls, pc)?;
            }
            Some(Caught::Ref(depth)) => {
                let exn = match exn {
                    Some(exn) => exn,
                    None => self.store_exception(tag, &args)?,
                };
                stack.extend(args);
                stack.push(Value::ExnRef(Some(exn)));
                jump(depth, stack, ctrls, pc)?;
            }
            Some(Caught::All(depth)) => jump(depth, stack, ctrls, pc)?,
            Some(Caught::AllRef(depth)) => {
                let exn = match exn {
                    Some(exn) => exn,
                    None => self.store_exception(tag, &args)?,
                };
                stack.push(Value::ExnRef(Some(exn)));
                jump(depth, stack, ctrls, pc)?;
            }
            None => {
                self.pending_exception = Some((tag, args, exn));
                return Err(Trap::UncaughtException.into());
            }
        }
        Ok(())
    }

    /// The first handler that takes `tag`, measured from the top frame.
    ///
    /// Inner frames are searched first. Within one `try_table`, source order
    /// wins. A `catch_all` matches every tag and passes no values. A
    /// `catch_ref` passes the parameters and one exnref. A `catch_all_ref`
    /// matches every tag and passes one exnref. The stored label is relative
    /// to that `try_table`.
    fn catch_depth(
        &self,
        env: usize,
        func: usize,
        tag: u32,
        ctrls: &[Frame],
    ) -> Result<Option<Caught>, Error> {
        let body = self.body(env, func)?;
        for (offset, frame) in ctrls.iter().rev().enumerate() {
            let Some((start, len)) = frame.catches else {
                continue;
            };
            let start = to_index(start)?;
            let len = to_index(len)?;
            let end = start.checked_add(len).ok_or(Error::broken("catch"))?;
            let catches = body.catches.get(start..end).ok_or(Error::broken("catch"))?;
            for catch in catches {
                match *catch {
                    Catch::Tag { tag: wanted, label } if self.tag_identity(env, wanted)? == tag => {
                        return Ok(Some(Caught::Tag(handler_depth(offset, label)?)));
                    }
                    Catch::Ref { tag: wanted, label } if self.tag_identity(env, wanted)? == tag => {
                        return Ok(Some(Caught::Ref(handler_depth(offset, label)?)));
                    }
                    Catch::All { label } => {
                        return Ok(Some(Caught::All(handler_depth(offset, label)?)));
                    }
                    Catch::AllRef { label } => {
                        return Ok(Some(Caught::AllRef(handler_depth(offset, label)?)));
                    }
                    Catch::Tag { .. } | Catch::Ref { .. } => {}
                }
            }
        }
        Ok(None)
    }

    fn branch_label(
        &self,
        env: usize,
        func_index: usize,
        start: u32,
        len: u32,
        default: u32,
        index: u32,
    ) -> Result<u32, Error> {
        let body = self.body(env, func_index)?;
        let start = to_index(start)?;
        let len = to_index(len)?;
        let end = start.checked_add(len).ok_or(Error::broken("br_table"))?;
        let labels = body
            .br_table
            .get(start..end)
            .ok_or(Error::broken("br_table"))?;
        Ok(match to_index(index) {
            Ok(slot) => labels.get(slot).copied().unwrap_or(default),
            Err(_) => default,
        })
    }

    fn set_global(&mut self, env: usize, index: u32, value: Value) -> Result<(), Error> {
        let at = to_index(index)?;
        let ty = self
            .env(env)?
            .module
            .globals
            .get(at)
            .ok_or(Error::broken("global"))?
            .ty;
        if !ty.mutable || !self.fits_env(env, value, ty.ty) {
            return Err(Error::broken("global"));
        }
        let slot = self
            .env(env)?
            .globals
            .get(at)
            .ok_or(Error::broken("global"))?;
        slot.set(value);
        Ok(())
    }
}

/// Default local value, or the unreachable null placeholder for a non-null
/// reference local. Validation guarantees that the placeholder is never read:
/// it exists only so initialized slots have a representation before their
/// first validating `local.set` or `local.tee`.
pub(super) fn local_zero_of(types: &[DefType], ty: ValType) -> Result<Value, Error> {
    if let ValType::Ref(reference) = ty {
        if matches!(reference.heap, HeapType::Index(_)) {
            return Ok(match null_heap_class(types, reference.heap) {
                AbstractHeap::Func | AbstractHeap::NoFunc => Value::FuncRef(None),
                AbstractHeap::Exn | AbstractHeap::NoExn => Value::ExnRef(None),
                AbstractHeap::Extern | AbstractHeap::NoExtern => Value::ExternRef(None),
                heap => Value::NullRef(heap),
            });
        }
    }
    zero_of(ty)
}

fn materialize(
    types: &[DefType],
    sig: &FuncType,
    groups: &[LocalGroup],
    args: &[Value],
) -> Result<Vec<Value>, Error> {
    if args.len() != sig.params.len() {
        return Err(Error::broken("arguments"));
    }
    let mut total = args.len();
    for group in groups {
        total = total
            .checked_add(to_index(group.count)?)
            .ok_or(Error::resource("locals"))?;
    }
    let mut locals = Vec::new();
    locals
        .try_reserve(total)
        .map_err(|_| Error::resource("locals"))?;
    locals.extend_from_slice(args);
    for group in groups {
        let zero = local_zero_of(types, group.ty)?;
        for _ in 0..group.count {
            locals.push(zero);
        }
    }
    Ok(locals)
}

pub(super) fn enter(
    stack: &[Value],
    ctrls: &mut Vec<Frame>,
    params: u32,
    results: u32,
    end: u32,
    restart: Option<usize>,
    catches: Option<(u32, u32)>,
) -> Result<(), Error> {
    let param_count = to_index(params)?;
    if stack.len() < param_count {
        return Err(Error::broken("block params"));
    }
    ctrls.push(Frame {
        base: stack.len() - param_count,
        branch: if restart.is_some() { params } else { results },
        results,
        end: to_index(end)?,
        restart,
        catches,
    });
    Ok(())
}

enum Caught {
    /// `catch`. The depth's label receives the tag parameters.
    Tag(u32),
    /// `catch_ref`. The depth's label receives the parameters and one exnref.
    Ref(u32),
    /// `catch_all`. The depth's label receives nothing.
    All(u32),
    /// `catch_all_ref`. The depth's label receives one exnref.
    AllRef(u32),
}

fn handler_depth(offset: usize, label: u32) -> Result<u32, Error> {
    let rel = to_index(label)?;
    // Catch labels are encoded in the context outside the `try_table` itself,
    // so the target sits one frame past the handler's own frame.
    let depth = offset
        .checked_add(1)
        .and_then(|base| base.checked_add(rel))
        .ok_or(Error::broken("catch"))?;
    u32::try_from(depth).map_err(|_| Error::broken("catch"))
}

fn jump(
    depth: u32,
    stack: &mut Vec<Value>,
    ctrls: &mut Vec<Frame>,
    pc: &mut usize,
) -> Result<(), Error> {
    let depth = to_index(depth)?;
    if depth >= ctrls.len() {
        return Err(Error::broken("label"));
    }
    let index = ctrls.len() - 1 - depth;
    let frame = ctrls.get(index).ok_or(Error::broken("label"))?;
    let base = frame.base;
    let branch = to_index(frame.branch)?;
    let restart = frame.restart;
    let end = frame.end;
    if stack.len() < branch {
        return Err(Error::broken("branch"));
    }
    let kept = stack.split_off(stack.len() - branch);
    ctrls.truncate(index + 1);
    stack.truncate(base);
    stack.extend(kept);
    *pc = restart.unwrap_or(end);
    Ok(())
}

fn end_frame(stack: &mut Vec<Value>, ctrls: &mut Vec<Frame>) -> Result<Option<Vec<Value>>, Error> {
    let frame = ctrls.pop().ok_or(Error::broken("control"))?;
    let results = to_index(frame.results)?;
    let expected = frame
        .base
        .checked_add(results)
        .ok_or(Error::broken("results"))?;
    if stack.len() != expected {
        return Err(Error::broken("results"));
    }
    let kept = stack.split_off(frame.base);
    if ctrls.is_empty() {
        return Ok(Some(kept));
    }
    stack.extend(kept);
    Ok(None)
}

pub(super) fn pop(stack: &mut Vec<Value>) -> Result<Value, Error> {
    stack.pop().ok_or(Error::broken("operand stack"))
}

/// Pop a memory address or size operand. Validation keys operand types on
/// the memory's index type, so both widths are sound here: `i32` operands
/// zero-extend and `i64` operands are already full width.
pub(super) fn pop_addr(stack: &mut Vec<Value>) -> Result<u64, Error> {
    match pop(stack)? {
        Value::I32(bits) => Ok(u64::from(bits)),
        Value::I64(bits) => Ok(bits),
        _ => Err(Error::broken("memory operand")),
    }
}

pub(super) fn pop_i32(stack: &mut Vec<Value>) -> Result<u32, Error> {
    match pop(stack)? {
        Value::I32(bits) => Ok(bits),
        Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("i32 operand")),
    }
}

pub(super) fn pop_i64(stack: &mut Vec<Value>) -> Result<u64, Error> {
    match pop(stack)? {
        Value::I64(bits) => Ok(bits),
        Value::I32(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("i64 operand")),
    }
}

enum HeapRef {
    Func(Option<u32>),
    Exn(Option<u32>),
    Extern(Option<u64>),
    Null(crate::types::AbstractHeap),
    I31(u32),
    Struct(u32),
    Array(u32),
}

fn pop_heap_ref(stack: &mut Vec<Value>) -> Result<HeapRef, Error> {
    match pop(stack)? {
        Value::FuncRef(func) => Ok(HeapRef::Func(func)),
        Value::ExnRef(exn) => Ok(HeapRef::Exn(exn)),
        Value::ExternRef(reference) => Ok(HeapRef::Extern(reference)),
        Value::StructRef(index) => Ok(HeapRef::Struct(index)),
        Value::ArrayRef(index) => Ok(HeapRef::Array(index)),
        Value::NullRef(heap) => Ok(HeapRef::Null(heap)),
        Value::I31Ref(bits) => Ok(HeapRef::I31(bits)),
        Value::I32(_)
        | Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::ContRef(_) => Err(Error::broken("reference operand")),
    }
}

fn push_heap_ref(stack: &mut Vec<Value>, value: HeapRef) {
    match value {
        HeapRef::Func(func) => stack.push(Value::FuncRef(func)),
        HeapRef::Exn(exn) => stack.push(Value::ExnRef(exn)),
        HeapRef::Extern(reference) => stack.push(Value::ExternRef(reference)),
        HeapRef::Null(heap) => stack.push(Value::NullRef(heap)),
        HeapRef::I31(bits) => stack.push(Value::I31Ref(bits)),
        HeapRef::Struct(index) => stack.push(Value::StructRef(index)),
        HeapRef::Array(index) => stack.push(Value::ArrayRef(index)),
    }
}

pub(super) fn pop_funcref(stack: &mut Vec<Value>) -> Result<Option<u32>, Error> {
    match pop(stack)? {
        Value::FuncRef(func) => Ok(func),
        Value::NullRef(crate::types::AbstractHeap::NoFunc) => Ok(None),
        Value::I32(_)
        | Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("funcref operand")),
    }
}

pub(super) fn pop_externref(stack: &mut Vec<Value>) -> Result<Option<u64>, Error> {
    match pop(stack)? {
        Value::ExternRef(value) => Ok(value),
        Value::NullRef(crate::types::AbstractHeap::NoExtern) => Ok(None),
        Value::NullRef(_) => Err(Error::broken("externref operand")),
        Value::I32(_)
        | Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("externref operand")),
    }
}

/// Pop one continuation reference operand. Indexed-type null continuations
/// carry the `NullRef` representation, abstract ones `ContRef(None)`; both
/// are null and trap uniformly.
fn pop_contref(stack: &mut Vec<Value>) -> Result<Option<u32>, Error> {
    match pop(stack)? {
        Value::ContRef(cont) => Ok(cont),
        Value::NullRef(crate::types::AbstractHeap::Cont | crate::types::AbstractHeap::NoCont) => {
            Ok(None)
        }
        Value::NullRef(_) => Err(Error::broken("contref operand")),
        _ => Err(Error::broken("contref operand")),
    }
}

fn pop_exnref(stack: &mut Vec<Value>) -> Result<Option<u32>, Error> {
    match pop(stack)? {
        Value::ExnRef(exn) => Ok(exn),
        Value::NullRef(crate::types::AbstractHeap::NoExn) => Ok(None),
        Value::NullRef(_) => Err(Error::broken("exnref operand")),
        Value::I32(_)
        | Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExternRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_)
        | Value::ContRef(_) => Err(Error::broken("exnref operand")),
    }
}

pub(super) fn pop_args(stack: &mut Vec<Value>, count: usize) -> Result<Vec<Value>, Error> {
    if stack.len() < count {
        return Err(Error::broken("call"));
    }
    Ok(stack.split_off(stack.len() - count))
}
