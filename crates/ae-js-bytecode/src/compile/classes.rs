use super::*;
use std::collections::{HashMap, HashSet};

/// Hidden `addInitializer` list: a JS Array binding plus a done-flag binding.
///
/// Spec: proposal-decorators `addInitializer`. The array collects one entry
/// per `addInitializer(fn)` call during decorator application; the flag
/// guards re-entrant or late calls once the owning site has run.
struct DecorInitList {
    arr: String,
    done: String,
}

/// Spec: proposal-decorators decorator application context.
///
/// `(kind, name_reg, is_static, is_private, access_reg, init_list, add_fn)`
/// for one decorated element. The list owns the `addInitializer` collection;
/// `add_fn` is the shared implementation instantiated once per decorator.
type DecorCtx<'a> = (
    &'a str,
    u32,
    Option<bool>,
    Option<bool>,
    Option<u32>,
    &'a DecorInitList,
    usize,
);

impl Compiler {
    /// Evaluates decorator expressions left to right.
    ///
    /// Spec: proposal-decorators `DecoratorListEvaluation`. Expressions run in
    /// the enclosing environment, before the decorated element is installed.
    fn eval_decorators(&mut self, decorators: &[Expr]) -> Result<Vec<u32>, CompileError> {
        let mut regs = Vec::with_capacity(decorators.len());
        for decorator in decorators {
            regs.push(self.compile_expr(decorator)?);
        }
        Ok(regs)
    }

    /// Applies already-evaluated decorators from the inside out.
    ///
    /// Spec: proposal-decorators application order. A decorator return of
    /// `undefined` keeps `value`. Any other return replaces it. A
    /// non-callable decorator throws when the call opcode invokes it.
    /// When `ctx` is present, each application calls the decorator as
    /// `(value, context)` with a fresh context object carrying
    /// `addInitializer`; otherwise the legacy single-argument call is emitted.
    ///
    /// Spec: proposal-decorators decorator context objects.
    fn apply_decorators(
        &mut self,
        decorators: &[u32],
        value: u32,
        ctx: Option<DecorCtx<'_>>,
    ) -> Result<u32, CompileError> {
        let mut current = value;
        for &decorator in decorators.iter().rev() {
            self.emit(Op::ArgMark);
            self.emit(Op::Arg { src: current });
            if let Some((kind, name, is_static, is_private, access, list, add_fn)) = ctx.as_ref() {
                let add_init = self.closure_here(*add_fn)?;
                let context = self.make_decorator_context(
                    kind,
                    *name,
                    *is_static,
                    *is_private,
                    *access,
                    add_init,
                )?;
                let _ = list;
                self.emit(Op::Arg { src: context });
            }
            let called = self.reg()?;
            let this_reg = self.reg()?;
            self.emit(Op::LoadUndef { dst: this_reg });
            self.emit(Op::Call {
                dst: called,
                callee: decorator,
                this_reg,
                mode: CALL,
            });
            let undef = self.reg()?;
            self.emit(Op::LoadUndef { dst: undef });
            let unchanged = self.reg()?;
            self.emit(Op::Bin {
                dst: unchanged,
                op: BIN_SEQ,
                left: called,
                right: undef,
            });
            let next = self.reg()?;
            self.emit(Op::Move {
                dst: next,
                src: current,
            });
            let skip = self.jump_if(unchanged, WHEN_TRUTHY);
            // Spec: proposal-decorators decorator return validation. Class and
            // method/getter/setter decorators must return `undefined` or a
            // callable; any other value is a TypeError at class definition.
            if let Some((kind, ..)) = ctx.as_ref() {
                let typed = self.reg()?;
                self.emit(Op::Un {
                    dst: typed,
                    op: UN_TYPEOF,
                    src: called,
                });
                let func_name = self.load_string("function")?;
                let is_fn = self.reg()?;
                self.emit(Op::Bin {
                    dst: is_fn,
                    op: BIN_SEQ,
                    left: typed,
                    right: func_name,
                });
                let ok = self.jump_if(is_fn, WHEN_TRUTHY);
                let message = match *kind {
                    "class" => "class decorator must return undefined or a constructor",
                    _ => "method decorator must return undefined or a function",
                };
                self.throw_type_error(message)?;
                let ok_pc = self.here()?;
                self.patch(ok, ok_pc)?;
            }
            self.emit(Op::Move {
                dst: next,
                src: called,
            });
            let resume = self.here()?;
            self.patch(skip, resume)?;
            current = next;
        }
        Ok(current)
    }

    pub(super) fn compile_class_stmt(&mut self, class: &Class) -> Result<(), CompileError> {
        let value = self.compile_class(class, None)?;
        if let Some(name) = &class.name {
            self.init_name(name, value)?;
        }
        Ok(())
    }

