use super::*;

/// A module evaluation is async when its own body awaits. Nested function
/// bodies are separate async functions and do not make the module itself async.
/// Class field initializers and static blocks do: they run as part of evaluation.
pub(super) fn module_body_awaits(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_awaits)
}

fn stmt_awaits(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Empty
        | Stmt::Continue(_)
        | Stmt::Break(_)
        | Stmt::Debugger
        | Stmt::Function { .. } => false,
        Stmt::Block(body) => module_body_awaits(body),
        Stmt::Expr(expr) | Stmt::Throw(expr) => expr_awaits(expr),
        Stmt::Return(expr) => expr.as_ref().is_some_and(expr_awaits),
        Stmt::Var { kind, decls } => *kind == VarKind::AwaitUsing || decls.iter().any(decl_awaits),
        Stmt::If {
            test,
            consequent,
            alternate,
        } => {
            expr_awaits(test)
                || stmt_awaits(consequent)
                || alternate.as_deref().is_some_and(stmt_awaits)
        }
        Stmt::While { test, body } | Stmt::Do { body, test } => {
            expr_awaits(test) || stmt_awaits(body)
        }
        Stmt::With { object, body } => expr_awaits(object) || stmt_awaits(body),
        Stmt::Label { body, .. } => stmt_awaits(body),
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            init.as_ref().is_some_and(for_init_awaits)
                || test.as_ref().is_some_and(expr_awaits)
                || update.as_ref().is_some_and(expr_awaits)
                || stmt_awaits(body)
        }
        Stmt::ForIn { left, right, body } => {
            for_left_awaits(left) || expr_awaits(right) || stmt_awaits(body)
        }
        Stmt::ForOf {
            left,
            right,
            body,
            is_await,
        } => *is_await || for_left_awaits(left) || expr_awaits(right) || stmt_awaits(body),
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            module_body_awaits(block)
                || handler.as_ref().is_some_and(|catch| {
                    module_body_awaits(&catch.body)
                        || catch.param.as_ref().is_some_and(binding_awaits)
                })
                || finalizer
                    .as_ref()
                    .is_some_and(|body| module_body_awaits(body))
        }
        Stmt::Switch {
            discriminant,
            cases,
        } => {
            expr_awaits(discriminant)
                || cases.iter().any(|case| {
                    case.test.as_ref().is_some_and(expr_awaits) || module_body_awaits(&case.body)
                })
        }
        Stmt::Class(class) => class_awaits(class),
        Stmt::Module(item) => module_item_awaits(item),
    }
}

fn module_item_awaits(item: &ModuleItem) -> bool {
    match item {
        ModuleItem::Import { .. }
        | ModuleItem::ExportNames { .. }
        | ModuleItem::ExportAll { .. } => false,
        ModuleItem::ExportDecl(stmt) => stmt_awaits(stmt),
        ModuleItem::ExportDefault { decl, expr } => {
            decl.as_deref().is_some_and(stmt_awaits) || expr.as_ref().is_some_and(expr_awaits)
        }
    }
}

fn decl_awaits(decl: &VarDecl) -> bool {
    binding_awaits(&decl.binding) || decl.init.as_ref().is_some_and(expr_awaits)
}

fn binding_awaits(binding: &Binding) -> bool {
    match binding {
        Binding::Ident(_) => false,
        Binding::Array { elements, rest } => {
            elements.iter().flatten().any(|element| {
                binding_awaits(&element.binding)
                    || element.default.as_ref().is_some_and(expr_awaits)
            }) || rest.as_deref().is_some_and(binding_awaits)
        }
        Binding::Object { props, rest } => {
            props.iter().any(|prop| {
                key_awaits(&prop.key)
                    || binding_awaits(&prop.binding)
                    || prop.default.as_ref().is_some_and(expr_awaits)
            }) || rest.as_deref().is_some_and(binding_awaits)
        }
    }
}

fn for_init_awaits(init: &ForInit) -> bool {
    match init {
        ForInit::Decl { kind, decls } => {
            *kind == VarKind::AwaitUsing || decls.iter().any(decl_awaits)
        }
        ForInit::Expr(expr) => expr_awaits(expr),
    }
}

fn for_left_awaits(left: &ForLeft) -> bool {
    match left {
        ForLeft::Decl {
            kind,
            binding,
            init,
        } => {
            *kind == VarKind::AwaitUsing
                || binding_awaits(binding)
                || init.as_ref().is_some_and(expr_awaits)
        }
        ForLeft::Expr(expr) => expr_awaits(expr),
    }
}

fn class_awaits(class: &Class) -> bool {
    class.super_class.as_deref().is_some_and(expr_awaits)
        || class.decorators.iter().any(expr_awaits)
        || class.elements.iter().any(class_element_awaits)
}

fn class_element_awaits(element: &ClassElement) -> bool {
    match element {
        ClassElement::Method {
            key, decorators, ..
        } => key_awaits(key) || decorators.iter().any(expr_awaits),
        ClassElement::Field {
            key,
            init,
            decorators,
            ..
        } => {
            key_awaits(key)
                || init.as_ref().is_some_and(expr_awaits)
                || decorators.iter().any(expr_awaits)
        }
        ClassElement::StaticBlock { body } => module_body_awaits(body),
    }
}

fn expr_awaits(expr: &Expr) -> bool {
    match expr {
        Expr::Await(_) => true,
        Expr::Function(_) | Expr::Arrow(_) => false,
        Expr::Class(class) => class_awaits(class),
        Expr::Paren(inner)
        | Expr::Unary {
            argument: inner, ..
        }
        | Expr::Update {
            argument: inner, ..
        }
        | Expr::Spread(inner) => expr_awaits(inner),
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            expr_awaits(left) || expr_awaits(right)
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => expr_awaits(test) || expr_awaits(consequent) || expr_awaits(alternate),
        Expr::Array { elements, .. } => elements.iter().flatten().any(expr_awaits),
        Expr::Object { props, .. } => props.iter().any(prop_awaits),
        Expr::Call {
            callee, arguments, ..
        }
        | Expr::New {
            callee, arguments, ..
        } => expr_awaits(callee) || arguments.iter().any(arg_awaits),
        Expr::Member {
            object, property, ..
        } => expr_awaits(object) || expr_awaits(property),
        Expr::Sequence(exprs) => exprs.iter().any(expr_awaits),
        Expr::Template(parts) => parts.iter().any(template_awaits),
        Expr::TaggedTemplate { tag, parts } => {
            expr_awaits(tag) || parts.iter().any(template_awaits)
        }
        Expr::Yield { value, .. } => value.as_deref().is_some_and(expr_awaits),
        Expr::ImportCall {
            specifier, options, ..
        } => expr_awaits(specifier) || options.as_deref().is_some_and(expr_awaits),
        Expr::Ident(_)
        | Expr::PrivateName(_)
        | Expr::This
        | Expr::Super
        | Expr::NewTarget
        | Expr::ImportMeta
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Regex { .. } => false,
    }
}

fn prop_awaits(prop: &ObjProp) -> bool {
    match prop {
        ObjProp::Value { key, value, .. } => key_awaits(key) || expr_awaits(value),
        ObjProp::Method { key, .. } => key_awaits(key),
        ObjProp::Spread(expr) => expr_awaits(expr),
    }
}

