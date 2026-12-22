use super::*;

/// Boundary marker and parent edge of one environment record.
///
/// Identifier lookup reads the flags and bindings it needs from the same
/// verified cell, so only the fields that survive a partial read live here.
pub(super) struct EnvSnap<'gc> {
    pub(super) derived: bool,
    pub(super) parent: Option<Gc<'gc, JsCell>>,
}

struct BindingView {
    index: usize,
    kind: u8,
    mutable: bool,
    initialized: bool,
    imm: u64,
    edge: u32,
}

pub(super) enum Found<'gc> {
    Binding { env: Gc<'gc, JsCell>, index: usize },
    Object(Val<'gc>),
}

impl<'gc> Interp<'gc> {
    pub(crate) fn enter_env(
        &mut self,
        with_obj: bool,
        target: Option<Gc<'gc, JsCell>>,
    ) -> Result<(), Fail<'gc>> {
        let (parent, derived) = {
            let frame = self.frames.last().ok_or_else(|| host("no frame"))?;
            if frame.first_env_done {
                (self.envs.last().copied(), false)
            } else {
                (frame.captured_env, !with_obj)
            }
        };
        let env = self.alloc_env(parent, derived, with_obj, target)?;
        self.envs.push(env);
        let frame = self.frames.last_mut().ok_or_else(|| host("no frame"))?;
        if !frame.first_env_done && !with_obj && !frame.eval_frame {
            // The first declarative environment of a bytecode function is its
            // VariableEnvironment (ECMA-262 §9.2.3, FunctionDeclarationInstantiation).
            frame.var_env = VariableEnv::Declarative(env);
        }
        frame.first_env_done = true;
        Ok(())
    }

    pub(crate) fn enter_var_env(&mut self) -> Result<(), Fail<'gc>> {
        // Spec: ECMA-262 §9.2.12 FunctionDeclarationInstantiation — when the
        // formals carry parameter expressions, the body's `var` bindings
        // instantiate in a fresh declarative environment BELOW the parameter
        // environment, so closures created by parameter initializers never
        // observe them. The first-enter rule in enter_env cannot express
        // this second tier, so the frame variable environment moves here
        // explicitly; later nested-block enters must not, which the
        // first_env_done flag already guarantees.
        self.enter_env(false, None)?;
        let env = self
            .envs
            .last()
            .copied()
            .ok_or_else(|| host("no environment"))?;
        // The variable-environment walk keys off the `derived` marker — only
        // boundary environments carry it — so the new tier must take the
        // marker itself; the parameter environment keeps its own copy of the
        // flag without harm since the walk stops at the first boundary it
        // finds. The frame slot stays in step for the eval machinery, which
        // reads it directly rather than walking.
        self.scope
            .mutate_cell_payload(env, |cell| {
                cell.set_derived(true);
            })
            .map_err(fail_gc)?;
        let frame = self.frames.last_mut().ok_or_else(|| host("no frame"))?;
        frame.var_env = VariableEnv::Declarative(env);
        // The parameter prologue is over: a direct eval in the body no longer
        // treats the current environment as an intervening scope.
        frame.param_phase = false;
        Ok(())
    }

    pub(crate) fn leave_env(&mut self) -> Result<(), Fail<'gc>> {
        let floor = self
            .frames
            .last()
            .map(|frame| frame.entry_envs)
            .unwrap_or(0);
        if self.envs.len() <= floor {
            return Err(host("LeaveEnv below the frame entry environment"));
        }
        self.envs.pop();
        Ok(())
    }

    pub(crate) fn declare(&mut self, name: &str, kind: u8) -> Result<(), Fail<'gc>> {
        if kind == DECL_LET || kind == DECL_CONST || kind == DECL_FNNAME {
            let env = self
                .envs
                .last()
                .copied()
                .ok_or_else(|| host("no environment"))?;
            if self.find_binding(env, name)?.is_some() {
                return Err(
                    self.syntax_error(&format!("Identifier '{name}' has already been declared"))
                );
            }
            if self.env_parent_null(env)? {
                // A lexical declaration at the root conflicts only with a
                // *restricted* global property — a non-configurable one — or
                // with an existing lexical binding; ordinary configurable
                // var-created properties are shadowed exactly as a fresh
                // `<script>` shadows them (ECMA-262 §16.1.7 step 8).
                let key = PKey::Str(name.into());
                if let Some(view) = self.prop_at(self.global, &key)? {
                    if !view.configurable {
                        return Err(self.syntax_error(&format!(
                            "Identifier '{name}' has already been declared"
                        )));
                    }
                }
            }
            let bind_kind = if kind == DECL_CONST {
                BIND_CONST
            } else {
                // Function-expression self-names are immutable through the
                // mutable flag alone — their kind stays lexical so the write
                // path can tell them apart from `const`, whose writes throw
                // even in sloppy mode (ECMA-262 §9.1.1.1.3 consensus).
                BIND_LET
            };
            let mutable = kind == DECL_LET;
            return self.add_binding(env, name, bind_kind, mutable, false, false);
        }
        if kind == DECL_VAR || kind == DECL_GLOBAL || kind == DECL_FUNCTION {
            let eval_target = self
                .frames
                .last()
                .filter(|frame| frame.eval_frame)
                .map(|frame| frame.var_env);
            let target = if let Some(target) = eval_target {
                Some(target)
            } else if kind == DECL_VAR || kind == DECL_FUNCTION {
                // Function declarations are var-scoped. Inside a function
                // they bind in that function's variable environment; at
                // script scope `var_env` is absent and they fall through to
                // the global object (ECMA-262 §14.1.2, §16.1.7).
                self.var_env()?.map(VariableEnv::Declarative)
            } else {
                None
            };
            match target {
                Some(VariableEnv::Declarative(env)) => {
                    if let Some(index) = self.find_binding(env, name)? {
                        let existing_kind = self
                            .scope
                            .get(env)
                            .map_err(fail_gc)?
                            .bindings_slice()
                            .get(index)
                            .map(|binding| binding.kind)
                            .unwrap_or(BIND_VAR);
                        if existing_kind != BIND_VAR {
                            return Err(self.syntax_error(&format!(
                                "Identifier '{name}' has already been declared"
                            )));
                        }
                    } else {
                        // Eval-created variable declarations are deletable
                        // (ECMA-262 §19.2.1.1 steps 13-14 use
                        // CreateMutableBinding with D = true); ordinary
                        // function locals are not.
                        let deletable = self
                            .frames
                            .last()
                            .is_some_and(|frame| frame.eval_frame && !frame.classic_script);
                        self.add_binding(env, name, BIND_VAR, true, true, deletable)?;
                    }
                    return Ok(());
                }
                Some(VariableEnv::Global) | None => {}
            }
        }
        // Script-level `var` and function declarations instantiate on the global
        // object (ECMA-262 §16.1.7, GlobalDeclarationInstantiation). A root lexical
        // declaration of the same name is an early instantiation error.
        if self.find_binding(self.lexical, name)?.is_some() {
            return Err(
                self.syntax_error(&format!("Identifier '{name}' has already been declared"))
            );
        }
        let global = self.global;
        let key = PKey::Str(name.into());
        // CreateGlobalVarBinding is non-configurable for script-level
        // declarations, but eval-instantiated globals are configurable
        // (ECMA-262 §19.2.1.1 steps 13-14 — the attribute depends on the
        // instantiation, not the name). `$262.evalScript` is a classic
        // script, so its bindings stay non-configurable.
        let in_eval = self
            .frames
            .last()
            .is_some_and(|frame| frame.eval_frame && !frame.classic_script);
        let existing = self.prop_at(global, &key)?;
        if kind == DECL_FUNCTION {
            // CreateGlobalFunctionBinding: a configurable property is
            // redefined with the function-binding attributes, while a
            // non-configurable writable data property only receives the new
            // value; anything else is a TypeError (ECMA-262 §9.1.1.4.16).
            match existing {
                None => {
                    if !self.extensible(self.global_val())? {
                        return Err(
                            self.type_error(&format!("cannot declare global function '{name}'"))
                        );
                    }
                    self.def_val(global, &key, Val::undef(), true, true, in_eval)?;
                }
                Some(view) => {
                    if view.configurable {
                        self.def_val(global, &key, Val::undef(), true, true, in_eval)?;
                    } else if view.accessor || !view.writable || !view.enumerable {
                        // CanDeclareGlobalFunction requires an existing
                        // non-configurable property to be a writable *and
                        // enumerable* data property (ECMA-262 §9.1.1.4.16).
                        return Err(
                            self.type_error(&format!("cannot declare global function '{name}'"))
                        );
                    }
                }
            }
            return Ok(());
        }
        if existing.is_none() {
            if !self.extensible(self.global_val())? {
                return Err(self.type_error(&format!("cannot declare global variable '{name}'")));
            }
            self.def_val(global, &key, Val::undef(), true, true, in_eval)?;
        }
        Ok(())
    }

    pub(crate) fn init_name(&mut self, name: &str, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        // Var initialization is an ordinary PutValue against the resolved
        // reference (ECMA-262 §13.7.5.9 — InitializeReferencedBinding is
        // assignment, not environment surgery), so a with-scope object
        // carrying the name absorbs the write exactly as it would for a
        // plain assignment.
        self.with_native_roots(|vm| {
            let value_root = vm.root_native(value);
            match vm.lookup(name)? {
                Some(Found::Binding { env, index }) => {
                    vm.write_binding(env, index, value_root.get(vm), true)
                }
                Some(Found::Object(obj)) => {
                    let obj_root = vm.root_native(obj);
                    // SetMutableBinding (ECMA-262 §8.1.1.2.3) re-checks existence
                    // before writing — a strict reference to a deleted binding
                    // throws rather than recreating the property.
                    let exists = vm.has(obj_root.get(vm), &parse_key(name))?;
                    if !exists && vm.frame_strict() {
                        return Err(vm.reference_error(&format!("{name} is not defined")));
                    }
                    let strict = vm.frame_strict();
                    vm.set_str(obj_root.get(vm), name, value_root.get(vm), strict)
                }
                None => {
                    let global = vm.name_global()?;
                    vm.set(global, parse_key(name), value_root.get(vm), global, false)
                }
            }
        })
    }

    /// The annex-B block-function copy targets the variable environment
    /// directly (ECMA-262 §B.3.2): the walk skips every intervening lexical
    /// binding — catch parameters in particular — and writes the first
    /// `BIND_VAR` binding of the name, falling back to the global object's
    /// own property. A missing binding means the hoist was suppressed and the
    /// copy is a no-op rather than an assignment.
    pub(crate) fn set_var_name(&mut self, name: &str, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        let mut current = self.envs.last().copied();
        let mut seen = ChainSeen::new();
        while let Some(env) = current {
            let raw = env.compressed().raw();
            if seen.visit(raw) {
                break;
            }
            if let Some(index) = self.find_binding(env, name)? {
                let kind = self
                    .scope
                    .get(env)
                    .map_err(fail_gc)?
                    .bindings_slice()
                    .get(index)
                    .map(|binding| binding.kind)
                    .unwrap_or(BIND_LET);
                if kind == BIND_VAR {
                    return self.write_binding(env, index, value, true);
                }
            }
            current = self.env_snap(env)?.parent;
        }
        let global = self.global;
        let key = PKey::Str(name.into());
        if self.prop_at(global, &key)?.is_some() {
            let global_val = Val::from_cell(global);
            self.set(global_val, key.clone(), value, global_val, false)?;
        }
        Ok(())
    }

    pub(crate) fn get_name(&mut self, name: &str) -> Result<Val<'gc>, Fail<'gc>> {
        if let Some(value) = self.plain_name(name)? {
            return Ok(value);
        }
        let found = self.lookup(name)?;
        self.read_found(name, found)
    }

    /// The global object an unresolved identifier reads or writes. A frame
    /// whose function was created in another realm resolves free names
    /// against that realm's global object (ECMA-262 §9.3.1: the running
    /// execution context's Realm is the callee's), so a cross-realm dynamic
    /// function sees the constructor realm's globals.
    pub(super) fn name_global(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(callee) = self.frames.last().and_then(|frame| frame.callee.cell) else {
            return Ok(self.global_val());
        };
        let global = self.realm_global_of(callee)?.unwrap_or(self.global);
        Ok(Val::from_cell(global))
    }

    /// Get the value of a reference that `lookup` already resolved.
    ///
    /// Object environments re-check the property here (GetBindingValue). That
    /// second `has` is the only extra trap; the lookup itself is not repeated.
    pub(super) fn read_found(
        &mut self,
        name: &str,
        found: Option<Found<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        match found {
            Some(Found::Binding { env, index }) => self.read_binding(env, index, true),
            Some(Found::Object(obj)) => self.with_native_roots(|vm| {
                let obj_root = vm.root_native(obj);
                // Object-environment GetBindingValue (ECMA-262 §8.1.1.2.2)
                // re-checks existence after the lookup's HasBinding — the
                // pair of `has` traps is observable through a proxy, and a
                // binding deleted in between answers undefined in sloppy
                // mode rather than reading through.
                let exists = vm.has(obj_root.get(vm), &parse_key(name))?;
                if !exists {
                    if vm.frame_strict() {
                        return Err(vm.reference_error(&format!("{name} is not defined")));
                    }
                    return Ok(Val::undef());
                }
                vm.get_str(obj_root.get(vm), name)
            }),
            None => self.with_native_roots(|vm| {
                let global = vm.name_global()?;
                let global_root = vm.root_native(global);
                let key = parse_key(name);
                if vm.has(global_root.get(vm), &key)? {
                    let g = global_root.get(vm);
                    vm.get(g, key, g)
                } else {
                    Err(vm.reference_error(&format!("{name} is not defined")))
                }
            }),
        }
    }

    /// `ResolveNameRef` — memoize the base of an identifier reference created
    /// once for a compound or logical assignment (ECMA-262 §13.15.2). Object
    /// bases (`with` objects, the global object) capture the object itself;
    /// declarative bindings capture the environment cell — bindings are
    /// push-only within an environment, so the cell plus a fresh env-local
    /// name lookup exactly reproduces the original reference even when a
    /// sloppy direct eval introduces a shadowing binding mid-operation
    /// (ECMA-262 §19.2.1.3).
    pub(crate) fn resolve_name_ref(&mut self, name: &str) -> Result<Val<'gc>, Fail<'gc>> {
        match self.lookup(name)? {
            Some(Found::Object(obj)) => Ok(obj),
            Some(Found::Binding { env, .. }) => Ok(Val::from_cell(env)),
            None => self.with_native_roots(|vm| {
                let global = vm.name_global()?;
                let global_root = vm.root_native(global);
                let key = parse_key(name);
                if vm.has(global_root.get(vm), &key)? {
                    Ok(global_root.get(vm))
                } else {
                    Ok(Val::null())
                }
            }),
        }
    }

    /// Read through a memoized reference base: a non-null base is the object
    /// environment captured at resolution time; null falls back to the exact
    /// declarative/global `GetName` behavior.
    pub(crate) fn get_name_ref(
        &mut self,
        name: &str,
        base: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if let Some(env) = self.env_cell_of(base)? {
            let Some(index) = self.find_binding(env, name)? else {
                return Err(host("memoized binding missing"));
            };
            return self.read_binding(env, index, true);
        }
        if self.is_object(base)? {
            return self.with_native_roots(|vm| {
                let base_root = vm.root_native(base);
                // GetBindingValue re-checks existence before reading — the second
                // `has` trap is observable, and a binding deleted since the
                // lookup answers undefined in sloppy mode rather than reading
                // through (ECMA-262 §8.1.1.2.2).
                let key = parse_key(name);
                if !vm.has(base_root.get(vm), &key)? {
                    if vm.frame_strict() {
                        return Err(vm.reference_error(&format!("{name} is not defined")));
                    }
                    return Ok(Val::undef());
                }
                vm.get_str(base_root.get(vm), name)
            });
        }
        self.get_name(name)
    }

    /// The environment cell behind a memoized reference capsule, if the
    /// capsule is one — environment cells carry `KIND_ENV` and never reach
    /// script-observable object positions, so the kind test is exact.
    fn env_cell_of(&self, val: Val<'gc>) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(None);
        };
        if self.kind(cell)? == KIND_ENV {
            return Ok(Some(cell));
        }
        Ok(None)
    }

    pub(crate) fn set_name_ref(
        &mut self,
        name: &str,
        base: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        if let Some(env) = self.env_cell_of(base)? {
            let Some(index) = self.find_binding(env, name)? else {
                return Err(host("memoized binding missing"));
            };
            let view = self.binding_view(env, index)?;
            if !view.initialized {
                return Err(
                    self.reference_error(&format!("Cannot access '{name}' before initialization"))
                );
            }
            if !view.mutable {
                // `const` writes throw in either mode, but every other
                // immutable binding — function-expression self-names in
                // particular — throws only for strict references and is a
                // silent no-op in sloppy mode (ECMA-262 §9.1.1.1.3).
                if view.kind == BIND_CONST || self.frame_strict() {
                    return Err(
                        self.type_error(&format!("Assignment to constant variable '{name}'"))
                    );
                }
                return Ok(());
            }
            return self.write_binding(env, index, value, true);
        }
        if self.is_object(base)? {
            return self.with_native_roots(|vm| {
                let base_root = vm.root_native(base);
                let value_root = vm.root_native(value);
                let strict = vm.frame_strict();
                // SetMutableBinding re-checks existence unconditionally — the
                // `has` trap pair is observable through a proxy in either mode;
                // only the consequence of a missing binding depends on
                // strictness (ECMA-262 §8.1.1.2.3).
                let key = parse_key(name);
                if !vm.has(base_root.get(vm), &key)? && strict {
                    return Err(vm.reference_error(&format!("{name} is not defined")));
                }
                vm.set_str(base_root.get(vm), name, value_root.get(vm), strict)
            });
        }
        // A null capsule means the reference was unresolvable when it was
        // created. PutValue then throws for a strict reference regardless of
        // any binding the right-hand side may have added since; sloppy code
        // creates the global property (ECMA-262 §6.2.5.6 step 2).
        if self.is_nullish(base) && self.frame_strict() {
            return Err(self.reference_error(&format!("{name} is not defined")));
        }
        self.set_name(name, value)
    }

    pub(crate) fn set_name(&mut self, name: &str, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let value_root = vm.root_native(value);
            match vm.lookup(name)? {
                Some(Found::Binding { env, index }) => {
                    let view = vm.binding_view(env, index)?;
                    if !view.initialized {
                        return Err(vm.reference_error(&format!(
                            "Cannot access '{name}' before initialization"
                        )));
                    }
                    if !view.mutable {
                        // `const` writes throw in either mode, but every other
                        // immutable binding — function-expression self-names in
                        // particular — follows SetMutableBinding literally: the
                        // write throws only when the reference is strict and is
                        // silently ignored otherwise (ECMA-262 §9.1.1.1.3).
                        if view.kind == BIND_CONST || vm.frame_strict() {
                            return Err(
                                vm.type_error(&format!("Assignment to constant variable '{name}'"))
                            );
                        }
                        return Ok(());
                    }
                    vm.write_binding(env, index, value_root.get(vm), true)
                }
                Some(Found::Object(obj)) => {
                    let obj_root = vm.root_native(obj);
                    // SetMutableBinding (ECMA-262 §8.1.1.2.3) re-checks existence
                    // before writing — a strict reference to a deleted binding
                    // throws rather than recreating the property.
                    let exists = vm.has(obj_root.get(vm), &parse_key(name))?;
                    let strict = vm.frame_strict();
                    if !exists && strict {
                        return Err(vm.reference_error(&format!("{name} is not defined")));
                    }
                    vm.set_str(obj_root.get(vm), name, value_root.get(vm), strict)
                }
                None => {
                    let global = vm.name_global()?;
                    let global_root = vm.root_native(global);
                    let key = parse_key(name);
                    let strict = vm.frame_strict();
                    if strict && !vm.has(global_root.get(vm), &key)? {
                        return Err(vm.reference_error(&format!("{name} is not defined")));
                    }
                    let g = global_root.get(vm);
                    vm.set(g, key, value_root.get(vm), g, strict)
                }
            }
        })
    }

    pub(crate) fn typeof_name(&mut self, name: &str) -> Result<String, Fail<'gc>> {
        match self.lookup(name)? {
            Some(Found::Binding { env, index }) => {
                let value = self.read_binding(env, index, true)?;
                self.type_name(value)
            }
            Some(Found::Object(obj)) => {
                let value = self.get_str(obj, name)?;
                self.type_name(value)
            }
            None => self.with_native_roots(|vm| {
                let global = vm.name_global()?;
                let global_root = vm.root_native(global);
                let key = parse_key(name);
                if vm.has(global_root.get(vm), &key)? {
                    let g = global_root.get(vm);
                    let value = vm.get(g, key, g)?;
                    vm.type_name(value)
                } else {
                    Ok("undefined".to_owned())
                }
            }),
        }
    }

    pub(crate) fn delete_name(&mut self, name: &str) -> Result<bool, Fail<'gc>> {
        match self.lookup(name)? {
            Some(Found::Binding { env, index }) => {
                if self.frame_strict() {
                    return Err(
                        self.syntax_error("Delete of an unqualified identifier in strict mode")
                    );
                }
                // Only eval-instantiated declarations are deletable; deleting
                // one removes the binding so later resolution looks outward
                // (ECMA-262 §9.1.1.1.7 with CreateMutableBinding D = true).
                let deletable = self
                    .scope
                    .get(env)
                    .map_err(fail_gc)?
                    .bindings_slice()
                    .get(index)
                    .is_some_and(|binding| binding.deletable);
                if !deletable {
                    return Ok(false);
                }
                self.scope
                    .mutate_cell(env, |cell, _| {
                        if index < cell.bindings_slice().len() {
                            let _ = cell.remove_binding(index);
                        }
                    })
                    .map_err(fail_gc)?;
                Ok(true)
            }
            Some(Found::Object(obj)) => self.delete(obj, parse_key(name), self.frame_strict()),
            None => self.with_native_roots(|vm| {
                let global = vm.name_global()?;
                let global_root = vm.root_native(global);
                let key = parse_key(name);
                if vm.has(global_root.get(vm), &key)? {
                    let strict = vm.frame_strict();
                    vm.delete(global_root.get(vm), key, strict)
                } else {
                    Ok(true)
                }
            }),
        }
    }

    /// Validates every declaration an eval or classic script introduces before
    /// any binding is created, so a rejected program leaves the global object
    /// and the enclosing environment untouched (ECMA-262 §16.1.7 steps 9-10,
    /// §19.2.1.1 steps 9-13).
    pub(super) fn precheck_declarations(
        &mut self,
        body: &[Stmt],
        strict: bool,
        var_env: VariableEnv<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let var_names = ae_js_bytecode::eval_var_declared_names(body, strict);
        let mut fn_names: Vec<String> = Vec::new();
        for stmt in body {
            if let Stmt::Function { func, .. } = stmt
                && let Some(name) = &func.name
                && !fn_names.iter().any(|seen| seen == name)
            {
                fn_names.push(name.clone());
            }
        }
        if let VariableEnv::Declarative(target) = var_env {
            // A var name may not hoist over a lexical binding in any block
            // between the eval and its variable environment.
            for name in &var_names {
                let mut current = self.envs.last().copied();
                let mut seen = Vec::new();
                while let Some(env) = current {
                    if env.compressed().raw() == target.compressed().raw() {
                        break;
                    }
                    let raw = env.compressed().raw();
                    if seen.contains(&raw) {
                        break;
                    }
                    seen.push(raw);
                    if let Some(index) = self.find_binding(env, name)? {
                        let kind = self
                            .scope
                            .get(env)
                            .map_err(fail_gc)?
                            .bindings_slice()
                            .get(index)
                            .map(|binding| binding.kind)
                            .unwrap_or(BIND_VAR);
                        if kind != BIND_VAR {
                            return Err(self.syntax_error(&format!(
                                "Identifier '{name}' has already been declared"
                            )));
                        }
                    }
                    current = self.env_snap(env)?.parent;
                }
            }
            return Ok(());
        }
        let global = self.global;
        for name in var_names.iter().chain(fn_names.iter()) {
            if self.find_binding(self.lexical, name)?.is_some() {
                return Err(
                    self.syntax_error(&format!("Identifier '{name}' has already been declared"))
                );
            }
        }
        let extensible = self.extensible(self.global_val())?;
        for name in &var_names {
            let key = PKey::Str(name.as_str().into());
            if self.prop_at(global, &key)?.is_none() && !extensible {
                return Err(self.type_error(&format!("cannot declare global variable '{name}'")));
            }
        }
        for name in &fn_names {
            let key = PKey::Str(name.as_str().into());
            match self.prop_at(global, &key)? {
                None => {
                    if !extensible {
                        return Err(
                            self.type_error(&format!("cannot declare global function '{name}'"))
                        );
                    }
                }
                Some(view) => {
                    if !view.configurable && (view.accessor || !view.writable || !view.enumerable) {
                        return Err(
                            self.type_error(&format!("cannot declare global function '{name}'"))
                        );
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn alloc_env(
        &mut self,
        parent: Option<Gc<'gc, JsCell>>,
        derived: bool,
        with_obj: bool,
        target: Option<Gc<'gc, JsCell>>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ENV);
            cell.set_derived(derived);
            cell.set_with_obj(with_obj);
            cell.set_parent(token.field_option(parent));
            cell.set_target(token.field_option(target));
            cell
        })
    }

    pub(super) fn env_snap(&self, env: Gc<'gc, JsCell>) -> Result<EnvSnap<'gc>, Fail<'gc>> {
        // One owner verification for the whole record; the parent and target
        // edges are validated individually by `resolve_field`.
        let object = self.scope.get(env).map_err(fail_gc)?;
        Ok(EnvSnap {
            derived: object.derived(),
            parent: self.scope.resolve_field(object.parent()).map_err(fail_gc)?,
        })
    }

    fn env_parent_null(&self, env: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(env).map_err(fail_gc)?.parent().is_null())
    }

    pub(super) fn var_env(&self) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let mut current = self.envs.last().copied();
        let mut seen = ChainSeen::new();
        while let Some(env) = current {
            let raw = env.compressed().raw();
            if seen.visit(raw) {
                break;
            }
            let snap = self.env_snap(env)?;
            if self.kind(env)? == KIND_ENV && snap.derived {
                return Ok(Some(env));
            }
            current = snap.parent;
        }
        Ok(None)
    }

    pub(super) fn lookup(&mut self, name: &str) -> Result<Option<Found<'gc>>, Fail<'gc>> {
        let mut current = self.envs.last().copied();
        let mut seen = ChainSeen::new();
        // Only an object environment consults a property key, so the key is
        // built on first use instead of on every identifier read.
        let mut object_key: Option<PKey> = None;
        while let Some(env) = current {
            let raw = env.compressed().raw();
            if seen.visit(raw) {
                break;
            }
            // One verified read supplies the environment's flags, its parent
            // edge, and its binding table. Snapshotting the cell and then
            // reading it again for the binding index would validate the same
            // environment twice per level, and an identifier read walks this
            // loop once per enclosing scope.
            let (with_obj, binding, mut parent, target) = {
                let object = self.scope.get(env).map_err(fail_gc)?;
                let binding = object.binding_pos(name);
                let parent = self.scope.resolve_field(object.parent()).map_err(fail_gc)?;
                // The target edge backs a `with` object environment only;
                // resolving it elsewhere would validate a null edge per level.
                let target = if object.with_obj() {
                    self.scope.resolve_field(object.target()).map_err(fail_gc)?
                } else {
                    None
                };
                (object.with_obj(), binding, parent, target)
            };
            let mut env = env;
            if with_obj && let Some(target) = target {
                let key = match object_key.take() {
                    Some(key) => key,
                    None => parse_key(name),
                };
                // Object-environment HasBinding order (ECMA-262 §8.1.1.2.1):
                // the property-existence check runs first and a miss ends
                // the lookup without ever reading `Symbol.unscopables` —
                // only a present binding consults the exclusion list.
                // Root `env` and `target` across `has` / `unscopable` because a
                // Proxy `has` trap or `@@unscopables` getter can run arbitrary JS
                // and trigger moving/compacting GC, relocating `env`, `target`,
                // and `parent`.
                let (found_obj, updated_env, updated_parent) = self.with_native_roots(|vm| {
                    let env_root = vm.root_cell(env);
                    let target_root = vm.root_native(Val::from_cell(target));
                    let found = vm.has(target_root.get(vm), &key)?
                        && !vm.unscopable(target_root.get(vm), name)?;
                    if found {
                        return Ok((Some(target_root.get(vm)), env_root.get(vm), None));
                    }
                    let cur_env = env_root.get(vm);
                    let cur_parent = {
                        let object = vm.scope.get(cur_env).map_err(fail_gc)?;
                        vm.scope.resolve_field(object.parent()).map_err(fail_gc)?
                    };
                    Ok((None, cur_env, cur_parent))
                })?;
                object_key = Some(key);
                if let Some(target_val) = found_obj {
                    return Ok(Some(Found::Object(target_val)));
                }
                env = updated_env;
                parent = updated_parent;
            }
            if let Some(index) = binding {
                return Ok(Some(Found::Binding { env, index }));
            }
            current = parent;
        }
        Ok(None)
    }

    fn unscopable(&mut self, obj: Val<'gc>, name: &str) -> Result<bool, Fail<'gc>> {
        let mark = self.get(obj, PKey::Sym(SYM_UNSCOPABLES), obj)?;
        if !self.is_object(mark)? {
            return Ok(false);
        }
        let bit = self.get_str(mark, name)?;
        self.to_boolean(bit)
    }

    pub(super) fn find_binding(
        &self,
        env: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<Option<usize>, Fail<'gc>> {
        let object = self.scope.get(env).map_err(fail_gc)?;
        Ok(object.binding_pos(name))
    }

    pub(super) fn add_binding(
        &mut self,
        env: Gc<'gc, JsCell>,
        name: &str,
        kind: u8,
        mutable: bool,
        initialized: bool,
        deletable: bool,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell_payload(env, |cell| {
                cell.push_binding(Binding {
                    name: name.into(),
                    kind,
                    mutable,
                    initialized,
                    deletable,
                    slot: crate::cell::Slot::undef(),
                    alias_env: ae_gc::GcField::null(),
                    alias_index: 0,
                });
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    fn import_target(
        &self,
        env: Gc<'gc, JsCell>,
        index: usize,
    ) -> Result<(Gc<'gc, JsCell>, usize), Fail<'gc>> {
        let alias = self
            .scope
            .read_field(env, |cell| &cell.bindings_slice()[index].alias_env)
            .map_err(fail_gc)?;
        let alias_index = self
            .scope
            .get(env)
            .map_err(fail_gc)?
            .bindings_slice()
            .get(index)
            .map(|binding| binding.alias_index)
            .unwrap_or(0);
        let Some(target) = alias else {
            return Err(host("import binding has no target"));
        };
        Ok((target, usize::try_from(alias_index).unwrap_or(usize::MAX)))
    }

    fn binding_view(&self, env: Gc<'gc, JsCell>, index: usize) -> Result<BindingView, Fail<'gc>> {
        let object = self.scope.get(env).map_err(fail_gc)?;
        let Some(binding) = object.bindings_slice().get(index) else {
            return Err(host("bad binding"));
        };
        Ok(BindingView {
            index,
            kind: binding.kind,
            mutable: binding.mutable,
            initialized: binding.initialized,
            imm: binding.slot.imm,
            edge: binding.slot.edge.raw().raw(),
        })
    }

    pub(super) fn read_binding(
        &mut self,
        env: Gc<'gc, JsCell>,
        index: usize,
        check_tdz: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let view = self.binding_view(env, index)?;
        if view.kind == crate::cell::BIND_IMPORT {
            let (target_env, target_index) = self.import_target(env, index)?;
            return self.read_binding(target_env, target_index, true);
        }
        if check_tdz && !view.initialized {
            // ECMA-262 §13.3.1 — reading an uninitialized lexical binding is a
            // catchable ReferenceError, never a host condition.
            return Err(self.reference_error("cannot access binding before initialization"));
        }
        self.read_edge(env, view.imm, view.edge, move |object| {
            object
                .bindings_slice()
                .get(view.index)
                .map(|binding| &binding.slot.edge)
                .unwrap_or(object.proto())
        })
    }

    pub(super) fn write_binding(
        &mut self,
        env: Gc<'gc, JsCell>,
        index: usize,
        value: Val<'gc>,
        init: bool,
    ) -> Result<(), Fail<'gc>> {
        let ok = self
            .scope
            .mutate_cell_field(
                env,
                |cell| binding_edge(cell, index),
                |cell, token| {
                    let Some(binding) = cell.bindings_slice_mut().get_mut(index) else {
                        return false;
                    };
                    write_slot(token, &mut binding.slot, value);
                    if init {
                        binding.initialized = true;
                    }
                    true
                },
            )
            .map_err(fail_gc)?;
        if ok { Ok(()) } else { Err(host("bad binding")) }
    }

    pub(super) fn global_val(&self) -> Val<'gc> {
        Val::from_cell(self.global)
    }
}