    pub(super) fn compile_class(
        &mut self,
        class: &Class,
        hint: Option<&str>,
    ) -> Result<u32, CompileError> {
        self.check_stack()?;
        // ECMA-262 §15.7.1 static semantics: neither field initializers nor
        // computed element names may contain `arguments` — the initializer
        // scope chain has no arguments object to resolve it against.
        // ECMA-262 §15.7.1: private names are unique within a class body —
        // the sole exception is one getter paired with one setter of the
        // same static-ness.
        {
            // A name that is accepted has at most a getter and a setter.
            let mut private_uses: HashMap<&str, Vec<(bool, MethodKind)>> = HashMap::new();
            for element in &class.elements {
                let entries: Vec<(&PropKey, MethodKind, bool)> = match element {
                    ClassElement::Method {
                        key,
                        kind,
                        is_static,
                        ..
                    } => vec![(key, *kind, *is_static)],
                    // An auto-accessor occupies the private name as both a
                    // getter and a setter, so it conflicts with every other
                    // use of that name (proposal-decorators).
                    ClassElement::Field {
                        key,
                        is_static,
                        auto: true,
                        ..
                    } => vec![
                        (key, MethodKind::Getter, *is_static),
                        (key, MethodKind::Setter, *is_static),
                    ],
                    ClassElement::Field { key, is_static, .. } => {
                        vec![(key, MethodKind::Method, *is_static)]
                    }
                    ClassElement::StaticBlock { .. } => continue,
                };
                for (key, kind, is_static) in entries {
                    let PropKey::Private(name) = key else {
                        continue;
                    };
                    let uses = private_uses.entry(name.as_str()).or_default();
                    let conflicts = uses.iter().any(|(st, k)| {
                        *st != is_static
                            || *k == MethodKind::Method
                            || kind == MethodKind::Method
                            || *k == kind
                    });
                    if conflicts {
                        return Err(err("duplicate private name in class body"));
                    }
                    uses.push((is_static, kind));
                }
            }
        }
        for element in &class.elements {
            // ECMA-262 §15.7.1: `arguments` is forbidden in field initializers
            // and static blocks — both evaluate in a scope with no arguments
            // object. Computed keys are unaffected: they evaluate in the
            // ordinary outer scope, where arguments may exist.
            let bad = match element {
                ClassElement::Method { .. } => false,
                ClassElement::Field { init, .. } => {
                    init.as_ref().is_some_and(expr_contains_arguments)
                }
                ClassElement::StaticBlock { body } => body.iter().any(stmt_contains_arguments),
            };
            if bad {
                return Err(err(
                    "'arguments' is not allowed in class field initializers or static blocks",
                ));
            }
        }
        self.enter();
        // ECMA-262 §15.7.1: private names are lexically scoped to the class
        // body. The second string is the binding that will hold the runtime
        // Private Name, not the key itself.
        let mut scope = Vec::new();
        let mut named = HashSet::new();
        for element in &class.elements {
            let key = match element {
                ClassElement::Method { key, .. } | ClassElement::Field { key, .. } => key,
                _ => continue,
            };
            if let PropKey::Private(name) = key
                && named.insert(name.as_str())
            {
                scope.push((name.clone(), format!("\u{200c}#{name}")));
            }
        }
        let pushed_private = !scope.is_empty();
        if let Some(name) = &class.name {
            self.declare(name, DECL_CONST)?;
        }
        // Class decorator expressions run while the class binding is still
        // uninitialized and before heritage or the class body (proposal-decorators).
        let class_decorators = self.eval_decorators(&class.decorators)?;
        // The heritage expression evaluates in the OUTER private environment:
        // the class's own private names enter scope only for the body
        // (ECMA-262 §15.7.1 — the private scope boundary is the class body,
        // not the heritage clause).
        let super_reg = if let Some(super_class) = &class.super_class {
            Some(self.compile_expr(super_class)?)
        } else {
            None
        };
        if pushed_private {
            self.push_private_scope(scope.clone());
            for (_, binding) in &scope {
                let dst = self.reg()?;
                self.emit(Op::FreshPrivate { dst });
                self.declare(binding, DECL_LET)?;
                self.init_name(binding, dst)?;
            }
        }
        let derived = super_reg.is_some();
        let mut ctor_func = None;
        let mut ctor_decorators: &[Expr] = &[];
        let mut elements = Vec::new();
        for element in &class.elements {
            match element {
                ClassElement::Method {
                    key,
                    func,
                    kind,
                    is_static,
                    decorators,
                } if is_constructor(key, *kind, *is_static) => {
                    ctor_func = Some(func);
                    ctor_decorators = decorators.as_slice();
                }
                other => elements.push(other),
            }
        }
        let ctor_deco_regs = self.eval_decorators(ctor_decorators)?;
        let mut element_deco_regs = Vec::with_capacity(elements.len());
        for element in &elements {
            let regs = match element {
                ClassElement::Method { decorators, .. }
                | ClassElement::Field { decorators, .. } => self.eval_decorators(decorators)?,
                ClassElement::StaticBlock { .. } => Vec::new(),
            };
            element_deco_regs.push(regs);
        }
        // Spec: proposal-decorators `addInitializer`.
        //
        // One hidden array per initializer site, created in the class
        // definition environment so every decorator closure and every field
        // initializer captures it. Lists are only allocated when a decorator
        // could push into them, keeping undecorated classes byte-identical.
        let class_inits = if class.decorators.is_empty() {
            None
        } else {
            let list = self.new_decor_init_list()?;
            let func = self.compile_add_initializer_fn(&list)?;
            Some((list, func))
        };
        let needs_instance_methods = !ctor_deco_regs.is_empty()
            || elements.iter().enumerate().any(|(i, element)| {
                !element_deco_regs[i].is_empty()
                    && matches!(
                        element,
                        ClassElement::Method {
                            is_static: false,
                            ..
                        }
                    )
            });
        let needs_static_methods = elements.iter().enumerate().any(|(i, element)| {
            !element_deco_regs[i].is_empty()
                && matches!(
                    element,
                    ClassElement::Method {
                        is_static: true,
                        ..
                    }
                )
        });
        let instance_method_inits = if needs_instance_methods {
            let list = self.new_decor_init_list()?;
            let func = self.compile_add_initializer_fn(&list)?;
            Some((list, func))
        } else {
            None
        };
        let static_method_inits = if needs_static_methods {
            let list = self.new_decor_init_list()?;
            let func = self.compile_add_initializer_fn(&list)?;
            Some((list, func))
        } else {
            None
        };
        let ctor_idx = if let Some(func) = ctor_func {
            self.prepare_func(
                func,
                Role::Constructor { derived },
                class.name.as_deref().or(hint),
            )?
        } else {
            self.synthetic_constructor(derived, class.name.as_deref().or(hint))?
        };
        // A class constructor's [[SourceText]] is the whole class production,
        // never its `constructor` method (ECMA-262 §20.2.3.5 — the
        // `ClassDeclaration` / `ClassExpression` text). This also covers the
        // implicit constructor, which has no source of its own.
        self.functions[ctor_idx].source.clone_from(&class.source);
        let ctor = self.reg()?;
        let ctor_id = u32::try_from(ctor_idx).map_err(|_| err("function index overflow"))?;
        self.emit(Op::Closure {
            dst: ctor,
            func: ctor_id,
        });
        // Spec: proposal-decorators constructor decorators run as method
        // decorators (`kind: "method"`, `name: "constructor"`); their
        // initializers join the instance list (construction, before fields).
        let ctor = if ctor_deco_regs.is_empty() {
            self.apply_decorators(&ctor_deco_regs, ctor, None)?
        } else if let Some((list, func)) = instance_method_inits.as_ref() {
            let name_reg = self.load_string("constructor")?;
            self.apply_decorators(
                &ctor_deco_regs,
                ctor,
                Some((
                    "method",
                    name_reg,
                    Some(false),
                    Some(false),
                    None,
                    list,
                    *func,
                )),
            )?
        } else {
            self.apply_decorators(&ctor_deco_regs, ctor, None)?
        };
        if let Some(name) = &class.name {
            self.init_name(name, ctor)?;
        }
        let proto = self.reg()?;
        self.emit(Op::Object { dst: proto });
        if let Some(super_reg) = super_reg {
            // ECMA-262 §15.7.14. `extends null` sets the instance prototype to null and
            // the constructor's [[Prototype]] to Function.prototype.
            let null_reg = self.reg()?;
            self.emit(Op::LoadNull { dst: null_reg });
            let is_null = self.reg()?;
            self.emit(Op::Bin {
                dst: is_null,
                op: BIN_SEQ,
                left: super_reg,
                right: null_reg,
            });
            let null_jump = self.jump_if(is_null, WHEN_TRUTHY);
            // Non-null heritage must be a constructor whose `prototype` is
            // an object or null — the op performs the spec's validation
            // ordering, including the user-visible Get (ECMA-262 §15.7.14).
            let super_proto = self.reg()?;
            self.emit(Op::ClassHeritage {
                dst: super_proto,
                super_reg,
            });
            self.emit(Op::SetProto {
                obj: proto,
                proto: super_proto,
            });
            self.emit(Op::SetProto {
                obj: ctor,
                proto: super_reg,
            });
            let end_jump = self.jump(0);
            let null_pc = self.here()?;
            self.patch(null_jump, null_pc)?;
            self.emit(Op::SetProto {
                obj: proto,
                proto: null_reg,
            });
            let function_name = self.name_id("Function")?;
            let function = self.reg()?;
            self.emit(Op::GetName {
                dst: function,
                name: function_name,
            });
            let proto_key = self.load_string("prototype")?;
            let function_proto = self.reg()?;
            self.emit(Op::GetProp {
                dst: function_proto,
                obj: function,
                key: proto_key,
            });
            self.emit(Op::SetProto {
                obj: ctor,
                proto: function_proto,
            });
            let end_pc = self.here()?;
            self.patch(end_jump, end_pc)?;
        }
        // ECMA-262 §15.7.10/§9.2.5: the constructor's `prototype` property is
        // non-writable, non-enumerable, non-configurable; the prototype's
        // `constructor` property is writable and configurable but
        // non-enumerable — both install with define semantics.
        let key = self.load_string("prototype")?;
        self.emit(Op::DefMethod {
            obj: ctor,
            key,
            src: proto,
            attrs: 0,
        });
        let key = self.load_string("constructor")?;
        self.emit(Op::DefMethod {
            obj: proto,
            key,
            src: ctor,
            attrs: 0b101,
        });
        // ECMA-262 §15.7.10: the constructor is a method definition whose
        // [[HomeObject]] is the class prototype, so `super` property
        // references inside the constructor body resolve against the
        // superclass prototype.
        self.emit(Op::SetHome {
            func: ctor,
            home: proto,
        });
        // ECMA-262 §15.7.10 step 10: every computed element key evaluates
        // once, in source order, during class definition — before any static
        // initializer runs and before construction touches instance field
        // initializers. Each key value is stored in a hidden lexical temp
        // that the initializer closures capture; `compile_key` resolves the
        // hoisted temp instead of re-evaluating the expression.
        let mut key_temps: Vec<Option<String>> = Vec::with_capacity(elements.len());
        let mut temp_index = 0usize;
        for element in &elements {
            let key = match element {
                ClassElement::Method { key, .. } | ClassElement::Field { key, .. } => key,
                ClassElement::StaticBlock { .. } => {
                    key_temps.push(None);
                    continue;
                }
            };
            if let PropKey::Computed(expr) = key {
                let value = self.compile_expr(expr)?;
                // ECMA-262 §15.7.10 step 10 / §13.3.5.1: ClassElementName
                // evaluation includes the ToPropertyKey conversion, so a
                // non-callable Symbol.toPrimitive or a throwing conversion
                // errors at class definition time — before any initializer
                // or static element runs, even if the class never
                // instantiates.
                let converted = self.reg()?;
                self.emit(Op::ToPropKey {
                    dst: converted,
                    src: value,
                });
                let temp = format!("\u{200c}ck{temp_index}");
                temp_index += 1;
                self.declare(&temp, DECL_LET)?;
                self.init_name(&temp, converted)?;
                key_temps.push(Some(temp));
            } else {
                key_temps.push(None);
            }
        }
        let mut field_inits = Vec::new();
        let mut private_installs: Vec<(String, PropKey, MethodKind)> = Vec::new();
        // Spec: proposal-decorators static extra initializers run after static
        // methods are assigned but before any static field or block runs.
        // Methods are applied in their own pass so a static field earlier in
        // source cannot seal that shared list before a later static method
        // decorator calls `addInitializer`. Fields and static blocks keep
        // their source order in the second pass. The flag then fires the list
        // ahead of the first static element; when the class has no static
        // elements the list runs after the element loop instead.
        let mut static_inits_run = false;
        let mut ordered = Vec::with_capacity(elements.len());
        let mut deferred = Vec::new();
        for (element_index, element) in elements.into_iter().enumerate() {
            let key_temp = key_temps.get(element_index).cloned().flatten();
            if matches!(element, ClassElement::Method { .. }) {
                ordered.push((element_index, key_temp, element));
            } else {
                deferred.push((element_index, key_temp, element));
            }
        }
        ordered.append(&mut deferred);
        for (element_index, key_temp, element) in ordered {
            let deco_regs = &element_deco_regs[element_index];
            match element {
                ClassElement::Method {
                    key,
                    func,
                    kind,
                    is_static,
                    decorators: _,
                } => {
                    let home = if *is_static { ctor } else { proto };
                    let method = self.compile_method(func, *kind)?;
                    // Spec: proposal-decorators method/getter/setter decorators.
                    //
                    // Each decorator runs as `(value, context)` with
                    // `context = { kind, name, static, private, access,
                    // addInitializer }`. Instance-element initializers collect
                    // into the class-wide instance list (run at construction
                    // before fields); static-element initializers collect into
                    // the class-wide static list (run at definition before
                    // static fields). `access.get` observes the finished
                    // method via a hidden binding updated after application.
                    let method = if deco_regs.is_empty() {
                        self.apply_decorators(deco_regs, method, None)?
                    } else {
                        let kind_str = match kind {
                            MethodKind::Method => "method",
                            MethodKind::Getter => "getter",
                            MethodKind::Setter => "setter",
                        };
                        let name_reg = self.decorator_name_reg(key, key_temp.as_deref())?;
                        let is_private = matches!(key, PropKey::Private(_));
                        static NEXT_FINAL: std::sync::atomic::AtomicU64 =
                            std::sync::atomic::AtomicU64::new(1);
                        let final_name = format!(
                            "\u{200c}df{}",
                            NEXT_FINAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        );
                        self.declare(&final_name, DECL_LET)?;
                        self.init_name(&final_name, method)?;
                        let access = match kind {
                            MethodKind::Method => {
                                let func = self.compile_access_get_method(&final_name)?;
                                let reg = self.closure_here(func)?;
                                Some(self.make_access_object(Some(reg), None)?)
                            }
                            MethodKind::Getter => {
                                let func = self.compile_access_call_getter(&final_name)?;
                                let reg = self.closure_here(func)?;
                                Some(self.make_access_object(Some(reg), None)?)
                            }
                            MethodKind::Setter => {
                                let func = self.compile_access_call_setter(&final_name)?;
                                let reg = self.closure_here(func)?;
                                Some(self.make_access_object(None, Some(reg))?)
                            }
                        };
                        let list = if *is_static {
                            static_method_inits.as_ref()
                        } else {
                            instance_method_inits.as_ref()
                        };
                        let method = if let Some((list, func)) = list {
                            self.apply_decorators(
                                deco_regs,
                                method,
                                Some((
                                    kind_str,
                                    name_reg,
                                    Some(*is_static),
                                    Some(is_private),
                                    access,
                                    list,
                                    *func,
                                )),
                            )?
                        } else {
                            self.apply_decorators(deco_regs, method, None)?
                        };
                        self.set_name(&final_name, method)?;
                        method
                    };
                    self.emit(Op::SetHome { func: method, home });
                    // Private methods are immutable bindings (ECMA-262 §15.7.1
                    // PrivateSet step 4): install them non-writable so the
                    // write path can detect assignment attempts exactly.
                    let private_method = matches!(key, PropKey::Private(_));
                    if private_method && !*is_static {
                        // ECMA-262 §9.2.7 InitializeInstanceElements: instance
                        // private methods and accessors install per-instance
                        // during construction — not on the prototype at class
                        // definition time. The closure object itself is created
                        // once here and shared across every instance; the
                        // hidden lexical temp carries it to the per-instance
                        // installer, which runs ahead of the field
                        // initializers.
                        let temp = format!("\u{200c}pm{temp_index}");
                        temp_index += 1;
                        self.declare(&temp, DECL_LET)?;
                        self.init_name(&temp, method)?;
                        private_installs.push((temp, key.clone(), *kind));
                        continue;
                    }
                    let key = self.compile_key_hoisted(key, key_temp.as_deref())?;
                    if *is_static {
                        self.emit(Op::CheckStaticKey { key });
                    }
                    match kind {
                        MethodKind::Getter => {
                            self.emit(Op::DefGetter {
                                obj: home,
                                key,
                                src: method,
                                enumerable: 0,
                            });
                        }
                        MethodKind::Setter => {
                            self.emit(Op::DefSetter {
                                obj: home,
                                key,
                                src: method,
                                enumerable: 0,
                            });
                        }
                        MethodKind::Method => {
                            self.emit(Op::DefMethod {
                                obj: home,
                                key,
                                src: method,
                                attrs: if private_method { 0b1100 } else { 0b1101 },
                            });
                        }
                    }
                }
                ClassElement::Field {
                    key,
                    init,
                    is_static,
                    decorators: _,
                    auto,
                } => {
                    // Spec: proposal-decorators field decorators and extra
                    // initializers.
                    //
                    // Each decorator runs as `(undefined, context)` with
                    // `context = { kind: "field", name, static, private,
                    // addInitializer }`. Returned initializer functions chain
                    // closest-first over the field value; `addInitializer`
                    // functions collect into a per-field list that runs
                    // immediately after this field initializes, with `this`
                    // set to the instance (or the constructor when static).
                    // The list seals right after application so late adds
                    // throw; per-construction runs use the noseal path.
                    let field_inits_list = if deco_regs.is_empty() {
                        None
                    } else {
                        let list = self.new_decor_init_list()?;
                        let func = self.compile_add_initializer_fn(&list)?;
                        Some((list, func))
                    };
                    // Spec: proposal-decorators auto-accessors use the
                    // accessor calling convention (`{ get, set }` in,
                    // `{ get, set, init }` out), never the field convention.
                    if *auto {
                        if let Some((list, func)) = field_inits_list.as_ref() {
                            self.compile_decorated_auto_field(
                                key,
                                init.as_ref(),
                                *is_static,
                                key_temp.as_deref(),
                                ctor,
                                proto,
                                &mut field_inits,
                                deco_regs,
                                list,
                                *func,
                            )?;
                            continue;
                        }
                    }
                    let extras = if let Some((list, func)) = field_inits_list.as_ref() {
                        let name_reg = self.decorator_name_reg(key, key_temp.as_deref())?;
                        let is_private = matches!(key, PropKey::Private(_));
                        // Spec: proposal-decorators field `access` observes the
                        // finished storage directly from the receiver.
                        let get_fn = self.compile_access_get_field(key, key_temp.as_deref())?;
                        let get_reg = self.closure_here(get_fn)?;
                        let set_fn = self.compile_access_set_field(key, key_temp.as_deref())?;
                        let set_reg = self.closure_here(set_fn)?;
                        let access = self.make_access_object(Some(get_reg), Some(set_reg))?;
                        let temps = self.apply_field_decorators(
                            deco_regs,
                            Some((
                                "field",
                                name_reg,
                                Some(*is_static),
                                Some(is_private),
                                Some(access),
                                list,
                                *func,
                            )),
                        )?;
                        self.emit_seal_inits(list)?;
                        temps
                    } else {
                        self.apply_field_decorators(deco_regs, None)?
                    };
                    let field_inits_ref = field_inits_list.as_ref().map(|(list, _)| list);
                    if *auto {
                        self.compile_auto_field(
                            key,
                            init.as_ref(),
                            *is_static,
                            key_temp.as_deref(),
                            ctor,
                            proto,
                            &mut field_inits,
                            &extras,
                            field_inits_ref,
                        )?;
                        continue;
                    }
                    let init_idx = self.compile_field_fn(
                        key,
                        init.as_ref(),
                        key_temp.as_deref(),
                        &extras,
                        field_inits_ref,
                    )?;
                    // Computed static field keys face the same `prototype`
                    // ban as methods — validate the hoisted key before the
                    // initializer runs (ECMA-262 §15.7.14). Literal keys
                    // already error at parse time.
                    if *is_static {
                        if let Some(temp) = key_temp.as_deref() {
                            let key_name = self.name_id(temp)?;
                            let key_reg = self.reg()?;
                            self.emit(Op::GetName {
                                dst: key_reg,
                                name: key_name,
                            });
                            self.emit(Op::CheckStaticKey { key: key_reg });
                        }
                    }
                    if *is_static {
                        if !static_inits_run {
                            if let Some((list, _)) = static_method_inits.as_ref() {
                                self.emit_run_inits(list, ctor)?;
                            }
                            static_inits_run = true;
                        }
                        self.emit(Op::ArgMark);
                        let call = self.reg()?;
                        let func = self.reg()?;
                        let id =
                            u32::try_from(init_idx).map_err(|_| err("function index overflow"))?;
                        self.emit(Op::Closure {
                            dst: func,
                            func: id,
                        });
                        // Static field initializers home-bind to the class
                        // constructor itself so `super` resolves against the
                        // superclass static surface (ECMA-262 §15.7.14).
                        self.emit(Op::SetHome { func, home: ctor });
                        self.emit(Op::Call {
                            dst: call,
                            callee: func,
                            this_reg: ctor,
                            mode: CALL_METHOD,
                        });
                    } else {
                        field_inits.push(
                            u32::try_from(init_idx).map_err(|_| err("function index overflow"))?,
                        );
                    }
                }
                ClassElement::StaticBlock { body } => {
                    // Static fields and blocks share one evaluation order —
                    // textual — because both compile to immediate constructor-
                    // receiver calls in element order (ECMA-262 §15.7.14).
                    if !static_inits_run {
                        if let Some((list, _)) = static_method_inits.as_ref() {
                            self.emit_run_inits(list, ctor)?;
                        }
                        static_inits_run = true;
                    }
                    let block_idx = self.compile_static_block_fn(body)?;
                    self.emit(Op::ArgMark);
                    let call = self.reg()?;
                    let func = self.reg()?;
                    let id =
                        u32::try_from(block_idx).map_err(|_| err("function index overflow"))?;
                    self.emit(Op::Closure {
                        dst: func,
                        func: id,
                    });
                    // ECMA-262 §15.7.14: the static block's [[HomeObject]] is
                    // the class constructor itself — `super.x` inside the
                    // block reads the heritage chain exactly as static
                    // methods do.
                    self.emit(Op::SetHome { func, home: ctor });
                    self.emit(Op::Call {
                        dst: call,
                        callee: func,
                        this_reg: ctor,
                        mode: CALL_METHOD,
                    });
                }
            }
        }
        if !private_installs.is_empty() {
            let installer = self.compile_private_installer(&private_installs)?;
            let installer_id =
                u32::try_from(installer).map_err(|_| err("function index overflow"))?;
            // ECMA-262 §9.2.7: every private method installs before any field
            // initializer runs, regardless of interleaving in source order.
            field_inits.insert(0, installer_id);
        }
        // Spec: proposal-decorators instance extra initializers.
        //
        // Method-derived initializers run at construction after private
        // methods install but before any field, so the runner joins
        // `field_inits` immediately behind the private installer. The list
        // seals here at class-definition time; per-construction runs use the
        // noseal path.
        if let Some((list, _)) = instance_method_inits.as_ref() {
            self.emit_seal_inits(list)?;
            let runner = self.compile_inits_runner(list)?;
            let runner_id = u32::try_from(runner).map_err(|_| err("function index overflow"))?;
            let at = usize::from(!private_installs.is_empty());
            let at = at.min(field_inits.len());
            field_inits.insert(at, runner_id);
        }
        if !static_inits_run {
            if let Some((list, _)) = static_method_inits.as_ref() {
                self.emit_run_inits(list, ctor)?;
            }
        }
        self.functions[ctor_idx].field_inits = field_inits;
        // Spec: proposal-decorators class decorators and class initializers.
        //
        // Each class decorator runs as `(value, context)` with
        // `context = { kind: "class", name, addInitializer }`. Initializers
        // collected via `addInitializer` run after the class is finished,
        // with `this` set to the final class value.
        let class_value = if let Some((list, func)) = class_inits.as_ref() {
            let name_reg = if let Some(name) = &class.name {
                self.load_string(name)?
            } else {
                let dst = self.reg()?;
                self.emit(Op::LoadUndef { dst });
                dst
            };
            let applied = self.apply_decorators(
                &class_decorators,
                ctor,
                Some(("class", name_reg, None, None, None, list, *func)),
            )?;
            self.emit_run_inits(list, applied)?;
            applied
        } else {
            self.apply_decorators(&class_decorators, ctor, None)?
        };
        if pushed_private {
            self.pop_private_scope();
        }
        self.leave();
        Ok(class_value)
    }