fn arg_awaits(arg: &Arg) -> bool {
    match arg {
        Arg::Expr(expr) | Arg::Spread(expr) => expr_awaits(expr),
    }
}

fn template_awaits(part: &TemplatePart) -> bool {
    match part {
        TemplatePart::Text { .. } => false,
        TemplatePart::Expr(expr) => expr_awaits(expr),
    }
}

fn key_awaits(key: &PropKey) -> bool {
    match key {
        PropKey::Computed(expr) => expr_awaits(expr),
        _ => false,
    }
}

/// True when evaluating `stmt` can retain the surrounding lexical bindings.
///
/// This gates the per-iteration environment elision of ECMA-262 §14.7.4.3: a
/// closure of any kind (function, arrow, class, method shorthand) or a direct
/// `eval` can observe an earlier iteration's binding, and a `with` statement
/// can resolve names dynamically. Anything unrecognized counts as capturing.
pub(super) fn stmt_captures(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Empty | Stmt::Debugger | Stmt::Continue(_) | Stmt::Break(_) => false,
        Stmt::Block(body) => body.iter().any(stmt_captures),
        Stmt::Expr(expr) => expr_captures(expr),
        Stmt::Var { decls, .. } => decls.iter().any(decl_captures),
        Stmt::If {
            test,
            consequent,
            alternate,
        } => {
            expr_captures(test)
                || stmt_captures(consequent)
                || alternate.as_deref().is_some_and(stmt_captures)
        }
        Stmt::While { test, body } => expr_captures(test) || stmt_captures(body),
        Stmt::Do { body, test } => stmt_captures(body) || expr_captures(test),
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            init.as_ref().is_some_and(for_init_captures)
                || test.as_ref().is_some_and(expr_captures)
                || update.as_ref().is_some_and(expr_captures)
                || stmt_captures(body)
        }
        Stmt::ForIn { left, right, body }
        | Stmt::ForOf {
            left, right, body, ..
        } => for_left_captures(left) || expr_captures(right) || stmt_captures(body),
        Stmt::Return(value) => value.as_ref().is_some_and(expr_captures),
        Stmt::Throw(expr) => expr_captures(expr),
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            block.iter().any(stmt_captures)
                || handler.as_ref().is_some_and(catch_captures)
                || finalizer
                    .as_ref()
                    .is_some_and(|body| body.iter().any(stmt_captures))
        }
        Stmt::Function { .. } | Stmt::Class(_) | Stmt::With { .. } | Stmt::Module(_) => true,
        Stmt::Switch {
            discriminant,
            cases,
        } => {
            expr_captures(discriminant)
                || cases.iter().any(|case| {
                    case.test.as_ref().is_some_and(expr_captures)
                        || case.body.iter().any(stmt_captures)
                })
        }
        Stmt::Label { body, .. } => stmt_captures(body),
    }
}

fn for_init_captures(init: &ForInit) -> bool {
    match init {
        ForInit::Decl { decls, .. } => decls.iter().any(decl_captures),
        ForInit::Expr(expr) => expr_captures(expr),
    }
}

fn for_left_captures(left: &ForLeft) -> bool {
    match left {
        ForLeft::Decl { binding, init, .. } => {
            binding_captures(binding) || init.as_ref().is_some_and(expr_captures)
        }
        ForLeft::Expr(expr) => expr_captures(expr),
    }
}

fn catch_captures(catch: &Catch) -> bool {
    catch.param.as_ref().is_some_and(binding_captures) || catch.body.iter().any(stmt_captures)
}

pub(super) fn decl_captures(decl: &VarDecl) -> bool {
    binding_captures(&decl.binding) || decl.init.as_ref().is_some_and(expr_captures)
}

fn binding_captures(binding: &Binding) -> bool {
    match binding {
        Binding::Ident(_) => false,
        Binding::Array { elements, rest } => {
            elements.iter().flatten().any(|element| {
                binding_captures(&element.binding)
                    || element.default.as_ref().is_some_and(expr_captures)
            }) || rest.as_deref().is_some_and(binding_captures)
        }
        Binding::Object { props, rest } => {
            props.iter().any(|prop| {
                key_captures(&prop.key)
                    || binding_captures(&prop.binding)
                    || prop.default.as_ref().is_some_and(expr_captures)
            }) || rest.as_deref().is_some_and(binding_captures)
        }
    }
}

pub(super) fn expr_captures(expr: &Expr) -> bool {
    match expr {
        Expr::Function(_) | Expr::Arrow(_) | Expr::Class(_) => true,
        // Direct `eval` compiles in the caller's environment and can retain
        // the loop bindings; a bare reference is treated the same way.
        Expr::Ident(name) => name == "eval",
        Expr::Paren(inner)
        | Expr::Spread(inner)
        | Expr::Await(inner)
        | Expr::Unary {
            argument: inner, ..
        }
        | Expr::Update {
            argument: inner, ..
        } => expr_captures(inner),
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            expr_captures(left) || expr_captures(right)
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => expr_captures(test) || expr_captures(consequent) || expr_captures(alternate),
        Expr::Array { elements, .. } => elements.iter().flatten().any(expr_captures),
        Expr::Object { props, .. } => props.iter().any(obj_prop_captures),
        Expr::Call {
            callee, arguments, ..
        }
        | Expr::New {
            callee, arguments, ..
        } => expr_captures(callee) || arguments.iter().any(arg_captures),
        Expr::Member {
            object,
            property,
            computed,
            ..
        } => expr_captures(object) || (*computed && expr_captures(property)),
        Expr::Sequence(exprs) => exprs.iter().any(expr_captures),
        Expr::Template(parts) => parts.iter().any(template_captures),
        Expr::TaggedTemplate { tag, parts } => {
            expr_captures(tag) || parts.iter().any(template_captures)
        }
        Expr::Yield { value, .. } => value.as_deref().is_some_and(expr_captures),
        Expr::ImportCall {
            specifier, options, ..
        } => expr_captures(specifier) || options.as_deref().is_some_and(expr_captures),
        Expr::PrivateName(_)
        | Expr::This
        | Expr::Super
        | Expr::NewTarget
        | Expr::ImportMeta
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Regex { .. } => false,
    }
}

fn obj_prop_captures(prop: &ObjProp) -> bool {
    match prop {
        ObjProp::Value { key, value, .. } => key_captures(key) || expr_captures(value),
        ObjProp::Method { .. } => true,
        ObjProp::Spread(expr) => expr_captures(expr),
    }
}

fn arg_captures(arg: &Arg) -> bool {
    match arg {
        Arg::Expr(expr) | Arg::Spread(expr) => expr_captures(expr),
    }
}

fn template_captures(part: &TemplatePart) -> bool {
    match part {
        TemplatePart::Text { .. } => false,
        TemplatePart::Expr(expr) => expr_captures(expr),
    }
}

fn key_captures(key: &PropKey) -> bool {
    match key {
        PropKey::Computed(expr) => expr_captures(expr),
        _ => false,
    }
}

