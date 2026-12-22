use super::*;

impl Compiler {
    pub(super) fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), CompileError> {
        self.check_stack()?;
        match stmt {
            Stmt::Empty | Stmt::Debugger => {
                if matches!(stmt, Stmt::Debugger) {
                    self.emit(Op::Debugger);
                }
                Ok(())
            }
            Stmt::Block(body) => {
                // A block that declares no lexical binding gets no environment:
                // the one it would create is empty, and an empty declarative
                // environment is unobservable — nothing can name a binding in
                // it, `var` still instantiates in the variable environment, and
                // a nested `eval` declares into its own environment. Skipping
                // the per-entry allocation matters because a block inside a
                // loop would otherwise allocate one cell per iteration.
                if block_declares_lexicals(body) {
                    self.enter();
                    self.compile_scope(body, ScopeKind::Block)?;
                    self.leave();
                } else {
                    self.compile_scope(body, ScopeKind::Block)?;
                }
                Ok(())
            }
            Stmt::Expr(expr) => {
                let value = self.compile_expr(expr)?;
                if self.completing {
                    self.emit(Op::SetCompletion { src: value });
                }
                Ok(())
            }
            Stmt::Var { kind, decls } => self.compile_var(*kind, decls),
            Stmt::If {
                test,
                consequent,
                alternate,
            } => self.compile_if(test, consequent, alternate.as_deref()),
            Stmt::While { test, body } => self.compile_while(test, body, Vec::new()),
            Stmt::Do { body, test } => self.compile_do(body, test, Vec::new()),
            Stmt::For {
                init,
                test,
                update,
                body,
            } => self.compile_for(
                init.as_ref(),
                test.as_ref(),
                update.as_ref(),
                body,
                Vec::new(),
            ),
            Stmt::ForIn { left, right, body } => self.compile_for_in(left, right, body, Vec::new()),
            Stmt::ForOf {
                left,
                right,
                body,
                is_await,
            } => self.compile_for_of(left, right, body, Vec::new(), *is_await),
            Stmt::Continue(label) => self.jump_loop(label.as_deref(), true),
            Stmt::Break(label) => self.jump_loop(label.as_deref(), false),
            Stmt::Return(expr) => {
                if self.functions[self.current].script {
                    return Err(err("'return' is not allowed at script level"));
                }
                let src = if let Some(expr) = expr {
                    let value = self.compile_expr(expr)?;
                    // ECMA-262 §13.10.1 step 3: an explicit return expression in
                    // an async generator awaits before the completion crosses
                    // the generator boundary. Bare `return;` and implicit
                    // completion carry no await at all.
                    if self.functions[self.current].is_async
                        && self.functions[self.current].is_generator
                    {
                        let dst = self.reg()?;
                        self.emit(Op::Await { dst, src: value });
                        dst
                    } else {
                        value
                    }
                } else {
                    let dst = self.reg()?;
                    self.emit(Op::LoadUndef { dst });
                    dst
                };
                self.emit(Op::Return { src });
                Ok(())
            }
            Stmt::Throw(expr) => {
                let src = self.compile_expr(expr)?;
                self.emit(Op::Throw { src });
                Ok(())
            }
            Stmt::Try {
                block,
                handler,
                finalizer,
            } => self.compile_try(block, handler.as_ref(), finalizer.as_ref()),
            Stmt::Function { func, annex_b } => {
                let Some(name) = &func.name else {
                    return Err(err("function declaration requires a name"));
                };
                if self.copy_fn.iter().any(|found| found == name) {
                    // The closure already lives in the block-local binding —
                    // the statement's evaluation copies the binding's current
                    // value across to the variable environment (§B.3.2); when
                    // the hoist was suppressed no var binding exists and the
                    // copy is a no-op.
                    let src = self.reg()?;
                    let name_id = self.name_id(name)?;
                    self.emit(Op::GetName {
                        dst: src,
                        name: name_id,
                    });
                    self.emit(Op::SetVarName { name: name_id, src });
                    return Ok(());
                }
                if self.skip_fn.iter().any(|found| found == name) {
                    return Ok(());
                }
                // ECMA-262 §14.1.1 / Annex B.3.3. A strict `if (test) function f` is an early error.
                // Sloppy statement-position functions are vars, initialized when the statement runs.
                if self.functions[self.current].strict && !annex_b {
                    return Err(err(
                        "function declarations in strict mode must be at the top level or inside a block",
                    ));
                }
                let value = self.compile_func(func, Role::Function, None)?;
                self.set_name(name, value)
            }
            Stmt::Class(class) => self.compile_class_stmt(class),
            Stmt::Switch {
                discriminant,
                cases,
            } => self.compile_switch(discriminant, cases, Vec::new()),
            Stmt::Label { name, body } => self.compile_label(name, body),
            Stmt::With { object, body } => {
                if self.functions[self.current].strict {
                    return Err(err("'with' is not allowed in strict mode"));
                }
                // §14.11 step 10: a with body that completes with the empty
                // value still yields `undefined`, so the completion register
                // resets before entry exactly as it does for the other
                // composite statements.
                self.reset_completion()?;
                let obj = self.compile_expr(object)?;
                self.emit(Op::EnterWith { obj });
                self.env_depth += 1;
                self.with_depth += 1;
                let res = self.compile_stmt(body);
                self.with_depth -= 1;
                res?;
                self.leave();
                Ok(())
            }
            Stmt::Module(item) => self.compile_module_item(item),
        }
    }

    fn compile_module_item(&mut self, item: &ModuleItem) -> Result<(), CompileError> {
        match item {
            ModuleItem::Import { .. }
            | ModuleItem::ExportNames { .. }
            | ModuleItem::ExportAll { .. } => Ok(()),
            ModuleItem::ExportDecl(stmt) => {
                if let Stmt::Function { func, .. } = stmt.as_ref()
                    && let Some(name) = &func.name
                    && self.skip_fn.iter().any(|found| found == name)
                {
                    return Ok(());
                }
                self.compile_stmt(stmt)
            }
            ModuleItem::ExportDefault { decl, expr } => {
                if let Some(stmt) = decl {
                    if matches!(stmt.as_ref(), Stmt::Function { .. }) {
                        return Ok(());
                    }
                    if let Stmt::Class(class) = stmt.as_ref() {
                        let hint = class.name.as_deref().or(Some("default"));
                        let value = self.compile_class(class, hint)?;
                        if let Some(name) = &class.name {
                            self.init_name(name, value)?;
                        }
                        return self.init_name("*default*", value);
                    }
                    return self.compile_stmt(stmt);
                }
                let Some(expr) = expr else {
                    return Err(err("export default has no value"));
                };
                let value = self.compile_expr_infer(expr, "default")?;
                self.init_name("*default*", value)
            }
        }
    }

    pub(super) fn link_default_exports(&mut self, stmts: &[Stmt]) -> Result<(), CompileError> {
        for stmt in stmts {
            let Stmt::Module(ModuleItem::ExportDefault {
                decl: Some(inner), ..
            }) = stmt
            else {
                continue;
            };
            let Stmt::Function { func, .. } = inner.as_ref() else {
                continue;
            };
            let Some(name) = &func.name else {
                continue;
            };
            if name == "*default*" {
                continue;
            }
            let src = self.reg()?;
            let id = self.name_id(name)?;
            self.emit(Op::GetName { dst: src, name: id });
            self.init_name("*default*", src)?;
        }
        Ok(())
    }

    fn compile_var(&mut self, kind: VarKind, decls: &[VarDecl]) -> Result<(), CompileError> {
        for decl in decls {
            let dest = match kind {
                VarKind::Var => Dest::Var,
                VarKind::Let => Dest::Let,
                VarKind::Const | VarKind::Using | VarKind::AwaitUsing => Dest::Const,
            };
            if let Some(init) = &decl.init {
                // ECMA-262 §14.3.2.1: `var` resolves the binding before the
                // initializer runs. Inside `with`, that captures the object
                // binding so a later `delete` cannot retarget the write.
                if matches!(kind, VarKind::Var)
                    && let Binding::Ident(name) = &decl.binding
                {
                    self.declare(name, DECL_VAR)?;
                    let base = self.reg()?;
                    let name_id = self.name_id(name)?;
                    self.emit(Op::ResolveNameRef {
                        dst: base,
                        name: name_id,
                    });
                    let value = match Self::binding_hint(&decl.binding) {
                        Some(hint) => self.compile_expr_infer(init, hint)?,
                        None => self.compile_expr(init)?,
                    };
                    self.emit(Op::SetNameRef {
                        name: name_id,
                        ref_obj: base,
                        src: value,
                    });
                    continue;
                }
                let value = match Self::binding_hint(&decl.binding) {
                    Some(hint) => self.compile_expr_infer(init, hint)?,
                    None => self.compile_expr(init)?,
                };
                if matches!(kind, VarKind::Using | VarKind::AwaitUsing) {
                    // ECMA-262 §14.3.3.1: the resource validates and captures
                    // its dispose method before the binding initializes, so a
                    // non-disposable acquisition throws while the name is
                    // still uninitialized. The value copies into the scope's
                    // pre-allocated pair — the disposal sequence never reads
                    // the binding itself, sidestepping TDZ entirely.
                    let (method_reg, value_reg) = {
                        let frame = self
                            .using_frames
                            .last_mut()
                            .ok_or_else(|| err("using declaration outside a disposal scope"))?;
                        let entry = frame
                            .entries
                            .get(frame.cursor)
                            .ok_or_else(|| err("using declarator without a disposal slot"))?;
                        let pair = (entry.method, entry.value);
                        frame.cursor += 1;
                        pair
                    };
                    if matches!(kind, VarKind::AwaitUsing) {
                        self.emit(Op::UsingAcquireAsync {
                            dst: method_reg,
                            src: value,
                        });
                    } else {
                        self.emit(Op::UsingAcquire {
                            dst: method_reg,
                            src: value,
                        });
                    }
                    self.emit(Op::Move {
                        dst: value_reg,
                        src: value,
                    });
                }
                self.bind(&decl.binding, value, dest)?;
            } else if kind != VarKind::Var {
                // LexicalBinding without an initializer is initialized to
                // undefined (ECMA-262 §14.3.1.2). `const` without an
                // initializer is rejected by the parser before this point.
                let value = self.reg()?;
                self.emit(Op::LoadUndef { dst: value });
                self.bind(&decl.binding, value, dest)?;
            }
        }
        Ok(())
    }

    /// ECMA-262 UpdateEmpty semantics: composite statements complete with
    /// `undefined` — never the empty completion — when their bodies produce
    /// no value, so the completion register resets before the statement runs.
    /// Value-producing statements inside the body overwrite it afterward.
    fn reset_completion(&mut self) -> Result<(), CompileError> {
        if self.completing {
            let reg = self.reg()?;
            self.emit(Op::LoadUndef { dst: reg });
            self.emit(Op::SetCompletion { src: reg });
        }
        Ok(())
    }

    /// If-clause statement positions holding a bare sloppy function compile
    /// as if the function were the sole item of a synthetic block — the
    /// synthetic scope carries its block-local binding while the annex-B
    /// hoist plus copy still apply (ECMA-262 §B.3.3).
    fn compile_if_body(&mut self, stmt: &Stmt) -> Result<(), CompileError> {
        let sloppy = !self.functions[self.current].strict;
        if sloppy {
            if let Stmt::Function { func, .. } = stmt {
                if !func.is_generator && !func.is_async && func.name.is_some() {
                    // The parser marks statement positions `annex_b: false`
                    // since the flag tracks block membership — but the
                    // synthetic block *is* the annex-B production (§B.3.3),
                    // so the copy compiled here carries the flag itself.
                    if stack::remaining() / COPY_WALK_FACTOR <= self.walk_bytes {
                        return Err(err(stack::EXHAUSTED_MESSAGE));
                    }
                    let fixed = Stmt::Function {
                        func: func.clone(),
                        annex_b: true,
                    };
                    self.enter();
                    self.compile_scope(std::slice::from_ref(&fixed), ScopeKind::Block)?;
                    self.leave();
                    return Ok(());
                }
            }
        }
        self.compile_stmt(stmt)
    }

    fn compile_if(
        &mut self,
        test: &Expr,
        consequent: &Stmt,
        alternate: Option<&Stmt>,
    ) -> Result<(), CompileError> {
        let strict = self.functions[self.current].strict;
        reject_bare_lexical(consequent, strict, false)?;
        self.reset_completion()?;
        if let Some(alt) = alternate {
            reject_bare_lexical(alt, strict, false)?;
        }
        let test = self.compile_expr(test)?;
        let else_jump = self.jump_if(test, WHEN_FALSY);
        self.compile_if_body(consequent)?;
        if let Some(alt) = alternate {
            let end_jump = self.jump(0);
            let else_pc = self.here()?;
            self.patch(else_jump, else_pc)?;
            self.compile_if_body(alt)?;
            let end_pc = self.here()?;
            self.patch(end_jump, end_pc)?;
        } else {
            let end_pc = self.here()?;
            self.patch(else_jump, end_pc)?;
        }
        Ok(())
    }

    fn compile_while(
        &mut self,
        test: &Expr,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        reject_bare_lexical(body, self.functions[self.current].strict, true)?;
        self.reset_completion()?;
        let loop_pc = self.here()?;
        let test = self.compile_expr(test)?;
        let end_jump = self.jump_if(test, WHEN_FALSY);
        self.push_loop(labels, self.env_depth, self.env_depth, true, None);
        self.compile_stmt(body)?;
        let _ = self.jump(loop_pc);
        let end_pc = self.here()?;
        self.patch(end_jump, end_pc)?;
        self.finish_loop(loop_pc, end_pc)
    }

    fn compile_do(
        &mut self,
        body: &Stmt,
        test: &Expr,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        reject_bare_lexical(body, self.functions[self.current].strict, true)?;
        self.reset_completion()?;
        let loop_pc = self.here()?;
        self.push_loop(labels, self.env_depth, self.env_depth, true, None);
        self.compile_stmt(body)?;
        let continue_pc = self.here()?;
        let test = self.compile_expr(test)?;
        let again = self.jump_if(test, WHEN_TRUTHY);
        self.patch(again, loop_pc)?;
        let end_pc = self.here()?;
        self.patch_continues_to(continue_pc)?;
        self.finish_breaks(end_pc)
    }

    fn compile_for(
        &mut self,
        init: Option<&ForInit>,
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        reject_bare_lexical(body, self.functions[self.current].strict, true)?;
        self.reset_completion()?;
        let lexical = matches!(
            init,
            Some(ForInit::Decl {
                kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                ..
            })
        );
        if let Some(ForInit::Decl {
            kind: VarKind::Var,
            decls,
        }) = init
        {
            self.compile_var(VarKind::Var, decls)?;
        } else if let Some(ForInit::Expr(expr)) = init {
            let _ = self.compile_expr(expr)?;
        }
        if lexical {
            let ForInit::Decl { kind, decls } =
                init.ok_or_else(|| err("missing for initializer"))?
            else {
                return Err(err("missing for lexical initializer"));
            };
            if matches!(kind, VarKind::Using | VarKind::AwaitUsing) {
                return self.compile_for_using(*kind, decls, test, update, body, labels);
            }
            self.compile_for_lexical(*kind, decls, test, update, body, labels)
        } else {
            self.compile_for_plain(test, update, body, labels)
        }
    }

    /// C-style `for (using x = …;;)`: the resource acquires once in the
    /// loop's own scope and disposes when the loop completes — exhaustion,
    /// break, return, or throw — so the loop compiles inside a try/finally
    /// whose depth padding comes from the scope the binding lives in
    /// (ECMA-262 §14.7.4.1 with §14.3.3).
    fn compile_for_using(
        &mut self,
        kind: VarKind,
        decls: &[VarDecl],
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        self.enter();
        let is_async = matches!(kind, VarKind::AwaitUsing);
        let mut entries = Vec::new();
        // The region opens before the first acquisition: when a later
        // initializer throws, the resources already acquired must still
        // dispose — and the undefined-method witness in each unacquired
        // register pair keeps the sequence exact (ECMA-262 §14.3.3.1).
        let try_at = self.emit(Op::Try {
            catch_pc: u32::MAX,
            finally_pc: u32::MAX,
            end_pc: 0,
        });
        for decl in decls {
            let value = if let Some(init) = &decl.init {
                self.compile_expr(init)?
            } else {
                return Err(err("using declaration requires an initializer"));
            };
            let method = self.reg()?;
            let value_reg = self.reg()?;
            let scratch = self.reg()?;
            self.emit(Op::LoadBool {
                dst: method,
                value: false,
            });
            if is_async {
                self.emit(Op::UsingAcquireAsync {
                    dst: method,
                    src: value,
                });
            } else {
                self.emit(Op::UsingAcquire {
                    dst: method,
                    src: value,
                });
            }
            self.emit(Op::Move {
                dst: value_reg,
                src: value,
            });
            self.declare_binding(&decl.binding, VarKind::Const)?;
            self.bind(&decl.binding, value, Dest::Const)?;
            entries.push((method, value_reg, scratch));
        }
        self.compile_for_plain(test, update, body, labels)?;
        self.emit(Op::TryEnd);
        let finally_pc = self.here()?;
        for (method, value_reg, scratch) in entries.iter().rev() {
            if is_async {
                self.emit(Op::DisposeAsync {
                    method: *method,
                    value: *value_reg,
                    scratch: *scratch,
                });
            } else {
                self.emit(Op::Dispose {
                    method: *method,
                    value: *value_reg,
                });
            }
        }
        self.emit(Op::FinallyEnd);
        let end_pc = self.here()?;
        let op = self.functions[self.current]
            .ops
            .get_mut(try_at)
            .ok_or_else(|| err("missing try"))?;
        if let Op::Try {
            catch_pc,
            finally_pc: finally_slot,
            end_pc: end_slot,
        } = op
        {
            *catch_pc = u32::MAX;
            *finally_slot = finally_pc;
            *end_slot = end_pc;
        }
        self.leave();
        Ok(())
    }

    fn compile_for_plain(
        &mut self,
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        let loop_pc = self.here()?;
        let end_jump = if let Some(test) = test {
            let value = self.compile_expr(test)?;
            Some(self.jump_if(value, WHEN_FALSY))
        } else {
            None
        };
        let continue_depth = self.env_depth;
        self.push_loop(labels, self.env_depth, continue_depth, true, None);
        self.compile_stmt(body)?;
        let continue_pc = self.here()?;
        if let Some(update) = update {
            let _ = self.compile_expr(update)?;
        }
        let _ = self.jump(loop_pc);
        let end_pc = self.here()?;
        if let Some(index) = end_jump {
            self.patch(index, end_pc)?;
        }
        self.patch_continues_to(continue_pc)?;
        self.finish_breaks(end_pc)
    }

    /// Per-iteration environment for `for (let/const ...)`.
    ///
    /// ECMA-262 §14.7.4.3. The body closes over the environment from before the
    /// update; the update runs in a fresh environment whose result feeds the next copy.
    fn compile_for_lexical(
        &mut self,
        kind: VarKind,
        decls: &[VarDecl],
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        self.reject_for_head_var_collisions(decls, body)?;
        // Per-iteration copy semantics are observable only through a closure
        // (or direct `eval`) that retains an earlier iteration's binding.
        // Without one, the loop runs in a single environment exactly as a
        // `var` loop does; the copies could never be distinguished.
        if !decls.iter().any(decl_captures)
            && !test.is_some_and(expr_captures)
            && !update.is_some_and(expr_captures)
            && !stmt_captures(body)
        {
            return self.compile_for_lexical_flat(kind, decls, test, update, body, labels);
        }
        // Per-iteration copy semantics (ECMA-262 §14.7.4.3): the initializer
        // destructures exactly once; every later iteration creates fresh
        // bindings initialized by copying the previous iteration's values by
        // NAME — never by re-destructuring the original source. The carried
        // slots therefore hold one register per bound name rather than the
        // destructuring source.
        type Carried = (Vec<String>, Vec<(String, u32)>);
        let mut carried: Vec<Carried> = Vec::new();
        self.enter();
        for decl in decls {
            let mut names = Vec::new();
            bound_names(&decl.binding, &mut names);
            // A classic for-loop `let` may omit the initializer; the binding
            // starts undefined exactly as a no-initializer lexical declaration
            // does, and the per-iteration copies proceed by name either way
            // (ECMA-262 §14.7.4.3 step 2, §14.3.1.2). `const` without an
            // initializer is a parse error before compilation.
            let value = if let Some(init) = &decl.init {
                self.compile_expr(init)?
            } else {
                if matches!(kind, VarKind::Const) {
                    // `for (const x; ...)` omits the required initializer —
                    // the per-iteration form only forgives `let`
                    // (ECMA-262 §14.7.4.1 early error, §14.3.1).
                    return Err(err("missing initializer in for-loop lexical declaration"));
                }
                let dst = self.reg()?;
                self.emit(Op::LoadUndef { dst });
                dst
            };
            self.declare_binding(&decl.binding, kind)?;
            self.bind(&decl.binding, value, dest_kind(kind))?;
            let mut slots = Vec::new();
            for name in &names {
                let dst = self.reg()?;
                let name_id = self.name_id(name)?;
                self.emit(Op::GetName { dst, name: name_id });
                slots.push((name.clone(), dst));
            }
            carried.push((names, slots));
        }
        self.leave();
        let loop_pc = self.here()?;
        let body_depth = self.env_depth + 1;
        self.enter();
        for (names, slots) in &carried {
            for (name, slot) in names.iter().zip(slots.iter()) {
                self.declare(
                    name,
                    if matches!(kind, VarKind::Const) {
                        DECL_CONST
                    } else {
                        DECL_LET
                    },
                )?;
                self.init_name(name, slot.1)?;
            }
        }
        let end_jump = if let Some(test) = test {
            let value = self.compile_expr(test)?;
            Some(self.jump_if(value, WHEN_FALSY))
        } else {
            None
        };
        self.push_loop(labels, self.env_depth - 1, body_depth, true, None);
        self.compile_stmt(body)?;
        let continue_pc = self.here()?;
        // Copy every bound name forward: read the values out of the closing
        // iteration environment, open the next one, and initialize the fresh
        // bindings there before the update expression runs (ECMA-262
        // §14.7.4.4 — the update evaluates in the new iteration's scope).
        let mut temps = Vec::new();
        for (names, _) in &carried {
            let mut regs = Vec::new();
            for name in names {
                let dst = self.reg()?;
                let name_id = self.name_id(name)?;
                self.emit(Op::GetName { dst, name: name_id });
                regs.push((name.clone(), dst));
            }
            temps.push(regs);
        }
        self.leave();
        self.enter();
        for regs in &temps {
            for (name, reg) in regs {
                self.declare(
                    name,
                    if matches!(kind, VarKind::Const) {
                        DECL_CONST
                    } else {
                        DECL_LET
                    },
                )?;
                self.init_name(name, *reg)?;
            }
        }
        if let Some(update) = update {
            let _ = self.compile_expr(update)?;
        }
        // After the update, capture the values back into the carried slots so
        // the next loop-top copy observes them.
        for (index, (names, _)) in carried.iter().enumerate() {
            for (name, slot) in names.iter().zip(carried[index].1.iter()) {
                let src = self.reg()?;
                let name_id = self.name_id(name)?;
                self.emit(Op::GetName {
                    dst: src,
                    name: name_id,
                });
                self.emit(Op::Move { dst: slot.1, src });
            }
        }
        self.leave();
        let _ = self.jump(loop_pc);
        if let Some(index) = end_jump {
            // The test-false path is still inside the body environment. The compiler
            // depth is already balanced by the normal-path LeaveEnv.
            let cleanup = self.here()?;
            self.emit(Op::LeaveEnv);
            self.patch(index, cleanup)?;
        }
        self.patch_continues_to(continue_pc)?;
        self.finish_breaks(self.here()?)
    }

    /// `for (let …)` whose bindings nothing can capture: one environment for
    /// the whole loop.
    ///
    /// Spec: ECMA-262 §14.7.4.3 — a fresh environment per iteration is
    /// observable only through a closure or direct `eval` that retains an
    /// earlier iteration's binding, and [`Self::compile_for_lexical`] only
    /// takes this path when none can occur. The loop is then exactly a plain
    /// loop over one lexical environment.
    fn compile_for_lexical_flat(
        &mut self,
        kind: VarKind,
        decls: &[VarDecl],
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        self.enter();
        for decl in decls {
            let value = if let Some(init) = &decl.init {
                self.compile_expr(init)?
            } else {
                if matches!(kind, VarKind::Const) {
                    // `for (const x; ...)` omits the required initializer —
                    // the per-iteration form only forgives `let`
                    // (ECMA-262 §14.7.4.1 early error, §14.3.1).
                    return Err(err("missing initializer in for-loop lexical declaration"));
                }
                let dst = self.reg()?;
                self.emit(Op::LoadUndef { dst });
                dst
            };
            self.declare_binding(&decl.binding, kind)?;
            self.bind(&decl.binding, value, dest_kind(kind))?;
        }
        let result = self.compile_for_plain(test, update, body, labels);
        self.leave();
        result
    }

    /// ECMA-262 §14.7.5.4/§14.7.5.6 early errors: a lexical loop head's
    /// bound names must not collide with the body's var-declared names.
    /// Genuine vars only — same-named block functions suppress their annex-B
    /// hoist rather than erroring, exactly as the classic-for path handles.
    /// ECMA-262 §14.7.4.1 early error: a classic `for` head's lexical bound
    /// names must not occur in the var-declared names of the body.
    ///
    /// Loop-header lexicals suppress the annex-B hoist of a same-named block
    /// function in the body rather than colliding with it (ECMA-262 §B.3.2),
    /// so only genuine vars count. Both the per-iteration and the flat loop
    /// lowering run this check.
    fn reject_for_head_var_collisions(
        &self,
        decls: &[VarDecl],
        body: &Stmt,
    ) -> Result<(), CompileError> {
        let mut head_names = Vec::new();
        for decl in decls {
            bound_names(&decl.binding, &mut head_names);
        }
        let mut body_vars = Vec::new();
        let strict = self.functions[self.current].strict;
        collect_vars_stmt(body, &mut body_vars, strict, true, &head_names);
        for name in &head_names {
            if body_vars.iter().any(|found| found == name) {
                return Err(err(format!(
                    "identifier '{name}' has already been declared"
                )));
            }
        }
        Ok(())
    }

    fn reject_head_var_collisions(&self, left: &ForLeft, body: &Stmt) -> Result<(), CompileError> {
        if let ForLeft::Decl {
            kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
            binding,
            ..
        } = left
        {
            let mut head_names = Vec::new();
            bound_names(binding, &mut head_names);
            let mut body_vars = Vec::new();
            let strict = self.functions[self.current].strict;
            collect_vars_stmt(body, &mut body_vars, strict, true, &head_names);
            for name in &head_names {
                if body_vars.iter().any(|found| found == name) {
                    return Err(err(format!(
                        "identifier '{name}' has already been declared"
                    )));
                }
            }
        }
        Ok(())
    }

    fn compile_for_in(
        &mut self,
        left: &ForLeft,
        right: &Expr,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        reject_bare_lexical(body, self.functions[self.current].strict, true)?;
        self.reject_head_var_collisions(left, body)?;
        self.reset_completion()?;
        let lexical = matches!(
            left,
            ForLeft::Decl {
                kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                ..
            }
        );
        // Same head-evaluation TDZ scope as for-of (ECMA-262 §14.7.5.6).
        if lexical {
            self.enter();
            if let ForLeft::Decl { kind, binding, .. } = left {
                self.declare_binding(binding, *kind)?;
            }
        }
        if let ForLeft::Decl {
            kind: VarKind::Var,
            binding: Binding::Ident(name),
            init: Some(init),
        } = left
        {
            // Annex B.3.5: the initializer runs once, before the right-hand
            // side, and the binding keeps that value when the loop is empty.
            if self.functions[self.current].strict {
                return Err(err("for-in initializer is not allowed in strict mode"));
            }
            let value = self.compile_expr(init)?;
            self.set_name(name, value)?;
        }
        let obj = self.compile_expr(right)?;
        let iter = self.reg()?;
        self.emit(Op::ForIn { dst: iter, obj });
        let loop_pc = self.here()?;
        let key = self.reg()?;
        let done = self.emit(Op::ForInNext {
            dst: key,
            iter,
            done_pc: 0,
        });
        let outer = self.env_depth;
        if lexical {
            self.enter();
        }
        self.bind_for_left(left, key)?;
        self.push_loop(labels, outer, outer, true, None);
        self.compile_stmt(body)?;
        if lexical {
            self.leave();
        }
        let _ = self.jump(loop_pc);
        let end_pc = self.here()?;
        self.patch(done, end_pc)?;
        let result = self.finish_loop(loop_pc, end_pc);
        if lexical {
            self.leave();
        }
        result
    }

    fn compile_for_of(
        &mut self,
        left: &ForLeft,
        right: &Expr,
        body: &Stmt,
        labels: Vec<String>,
        is_await: bool,
    ) -> Result<(), CompileError> {
        reject_bare_lexical(body, self.functions[self.current].strict, true)?;
        self.reject_head_var_collisions(left, body)?;
        self.reset_completion()?;
        if is_await {
            return self.compile_for_await_of(left, right, body, labels);
        }
        let lexical = matches!(
            left,
            ForLeft::Decl {
                kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                ..
            }
        );
        // Spec: ECMA-262 §14.7.5.6 (`ForIn/OfHeadEvaluation`) — a lexical head
        // declaration instantiates its bindings in a fresh environment before
        // the right side evaluates, so a self-referencing expression like
        // `for (const x of [x])` reads the uninitialized binding and throws.
        if lexical {
            self.enter();
            if let ForLeft::Decl { kind, binding, .. } = left {
                self.declare_binding(binding, *kind)?;
            }
        }
        let iterable = self.compile_expr(right)?;
        let iter = self.reg()?;
        let next_fn = self.reg()?;
        self.emit(Op::GetIterator {
            dst: iter,
            next: next_fn,
            src: iterable,
        });
        // ECMA-262 §14.7.5.6/§7.4.8 — IteratorClose runs on every abrupt
        // completion of the loop body: throw, return, break — but never when
        // the iterator exhausts. Routing the whole loop through a synthetic
        // finally region makes the ordering correct by construction: nested
        // finally blocks run first, the close follows as the completion
        // unwinds, and a throwing close supersedes exactly as a user-written
        // ECMA-262 §14.7.5.6/§7.4.8 — IteratorClose runs exactly when the
        // loop BODY completes abruptly: throw, return, break, binding
        // errors. Errors from the iteration machinery itself — next() or
        // result inspection — bypass the close, so the step happens outside
        // the guarded region and the body is guarded per iteration. The
        // body_done flag distinguishes normal completion (iterate on) from
        // abrupt ones in the finally region, whose interception ordering is
        // correct by construction for nested finally blocks. The wrap scope
        // exists purely for depth: the try record's env_len must sit
        // strictly deeper than the break unwind target, or the strict-
        // inequality interception scan never routes exits into the close.
        let pre_depth = self.env_depth;
        self.enter();
        let body_done = self.reg()?;
        // A using head binds one resource per iteration; its disposal hooks
        // the same per-iteration finally region as the iterator close, so
        // normal iterations dispose exactly as abrupt ones do. The register
        // triple is shared across iterations and reset at region entry — an
        // acquisition failure leaves it undefined rather than double-disposing
        // the previous iteration's resource.
        let using_head = matches!(
            left,
            ForLeft::Decl {
                kind: VarKind::Using | VarKind::AwaitUsing,
                ..
            }
        );
        let using_async = matches!(
            left,
            ForLeft::Decl {
                kind: VarKind::AwaitUsing,
                ..
            }
        );
        let using_regs = if using_head {
            let method = self.reg()?;
            let value_reg = self.reg()?;
            let scratch = self.reg()?;
            Some((method, value_reg, scratch))
        } else {
            None
        };
        let loop_pc = self.here()?;
        let value = self.reg()?;
        let done = self.emit(Op::IterStep {
            dst: value,
            iter,
            next: next_fn,
            done_pc: 0,
        });
        let inner_depth = self.env_depth;
        // Every iteration enters a fresh scope, lexical head or not: the
        // continue unwind must find the close region strictly deeper than
        // its target so the interception scan retires the record through
        // the finally path — with the iteration's flag preset the close
        // itself stays silent. Uniform depth keeps var- and let-headed
        // loops on one code path.
        self.enter();
        let try_at = self.emit(Op::Try {
            catch_pc: u32::MAX,
            finally_pc: u32::MAX,
            end_pc: 0,
        });
        self.emit(Op::LoadBool {
            dst: body_done,
            value: false,
        });
        self.bind_for_left(left, value)?;
        if let Some((method_reg, value_reg, _)) = using_regs {
            self.emit(Op::LoadBool {
                dst: method_reg,
                value: false,
            });
            if using_async {
                self.emit(Op::UsingAcquireAsync {
                    dst: method_reg,
                    src: value,
                });
            } else {
                self.emit(Op::UsingAcquire {
                    dst: method_reg,
                    src: value,
                });
            }
            self.emit(Op::Move {
                dst: value_reg,
                src: value,
            });
        }
        self.push_loop_close(
            labels,
            pre_depth,
            inner_depth,
            true,
            Some(iter),
            true,
            Some(body_done),
        );
        self.compile_stmt(body)?;
        self.emit(Op::LoadBool {
            dst: body_done,
            value: true,
        });
        self.emit(Op::TryEnd);
        let after_try = self.here()?;
        // Normal completion reaches here through the finally region with the
        // iteration environment still active — the close skips and the
        // per-iteration scope exits before stepping again. Abrupt exits
        // unwind past both leaves through the runtime's env restoration.
        self.leave();
        let _ = self.jump(loop_pc);
        let finally_pc = self.here()?;
        if let Some((method_reg, value_reg, scratch)) = using_regs {
            if using_async {
                self.emit(Op::DisposeAsync {
                    method: method_reg,
                    value: value_reg,
                    scratch,
                });
            } else {
                self.emit(Op::Dispose {
                    method: method_reg,
                    value: value_reg,
                });
            }
        }
        let skip_close = self.jump_if(body_done, WHEN_TRUTHY);
        self.emit(Op::IterClose { iter });
        let after_close = self.here()?;
        self.patch(skip_close, after_close)?;
        self.emit(Op::FinallyEnd);
        let done_pc = self.here()?;
        self.patch(done, done_pc)?;
        {
            let op = self.functions[self.current]
                .ops
                .get_mut(try_at)
                .ok_or_else(|| err("missing try"))?;
            if let Op::Try {
                catch_pc,
                finally_pc: finally_slot,
                end_pc: end_slot,
            } = op
            {
                *catch_pc = u32::MAX;
                *finally_slot = finally_pc;
                *end_slot = after_try;
            }
        }
        self.leave();
        let after_leave = self.here()?;
        let result = self.finish_loop(loop_pc, after_leave);
        if lexical {
            self.leave();
        }
        result
    }

    /// `for await (… of …)` (ECMA-262 §14.7.5.7): each step calls the
    /// iterator's `next`, awaits the result promise, and reads `done`/`value`
    /// off the resolved object. Iterator acquisition uses the same protocol
    /// walk as sync iteration — async iterators chain `Symbol.iterator` to
    /// `this` through `%IteratorPrototype%`, while sync iterables step through
    /// their own `next` and have their results awaited, which matches the
    /// async-from-sync wrapper's observable stepping order.
    fn compile_for_await_of(
        &mut self,
        left: &ForLeft,
        right: &Expr,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        reject_bare_lexical(body, self.functions[self.current].strict, true)?;
        self.reject_head_var_collisions(left, body)?;
        self.reset_completion()?;
        let iterable = self.compile_expr(right)?;
        let iter = self.reg()?;
        self.emit(Op::GetAsyncIterator {
            dst: iter,
            src: iterable,
        });
        // Wrap scope and flag live outside the loop cycle — see compile_for_of
        // for the close architecture this mirrors.
        let pre_depth = self.env_depth;
        self.enter();
        let body_done = self.reg()?;
        // The using-head disposal integration mirrors compile_for_of —
        // acquisition per iteration inside the region, disposal ahead of the
        // close gate in its finally.
        let using_head = matches!(
            left,
            ForLeft::Decl {
                kind: VarKind::Using | VarKind::AwaitUsing,
                ..
            }
        );
        let using_async = matches!(
            left,
            ForLeft::Decl {
                kind: VarKind::AwaitUsing,
                ..
            }
        );
        let using_regs = if using_head {
            let method = self.reg()?;
            let value_reg = self.reg()?;
            let scratch = self.reg()?;
            Some((method, value_reg, scratch))
        } else {
            None
        };
        let loop_pc = self.here()?;
        // result = await iter.next()
        let next_method = self.reg()?;
        let key_next = self.load_string("next")?;
        self.emit(Op::GetProp {
            dst: next_method,
            obj: iter,
            key: key_next,
        });
        let raw = self.reg()?;
        self.emit(Op::ArgMark);
        self.emit(Op::Call {
            dst: raw,
            callee: next_method,
            this_reg: iter,
            mode: CALL_METHOD,
        });
        let resolved = self.reg()?;
        self.emit(Op::Await {
            dst: resolved,
            src: raw,
        });
        // if resolved.done → exit
        let done_val = self.reg()?;
        let key_done = self.load_string("done")?;
        self.emit(Op::GetProp {
            dst: done_val,
            obj: resolved,
            key: key_done,
        });
        let skip_body = self.emit(Op::JumpIf {
            src: done_val,
            pc: 0,
            when: WHEN_TRUTHY,
        });
        let value = self.reg()?;
        let key_value = self.load_string("value")?;
        self.emit(Op::GetProp {
            dst: value,
            obj: resolved,
            key: key_value,
        });
        // The close architecture mirrors compile_for_of exactly. Async
        // iteration adds no new completion shapes: the await machinery sits
        // in the unguarded step sequence, so protocol errors bypass the
        // close while body completions route through the per-iteration
        // region.
        let inner_depth = self.env_depth;
        self.enter();
        let try_at = self.emit(Op::Try {
            catch_pc: u32::MAX,
            finally_pc: u32::MAX,
            end_pc: 0,
        });
        self.emit(Op::LoadBool {
            dst: body_done,
            value: false,
        });
        self.bind_for_left(left, value)?;
        if let Some((method_reg, value_reg, _)) = using_regs {
            self.emit(Op::LoadBool {
                dst: method_reg,
                value: false,
            });
            if using_async {
                self.emit(Op::UsingAcquireAsync {
                    dst: method_reg,
                    src: value,
                });
            } else {
                self.emit(Op::UsingAcquire {
                    dst: method_reg,
                    src: value,
                });
            }
            self.emit(Op::Move {
                dst: value_reg,
                src: value,
            });
        }
        self.push_loop_close(
            labels,
            pre_depth,
            inner_depth,
            true,
            Some(iter),
            true,
            Some(body_done),
        );
        self.compile_stmt(body)?;
        self.emit(Op::LoadBool {
            dst: body_done,
            value: true,
        });
        self.emit(Op::TryEnd);
        let after_try = self.here()?;
        self.leave();
        let _ = self.jump(loop_pc);
        let finally_pc = self.here()?;
        if let Some((method_reg, value_reg, scratch)) = using_regs {
            if using_async {
                self.emit(Op::DisposeAsync {
                    method: method_reg,
                    value: value_reg,
                    scratch,
                });
            } else {
                self.emit(Op::Dispose {
                    method: method_reg,
                    value: value_reg,
                });
            }
        }
        let skip_close = self.jump_if(body_done, WHEN_TRUTHY);
        self.emit(Op::IterClose { iter });
        let after_close = self.here()?;
        self.patch(skip_close, after_close)?;
        self.emit(Op::FinallyEnd);
        let close_pc = self.here()?;
        self.patch(skip_body, close_pc)?;
        {
            let op = self.functions[self.current]
                .ops
                .get_mut(try_at)
                .ok_or_else(|| err("missing try"))?;
            if let Op::Try {
                catch_pc,
                finally_pc: finally_slot,
                end_pc: end_slot,
            } = op
            {
                *catch_pc = u32::MAX;
                *finally_slot = finally_pc;
                *end_slot = after_try;
            }
        }
        self.leave();
        let after_leave = self.here()?;
        self.finish_loop(loop_pc, after_leave)
    }

    fn bind_for_left(&mut self, left: &ForLeft, src: u32) -> Result<(), CompileError> {
        match left {
            ForLeft::Decl { kind, binding, .. } => {
                // Using bindings declare per iteration exactly as let/const
                // do — the fresh-binding closure capture semantics are the
                // same even though acquisition itself is immutable.
                if matches!(
                    kind,
                    VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing
                ) {
                    self.declare_binding(binding, *kind)?;
                }
                self.bind(binding, src, dest_kind(*kind))
            }
            ForLeft::Expr(expr) => self.assign_to(expr, src),
        }
    }

    fn declare_binding(&mut self, binding: &Binding, kind: VarKind) -> Result<(), CompileError> {
        let mut names = Vec::new();
        bound_names(binding, &mut names);
        let decl = match kind {
            VarKind::Var => DECL_VAR,
            VarKind::Using | VarKind::AwaitUsing => DECL_CONST,
            VarKind::Let => DECL_LET,
            VarKind::Const => DECL_CONST,
        };
        for name in names {
            self.declare(&name, decl)?;
        }
        Ok(())
    }

    fn push_loop(
        &mut self,
        labels: Vec<String>,
        break_depth: u32,
        continue_depth: u32,
        can_continue: bool,
        iter: Option<u32>,
    ) {
        self.push_loop_close(
            labels,
            break_depth,
            continue_depth,
            can_continue,
            iter,
            false,
            None,
        );
    }

    fn push_loop_close(
        &mut self,
        labels: Vec<String>,
        break_depth: u32,
        continue_depth: u32,
        can_continue: bool,
        iter: Option<u32>,
        fin_close: bool,
        done_reg: Option<u32>,
    ) {
        self.loops.push(Loop {
            labels,
            breaks: Vec::new(),
            continues: Vec::new(),
            can_continue,
            iter,
            break_depth,
            continue_depth,
            fin_close,
            done_reg,
        });
    }

    fn finish_loop(&mut self, continue_pc: u32, break_pc: u32) -> Result<(), CompileError> {
        self.patch_continues_to(continue_pc)?;
        self.finish_breaks(break_pc)
    }

    fn patch_continues_to(&mut self, pc: u32) -> Result<(), CompileError> {
        let continues = self
            .loops
            .last()
            .map(|frame| frame.continues.clone())
            .ok_or_else(|| err("continue target missing"))?;
        for index in continues {
            self.patch(index, pc)?;
        }
        Ok(())
    }

    fn finish_breaks(&mut self, pc: u32) -> Result<(), CompileError> {
        let frame = self
            .loops
            .pop()
            .ok_or_else(|| err("break target missing"))?;
        for index in frame.breaks {
            self.patch(index, pc)?;
        }
        Ok(())
    }

    fn jump_loop(&mut self, label: Option<&str>, is_continue: bool) -> Result<(), CompileError> {
        let frame = self
            .loops
            .iter()
            .rev()
            .find(|frame| {
                if is_continue && !frame.can_continue {
                    return false;
                }
                match label {
                    Some(name) => frame.labels.iter().any(|found| found == name),
                    None => true,
                }
            })
            .ok_or_else(|| {
                if is_continue {
                    err("'continue' outside of a loop")
                } else {
                    err("'break' has no target")
                }
            })?;
        let depth = if is_continue {
            frame.continue_depth
        } else {
            frame.break_depth
        };
        let iter = if is_continue { None } else { frame.iter };
        if let Some(iter) = iter
            && !frame.fin_close
        {
            self.emit(Op::IterClose { iter });
        }
        // A continue completes the iteration normally even when it exits
        // inner close-guarded loops abruptly: presetting the target loop's
        // body_done flag routes its own region through the no-close path,
        // while inner loops keep their flags false and close exactly as the
        // spec's abrupt-completion rule requires.
        if is_continue {
            let target_done = self
                .loops
                .iter()
                .rev()
                .find(|frame| {
                    if !frame.can_continue {
                        return false;
                    }
                    match label {
                        Some(name) => frame.labels.iter().any(|found| found == name),
                        None => true,
                    }
                })
                .and_then(|frame| frame.done_reg);
            if let Some(done_reg) = target_done {
                self.emit(Op::LoadBool {
                    dst: done_reg,
                    value: true,
                });
            }
        }
        let index = self.unwind(depth, 0);
        if is_continue {
            self.loops
                .iter_mut()
                .rev()
                .find(|frame| {
                    if !frame.can_continue {
                        return false;
                    }
                    match label {
                        Some(name) => frame.labels.iter().any(|found| found == name),
                        None => true,
                    }
                })
                .ok_or_else(|| err("'continue' outside of a loop"))?
                .continues
                .push(index);
        } else {
            self.loops
                .iter_mut()
                .rev()
                .find(|frame| match label {
                    Some(name) => frame.labels.iter().any(|found| found == name),
                    None => true,
                })
                .ok_or_else(|| err("'break' has no target"))?
                .breaks
                .push(index);
        }
        Ok(())
    }

    fn compile_label(&mut self, name: &str, body: &Stmt) -> Result<(), CompileError> {
        // ECMA-262 §14.13.1: a LabelledItem is only ever a Statement or —
        // in sloppy mode, per Annex B.3.2 — a plain function declaration.
        // Generators, async functions, classes, and lexical declarations
        // are early errors in every mode.
        let mut probe = body;
        while let Stmt::Label { body: inner, .. } = probe {
            probe = inner;
        }
        match probe {
            Stmt::Function { func, .. } if func.is_generator || func.is_async => {
                return Err(err(
                    "labelled function declarations must be plain functions",
                ));
            }
            Stmt::Class(_)
            | Stmt::Var {
                kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                ..
            } => {
                return Err(err("lexical declarations cannot appear as labelled items"));
            }
            _ => {}
        }
        let mut labels = vec![name.to_owned()];
        let mut current = body;
        while let Stmt::Label { name, body } = current {
            labels.push(name.clone());
            current = body;
        }
        match current {
            Stmt::While { test, body } => self.compile_while(test, body, labels),
            Stmt::Do { body, test } => self.compile_do(body, test, labels),
            Stmt::For {
                init,
                test,
                update,
                body,
            } => self.compile_for(init.as_ref(), test.as_ref(), update.as_ref(), body, labels),
            Stmt::ForIn { left, right, body } => self.compile_for_in(left, right, body, labels),
            Stmt::ForOf {
                left,
                right,
                body,
                is_await,
            } => self.compile_for_of(left, right, body, labels, *is_await),
            Stmt::Switch {
                discriminant,
                cases,
            } => self.compile_switch(discriminant, cases, labels),
            other => {
                self.push_loop(labels, self.env_depth, self.env_depth, false, None);
                self.compile_stmt(other)?;
                let end_pc = self.here()?;
                self.finish_breaks(end_pc)
            }
        }
    }

    fn compile_try(
        &mut self,
        block: &[Stmt],
        handler: Option<&ae_js_syntax::Catch>,
        finalizer: Option<&Vec<Stmt>>,
    ) -> Result<(), CompileError> {
        if handler.is_none() && finalizer.is_none() {
            return Err(err("'try' requires 'catch' or 'finally'"));
        }
        self.reset_completion()?;
        // ECMA-262 §14.15.2 step sequencing: when the finally clause
        // completes normally the statement's completion is the try (or
        // catch) completion — the finally's own normal value is discarded.
        // The capture register preserves the pre-finally completion across
        // the region, and the restore inside the finally tail runs on every
        // entry kind; abrupt entries are unaffected because their pending
        // completion supersedes the register at frame resolution.
        let saved = if finalizer.is_some() {
            Some(self.reg()?)
        } else {
            None
        };
        let try_at = self.emit(Op::Try {
            catch_pc: u32::MAX,
            finally_pc: u32::MAX,
            end_pc: 0,
        });
        self.enter();
        self.compile_scope(block, ScopeKind::Block)?;
        self.leave();
        if let Some(saved) = saved {
            self.emit(Op::LoadCompletion { dst: saved });
        }
        self.emit(Op::TryEnd);
        let catch_pc = if let Some(catch) = handler {
            let pc = self.here()?;
            self.enter();
            if let Some(param) = &catch.param {
                self.declare_binding(param, VarKind::Let)?;
                let exc = self.reg()?;
                self.emit(Op::LoadException { dst: exc });
                self.bind(param, exc, Dest::Let)?;
            }
            // The catch body's block is its own declarative environment
            // nested inside the parameter scope (ECMA-262 §14.15.3) — sharing
            // one environment would conflate block-level bindings with the
            // parameter binding of the same name.
            self.enter();
            self.compile_scope(&catch.body, ScopeKind::Block)?;
            self.leave();
            self.leave();
            if let Some(saved) = saved {
                self.emit(Op::LoadCompletion { dst: saved });
            }
            // The catch-completion path re-enters the ordinary try lifecycle:
            // TryEnd pops the activation's record — or routes into the finally
            // region when one exists — so the frame's try-record stack stays
            // ordered and an enclosing try never observes the stale inner
            // record above its own (ECMA-262 §14.15.2).
            self.emit(Op::TryEnd);
            pc
        } else {
            u32::MAX
        };
        let finally_pc = if finalizer.is_some() {
            self.here()?
        } else {
            u32::MAX
        };
        if let Some(finalizer) = finalizer {
            self.enter();
            // A `break`/`continue` in the finally carries the finally's own
            // completion, not the try value. Reset so a bare `break` is
            // empty (then `undefined`) while `42; break` keeps 42
            // (ECMA-262 §14.15.2, UpdateEmpty).
            self.reset_completion()?;
            self.compile_scope(finalizer, ScopeKind::Block)?;
            self.leave();
            if let Some(saved) = saved {
                self.emit(Op::SetCompletion { src: saved });
            }
            self.emit(Op::FinallyEnd);
        }
        let end_pc = self.here()?;
        let op = self.functions[self.current]
            .ops
            .get_mut(try_at)
            .ok_or_else(|| err("missing try"))?;
        if let Op::Try {
            catch_pc: catch_slot,
            finally_pc: finally_slot,
            end_pc: end_slot,
        } = op
        {
            *catch_slot = catch_pc;
            *finally_slot = finally_pc;
            *end_slot = end_pc;
        }
        Ok(())
    }

    fn compile_switch(
        &mut self,
        discriminant: &Expr,
        cases: &[SwitchCase],
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        self.reset_completion()?;
        let value = self.compile_expr(discriminant)?;
        self.enter();
        let flat = case_statements(cases);
        let strict = self.functions[self.current].strict;
        check_scope(&flat, &[], strict)?;
        // ECMA-262 §14.11.1: the annex-B relaxation that lifts sloppy block
        // functions out of the lexical set applies to Blocks, never to the
        // CaseBlock — so a case-level plain function stays lexical for the
        // collision rule and errors against same-named vars. The collector's
        // suppression keeps the function's own legacy hoist from counting as
        // that var; only genuine var declarations collide.
        let mut fn_top = Vec::new();
        for &stmt in &flat {
            if let Stmt::Function {
                func,
                annex_b: true,
            } = stmt
            {
                if !strict && !func.is_generator && !func.is_async {
                    if let Some(name) = &func.name {
                        fn_top.push(name.clone());
                    }
                }
            }
        }
        for name in &fn_top {
            let mut vars = Vec::new();
            for &stmt in &flat {
                collect_vars_stmt(stmt, &mut vars, strict, true, &fn_top);
            }
            if vars.iter().any(|found| found == name) {
                return Err(err(format!(
                    "identifier '{name}' has already been declared"
                )));
            }
        }
        self.declare_lexicals(&flat, strict)?;
        // Keep the switch's own lexical environment; the trailing LeaveEnv at
        // the end of the switch closes it after any nested case scopes unwind.
        let break_depth = self.env_depth;
        self.push_loop(labels, break_depth, self.env_depth, false, None);
        let mut jumps = Vec::new();
        let mut default_jump = None;
        for (case_index, case) in cases.iter().enumerate() {
            if let Some(test) = &case.test {
                let test = self.compile_expr(test)?;
                let cmp = self.reg()?;
                self.emit(Op::Bin {
                    dst: cmp,
                    op: BIN_SEQ,
                    left: value,
                    right: test,
                });
                jumps.push((case_index, self.jump_if(cmp, WHEN_TRUTHY)));
            }
        }
        // ECMA-262 §14.11.2: every case expression is compared before the
        // default clause fires, regardless of where default appears in source
        // order. The default jump therefore emits only after all comparisons.
        if cases.iter().any(|case| case.test.is_none()) {
            default_jump = Some(self.jump(0));
        }
        let fallthrough_end = self.jump(0);
        let mut body_starts = Vec::new();
        for case in cases {
            body_starts.push(self.here()?);
            for stmt in &case.body {
                self.compile_stmt(stmt)?;
            }
        }
        let end_pc = self.here()?;
        for (case_index, jump) in jumps {
            let Some(pc) = body_starts.get(case_index).copied() else {
                return Err(err("missing switch case"));
            };
            self.patch(jump, pc)?;
        }
        if let Some(jump) = default_jump {
            let default_index = cases.iter().position(|case| case.test.is_none());
            let pc = default_index
                .and_then(|index| body_starts.get(index).copied())
                .unwrap_or(end_pc);
            self.patch(jump, pc)?;
        }
        self.patch(fallthrough_end, end_pc)?;
        self.finish_breaks(end_pc)?;
        self.leave();
        Ok(())
    }

    /// Opens the close-on-abrupt region around destructuring binding work.
    /// Exceptions escaping the iterator's own `next` skip the close, but
    /// exceptions from target evaluation, defaults, or nested binding close
    /// the iterator before propagating (ECMA-262 §14.3.3.1, §13.15.5.5 —
    /// the close covers `BindingInitialization`, not `IteratorStep`).
    /// Opens a close-guarded destructuring region: the try intercepts every
    /// abrupt completion — throws exactly as generator return unwinds — and
    /// the finally closes the pattern iterator unless the binding work
    /// finished normally, which the flag register records (ECMA-262
    /// §13.7.5.13 step 5 with §7.4.6).
    pub(super) fn close_region_start(&mut self) -> Result<(usize, u32), CompileError> {
        let flag = self.reg()?;
        self.emit(Op::LoadBool {
            dst: flag,
            value: false,
        });
        let try_at = self.emit(Op::Try {
            catch_pc: u32::MAX,
            finally_pc: u32::MAX,
            end_pc: 0,
        });
        Ok((try_at, flag))
    }

    /// Closes a region opened by `close_region_start`: the normal path presets
    /// the flag so the finally skips its close, while every abrupt completion
    /// arrives with the flag still clear and closes exactly once.
    pub(super) fn close_region_end(
        &mut self,
        try_at: usize,
        flag: u32,
        iter: u32,
    ) -> Result<(), CompileError> {
        self.emit(Op::LoadBool {
            dst: flag,
            value: true,
        });
        self.emit(Op::TryEnd);
        let finally_pc = self.here()?;
        let skip_close = self.jump_if(flag, WHEN_TRUTHY);
        self.emit(Op::IterClose { iter });
        let after_close = self.here()?;
        self.patch(skip_close, after_close)?;
        self.emit(Op::FinallyEnd);
        let end_pc = self.here()?;
        let op = self.functions[self.current]
            .ops
            .get_mut(try_at)
            .ok_or_else(|| err("missing try"))?;
        if let Op::Try {
            catch_pc: catch_slot,
            finally_pc: finally_slot,
            end_pc: end_slot,
        } = op
        {
            *catch_slot = u32::MAX;
            *finally_slot = finally_pc;
            *end_slot = end_pc;
        }
        Ok(())
    }
}