    pub(super) fn compile_method(
        &mut self,
        func: &Func,
        kind: MethodKind,
    ) -> Result<u32, CompileError> {
        // Accessors carry the `get `/`set ` prefix in their function name
        // (ECMA-262 §14.3.9/§14.4.10 SetFunctionName with the prefix step).
        if matches!(kind, MethodKind::Getter | MethodKind::Setter) {
            if let Some(name) = &func.name {
                let prefix = if matches!(kind, MethodKind::Getter) {
                    "get "
                } else {
                    "set "
                };
                let prefixed = format!("{prefix}{name}");
                return self.compile_func_with_name(func, Role::Method, None, Some(&prefixed));
            }
        }
        self.compile_func(func, Role::Method, None)
    }

    /// Compiles the per-instance private element installer: a synthetic
    /// zero-argument function that defines each instance private method and
    /// accessor on `this` in definition order. The closures are read from
    /// the hidden lexical temps captured at class evaluation, so every
    /// instance receives the same function objects (ECMA-262 §9.2.7).
    fn compile_private_installer(
        &mut self,
        installs: &[(String, PropKey, MethodKind)],
    ) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: None,
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: true,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = true;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        for (temp, key, kind) in installs {
            let temp_id = self.intern_string(temp)?;
            let method = self.reg()?;
            self.emit(Op::GetName {
                dst: method,
                name: temp_id,
            });
            let this_reg = self.reg()?;
            self.emit(Op::LoadThis { dst: this_reg });
            let key_reg = self.compile_key_hoisted(key, None)?;
            match kind {
                MethodKind::Getter => {
                    self.emit(Op::DefGetter {
                        obj: this_reg,
                        key: key_reg,
                        src: method,
                        enumerable: 0,
                    });
                }
                MethodKind::Setter => {
                    self.emit(Op::DefSetter {
                        obj: this_reg,
                        key: key_reg,
                        src: method,
                        enumerable: 0,
                    });
                }
                MethodKind::Method => {
                    self.emit(Op::DefMethod {
                        obj: this_reg,
                        key: key_reg,
                        src: method,
                        attrs: 0b1100,
                    });
                }
            }
        }
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    /// Field decorators may return an initializer. `undefined` leaves the
    /// field's own initializer alone. Any other non-function is a TypeError
    /// at class definition. Closest decorator runs first (proposal-decorators).
    ///
    /// Spec: proposal-decorators decorator context objects. When `ctx` is
    /// present each decorator runs as `(undefined, context)` with
    /// `context = { kind: "field", name, static, private, addInitializer }`.
    fn apply_field_decorators(
        &mut self,
        decorators: &[u32],
        ctx: Option<DecorCtx<'_>>,
    ) -> Result<Vec<String>, CompileError> {
        let mut temps = Vec::new();
        for &decorator in decorators.iter().rev() {
            self.emit(Op::ArgMark);
            let arg = self.reg()?;
            self.emit(Op::LoadUndef { dst: arg });
            self.emit(Op::Arg { src: arg });
            if let Some((kind, name, is_static, is_private, access, list, add_fn)) = ctx.as_ref() {
                let add_init = self.closure_here(*add_fn)?;
                let context = self.make_decorator_context(
                    kind,
                    *name,
                    *is_static,
                    *is_private,
                    *access,
                    add_init,
                )?;
                let _ = list;
                self.emit(Op::Arg { src: context });
            }
            let called = self.reg()?;
            let this_reg = self.reg()?;
            self.emit(Op::LoadUndef { dst: this_reg });
            self.emit(Op::Call {
                dst: called,
                callee: decorator,
                this_reg,
                mode: CALL,
            });
            let typed = self.reg()?;
            self.emit(Op::Un {
                dst: typed,
                op: UN_TYPEOF,
                src: called,
            });
            let undef_name = self.load_string("undefined")?;
            let is_undef = self.reg()?;
            self.emit(Op::Bin {
                dst: is_undef,
                op: BIN_SEQ,
                left: typed,
                right: undef_name,
            });
            let skip = self.jump_if(is_undef, WHEN_TRUTHY);
            let func_name = self.load_string("function")?;
            let is_fn = self.reg()?;
            self.emit(Op::Bin {
                dst: is_fn,
                op: BIN_SEQ,
                left: typed,
                right: func_name,
            });
            let ok = self.jump_if(is_fn, WHEN_TRUTHY);
            self.throw_type_error("field decorator must return undefined or a function")?;
            let resume = self.here()?;
            self.patch(ok, resume)?;
            let end = self.here()?;
            self.patch(skip, end)?;
            // The binding exists for either result. The field initializer
            // calls it only when it is a function; skipping `InitName` on
            // `undefined` left the later lookup unresolved.
            temps.push(self.stash_let(called)?);
        }
        Ok(temps)
    }