impl Compiler {
    pub(super) fn compile_scope(
        &mut self,
        stmts: &[Stmt],
        kind: ScopeKind,
    ) -> Result<(), CompileError> {
        let strict = self.functions[self.current].strict;
        // `check_scope` walks every statement nested in what it is given, so a
        // block inside a script or function body has already been checked.
        // Checking it again made nested blocks cost the cube of their depth.
        if kind != ScopeKind::Block {
            check_scope(stmts, &[], strict)?;
        }
        if kind == ScopeKind::Module {
            check_module(stmts)?;
            if module_contains_new_target(stmts) {
                return Err(err("new.target is not allowed in module code"));
            }
        }
        if kind == ScopeKind::Block {
            let mut lexicals = Vec::new();
            for stmt in stmts {
                lexical_names(stmt, strict, &mut lexicals);
            }
            let mut names: Vec<String> = lexicals.into_iter().map(|(name, _)| name).collect();
            // Sloppy plain block functions are block-lexical bindings too —
            // lexical_names omits them exactly because they also hoist, but
            // for collision purposes they intervene precisely like a `let`.
            if !strict {
                for stmt in stmts {
                    if let Stmt::Function {
                        func,
                        annex_b: true,
                    } = stmt
                    {
                        if !func.is_generator && !func.is_async {
                            if let Some(name) = &func.name {
                                if !names.iter().any(|found| found == name) {
                                    names.push(name.clone());
                                }
                            }
                        }
                    }
                }
            }
            self.block_lexical_stack.push(names);
            let result = self.compile_scope_inner(stmts, kind);
            self.block_lexical_stack.pop();
            return result;
        }
        self.compile_scope_inner(stmts, kind)
    }