    fn stash_let(&mut self, value: u32) -> Result<String, CompileError> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let name = format!(
            "\u{200c}fi{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        self.declare(&name, DECL_LET)?;
        self.init_name(&name, value)?;
        Ok(name)
    }

    /// Spec: proposal-decorators `addInitializer`.
    fn new_decor_init_list(&mut self) -> Result<DecorInitList, CompileError> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let arr_name = format!("\u{200c}dia{id}");
        let done_name = format!("\u{200c}did{id}");
        let arr_reg = self.reg()?;
        self.emit(Op::Array { dst: arr_reg });
        self.declare(&arr_name, DECL_LET)?;
        self.init_name(&arr_name, arr_reg)?;
        let done_reg = self.reg()?;
        self.emit(Op::LoadBool {
            dst: done_reg,
            value: false,
        });
        self.declare(&done_name, DECL_LET)?;
        self.init_name(&done_name, done_reg)?;
        Ok(DecorInitList {
            arr: arr_name,
            done: done_name,
        })
    }

    /// Spec: proposal-decorators `addInitializer`.
    ///
    /// Compiles the shared implementation once; each `Closure` of it captures
    /// the owning list's bindings, so every context gets a fresh function
    /// object pushing into the same array. Non-callable arguments and calls
    /// after the owning site ran are TypeErrors.
    fn compile_add_initializer_fn(&mut self, list: &DecorInitList) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("addInitializer".to_owned()),
            length: 1,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = false;
        self.enter();
        let func = self.reg()?;
        self.emit(Op::LoadArg {
            dst: func,
            index: 0,
        });
        let typed = self.reg()?;
        self.emit(Op::Un {
            dst: typed,
            op: UN_TYPEOF,
            src: func,
        });
        let func_name = self.load_string("function")?;
        let is_fn = self.reg()?;
        self.emit(Op::Bin {
            dst: is_fn,
            op: BIN_SEQ,
            left: typed,
            right: func_name,
        });
        let callable = self.jump_if(is_fn, WHEN_TRUTHY);
        self.throw_type_error("addInitializer must be called with a function")?;
        let callable_pc = self.here()?;
        self.patch(callable, callable_pc)?;
        let done = self.load_binding(&list.done)?;
        let ready = self.jump_if(done, WHEN_FALSY);
        self.throw_type_error("addInitializer cannot be called after decoration")?;
        let ready_pc = self.here()?;
        self.patch(ready, ready_pc)?;
        let arr = self.load_binding(&list.arr)?;
        let push_key = self.load_string("push")?;
        let push = self.reg()?;
        self.emit(Op::GetProp {
            dst: push,
            obj: arr,
            key: push_key,
        });
        self.emit(Op::ArgMark);
        self.emit(Op::Arg { src: func });
        let pushed = self.reg()?;
        self.emit(Op::Call {
            dst: pushed,
            callee: push,
            this_reg: arr,
            mode: CALL_METHOD,
        });
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    /// Spec: proposal-decorators decorator context objects.
    ///
    /// Builds `{ kind, name, [static, private, access,] addInitializer }`
    /// with plain data properties. `is_static`/`is_private`/`access` are
    /// omitted for class contexts and present for class-element contexts.
    #[allow(clippy::too_many_arguments)]
    fn make_decorator_context(
        &mut self,
        kind: &str,
        name: u32,
        is_static: Option<bool>,
        is_private: Option<bool>,
        access: Option<u32>,
        add_init: u32,
    ) -> Result<u32, CompileError> {
        let dst = self.reg()?;
        self.emit(Op::Object { dst });
        let kind_key = self.load_string("kind")?;
        let kind_val = self.load_string(kind)?;
        self.emit(Op::DefMethod {
            obj: dst,
            key: kind_key,
            src: kind_val,
            attrs: 7,
        });
        let name_key = self.load_string("name")?;
        self.emit(Op::DefMethod {
            obj: dst,
            key: name_key,
            src: name,
            attrs: 7,
        });
        if let Some(value) = is_static {
            let key = self.load_string("static")?;
            let val = self.reg()?;
            self.emit(Op::LoadBool { dst: val, value });
            self.emit(Op::DefMethod {
                obj: dst,
                key,
                src: val,
                attrs: 7,
            });
        }
        if let Some(value) = is_private {
            let key = self.load_string("private")?;
            let val = self.reg()?;
            self.emit(Op::LoadBool { dst: val, value });
            self.emit(Op::DefMethod {
                obj: dst,
                key,
                src: val,
                attrs: 7,
            });
        }
        if let Some(access) = access {
            let key = self.load_string("access")?;
            self.emit(Op::DefMethod {
                obj: dst,
                key,
                src: access,
                attrs: 7,
            });
        }
        let key = self.load_string("addInitializer")?;
        self.emit(Op::DefMethod {
            obj: dst,
            key,
            src: add_init,
            attrs: 7,
        });
        Ok(dst)
    }

    /// Spec: proposal-decorators `addInitializer` timing.
    ///
    /// Marks the list done before running so re-entrant adds throw, then runs
    /// every collected initializer with the given `this` value.
    fn emit_run_inits(&mut self, list: &DecorInitList, this_reg: u32) -> Result<(), CompileError> {
        self.emit_seal_inits(list)?;
        self.emit_run_inits_noseal(list, this_reg)
    }

    /// Spec: proposal-decorators `addInitializer`.
    ///
    /// Freezes one initializer list without running it. Per-instance lists
    /// seal at class-definition time (right after their decorators apply) and
    /// run later on every construction; the runner itself must not re-seal.
    fn emit_seal_inits(&mut self, list: &DecorInitList) -> Result<(), CompileError> {
        let done_val = self.reg()?;
        self.emit(Op::LoadBool {
            dst: done_val,
            value: true,
        });
        self.set_name(&list.done, done_val)
    }

    /// Spec: proposal-decorators `addInitializer` timing.
    ///
    /// Runs every collected initializer with the given `this` value without
    /// touching the done flag. Used for per-construction runs whose lists
    /// sealed at class-definition time.
    fn emit_run_inits_noseal(
        &mut self,
        list: &DecorInitList,
        this_reg: u32,
    ) -> Result<(), CompileError> {
        let arr = self.load_binding(&list.arr)?;
        self.emit(Op::RunInitializers { arr, this_reg });
        Ok(())
    }

    /// Spec: proposal-decorators decorator context `name`.
    ///
    /// Literal keys use their text (`"x"`); numeric keys use their decimal
    /// spelling (`1` for `accessor 1`); private keys use the description
    /// without `#`; computed keys use the hoisted ToPropertyKey value, which
    /// is already evaluated once in source order before any initializer runs
    /// (ECMA-262 §15.7.10 step 10).
    fn decorator_name_reg(
        &mut self,
        key: &PropKey,
        hoisted: Option<&str>,
    ) -> Result<u32, CompileError> {
        match key {
            PropKey::Ident(name) | PropKey::String(name) => self.load_string(name),
            PropKey::Number(value) => self.load_string(&value.to_string()),
            PropKey::Private(name) => self.load_string(name),
            PropKey::Computed(_) => {
                let Some(temp) = hoisted else {
                    return Err(err("computed decorator name is missing"));
                };
                self.load_binding(temp)
            }
        }
    }

    /// Spec: proposal-decorators decorator context `access` key operand.
    ///
    /// Emits the property key for an access closure body. Literals use their
    /// text, numeric keys use a numeric constant, private keys resolve through
    /// the class private scope (ECMA-262 §15.7.1), and computed keys reuse the
    /// hoisted ToPropertyKey value.
    fn emit_access_key(
        &mut self,
        key: &PropKey,
        hoisted: Option<&str>,
    ) -> Result<u32, CompileError> {
        match key {
            PropKey::Ident(name) | PropKey::String(name) => self.load_string(name),
            PropKey::Number(value) => {
                let idx = self.intern_number(*value)?;
                let dst = self.reg()?;
                self.emit(Op::LoadConst { dst, idx });
                Ok(dst)
            }
            PropKey::Private(name) => self.load_private(name),
            PropKey::Computed(_) => {
                let Some(temp) = hoisted else {
                    return Err(err("computed decorator name is missing"));
                };
                self.load_binding(temp)
            }
        }
    }

    /// Spec: proposal-decorators decorator context `access.get` for methods.
    ///
    /// Returns the final (possibly replaced) method function. The hidden
    /// binding is updated after every decorator applies, so the closure
    /// observes the finished value.
    fn compile_access_get_method(&mut self, final_binding: &str) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("accessGet".to_owned()),
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = false;
        self.enter();
        let value = self.load_binding(final_binding)?;
        self.emit(Op::Return { src: value });
        self.restore(saved);
        Ok(idx)
    }

    /// Spec: proposal-decorators decorator context `access.get` for getters
    /// and auto-accessors. Calls the final getter with the receiver as `this`.
    fn compile_access_call_getter(&mut self, final_binding: &str) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("accessGet".to_owned()),
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = false;
        self.enter();
        let func = self.load_binding(final_binding)?;
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        self.emit(Op::ArgMark);
        let dst = self.reg()?;
        self.emit(Op::Call {
            dst,
            callee: func,
            this_reg,
            mode: CALL_METHOD,
        });
        self.emit(Op::Return { src: dst });
        self.restore(saved);
        Ok(idx)
    }

    /// Spec: proposal-decorators decorator context `access.set` for setters
    /// and auto-accessors. Calls the final setter with the receiver as `this`.
    fn compile_access_call_setter(&mut self, final_binding: &str) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("accessSet".to_owned()),
            length: 1,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = false;
        self.enter();
        let func = self.load_binding(final_binding)?;
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let value = self.reg()?;
        self.emit(Op::LoadArg {
            dst: value,
            index: 0,
        });
        self.emit(Op::ArgMark);
        self.emit(Op::Arg { src: value });
        let dst = self.reg()?;
        self.emit(Op::Call {
            dst,
            callee: func,
            this_reg,
            mode: CALL_METHOD,
        });
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    /// Spec: proposal-decorators decorator context `access.get` for fields.
    /// Reads the finished field value from the receiver.
    fn compile_access_get_field(
        &mut self,
        key: &PropKey,
        hoisted: Option<&str>,
    ) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("accessGet".to_owned()),
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = false;
        self.enter();
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let key_reg = self.emit_access_key(key, hoisted)?;
        let dst = self.reg()?;
        self.emit(Op::GetProp {
            dst,
            obj: this_reg,
            key: key_reg,
        });
        self.emit(Op::Return { src: dst });
        self.restore(saved);
        Ok(idx)
    }

    /// Spec: proposal-decorators decorator context `access.set` for fields.
    /// Writes the field value on the receiver with Set semantics.
    fn compile_access_set_field(
        &mut self,
        key: &PropKey,
        hoisted: Option<&str>,
    ) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("accessSet".to_owned()),
            length: 1,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = false;
        self.enter();
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let value = self.reg()?;
        self.emit(Op::LoadArg {
            dst: value,
            index: 0,
        });
        let key_reg = self.emit_access_key(key, hoisted)?;
        self.emit(Op::SetProp {
            obj: this_reg,
            key: key_reg,
            src: value,
        });
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    /// Spec: proposal-decorators decorator context `access` object.
    /// Builds `{ get?, set? }` with plain data properties.
    fn make_access_object(
        &mut self,
        get: Option<u32>,
        set: Option<u32>,
    ) -> Result<u32, CompileError> {
        let dst = self.reg()?;
        self.emit(Op::Object { dst });
        if let Some(get) = get {
            let key = self.load_string("get")?;
            self.emit(Op::DefMethod {
                obj: dst,
                key,
                src: get,
                attrs: 7,
            });
        }
        if let Some(set) = set {
            let key = self.load_string("set")?;
            self.emit(Op::DefMethod {
                obj: dst,
                key,
                src: set,
                attrs: 7,
            });
        }
        Ok(dst)
    }

    /// Spec: proposal-decorators instance extra initializers.
    ///
    /// Compiles a synthetic instance-field initializer that runs one hidden
    /// `addInitializer` list with `this` set to the instance under
    /// construction. The returned function index joins `field_inits` ahead of
    /// every field, so method-derived initializers run before any field
    /// (ECMA-262 §15.7.14 InitializeInstanceElements ordering).
    fn compile_inits_runner(&mut self, list: &DecorInitList) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("extraInitializer".to_owned()),
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: true,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = true;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        self.emit_run_inits_noseal(list, this_reg)?;
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    fn throw_type_error(&mut self, message: &str) -> Result<(), CompileError> {
        let ctor_id = self.name_id("TypeError")?;
        let ctor = self.reg()?;
        self.emit(Op::GetName {
            dst: ctor,
            name: ctor_id,
        });
        self.emit(Op::ArgMark);
        let msg = self.load_string(message)?;
        self.emit(Op::Arg { src: msg });
        let err = self.reg()?;
        self.emit(Op::Call {
            dst: err,
            callee: ctor,
            this_reg: 0,
            mode: CALL_NEW,
        });
        self.emit(Op::Throw { src: err });
        Ok(())
    }

    /// Calls field-decorator initializers closest-first. `this` is the object
    /// being initialized.
    fn apply_extra_initializers(
        &mut self,
        temps: &[String],
        mut value: u32,
    ) -> Result<u32, CompileError> {
        for temp in temps {
            let func = self.load_binding(temp)?;
            let typed = self.reg()?;
            self.emit(Op::Un {
                dst: typed,
                op: UN_TYPEOF,
                src: func,
            });
            let func_name = self.load_string("function")?;
            let is_fn = self.reg()?;
            self.emit(Op::Bin {
                dst: is_fn,
                op: BIN_SEQ,
                left: typed,
                right: func_name,
            });
            let call_it = self.jump_if(is_fn, WHEN_TRUTHY);
            let keep = self.reg()?;
            self.emit(Op::Move {
                dst: keep,
                src: value,
            });
            let after = self.jump(0);
            let call_pc = self.here()?;
            self.patch(call_it, call_pc)?;
            self.emit(Op::ArgMark);
            self.emit(Op::Arg { src: value });
            let dst = self.reg()?;
            let this_reg = self.reg()?;
            self.emit(Op::LoadThis { dst: this_reg });
            self.emit(Op::Call {
                dst,
                callee: func,
                this_reg,
                mode: CALL_METHOD,
            });
            self.emit(Op::Move {
                dst: keep,
                src: dst,
            });
            let end = self.here()?;
            self.patch(after, end)?;
            value = keep;
        }
        Ok(value)
    }

    /// `accessor name = init` (proposal-decorators).
    ///
    /// The getter and setter live on the prototype, or on the constructor
    /// when the element is static. Instance private auto-accessors are own
    /// elements of each instance, like other private methods. The initializer
    /// writes a distinct private slot, so a subclass override does not share
    /// storage with the base accessor.
    fn compile_auto_field(
        &mut self,
        key: &PropKey,
        init: Option<&Expr>,
        is_static: bool,
        hoisted: Option<&str>,
        ctor: u32,
        proto: u32,
        field_inits: &mut Vec<u32>,
        extras: &[String],
        inits: Option<&DecorInitList>,
    ) -> Result<(), CompileError> {
        let label = match key {
            PropKey::Ident(name) | PropKey::String(name) | PropKey::Private(name) => name.as_str(),
            PropKey::Number(_) | PropKey::Computed(_) => "accessor",
        };
        let backing = self.bind_fresh_private(label)?;
        let get_idx = self.compile_auto_get(&backing)?;
        let set_idx = self.compile_auto_set(&backing)?;
        let getter = self.closure_here(get_idx)?;
        let setter = self.closure_here(set_idx)?;
        let home = if is_static { ctor } else { proto };
        self.emit(Op::SetHome { func: getter, home });
        self.emit(Op::SetHome { func: setter, home });
        let private = matches!(key, PropKey::Private(_));
        let install_on_instance = private && !is_static;
        let (getter_temp, setter_temp) = if install_on_instance {
            let getter_temp = format!(
                "\u{200c}ag{}",
                backing
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
            );
            let setter_temp = format!(
                "\u{200c}as{}",
                backing
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
            );
            self.declare(&getter_temp, DECL_LET)?;
            self.init_name(&getter_temp, getter)?;
            self.declare(&setter_temp, DECL_LET)?;
            self.init_name(&setter_temp, setter)?;
            (Some(getter_temp), Some(setter_temp))
        } else {
            if is_static {
                if let Some(temp) = hoisted {
                    let key_name = self.name_id(temp)?;
                    let key_reg = self.reg()?;
                    self.emit(Op::GetName {
                        dst: key_reg,
                        name: key_name,
                    });
                    self.emit(Op::CheckStaticKey { key: key_reg });
                }
            }
            let key_reg = self.compile_key_hoisted(key, hoisted)?;
            self.emit(Op::DefSetter {
                obj: home,
                key: key_reg,
                src: setter,
                enumerable: 0,
            });
            let key_reg = self.compile_key_hoisted(key, hoisted)?;
            self.emit(Op::DefGetter {
                obj: home,
                key: key_reg,
                src: getter,
                enumerable: 0,
            });
            (None, None)
        };
        let init_idx = self.compile_auto_storage(
            key,
            init,
            hoisted,
            &backing,
            getter_temp.as_deref(),
            setter_temp.as_deref(),
            extras,
            inits,
        )?;
        let id = u32::try_from(init_idx).map_err(|_| err("function index overflow"))?;
        if is_static {
            self.emit(Op::ArgMark);
            let call = self.reg()?;
            let func = self.reg()?;
            self.emit(Op::Closure {
                dst: func,
                func: id,
            });
            self.emit(Op::SetHome { func, home: ctor });
            self.emit(Op::Call {
                dst: call,
                callee: func,
                this_reg: ctor,
                mode: CALL_METHOD,
            });
        } else {
            field_inits.push(id);
        }
        Ok(())
    }

    /// Spec: proposal-decorators auto-accessor decorators.
    ///
    /// Each decorator runs as `({ get, set }, context)` with
    /// `context = { kind: "accessor", name, static, private, access,
    /// addInitializer }`. A return of `undefined` keeps the current pair; any
    /// other return must be an object whose optional `get`/`set` replace the
    /// pair and whose optional `init` chains closest-first over the backing
    /// initial value (like a field initializer). Per-field `addInitializer`
    /// functions run immediately after this accessor initializes.
    #[allow(clippy::too_many_arguments)]
    fn compile_decorated_auto_field(
        &mut self,
        key: &PropKey,
        init: Option<&Expr>,
        is_static: bool,
        hoisted: Option<&str>,
        ctor: u32,
        proto: u32,
        field_inits: &mut Vec<u32>,
        deco_regs: &[u32],
        list: &DecorInitList,
        add_fn: usize,
    ) -> Result<(), CompileError> {
        let label = match key {
            PropKey::Ident(name) | PropKey::String(name) | PropKey::Private(name) => name.as_str(),
            PropKey::Number(_) | PropKey::Computed(_) => "accessor",
        };
        let backing = self.bind_fresh_private(label)?;
        let get_idx = self.compile_auto_get(&backing)?;
        let set_idx = self.compile_auto_set(&backing)?;
        let orig_get = self.closure_here(get_idx)?;
        let orig_set = self.closure_here(set_idx)?;
        let home = if is_static { ctor } else { proto };
        self.emit(Op::SetHome {
            func: orig_get,
            home,
        });
        self.emit(Op::SetHome {
            func: orig_set,
            home,
        });
        static NEXT_AF: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let af_id = NEXT_AF.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let final_get_name = format!("\u{200c}dg{af_id}");
        let final_set_name = format!("\u{200c}ds{af_id}");
        self.declare(&final_get_name, DECL_LET)?;
        self.init_name(&final_get_name, orig_get)?;
        self.declare(&final_set_name, DECL_LET)?;
        self.init_name(&final_set_name, orig_set)?;
        let access_get_fn = self.compile_access_call_getter(&final_get_name)?;
        let access_get = self.closure_here(access_get_fn)?;
        let access_set_fn = self.compile_access_call_setter(&final_set_name)?;
        let access_set = self.closure_here(access_set_fn)?;
        let access = self.make_access_object(Some(access_get), Some(access_set))?;
        let name_reg = self.decorator_name_reg(key, hoisted)?;
        let is_private = matches!(key, PropKey::Private(_));
        let mut cur_get = orig_get;
        let mut cur_set = orig_set;
        let mut cur_value = self.reg()?;
        self.emit(Op::Object { dst: cur_value });
        let get_key = self.load_string("get")?;
        self.emit(Op::DefMethod {
            obj: cur_value,
            key: get_key,
            src: cur_get,
            attrs: 7,
        });
        let set_key = self.load_string("set")?;
        self.emit(Op::DefMethod {
            obj: cur_value,
            key: set_key,
            src: cur_set,
            attrs: 7,
        });
        let mut init_temps: Vec<String> = Vec::new();
        for &decorator in deco_regs.iter().rev() {
            let add_init = self.closure_here(add_fn)?;
            let context = self.make_decorator_context(
                "accessor",
                name_reg,
                Some(is_static),
                Some(is_private),
                Some(access),
                add_init,
            )?;
            self.emit(Op::ArgMark);
            self.emit(Op::Arg { src: cur_value });
            self.emit(Op::Arg { src: context });
            let called = self.reg()?;
            let this_reg = self.reg()?;
            self.emit(Op::LoadUndef { dst: this_reg });
            self.emit(Op::Call {
                dst: called,
                callee: decorator,
                this_reg,
                mode: CALL,
            });
            let typed = self.reg()?;
            self.emit(Op::Un {
                dst: typed,
                op: UN_TYPEOF,
                src: called,
            });
            let undef_name = self.load_string("undefined")?;
            let is_undef = self.reg()?;
            self.emit(Op::Bin {
                dst: is_undef,
                op: BIN_SEQ,
                left: typed,
                right: undef_name,
            });
            let keep = self.jump_if(is_undef, WHEN_TRUTHY);
            let obj_name = self.load_string("object")?;
            let is_obj = self.reg()?;
            self.emit(Op::Bin {
                dst: is_obj,
                op: BIN_SEQ,
                left: typed,
                right: obj_name,
            });
            let obj_ok = self.jump_if(is_obj, WHEN_TRUTHY);
            self.throw_type_error("accessor decorator must return undefined or an object")?;
            let obj_pc = self.here()?;
            self.patch(obj_ok, obj_pc)?;
            let null_reg = self.reg()?;
            self.emit(Op::LoadNull { dst: null_reg });
            let not_null = self.reg()?;
            self.emit(Op::Bin {
                dst: not_null,
                op: BIN_SNE,
                left: called,
                right: null_reg,
            });
            let nn_ok = self.jump_if(not_null, WHEN_TRUTHY);
            self.throw_type_error("accessor decorator must return undefined or an object")?;
            let nn_pc = self.here()?;
            self.patch(nn_ok, nn_pc)?;
            for (prop, is_init) in [("get", false), ("set", false), ("init", true)] {
                let prop_key = self.load_string(prop)?;
                let prop_val = self.reg()?;
                self.emit(Op::GetProp {
                    dst: prop_val,
                    obj: called,
                    key: prop_key,
                });
                let prop_typed = self.reg()?;
                self.emit(Op::Un {
                    dst: prop_typed,
                    op: UN_TYPEOF,
                    src: prop_val,
                });
                let prop_undef = self.reg()?;
                self.emit(Op::Bin {
                    dst: prop_undef,
                    op: BIN_SEQ,
                    left: prop_typed,
                    right: undef_name,
                });
                let prop_keep = self.jump_if(prop_undef, WHEN_TRUTHY);
                let func_name = self.load_string("function")?;
                let prop_is_fn = self.reg()?;
                self.emit(Op::Bin {
                    dst: prop_is_fn,
                    op: BIN_SEQ,
                    left: prop_typed,
                    right: func_name,
                });
                let prop_ok = self.jump_if(prop_is_fn, WHEN_TRUTHY);
                self.throw_type_error(
                    "accessor decorator result properties must be undefined or functions",
                )?;
                let prop_pc = self.here()?;
                self.patch(prop_ok, prop_pc)?;
                if is_init {
                    init_temps.push(self.stash_let(prop_val)?);
                } else if prop == "get" {
                    cur_get = prop_val;
                } else {
                    cur_set = prop_val;
                }
                let prop_done = self.here()?;
                self.patch(prop_keep, prop_done)?;
            }
            let next_value = self.reg()?;
            self.emit(Op::Object { dst: next_value });
            let get_key = self.load_string("get")?;
            self.emit(Op::DefMethod {
                obj: next_value,
                key: get_key,
                src: cur_get,
                attrs: 7,
            });
            let set_key = self.load_string("set")?;
            self.emit(Op::DefMethod {
                obj: next_value,
                key: set_key,
                src: cur_set,
                attrs: 7,
            });
            cur_value = next_value;
            let done_pc = self.here()?;
            self.patch(keep, done_pc)?;
        }
        self.set_name(&final_get_name, cur_get)?;
        self.set_name(&final_set_name, cur_set)?;
        self.emit_seal_inits(list)?;
        self.emit(Op::SetHome {
            func: cur_get,
            home,
        });
        self.emit(Op::SetHome {
            func: cur_set,
            home,
        });
        let private = matches!(key, PropKey::Private(_));
        let install_on_instance = private && !is_static;
        let (getter_temp, setter_temp) = if install_on_instance {
            let getter_temp = format!(
                "\u{200c}ag{}",
                backing
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
            );
            let setter_temp = format!(
                "\u{200c}as{}",
                backing
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
            );
            self.declare(&getter_temp, DECL_LET)?;
            self.init_name(&getter_temp, cur_get)?;
            self.declare(&setter_temp, DECL_LET)?;
            self.init_name(&setter_temp, cur_set)?;
            (Some(getter_temp), Some(setter_temp))
        } else {
            if is_static {
                if let Some(temp) = hoisted {
                    let key_name = self.name_id(temp)?;
                    let key_reg = self.reg()?;
                    self.emit(Op::GetName {
                        dst: key_reg,
                        name: key_name,
                    });
                    self.emit(Op::CheckStaticKey { key: key_reg });
                }
            }
            let key_reg = self.compile_key_hoisted(key, hoisted)?;
            self.emit(Op::DefSetter {
                obj: home,
                key: key_reg,
                src: cur_set,
                enumerable: 0,
            });
            let key_reg = self.compile_key_hoisted(key, hoisted)?;
            self.emit(Op::DefGetter {
                obj: home,
                key: key_reg,
                src: cur_get,
                enumerable: 0,
            });
            (None, None)
        };
        let init_idx = self.compile_auto_storage(
            key,
            init,
            hoisted,
            &backing,
            getter_temp.as_deref(),
            setter_temp.as_deref(),
            &init_temps,
            Some(list),
        )?;
        let id = u32::try_from(init_idx).map_err(|_| err("function index overflow"))?;
        if is_static {
            self.emit(Op::ArgMark);
            let call = self.reg()?;
            let func = self.reg()?;
            self.emit(Op::Closure {
                dst: func,
                func: id,
            });
            self.emit(Op::SetHome { func, home: ctor });
            self.emit(Op::Call {
                dst: call,
                callee: func,
                this_reg: ctor,
                mode: CALL_METHOD,
            });
        } else {
            field_inits.push(id);
        }
        Ok(())
    }

    fn compile_auto_get(&mut self, backing: &str) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: None,
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let key = self.load_binding(backing)?;
        let dst = self.reg()?;
        self.emit(Op::GetProp {
            dst,
            obj: this_reg,
            key,
        });
        self.emit(Op::Return { src: dst });
        self.restore(saved);
        Ok(idx)
    }

    fn compile_auto_set(&mut self, backing: &str) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: None,
            length: 1,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        let value = self.reg()?;
        self.emit(Op::LoadArg {
            dst: value,
            index: 0,
        });
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let key = self.load_binding(backing)?;
        self.emit(Op::SetProp {
            obj: this_reg,
            key,
            src: value,
        });
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    /// Writes the auto-accessor's private slot. When `getter_temp` is set,
    /// this is an instance private accessor: the shared getter and setter
    /// are installed on `this` after the slot exists.
    fn compile_auto_storage(
        &mut self,
        key: &PropKey,
        init: Option<&Expr>,
        hoisted: Option<&str>,
        backing: &str,
        getter_temp: Option<&str>,
        setter_temp: Option<&str>,
        extras: &[String],
        inits: Option<&DecorInitList>,
    ) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: None,
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: true,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = true;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        let private_hint;
        let hint = match key {
            PropKey::Ident(name) | PropKey::String(name) => Some(name.as_str()),
            PropKey::Private(name) => {
                private_hint = format!("#{name}");
                Some(private_hint.as_str())
            }
            _ => None,
        };
        let value = if let Some(init) = init {
            if let Some(hint) = hint {
                self.compile_expr_infer(init, hint)?
            } else {
                self.compile_expr(init)?
            }
        } else {
            let dst = self.reg()?;
            self.emit(Op::LoadUndef { dst });
            dst
        };
        let value = self.apply_extra_initializers(extras, value)?;
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let slot = self.load_binding(backing)?;
        self.emit(Op::DefMethod {
            obj: this_reg,
            key: slot,
            src: value,
            attrs: 0b101,
        });
        // Spec: proposal-decorators field extra initializers run immediately
        // after the auto-accessor slot initializes, with `this` set to the
        // instance (or the constructor when static). Sealed at class-
        // definition time; this per-construction run uses the noseal path.
        if let Some(list) = inits {
            self.emit_run_inits_noseal(list, this_reg)?;
        }
        if let (Some(getter_temp), Some(setter_temp)) = (getter_temp, setter_temp) {
            let getter = self.reg()?;
            let getter_name = self.intern_string(getter_temp)?;
            self.emit(Op::GetName {
                dst: getter,
                name: getter_name,
            });
            let setter = self.reg()?;
            let setter_name = self.intern_string(setter_temp)?;
            self.emit(Op::GetName {
                dst: setter,
                name: setter_name,
            });
            let key_reg = self.compile_key_hoisted(key, hoisted)?;
            self.emit(Op::DefSetter {
                obj: this_reg,
                key: key_reg,
                src: setter,
                enumerable: 0,
            });
            let key_reg = self.compile_key_hoisted(key, hoisted)?;
            self.emit(Op::DefGetter {
                obj: this_reg,
                key: key_reg,
                src: getter,
                enumerable: 0,
            });
        }
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    fn compile_field_fn(
        &mut self,
        key: &PropKey,
        init: Option<&Expr>,
        hoisted: Option<&str>,
        extras: &[String],
        inits: Option<&DecorInitList>,
    ) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: None,
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: true,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = true;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        // ECMA-262 §15.7.10 — ClassFieldDefinitionEvaluation applies
        // SetFunctionName when the initializer is an anonymous function
        // definition, so literal keys infer into the function's `name`.
        // Private keys infer with the `#` spelling — the same string the
        // parser hands to private methods (ECMA-262 §15.7.10 step 7 —
        // SetFunctionName receives the PrivateIdentifier's own text).
        let private_hint;
        let hint = match key {
            PropKey::Ident(name) | PropKey::String(name) => Some(name.as_str()),
            PropKey::Private(name) => {
                private_hint = format!("#{name}");
                Some(private_hint.as_str())
            }
            _ => None,
        };
        let value = if let Some(init) = init {
            if let Some(hint) = hint {
                self.compile_expr_infer(init, hint)?
            } else {
                self.compile_expr(init)?
            }
        } else {
            let dst = self.reg()?;
            self.emit(Op::LoadUndef { dst });
            dst
        };
        let value = self.apply_extra_initializers(extras, value)?;
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let key_reg = self.compile_key_hoisted(key, hoisted)?;
        // ECMA-262 §15.7.5/§10.1: private fields install with define
        // semantics (writable, non-enumerable, configurable) — a SetProp
        // would trip the brand check because the element does not exist yet.
        if matches!(key, PropKey::Private(_)) {
            self.emit(Op::DefMethod {
                obj: this_reg,
                key: key_reg,
                src: value,
                attrs: 0b101,
            });
        } else {
            // ECMA-262 §15.7.10 — field installation is DefineOwnProperty
            // (CreateDataPropertyOrThrow), never Set: an inherited setter on
            // the superclass prototype chain must not intercept it, and the
            // property lands writable+enumerable+configurable.
            self.emit(Op::DefMethod {
                obj: this_reg,
                key: key_reg,
                src: value,
                attrs: 0b111,
            });
        }
        // Spec: proposal-decorators field extra initializers run immediately
        // after the field initializes, with `this` set to the instance (or
        // the constructor when static). Sealed at class-definition time;
        // this per-construction run uses the noseal path.
        if let Some(list) = inits {
            self.emit_run_inits_noseal(list, this_reg)?;
        }
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    /// Compiles a class static block body as a synthetic zero-argument
    /// function. The block runs once at class definition time with `this`
    /// bound to the constructor (ECMA-262 §15.7.14); its completion value is
    /// discarded.
    fn compile_static_block_fn(&mut self, body: &[Stmt]) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: None,
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: true,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = true;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        // A static block is a body of its own: no enclosing check reaches it.
        check_scope(body, &[], true)?;
        self.compile_scope(body, ScopeKind::Block)?;
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.leave();
        self.restore(saved);
        Ok(idx)
    }

    fn synthetic_constructor(
        &mut self,
        derived: bool,
        hint: Option<&str>,
    ) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: hint.map(std::borrow::ToOwned::to_owned),
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived,
            class_ctor: true,
            construct: true,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.completing = false;
        self.allows_super = derived;
        self.enter();
        if derived {
            self.emit(Op::ArgMark);
            let rest = self.reg()?;
            self.emit(Op::ArgsRest { dst: rest, skip: 0 });
            // ECMA-262 §10.2.3 — the default constructor forwards its
            // argument list to super directly; spreading through the
            // iteration protocol would expose a user-visible
            // Array.prototype[Symbol.iterator] the specification never
            // consults.
            self.emit(Op::SpreadDirect { src: rest });
            let dst = self.reg()?;
            self.emit(Op::SuperCall { dst });
        }
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }
}

fn is_constructor(key: &PropKey, kind: MethodKind, is_static: bool) -> bool {
    !is_static
        && kind == MethodKind::Method
        && matches!(key, PropKey::Ident(name) | PropKey::String(name) if name == "constructor")
}