    fn compile_scope_inner(&mut self, stmts: &[Stmt], kind: ScopeKind) -> Result<(), CompileError> {
        let strict = self.functions[self.current].strict;
        let saved_skip = self.skip_fn.clone();
        let saved_copy = self.copy_fn.clone();
        self.skip_fn.clear();
        self.copy_fn.clear();
        // Script lexical instantiation is checked before any var binding is
        // created. `let` colliding with an existing global var must throw
        // with no bindings from this script installed (ECMA-262 §16.1.7).
        if kind == ScopeKind::Script || kind == ScopeKind::Module {
            self.declare_lexicals(stmts, strict)?;
        }
        if kind != ScopeKind::Block {
            // ECMA-262 §19.2.1.4 (eval) and §16.1.7 (scripts): function
            // declarations instantiate before var-scoped names, so a
            // non-declarable global function throws before any var binding is
            // created. The global target validates with
            // CanDeclareGlobalFunction; declarative targets treat the name as
            // an ordinary var.
            let mut hoisted = Vec::new();
            for stmt in stmts {
                if let Some(func) = hoistable_func(stmt)
                    && let Some(name) = &func.name
                {
                    hoisted.push((name.clone(), func));
                }
            }
            for (name, func) in hoisted {
                self.declare(&name, DECL_FUNCTION)?;
                let role = Role::Function;
                let value = self.compile_func(func, role, None)?;
                self.init_name(&name, value)?;
                self.skip_fn.push(name);
            }
            let vars = collect_scope_var_names(stmts, strict);
            let mut seen = Vec::new();
            for name in vars {
                if seen.iter().any(|found| found == &name) {
                    continue;
                }
                seen.push(name.clone());
                // Annex B.3.3 does not create a var binding for a block
                // function whose name is already a parameter, including the
                // arguments object. A fresh binding here would be undefined
                // and would hide that parameter in the var environment of a
                // non-simple parameter list (ECMA-262 §B.3.3 with §10.2.11).
                let hides_param = kind == ScopeKind::Function
                    && self
                        .fn_param_names
                        .last()
                        .is_some_and(|params| params.iter().any(|param| param == &name));
                if hides_param {
                    continue;
                }
                let decl_kind = if kind == ScopeKind::Script {
                    DECL_GLOBAL
                } else {
                    DECL_VAR
                };
                self.declare(&name, decl_kind)?;
            }
            if kind == ScopeKind::Module {
                self.link_default_exports(stmts)?;
                self.module_eval_pc = Some(self.here()?);
            }
        }
        if kind != ScopeKind::Script && kind != ScopeKind::Module {
            self.declare_lexicals(stmts, strict)?;
        }
        // ECMA-262 §8.2.2/§14.3.3: a scope carrying using declarations runs
        // its disposal sequence on every exit — normal fall-through exactly
        // as abrupt unwind — so the statement list compiles inside a
        // synthetic try/finally whose finally emits the reverse-order
        // Dispose calls. Register pairs pre-allocate before the region:
        // declarations bypassed by control flow leave their method undefined,
        // which the dispose op reads as the no-op witness.
        let mut using_kinds: Vec<bool> = Vec::new();
        for stmt in stmts {
            if let Stmt::Var { kind, decls } = stmt {
                if matches!(kind, VarKind::Using | VarKind::AwaitUsing) {
                    let is_async = matches!(kind, VarKind::AwaitUsing);
                    for _ in decls {
                        using_kinds.push(is_async);
                    }
                }
            }
        }
        let using_count = using_kinds.len();
        if using_count == 0 {
            for stmt in stmts {
                self.compile_stmt(stmt)?;
            }
        } else {
            let mut entries = Vec::new();
            for is_async in using_kinds {
                let method = self.reg()?;
                let value = self.reg()?;
                let scratch = self.reg()?;
                self.emit(Op::LoadBool {
                    dst: method,
                    value: false,
                });
                self.emit(Op::LoadUndef { dst: value });
                entries.push(UsingEntry {
                    method,
                    value,
                    scratch,
                    is_async,
                });
            }
            self.using_frames.push(UsingFrame { entries, cursor: 0 });
            let try_at = self.emit(Op::Try {
                catch_pc: u32::MAX,
                finally_pc: u32::MAX,
                end_pc: 0,
            });
            for stmt in stmts {
                self.compile_stmt(stmt)?;
            }
            self.emit(Op::TryEnd);
            let frame = self
                .using_frames
                .pop()
                .ok_or_else(|| err("using frame missing"))?;
            let finally_pc = self.here()?;
            for entry in frame.entries.iter().rev() {
                if entry.is_async {
                    self.emit(Op::DisposeAsync {
                        method: entry.method,
                        value: entry.value,
                        scratch: entry.scratch,
                    });
                } else {
                    self.emit(Op::Dispose {
                        method: entry.method,
                        value: entry.value,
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
        }
        self.skip_fn = saved_skip;
        self.copy_fn = saved_copy;
        Ok(())
    }

    pub(super) fn declare_lexicals(
        &mut self,
        stmts: &[impl Borrow<Stmt>],
        strict: bool,
    ) -> Result<(), CompileError> {
        let mut names = Vec::new();
        for stmt in stmts {
            lexical_names(stmt.borrow(), strict, &mut names);
        }
        for (name, immutable) in &names {
            let kind = if *immutable { DECL_CONST } else { DECL_LET };
            self.declare(name, kind)?;
        }
        // BlockDeclarationInstantiation initializes block-level functions when
        // the block is entered (ECMA-262 §14.2.3): every function in strict
        // mode, plus generators and async functions in every mode — Annex B
        // var-hoisting never applies to them, so they are lexicals even in
        // sloppy code and would otherwise sit in the dead zone.
        for stmt in stmts {
            if let Stmt::Function {
                func,
                annex_b: true,
            } = stmt.borrow()
            {
                if strict || func.is_generator || func.is_async {
                    if let Some(name) = &func.name {
                        let value = self.compile_func(func, Role::Function, None)?;
                        self.init_name(name, value)?;
                        self.skip_fn.push(name.clone());
                    }
                }
            }
        }
        // Sloppy plain block functions are block-scoped bindings instantiated
        // at entry exactly like their strict counterparts (ECMA-262 §B.3.2 —
        // BlockDeclarationInstantiation); the annex-B var hoist is the
        // additional piece, copied across when the declaration itself
        // evaluates. Duplicates share one binding, last wins.
        if !strict {
            let mut declared: Vec<String> = Vec::new();
            for stmt in stmts {
                if let Stmt::Function {
                    func,
                    annex_b: true,
                } = stmt.borrow()
                {
                    if func.is_generator || func.is_async {
                        continue;
                    }
                    if let Some(name) = &func.name {
                        if !declared.iter().any(|found| found == name) {
                            declared.push(name.clone());
                            self.declare(name, DECL_LET)?;
                        }
                        let value = self.compile_func(func, Role::Function, None)?;
                        self.init_name(name, value)?;
                        let is_param = self
                            .fn_param_names
                            .last()
                            .is_some_and(|params| params.iter().any(|param| param == name));
                        let enclosing = self.block_lexical_stack.len().saturating_sub(1);
                        let is_blocked = self.block_lexical_stack[..enclosing]
                            .iter()
                            .any(|scope| scope.iter().any(|blocked| blocked == name));
                        if !is_param
                            && !is_blocked
                            && !self.copy_fn.iter().any(|found| found == name)
                        {
                            self.copy_fn.push(name.clone());
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

pub(super) fn reject_bare_lexical(
    stmt: &Stmt,
    strict: bool,
    loop_body: bool,
) -> Result<(), CompileError> {
    // ECMA-262 §14.6.1/§14.7.1.1: IsLabelledFunction is an early error in
    // every single-statement body position regardless of language mode —
    // the sloppy if-clause allowance covers only bare declarations, never
    // label-wrapped ones.
    let mut peeled = stmt;
    let mut labelled = false;
    while let Stmt::Label { body, .. } = peeled {
        labelled = true;
        peeled = body;
    }
    if labelled && matches!(peeled, Stmt::Function { .. }) {
        return Err(err(
            "labelled function declaration is not allowed in a single-statement context",
        ));
    }
    match stmt {
        Stmt::Var {
            kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
            ..
        }
        | Stmt::Class(_) => Err(err(
            "lexical declaration is not allowed in a single-statement context",
        )),
        // ECMA-262 §14.7/§14.6 vs §B.3.4: a function declaration is never a
        // valid loop body, but sloppy mode allows plain functions — never
        // generators or async functions — as if-statement clauses.
        Stmt::Function { func, .. } => {
            let legal_sloppy_if = !loop_body && !strict && !func.is_generator && !func.is_async;
            if legal_sloppy_if {
                Ok(())
            } else {
                Err(err(
                    "function declaration is not allowed in a single-statement context",
                ))
            }
        }
        _ => Ok(()),
    }
}

/// True when entering `body` as a block must create a declarative environment
/// because it introduces a binding there (ECMA-262 §14.2.3
/// `BlockDeclarationInstantiation`): a `let`/`const`/`using`/`class`, or a
/// block-level function declaration in either mode.
///
/// The answer is a conservative superset: a `false` result guarantees that
/// `BlockDeclarationInstantiation` would introduce no binding, so the block's
/// environment would stay empty and unobservable.
pub(super) fn block_declares_lexicals(body: &[Stmt]) -> bool {
    let mut names = Vec::new();
    for stmt in body {
        if matches!(stmt, Stmt::Function { .. }) {
            return true;
        }
        lexical_names(stmt, false, &mut names);
        if !names.is_empty() {
            return true;
        }
    }
    false
}

fn lexical_names(stmt: &Stmt, strict: bool, out: &mut Vec<(String, bool)>) {
    match stmt {
        Stmt::Var {
            kind: kind @ (VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing),
            decls,
        } => {
            // `const` bindings are immutable for the binding's whole lifetime,
            // including the dead zone — hoisting must preserve the kind or the
            // immutability is lost (ECMA-262 §14.3.1, §9.1.1.1). using
            // bindings share that immutability exactly (§14.3.3).
            let immutable = matches!(kind, VarKind::Const | VarKind::Using | VarKind::AwaitUsing);
            for decl in decls {
                let mut names = Vec::new();
                bound_names(&decl.binding, &mut names);
                out.extend(names.into_iter().map(|name| (name, immutable)));
            }
        }
        Stmt::Class(class) => {
            if let Some(name) = &class.name {
                out.push((name.clone(), false));
            }
        }
        Stmt::Function {
            func,
            annex_b: true,
        } if strict || func.is_generator || func.is_async => {
            if let Some(name) = &func.name {
                out.push((name.clone(), false));
            }
        }
        Stmt::Module(item) => lexical_module_item(item, strict, out),
        _ => {}
    }
}

fn module_contains_new_target(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_new_target)
}

fn stmt_new_target(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Function { .. } => false,
        Stmt::Class(_) => false,
        Stmt::Expr(expr) | Stmt::Throw(expr) | Stmt::Return(Some(expr)) => expr_new_target(expr),
        Stmt::Var { decls, .. } => decls
            .iter()
            .any(|decl| decl.init.as_ref().is_some_and(expr_new_target)),
        Stmt::Block(body) => body.iter().any(stmt_new_target),
        Stmt::If {
            test,
            consequent,
            alternate,
        } => {
            expr_new_target(test)
                || stmt_new_target(consequent)
                || alternate.as_deref().is_some_and(stmt_new_target)
        }
        Stmt::While { test, body } | Stmt::Do { body, test } => {
            expr_new_target(test) || stmt_new_target(body)
        }
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            init.as_ref().is_some_and(|item| match item {
                ForInit::Expr(expr) => expr_new_target(expr),
                ForInit::Decl { decls, .. } => decls
                    .iter()
                    .any(|decl| decl.init.as_ref().is_some_and(expr_new_target)),
            }) || test.as_ref().is_some_and(expr_new_target)
                || update.as_ref().is_some_and(expr_new_target)
                || stmt_new_target(body)
        }
        Stmt::ForIn { left, right, body }
        | Stmt::ForOf {
            left, right, body, ..
        } => {
            (match left {
                ForLeft::Expr(expr) => expr_new_target(expr),
                ForLeft::Decl { .. } => false,
            }) || expr_new_target(right)
                || stmt_new_target(body)
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            block.iter().any(stmt_new_target)
                || handler
                    .as_ref()
                    .is_some_and(|catch| catch.body.iter().any(stmt_new_target))
                || finalizer
                    .as_ref()
                    .is_some_and(|body| body.iter().any(stmt_new_target))
        }
        Stmt::Switch {
            discriminant,
            cases,
        } => {
            expr_new_target(discriminant)
                || cases.iter().any(|case| {
                    case.test.as_ref().is_some_and(expr_new_target)
                        || case.body.iter().any(stmt_new_target)
                })
        }
        Stmt::Label { body, .. } | Stmt::With { body, .. } => stmt_new_target(body),
        Stmt::Module(item) => match item {
            ModuleItem::ExportDecl(stmt) => stmt_new_target(stmt),
            ModuleItem::ExportDefault { decl, expr } => {
                decl.as_deref().is_some_and(stmt_new_target)
                    || expr.as_ref().is_some_and(expr_new_target)
            }
            _ => false,
        },
        _ => false,
    }
}

fn expr_new_target(expr: &Expr) -> bool {
    match expr {
        Expr::NewTarget => true,
        Expr::ImportMeta => false,
        Expr::Function(_) | Expr::Arrow(_) | Expr::Class(_) => false,
        Expr::Paren(inner)
        | Expr::Unary {
            argument: inner, ..
        }
        | Expr::Spread(inner) => expr_new_target(inner),
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            expr_new_target(left) || expr_new_target(right)
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => expr_new_target(test) || expr_new_target(consequent) || expr_new_target(alternate),
        _ => false,
    }
}

fn hoistable_func(stmt: &Stmt) -> Option<&Func> {
    match stmt {
        Stmt::Function { func, .. } => Some(func),
        Stmt::Module(ModuleItem::ExportDecl(inner)) => hoistable_func(inner),
        Stmt::Module(ModuleItem::ExportDefault {
            decl: Some(inner), ..
        }) => hoistable_func(inner),
        _ => None,
    }
}

fn check_module(stmts: &[Stmt]) -> Result<(), CompileError> {
    let mut lexical = Vec::new();
    let mut vars = Vec::new();
    let mut exports = Vec::new();
    let mut local_exports = Vec::new();
    for stmt in stmts {
        module_names(
            stmt,
            &mut lexical,
            &mut vars,
            &mut exports,
            &mut local_exports,
        )?;
    }
    for local in &local_exports {
        if !lexical.iter().any(|found| found == local) && !vars.iter().any(|found| found == local) {
            return Err(err(format!("export '{local}' is not declared")));
        }
    }
    let mut seen = Vec::new();
    for name in &lexical {
        if seen.iter().any(|found| found == name) {
            return Err(err(format!(
                "identifier '{name}' has already been declared"
            )));
        }
        seen.push(name.clone());
    }
    for name in &vars {
        if lexical.iter().any(|found| found == name) {
            return Err(err(format!(
                "identifier '{name}' has already been declared"
            )));
        }
    }
    let mut seen_exports = Vec::new();
    for name in &exports {
        if seen_exports.iter().any(|found| found == name) {
            return Err(err(format!("duplicate export '{name}'")));
        }
        seen_exports.push(name.clone());
    }
    Ok(())
}

fn module_names(
    stmt: &Stmt,
    lexical: &mut Vec<String>,
    vars: &mut Vec<String>,
    exports: &mut Vec<String>,
    local_exports: &mut Vec<String>,
) -> Result<(), CompileError> {
    match stmt {
        Stmt::Module(ModuleItem::Import {
            default_bind,
            names,
            namespace,
            ..
        }) => {
            if let Some(name) = default_bind {
                lexical.push(name.clone());
            }
            for (_, local) in names {
                lexical.push(local.clone());
            }
            if let Some(name) = namespace {
                lexical.push(name.clone());
            }
            Ok(())
        }
        Stmt::Module(ModuleItem::ExportDecl(inner)) => {
            export_decl_names(inner, lexical, vars, exports)
        }
        Stmt::Module(ModuleItem::ExportNames { names, from, .. }) => {
            for (local, exported) in names {
                exports.push(exported.clone());
                if from.is_none() {
                    local_exports.push(local.clone());
                }
            }
            Ok(())
        }
        Stmt::Module(ModuleItem::ExportAll { namespace, .. }) => {
            if let Some(name) = namespace {
                exports.push(name.clone());
            }
            Ok(())
        }
        Stmt::Module(ModuleItem::ExportDefault { decl, .. }) => {
            exports.push("default".to_owned());
            if let Some(inner) = decl {
                if let Some(func) = hoistable_func(inner)
                    && let Some(name) = &func.name
                {
                    lexical.push(name.clone());
                    if name != "*default*" {
                        lexical.push("*default*".to_owned());
                    }
                } else if let Stmt::Class(class) = inner.as_ref() {
                    lexical.push("*default*".to_owned());
                    if let Some(name) = &class.name {
                        lexical.push(name.clone());
                    }
                }
            } else {
                lexical.push("*default*".to_owned());
            }
            Ok(())
        }
        Stmt::Function { func, .. } => {
            if let Some(name) = &func.name {
                lexical.push(name.clone());
            }
            Ok(())
        }
        Stmt::Class(class) => {
            if let Some(name) = &class.name {
                lexical.push(name.clone());
            }
            Ok(())
        }
        Stmt::Var { kind, decls } => {
            let dest = if matches!(kind, VarKind::Var) {
                &mut *vars
            } else {
                &mut *lexical
            };
            for decl in decls {
                bound_names(&decl.binding, dest);
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn export_decl_names(
    stmt: &Stmt,
    lexical: &mut Vec<String>,
    vars: &mut Vec<String>,
    exports: &mut Vec<String>,
) -> Result<(), CompileError> {
    let mut names = Vec::new();
    match stmt {
        Stmt::Function { func, .. } => {
            if let Some(name) = &func.name {
                names.push(name.clone());
                lexical.push(name.clone());
            }
        }
        Stmt::Class(class) => {
            if let Some(name) = &class.name {
                names.push(name.clone());
                lexical.push(name.clone());
            }
        }
        Stmt::Var { kind, decls } => {
            for decl in decls {
                bound_names(&decl.binding, &mut names);
            }
            if matches!(kind, VarKind::Var) {
                vars.extend(names.iter().cloned());
            } else {
                lexical.extend(names.iter().cloned());
            }
        }
        _ => return Err(err("export expects a declaration")),
    }
    exports.extend(names);
    Ok(())
}

fn lexical_module_item(item: &ModuleItem, strict: bool, out: &mut Vec<(String, bool)>) {
    match item {
        ModuleItem::Import {
            default_bind,
            names,
            namespace,
            ..
        } => {
            if let Some(name) = default_bind {
                out.push((name.clone(), true));
            }
            for (_, local) in names {
                out.push((local.clone(), true));
            }
            if let Some(name) = namespace {
                out.push((name.clone(), true));
            }
        }
        ModuleItem::ExportDecl(stmt) => lexical_names(stmt, strict, out),
        ModuleItem::ExportNames { .. } | ModuleItem::ExportAll { .. } => {}
        ModuleItem::ExportDefault { decl, .. } => {
            let anon_fn = matches!(
                decl.as_deref(),
                Some(Stmt::Function { func, .. }) if func.name.as_deref() == Some("*default*")
            );
            if !anon_fn {
                out.push(("*default*".to_owned(), true));
            }
            if let Some(stmt) = decl {
                lexical_names(stmt, strict, out);
            }
        }
    }
}

/// Var collection with the annex-B suppression list (ECMA-262 §B.3.2): a
/// sloppy block or statement-position function only var-hoists when no
/// intervening block, loop, or switch scope lexically declares its name —
/// the suppressed names never reach the variable environment at all. Genuine
/// `var` declarations hoist regardless; the suppression applies only to the
/// function hoists. Catch parameters do not suppress — their interleaving is
/// the separate §B.3.4 mechanism.
/// `VarDeclaredNames` of an eval script body (ECMA-262 §8.2.8): the names
/// EvalDeclarationInstantiation hoists into the variable environment, or
/// rejects when an intervening declarative environment already binds them
/// (§19.2.1.4 step 3.b).
pub fn eval_var_declared_names(body: &[Stmt], strict: bool) -> Vec<String> {
    collect_scope_var_names(body, strict)
}

/// Collect the `var`-declared names a function or script scope instantiates:
/// the same blocked-by-lexical collection compile_scope performs, shared so
/// the parameter-copy pass declares exactly the set the body will.
pub(super) fn collect_scope_var_names(stmts: &[Stmt], strict: bool) -> Vec<String> {
    // The scope's own lexical declarations intervene between nested block
    // functions and the variable environment exactly as they do in block
    // validation — their suppression belongs in collection.
    let mut own_lexicals = Vec::new();
    for stmt in stmts {
        lexical_names(stmt, strict, &mut own_lexicals);
    }
    let own_names: Vec<String> = own_lexicals.into_iter().map(|(name, _)| name).collect();
    let mut vars = Vec::new();
    collect_vars_blocked(stmts, &mut vars, strict, &own_names);
    vars
}

/// The statements of every clause: a `CaseBlock` is one scope (ECMA-262 §14.12.4).
pub(super) fn case_statements(cases: &[SwitchCase]) -> Vec<&Stmt> {
    cases.iter().flat_map(|case| &case.body).collect()
}

fn collect_vars_blocked(
    stmts: &[impl Borrow<Stmt>],
    out: &mut Vec<String>,
    strict: bool,
    blocked: &[String],
) {
    for stmt in stmts {
        collect_vars_stmt(stmt.borrow(), out, strict, false, blocked);
    }
}

/// The lexical names a nested scope introduces for suppression purposes.
fn scope_lexicals(stmts: &[impl Borrow<Stmt>], strict: bool) -> Vec<String> {
    let mut pairs = Vec::new();
    for stmt in stmts {
        lexical_names(stmt.borrow(), strict, &mut pairs);
    }
    pairs.into_iter().map(|(name, _)| name).collect()
}

fn push_fn_var(
    func: &Func,
    annex_b: bool,
    strict: bool,
    in_statement: bool,
    out: &mut Vec<String>,
) {
    // Direct source-element functions are vars in both modes (ECMA-262 §14.1.1).
    // Annex B.3.3 hoists sloppy block functions and statement-position functions as vars —
    // but only plain functions: generators and async functions are block-scoped lexicals
    // in every mode (ECMA-262 §B.3.3 restricts the legacy hoist to non-generator functions).
    // Strict block functions are lexicals, handled by `lexical_names`, not here.
    let hoist = if annex_b || in_statement {
        !strict && !func.is_generator && !func.is_async
    } else {
        true
    };
    if hoist {
        if let Some(name) = &func.name {
            out.push(name.clone());
        }
    }
}

pub(super) fn collect_vars_stmt(
    stmt: &Stmt,
    out: &mut Vec<String>,
    strict: bool,
    in_statement: bool,
    blocked: &[String],
) {
    match stmt {
        Stmt::Var {
            kind: VarKind::Var,
            decls,
        } => {
            for decl in decls {
                bound_names(&decl.binding, out);
            }
        }
        Stmt::Function { func, annex_b } => {
            let suppressed = func
                .name
                .as_ref()
                .is_some_and(|name| blocked.iter().any(|found| found == name));
            if !suppressed {
                push_fn_var(func, *annex_b, strict, in_statement, out);
            }
        }
        Stmt::Block(body) => {
            let mut inner = blocked.to_vec();
            inner.extend(scope_lexicals(body, strict));
            collect_vars_blocked(body, out, strict, &inner);
        }
        Stmt::If {
            consequent,
            alternate,
            ..
        } => {
            collect_vars_stmt(consequent, out, strict, true, blocked);
            if let Some(alt) = alternate {
                collect_vars_stmt(alt, out, strict, true, blocked);
            }
        }
        Stmt::While { body, .. }
        | Stmt::Do { body, .. }
        | Stmt::Label { body, .. }
        | Stmt::With { body, .. } => {
            collect_vars_stmt(body, out, strict, true, blocked);
        }
        Stmt::For { init, body, .. } => {
            let mut inner = blocked.to_vec();
            if let Some(ForInit::Decl { kind, decls }) = init {
                if matches!(kind, VarKind::Var) {
                    for decl in decls {
                        bound_names(&decl.binding, out);
                    }
                } else {
                    // Loop-header lexicals suppress annex-B hoists anywhere in
                    // the body exactly as a wrapping block's lexicals would.
                    for decl in decls {
                        let mut names = Vec::new();
                        bound_names(&decl.binding, &mut names);
                        inner.extend(names);
                    }
                }
            }
            collect_vars_stmt(body, out, strict, true, &inner);
        }
        Stmt::ForIn { left, body, .. } | Stmt::ForOf { left, body, .. } => {
            let mut inner = blocked.to_vec();
            if let ForLeft::Decl { kind, binding, .. } = left {
                if matches!(kind, VarKind::Var) {
                    bound_names(binding, out);
                } else {
                    let mut names = Vec::new();
                    bound_names(binding, &mut names);
                    inner.extend(names);
                }
            }
            collect_vars_stmt(body, out, strict, true, &inner);
        }
        Stmt::Switch { cases, .. } => {
            // The switch body is one shared block scope across every case:
            // its lexicals suppress hoists in all cases alike.
            let mut inner = blocked.to_vec();
            inner.extend(scope_lexicals(&case_statements(cases), strict));
            for case in cases {
                collect_vars_blocked(&case.body, out, strict, &inner);
            }
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            let mut try_inner = blocked.to_vec();
            try_inner.extend(scope_lexicals(block, strict));
            collect_vars_blocked(block, out, strict, &try_inner);
            if let Some(catch) = handler {
                let mut catch_inner = blocked.to_vec();
                catch_inner.extend(scope_lexicals(&catch.body, strict));
                // A destructuring catch parameter suppresses the annex-B hoist
                // for the names it binds — unlike a simple parameter, which
                // keeps the var binding for the §B.3.4 copy semantics.
                if let Some(param) = &catch.param {
                    if !matches!(param, ae_js_syntax::Binding::Ident(_)) {
                        let mut names = Vec::new();
                        bound_names(param, &mut names);
                        catch_inner.extend(names);
                    }
                }
                collect_vars_blocked(&catch.body, out, strict, &catch_inner);
            }
            if let Some(fin) = finalizer {
                let mut fin_inner = blocked.to_vec();
                fin_inner.extend(scope_lexicals(fin, strict));
                collect_vars_blocked(fin, out, strict, &fin_inner);
            }
        }
        Stmt::Module(ModuleItem::ExportDecl(stmt)) => {
            collect_vars_stmt(stmt, out, strict, in_statement, blocked);
        }
        Stmt::Module(ModuleItem::ExportDefault {
            decl: Some(stmt), ..
        }) => {
            collect_vars_stmt(stmt, out, strict, in_statement, blocked);
        }
        _ => {}
    }
}

pub(super) fn check_scope(
    stmts: &[impl Borrow<Stmt>],
    extra: &[String],
    strict: bool,
) -> Result<(), CompileError> {
    // Names inherited from the enclosing parameter or catch binding are not
    // LexicallyDeclaredNames of this scope: annex-B sloppy block functions —
    // which are not lexical declarations at all — may share their names
    // (ECMA-262 §B.3.2 lifts the collision rule that strict mode applies).
    let inherited: Vec<String> = extra.to_vec();
    let mut lexicals: Vec<(String, bool)> =
        extra.iter().map(|name| (name.clone(), false)).collect();
    for stmt in stmts {
        lexical_names(stmt.borrow(), strict, &mut lexicals);
    }
    // Annex-B collision rules (ECMA-262 §B.3.2/§B.3.3): plain sloppy block
    // functions are var-hoisted rather than lexical, but a collision between
    // one of them and a true lexical declaration of the same name — including
    // generator and async function declarations, which are lexical in every
    // mode — is still an early error. Plain-function/plain-function duplicate
    // pairs remain legal in sloppy mode.
    let mut plain_fns = Vec::new();
    for stmt in stmts {
        if let Stmt::Function {
            func,
            annex_b: true,
        } = stmt.borrow()
        {
            if !strict && !func.is_generator && !func.is_async {
                if let Some(name) = &func.name {
                    plain_fns.push(name.clone());
                }
            }
        }
    }
    let mut dup: Vec<&str> = Vec::new();
    for (name, _) in &lexicals {
        if dup.iter().any(|found| *found == name) {
            return Err(err(format!(
                "identifier '{name}' has already been declared"
            )));
        }
        dup.push(name.as_str());
    }
    for (name, _) in &lexicals {
        if inherited.iter().any(|outer| outer == name) {
            continue;
        }
        if plain_fns.iter().any(|found| found == name) {
            return Err(err(format!(
                "identifier '{name}' has already been declared"
            )));
        }
    }
    // Plain block functions colliding with one another stay legal in sloppy
    // mode, but a plain function duplicated against a generator or async
    // function errors through the lexical path above — generators and async
    // functions are lexicals in every mode.
    let mut vars = Vec::new();
    // This scope's own lexicals intervene between nested block functions and
    // the variable environment, so their hoists are suppressed rather than
    // colliding (ECMA-262 §B.3.2) — seed the collection with them.
    let own_lexical_names: Vec<String> = lexicals.iter().map(|(name, _)| name.clone()).collect();
    collect_vars_blocked(stmts, &mut vars, strict, &own_lexical_names);
    for (name, _) in &lexicals {
        if vars.iter().any(|found| found == name) {
            // The sloppy plain-function hoist puts the same name in both
            // lists legitimately; every other lexical/var overlap is an error.
            let self_hoist = plain_fns.iter().any(|found| found == name);
            // A var-hoisted name never errors against an inherited binding
            // in either mode: catch parameters live in their own scope while
            // the var belongs to the variable environment, and function
            // parameters share that environment outright — the collision
            // rule applies only to true lexical declarations of the same
            // scope (ECMA-262 §14.15.1 static semantics with §B.3.5).
            let inherited_var = inherited.iter().any(|outer| outer == name);
            if !self_hoist && !inherited_var {
                return Err(err(format!(
                    "identifier '{name}' has already been declared"
                )));
            }
        }
    }
    for stmt in stmts {
        check_nested(stmt.borrow(), strict)?;
    }
    Ok(())
}

fn check_nested(stmt: &Stmt, strict: bool) -> Result<(), CompileError> {
    if stack::exhausted() {
        return Err(err(stack::EXHAUSTED_MESSAGE));
    }
    match stmt {
        Stmt::Block(body) => check_scope(body, &[], strict),
        Stmt::If {
            consequent,
            alternate,
            ..
        } => {
            check_nested(consequent, strict)?;
            if let Some(alt) = alternate {
                check_nested(alt, strict)?;
            }
            Ok(())
        }
        Stmt::While { body, .. }
        | Stmt::Do { body, .. }
        | Stmt::Label { body, .. }
        | Stmt::With { body, .. } => check_nested(body, strict),
        Stmt::For { body, .. } | Stmt::ForIn { body, .. } | Stmt::ForOf { body, .. } => {
            check_nested(body, strict)
        }
        Stmt::Switch { cases, .. } => check_scope(&case_statements(cases), &[], strict),
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            check_scope(block, &[], strict)?;
            if let Some(catch) = handler {
                let mut extra = Vec::new();
                if let Some(param) = &catch.param {
                    bound_names(param, &mut extra);
                }
                // ECMA-262 §14.15.1: a catch parameter that is also a
                // LexicallyDeclaredName of the catch block is a SyntaxError.
                // That includes a function declaration directly in the block;
                // Annex B does not relax this case.
                for stmt in &catch.body {
                    if let Stmt::Function { func, .. } = stmt
                        && let Some(name) = &func.name
                        && extra.iter().any(|found| found == name)
                    {
                        return Err(err(format!(
                            "identifier '{name}' has already been declared"
                        )));
                    }
                }
                check_scope(&catch.body, &extra, strict)?;
            }
            if let Some(fin) = finalizer {
                check_scope(fin, &[], strict)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// `ContainsArguments` (ECMA-262 §15.7.1 static semantics): class field
/// initializers and computed field names may not reference `arguments`.
/// The scan descends into arrows — they have no arguments object of their
/// own — but stops at non-arrow function boundaries, where `arguments`
/// binds to the function's own object.
pub(super) fn expr_contains_arguments(expr: &Expr) -> bool {
    match expr {
        Expr::Ident(name) => name == "arguments",
        Expr::PrivateName(_)
        | Expr::This
        | Expr::Super
        | Expr::NewTarget
        | Expr::ImportMeta
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Regex { .. } => false,
        Expr::Array { elements, .. } => elements.iter().flatten().any(expr_contains_arguments),
        Expr::Object { props, .. } => props.iter().any(|prop| match prop {
            ObjProp::Value { key, value, .. } => {
                key_contains_arguments(key) || expr_contains_arguments(value)
            }
            ObjProp::Method { key, .. } => key_contains_arguments(key),
            ObjProp::Spread(inner) => expr_contains_arguments(inner),
        }),
        Expr::Paren(inner) | Expr::Await(inner) | Expr::Spread(inner) => {
            expr_contains_arguments(inner)
        }
        Expr::ImportCall {
            specifier, options, ..
        } => {
            expr_contains_arguments(specifier)
                || options.as_deref().is_some_and(expr_contains_arguments)
        }
        // Non-arrow functions create their own `arguments` binding.
        Expr::Function(_) => false,
        Expr::Class(class) => class_contains_arguments(class),
        Expr::Arrow(func) => func_contains_arguments(func),
        Expr::Yield { value, .. } => value.as_deref().is_some_and(expr_contains_arguments),
        Expr::Unary { argument, .. } | Expr::Update { argument, .. } => {
            expr_contains_arguments(argument)
        }
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            expr_contains_arguments(left) || expr_contains_arguments(right)
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => {
            expr_contains_arguments(test)
                || expr_contains_arguments(consequent)
                || expr_contains_arguments(alternate)
        }
        Expr::Call {
            callee, arguments, ..
        }
        | Expr::New {
            callee, arguments, ..
        } => {
            expr_contains_arguments(callee)
                || arguments.iter().any(|arg| {
                    let inner = match arg {
                        ae_js_syntax::Arg::Expr(inner) | ae_js_syntax::Arg::Spread(inner) => inner,
                    };
                    expr_contains_arguments(inner)
                })
        }
        Expr::Member {
            object,
            property,
            computed,
            ..
        } => expr_contains_arguments(object) || (*computed && expr_contains_arguments(property)),
        Expr::Sequence(items) => items.iter().any(expr_contains_arguments),
        Expr::Template(parts) => parts.iter().any(|part| match part {
            ae_js_syntax::TemplatePart::Text { .. } => false,
            ae_js_syntax::TemplatePart::Expr(inner) => expr_contains_arguments(inner),
        }),
        Expr::TaggedTemplate { tag, parts } => {
            expr_contains_arguments(tag)
                || parts.iter().any(|part| match part {
                    ae_js_syntax::TemplatePart::Text { .. } => false,
                    ae_js_syntax::TemplatePart::Expr(inner) => expr_contains_arguments(inner),
                })
        }
    }
}

fn key_contains_arguments(key: &PropKey) -> bool {
    match key {
        PropKey::Computed(expr) => expr_contains_arguments(expr),
        _ => false,
    }
}

fn func_contains_arguments(func: &Func) -> bool {
    let params = func
        .params
        .iter()
        .any(|param| param.default.as_ref().is_some_and(expr_contains_arguments));
    if params {
        return true;
    }
    if let Some(expression) = &func.expression {
        return expr_contains_arguments(expression);
    }
    func.body.iter().any(stmt_contains_arguments)
}

fn class_contains_arguments(class: &Class) -> bool {
    if let Some(super_class) = &class.super_class {
        if expr_contains_arguments(super_class) {
            return true;
        }
    }
    class.elements.iter().any(|element| match element {
        ClassElement::Method { key, .. } => key_contains_arguments(key),
        ClassElement::Field { key, init, .. } => {
            key_contains_arguments(key) || init.as_ref().is_some_and(expr_contains_arguments)
        }
        ClassElement::StaticBlock { body } => body.iter().any(stmt_contains_arguments),
    })
}

fn binding_contains_arguments(binding: &Binding) -> bool {
    match binding {
        Binding::Ident(_) => false,
        Binding::Array { elements, rest } => {
            elements.iter().flatten().any(|element| {
                element
                    .default
                    .as_ref()
                    .is_some_and(expr_contains_arguments)
                    || binding_contains_arguments(&element.binding)
            }) || rest.as_deref().is_some_and(binding_contains_arguments)
        }
        Binding::Object { props, rest } => {
            props.iter().any(|prop| {
                prop.default.as_ref().is_some_and(expr_contains_arguments)
                    || binding_contains_arguments(&prop.binding)
                    || key_contains_arguments(&prop.key)
            }) || rest.as_deref().is_some_and(binding_contains_arguments)
        }
    }
}

/// Scans eval-parsed statement lists for lexically-visible `arguments`
/// references, honoring the ordinary-function boundary (ECMA-262 §15.7.1).
#[must_use]
pub fn script_contains_arguments(body: &[Stmt]) -> bool {
    body.iter().any(stmt_contains_arguments)
}

pub(super) fn stmt_contains_arguments(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Empty | Stmt::Continue(_) | Stmt::Break(_) | Stmt::Debugger => false,
        Stmt::Block(body) => body.iter().any(stmt_contains_arguments),
        Stmt::Expr(expr) | Stmt::Throw(expr) => expr_contains_arguments(expr),
        Stmt::Return(expr) => expr.as_ref().is_some_and(expr_contains_arguments),
        Stmt::Var { decls, .. } => decls.iter().any(|decl| {
            decl.init.as_ref().is_some_and(expr_contains_arguments)
                || binding_contains_arguments(&decl.binding)
        }),
        Stmt::If {
            test,
            consequent,
            alternate,
        } => {
            expr_contains_arguments(test)
                || stmt_contains_arguments(consequent)
                || alternate.as_deref().is_some_and(stmt_contains_arguments)
        }
        Stmt::While { test, body } | Stmt::Do { test, body } => {
            expr_contains_arguments(test) || stmt_contains_arguments(body)
        }
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            test.as_ref().is_some_and(expr_contains_arguments)
                || update.as_ref().is_some_and(expr_contains_arguments)
                || stmt_contains_arguments(body)
                || match init {
                    Some(ForInit::Expr(expr)) => expr_contains_arguments(expr),
                    Some(ForInit::Decl { decls, .. }) => decls.iter().any(|decl| {
                        decl.init.as_ref().is_some_and(expr_contains_arguments)
                            || binding_contains_arguments(&decl.binding)
                    }),
                    None => false,
                }
        }
        Stmt::ForIn { right, body, .. } | Stmt::ForOf { right, body, .. } => {
            expr_contains_arguments(right) || stmt_contains_arguments(body)
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            block.iter().any(stmt_contains_arguments)
                || handler
                    .as_ref()
                    .is_some_and(|catch| catch.body.iter().any(stmt_contains_arguments))
                || finalizer
                    .as_ref()
                    .is_some_and(|finally| finally.iter().any(stmt_contains_arguments))
        }
        // Function declarations create their own `arguments` binding.
        Stmt::Function { .. } => false,
        Stmt::Class(class) => class_contains_arguments(class),
        Stmt::Switch {
            discriminant,
            cases,
        } => {
            expr_contains_arguments(discriminant)
                || cases.iter().any(|case| {
                    case.test.as_ref().is_some_and(expr_contains_arguments)
                        || case.body.iter().any(stmt_contains_arguments)
                })
        }
        Stmt::Label { body, .. } => stmt_contains_arguments(body),
        Stmt::With { object, body } => {
            expr_contains_arguments(object) || stmt_contains_arguments(body)
        }
        Stmt::Module(item) => module_contains_arguments(item),
    }
}

fn module_contains_arguments(item: &ModuleItem) -> bool {
    match item {
        ModuleItem::Import { .. }
        | ModuleItem::ExportNames { .. }
        | ModuleItem::ExportAll { .. } => false,
        ModuleItem::ExportDecl(stmt) => stmt_contains_arguments(stmt),
        ModuleItem::ExportDefault { decl, expr } => {
            decl.as_deref().is_some_and(stmt_contains_arguments)
                || expr.as_ref().is_some_and(expr_contains_arguments)
        }
    }
}

/// Names bound anywhere inside a parameter pattern — the pre-declaration
/// pass for non-simple parameter environments (ECMA-262 §9.2.12).
pub(super) fn param_binding_names(binding: &Binding, out: &mut Vec<String>) {
    match binding {
        Binding::Ident(name) => out.push(name.clone()),
        Binding::Array { elements, rest } => {
            for element in elements.iter().flatten() {
                param_binding_names(&element.binding, out);
            }
            if let Some(rest) = rest {
                param_binding_names(rest, out);
            }
        }
        Binding::Object { props, rest } => {
            for prop in props {
                param_binding_names(&prop.binding, out);
            }
            if let Some(rest) = rest {
                param_binding_names(rest, out);
            }
        }
    }
}
