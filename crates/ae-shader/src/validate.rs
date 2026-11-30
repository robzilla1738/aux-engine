//! Semantic and type validator for [`ShaderModule`].
//!
//! Validates entry points, duplicate declarations, binding collisions, workgroup
//! size bounds, scoping, mutability, and expression/statement type consistency,
//! returning structured [`ShaderDiagnostic`]s without panicking.

use std::collections::{HashMap, HashSet};

use crate::ir::{
    AddressSpace, Builtin, DiagnosticKind, Expr, Function, IoBinding, ResourceBinding, ScalarType,
    ShaderDiagnostic, ShaderError, ShaderModule, ShaderStage, SourceSpan, Stmt, StructDef, Type,
    UnaryOp,
};

const MAX_WORKGROUP_X: u32 = 1024;
const MAX_WORKGROUP_Y: u32 = 1024;
const MAX_WORKGROUP_Z: u32 = 64;
const MAX_WORKGROUP_INVOCATIONS: u32 = 1024;

/// Verified metadata extracted during module validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedModule {
    /// Entry points indexed by name with their validated stage.
    pub entry_points: HashMap<String, ShaderStage>,
    /// Resource bindings mapped to global variable names.
    pub bindings: HashMap<ResourceBinding, String>,
}

#[derive(Debug, Clone)]
struct VarBinding {
    ty: Type,
    mutable: bool,
}

struct Validator<'a> {
    module: &'a ShaderModule,
    structs: HashMap<&'a str, &'a StructDef>,
    consts: HashMap<&'a str, Type>,
    globals: HashMap<&'a str, VarBinding>,
    functions: HashMap<&'a str, &'a Function>,
    diagnostics: Vec<ShaderDiagnostic>,
}

impl<'a> Validator<'a> {
    fn new(module: &'a ShaderModule) -> Self {
        Self {
            module,
            structs: HashMap::new(),
            consts: HashMap::new(),
            globals: HashMap::new(),
            functions: HashMap::new(),
            diagnostics: Vec::new(),
        }
    }

    fn push_err(&mut self, span: Option<SourceSpan>, msg: impl Into<String>) {
        let diag = match span {
            Some(s) => ShaderDiagnostic::at(DiagnosticKind::Validation, s, msg),
            None => ShaderDiagnostic::new(DiagnosticKind::Validation, msg),
        };
        self.diagnostics.push(diag);
    }

    fn validate(mut self) -> Result<ValidatedModule, ShaderError> {
        let mut bindings = HashMap::new();
        let mut entry_points = HashMap::new();

        self.collect_structs();
        self.collect_consts();
        self.collect_globals(&mut bindings);
        self.collect_functions(&mut entry_points);

        if entry_points.is_empty() {
            self.push_err(None, "shader module contains no entry-point functions");
        }

        for func in &self.module.functions {
            self.validate_function(func);
        }

        if self.diagnostics.is_empty() {
            Ok(ValidatedModule {
                entry_points,
                bindings,
            })
        } else {
            Err(ShaderError::many(self.diagnostics))
        }
    }

    fn collect_structs(&mut self) {
        for s in &self.module.structs {
            if self.structs.insert(s.name.as_str(), s).is_some() {
                self.push_err(None, format!("duplicate struct declaration '{}'", s.name));
            }
            let mut field_names = HashSet::new();
            for field in &s.fields {
                if !field_names.insert(field.name.as_str()) {
                    self.push_err(
                        None,
                        format!("duplicate field '{}' in struct '{}'", field.name, s.name),
                    );
                }
            }
        }
        // Second pass checks field types once all struct names are registered.
        for s in &self.module.structs {
            for field in &s.fields {
                self.check_type_defined(&field.ty, None);
            }
        }
        // Third pass rejects direct and indirect cyclic struct graphs
        // (including through fixed-size and runtime-sized arrays).
        // Spec: W3C WGSL §6.2.7 (Structure types cannot contain themselves).
        self.check_struct_cycles();
    }

    fn check_struct_cycles(&mut self) {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum VisitState {
            Visiting,
            Visited,
        }

        fn collect_referenced_structs<'b>(ty: &'b Type, out: &mut Vec<&'b str>) {
            match ty {
                Type::Struct(name) => out.push(name.as_str()),
                Type::Array { elem, .. } => collect_referenced_structs(elem, out),
                _ => {}
            }
        }

        fn dfs<'b>(
            name: &'b str,
            structs: &HashMap<&'b str, &'b StructDef>,
            states: &mut HashMap<&'b str, VisitState>,
            reported: &mut HashSet<&'b str>,
            diagnostics: &mut Vec<ShaderDiagnostic>,
        ) {
            if states.get(name) == Some(&VisitState::Visited) {
                return;
            }
            states.insert(name, VisitState::Visiting);
            if let Some(sdef) = structs.get(name) {
                let mut deps = Vec::new();
                for field in &sdef.fields {
                    collect_referenced_structs(&field.ty, &mut deps);
                }
                for dep in deps {
                    match states.get(dep) {
                        Some(VisitState::Visiting) => {
                            if reported.insert(dep) {
                                diagnostics.push(ShaderDiagnostic::new(
                                    DiagnosticKind::Validation,
                                    format!(
                                        "cyclic struct dependency detected: '{name}' transitively contains '{dep}'"
                                    ),
                                ));
                            }
                        }
                        Some(VisitState::Visited) => {}
                        None => {
                            if structs.contains_key(dep) {
                                dfs(dep, structs, states, reported, diagnostics);
                            }
                        }
                    }
                }
            }
            states.insert(name, VisitState::Visited);
        }

        let mut states: HashMap<&'a str, VisitState> = HashMap::new();
        let mut reported: HashSet<&'a str> = HashSet::new();
        for s in &self.module.structs {
            if !states.contains_key(s.name.as_str()) {
                dfs(
                    s.name.as_str(),
                    &self.structs,
                    &mut states,
                    &mut reported,
                    &mut self.diagnostics,
                );
            }
        }
    }

    fn collect_consts(&mut self) {
        for c in &self.module.consts {
            let inferred = self.check_expr(&c.init, &[], c.span);
            let final_ty = match (&c.ty, inferred) {
                (Some(ann), Some(inf)) => {
                    self.check_type_defined(ann, Some(c.span));
                    if !types_compatible(ann, &inf, is_int_literal(&c.init)) {
                        self.push_err(
                            Some(c.span),
                            format!(
                                "const '{}' type mismatch: expected {ann:?}, got {inf:?}",
                                c.name
                            ),
                        );
                    }
                    ann.clone()
                }
                (Some(ann), None) => {
                    self.check_type_defined(ann, Some(c.span));
                    ann.clone()
                }
                (None, Some(inf)) => inf,
                (None, None) => Type::Scalar(ScalarType::F32),
            };
            if self.consts.insert(c.name.as_str(), final_ty).is_some() {
                self.push_err(
                    Some(c.span),
                    format!("duplicate const declaration '{}'", c.name),
                );
            }
        }
    }

    fn collect_globals(&mut self, bindings: &mut HashMap<ResourceBinding, String>) {
        for g in &self.module.globals {
            self.check_type_defined(&g.ty, Some(g.span));
            let mutable = matches!(
                g.address_space,
                AddressSpace::Storage { read_write: true }
                    | AddressSpace::Private
                    | AddressSpace::Workgroup
            );
            if self
                .globals
                .insert(
                    g.name.as_str(),
                    VarBinding {
                        ty: g.ty.clone(),
                        mutable,
                    },
                )
                .is_some()
            {
                self.push_err(
                    Some(g.span),
                    format!("duplicate global variable '{}'", g.name),
                );
            }

            let needs_binding = matches!(
                g.address_space,
                AddressSpace::Uniform | AddressSpace::Storage { .. } | AddressSpace::Handle
            );
            if needs_binding {
                if let Some(binding) = g.binding {
                    if let Some(prev) = bindings.insert(binding, g.name.clone()) {
                        self.push_err(
                            Some(g.span),
                            format!(
                                "resource binding collision at @group({}) @binding({}) between '{}' and '{}'",
                                binding.group, binding.binding, prev, g.name
                            ),
                        );
                    }
                } else {
                    self.push_err(
                        Some(g.span),
                        format!("resource global '{}' requires @group and @binding", g.name),
                    );
                }
            }
            if g.address_space == AddressSpace::Handle && !g.ty.is_handle() {
                self.push_err(
                    Some(g.span),
                    format!("handle global '{}' must be a texture or sampler", g.name),
                );
            }
            if g.address_space == AddressSpace::Uniform && g.ty.is_runtime_array() {
                self.push_err(
                    Some(g.span),
                    format!(
                        "uniform global '{}' cannot be a runtime-sized array",
                        g.name
                    ),
                );
            }
        }
    }

    fn collect_functions(&mut self, entry_points: &mut HashMap<String, ShaderStage>) {
        for func in &self.module.functions {
            if self.functions.insert(func.name.as_str(), func).is_some() {
                self.push_err(
                    Some(func.span),
                    format!("duplicate function declaration '{}'", func.name),
                );
            }
            if let Some(stage) = func.stage {
                entry_points.insert(func.name.clone(), stage);
            }
        }
    }

    fn check_type_defined(&mut self, ty: &Type, span: Option<SourceSpan>) {
        match ty {
            Type::Struct(name) => {
                if !self.structs.contains_key(name.as_str()) {
                    self.push_err(span, format!("unknown struct type '{name}'"));
                }
            }
            Type::Array { elem, count } => {
                if *count == Some(0) {
                    self.push_err(span, "array length must be greater than zero");
                }
                self.check_type_defined(elem, span);
            }
            Type::Vector { size, .. } if !(2..=4).contains(size) => {
                self.push_err(span, format!("invalid vector width {size}"));
            }
            Type::Matrix { cols, rows, .. }
                if !(2..=4).contains(cols) || !(2..=4).contains(rows) =>
            {
                self.push_err(span, format!("invalid matrix dimensions {cols}x{rows}"));
            }
            _ => {}
        }
    }

    fn validate_function(&mut self, func: &'a Function) {
        self.check_type_defined(&func.return_type, Some(func.span));
        let mut scopes: Vec<HashMap<String, VarBinding>> = vec![HashMap::new()];
        let mut param_names = HashSet::new();

        for p in &func.params {
            self.check_type_defined(&p.ty, Some(func.span));
            if !param_names.insert(p.name.as_str()) {
                self.push_err(
                    Some(func.span),
                    format!(
                        "duplicate parameter '{}' in function '{}'",
                        p.name, func.name
                    ),
                );
            }
            if let Some(scope) = scopes.last_mut() {
                scope.insert(
                    p.name.clone(),
                    VarBinding {
                        ty: p.ty.clone(),
                        mutable: false,
                    },
                );
            }
        }

        if let Some(stage) = func.stage {
            self.validate_entry_point(func, stage);
        }

        self.validate_stmts(&func.body, &mut scopes, func, 0);
        if func.return_type != Type::Void && !statements_guarantee_value_return(&func.body) {
            self.push_err(
                Some(func.span),
                format!(
                    "non-void function '{}' does not return a value on all control-flow paths",
                    func.name
                ),
            );
        }
    }

    fn validate_entry_point(&mut self, func: &Function, stage: ShaderStage) {
        let mut in_locs = HashSet::new();
        for p in &func.params {
            self.validate_io_param(&p.ty, p.binding, stage, true, &mut in_locs, func.span);
        }

        let mut out_locs = HashSet::new();
        let mut has_position_out = false;
        match stage {
            ShaderStage::Compute => {
                if func.return_type != Type::Void {
                    self.push_err(
                        Some(func.span),
                        format!("compute entry point '{}' must return void", func.name),
                    );
                }
                match func.workgroup_size {
                    None => self.push_err(
                        Some(func.span),
                        format!(
                            "compute entry point '{}' requires @workgroup_size",
                            func.name
                        ),
                    ),
                    Some([x, y, z]) => {
                        let total = x.saturating_mul(y).saturating_mul(z);
                        if x == 0
                            || y == 0
                            || z == 0
                            || x > MAX_WORKGROUP_X
                            || y > MAX_WORKGROUP_Y
                            || z > MAX_WORKGROUP_Z
                            || total > MAX_WORKGROUP_INVOCATIONS
                        {
                            self.push_err(
                                Some(func.span),
                                format!(
                                    "compute workgroup_size({x}, {y}, {z}) exceeds valid bounds"
                                ),
                            );
                        }
                    }
                }
            }
            ShaderStage::Vertex => {
                if let Type::Struct(sname) = &func.return_type {
                    if let Some(sdef) = self.structs.get(sname.as_str()).copied() {
                        for field in &sdef.fields {
                            if matches!(field.binding, Some(IoBinding::Builtin(Builtin::Position)))
                            {
                                has_position_out = true;
                            }
                            self.validate_io_param(
                                &field.ty,
                                field.binding,
                                stage,
                                false,
                                &mut out_locs,
                                func.span,
                            );
                        }
                    }
                } else {
                    if matches!(
                        func.return_binding,
                        Some(IoBinding::Builtin(Builtin::Position))
                    ) {
                        has_position_out = true;
                    }
                    self.validate_io_param(
                        &func.return_type,
                        func.return_binding,
                        stage,
                        false,
                        &mut out_locs,
                        func.span,
                    );
                }
                if !has_position_out {
                    self.push_err(
                        Some(func.span),
                        format!(
                            "vertex entry point '{}' must output @builtin(position)",
                            func.name
                        ),
                    );
                }
            }
            ShaderStage::Fragment => {
                if func.return_type != Type::Void {
                    self.validate_io_param(
                        &func.return_type,
                        func.return_binding,
                        stage,
                        false,
                        &mut out_locs,
                        func.span,
                    );
                }
            }
        }
    }

    fn validate_io_param(
        &mut self,
        ty: &Type,
        binding: Option<IoBinding>,
        stage: ShaderStage,
        is_input: bool,
        seen_locs: &mut HashSet<u32>,
        span: SourceSpan,
    ) {
        if let Type::Struct(sname) = ty
            && binding.is_none()
        {
            if let Some(sdef) = self.structs.get(sname.as_str()).copied() {
                for f in &sdef.fields {
                    self.validate_io_param(&f.ty, f.binding, stage, is_input, seen_locs, span);
                }
            }
            return;
        }
        match binding {
            Some(IoBinding::Location { index, .. }) => {
                if stage == ShaderStage::Compute {
                    self.push_err(
                        Some(span),
                        "compute entry points cannot use @location bindings",
                    );
                }
                if !seen_locs.insert(index) {
                    self.push_err(
                        Some(span),
                        format!("duplicate @location({index}) binding in entry point"),
                    );
                }
            }
            Some(IoBinding::Builtin(builtin)) => {
                if *ty != builtin.expected_type() {
                    self.push_err(
                        Some(span),
                        format!(
                            "builtin {:?} expects type {:?}, got {:?}",
                            builtin,
                            builtin.expected_type(),
                            ty
                        ),
                    );
                }
                let allowed = matches!(
                    (stage, is_input, builtin),
                    (
                        ShaderStage::Vertex,
                        true,
                        Builtin::VertexIndex | Builtin::InstanceIndex,
                    ) | (ShaderStage::Vertex, false, Builtin::Position)
                        | (
                            ShaderStage::Fragment,
                            true,
                            Builtin::Position | Builtin::FrontFacing
                        )
                        | (ShaderStage::Fragment, false, Builtin::FragDepth)
                        | (
                            ShaderStage::Compute,
                            true,
                            Builtin::GlobalInvocationId
                                | Builtin::LocalInvocationId
                                | Builtin::WorkgroupId
                                | Builtin::NumWorkgroups
                                | Builtin::LocalInvocationIndex,
                        )
                );
                if !allowed {
                    self.push_err(
                        Some(span),
                        format!(
                            "builtin {:?} is not valid for stage {:?} ({})",
                            builtin,
                            stage,
                            if is_input { "input" } else { "output" }
                        ),
                    );
                }
            }
            None => {
                self.push_err(
                    Some(span),
                    format!("entry-point I/O of type {ty:?} is missing @location or @builtin"),
                );
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn validate_stmts(
        &mut self,
        stmts: &[Stmt],
        scopes: &mut Vec<HashMap<String, VarBinding>>,
        func: &Function,
        loop_depth: usize,
    ) {
        for stmt in stmts {
            match stmt {
                Stmt::Let {
                    name,
                    ty,
                    init,
                    span,
                } => {
                    let inf = self.check_expr(init, scopes, *span);
                    let resolved = self.resolve_decl_type(ty.as_ref(), inf, init, *span);
                    if let Some(scope) = scopes.last_mut() {
                        scope.insert(
                            name.clone(),
                            VarBinding {
                                ty: resolved,
                                mutable: false,
                            },
                        );
                    }
                }
                Stmt::Var {
                    name,
                    ty,
                    init,
                    span,
                } => {
                    let inf = init
                        .as_ref()
                        .and_then(|e| self.check_expr(e, scopes, *span));
                    let resolved = match (ty.as_ref(), inf, init.as_ref()) {
                        (Some(ann), Some(inf_ty), Some(init_e)) => {
                            self.check_type_defined(ann, Some(*span));
                            if !types_compatible(ann, &inf_ty, is_int_literal(init_e)) {
                                self.push_err(
                                    Some(*span),
                                    format!(
                                        "var '{name}' type mismatch: expected {ann:?}, got {inf_ty:?}"
                                    ),
                                );
                            }
                            ann.clone()
                        }
                        (Some(ann), _, _) => {
                            self.check_type_defined(ann, Some(*span));
                            ann.clone()
                        }
                        (None, Some(inf_ty), _) => inf_ty,
                        (None, None, _) => {
                            self.push_err(
                                Some(*span),
                                format!("var '{name}' requires either a type or an initializer"),
                            );
                            Type::Scalar(ScalarType::F32)
                        }
                    };
                    if let Some(scope) = scopes.last_mut() {
                        scope.insert(
                            name.clone(),
                            VarBinding {
                                ty: resolved,
                                mutable: true,
                            },
                        );
                    }
                }
                Stmt::Assign {
                    target,
                    value,
                    span,
                    ..
                } => {
                    let target_ty = self.check_expr(target, scopes, *span);
                    let val_ty = self.check_expr(value, scopes, *span);
                    if !self.is_assignable(target, scopes) {
                        self.push_err(
                            Some(*span),
                            "cannot assign to immutable binding or read-only storage",
                        );
                    }
                    if let (Some(t), Some(v)) = (target_ty, val_ty)
                        && !types_compatible(&t, &v, is_int_literal(value))
                    {
                        self.push_err(
                            Some(*span),
                            format!("assignment type mismatch: target {t:?}, value {v:?}"),
                        );
                    }
                }
                Stmt::Expr { expr, span } => {
                    let _ = self.check_expr(expr, scopes, *span);
                }
                Stmt::If {
                    cond,
                    then_block,
                    else_block,
                    span,
                } => {
                    if let Some(cty) = self.check_expr(cond, scopes, *span)
                        && cty != Type::Scalar(ScalarType::Bool)
                    {
                        self.push_err(
                            Some(*span),
                            format!("if condition must be bool, got {cty:?}"),
                        );
                    }
                    scopes.push(HashMap::new());
                    self.validate_stmts(then_block, scopes, func, loop_depth);
                    scopes.pop();
                    scopes.push(HashMap::new());
                    self.validate_stmts(else_block, scopes, func, loop_depth);
                    scopes.pop();
                }
                Stmt::For {
                    init,
                    cond,
                    update,
                    body,
                    span,
                } => {
                    scopes.push(HashMap::new());
                    if let Some(i) = init {
                        self.validate_stmts(std::slice::from_ref(i), scopes, func, loop_depth);
                    }
                    if let Some(c) = cond
                        && let Some(cty) = self.check_expr(c, scopes, *span)
                        && cty != Type::Scalar(ScalarType::Bool)
                    {
                        self.push_err(
                            Some(*span),
                            format!("for condition must be bool, got {cty:?}"),
                        );
                    }
                    if let Some(u) = update {
                        self.validate_stmts(std::slice::from_ref(u), scopes, func, loop_depth + 1);
                    }
                    self.validate_stmts(body, scopes, func, loop_depth + 1);
                    scopes.pop();
                }
                Stmt::While { cond, body, span } => {
                    if let Some(cty) = self.check_expr(cond, scopes, *span)
                        && cty != Type::Scalar(ScalarType::Bool)
                    {
                        self.push_err(
                            Some(*span),
                            format!("while condition must be bool, got {cty:?}"),
                        );
                    }
                    scopes.push(HashMap::new());
                    self.validate_stmts(body, scopes, func, loop_depth + 1);
                    scopes.pop();
                }
                Stmt::Loop { body, .. } => {
                    scopes.push(HashMap::new());
                    self.validate_stmts(body, scopes, func, loop_depth + 1);
                    scopes.pop();
                }
                Stmt::Break(span) | Stmt::Continue(span) => {
                    if loop_depth == 0 {
                        self.push_err(Some(*span), "break/continue used outside of a loop");
                    }
                }
                Stmt::Discard(span) => {
                    if func.stage != Some(ShaderStage::Fragment) {
                        self.push_err(Some(*span), "discard is only valid inside fragment shaders");
                    }
                }
                Stmt::Return { value, span } => match (&func.return_type, value) {
                    (Type::Void, Some(_)) => {
                        self.push_err(Some(*span), "void function cannot return a value");
                    }
                    (Type::Void, None) => {}
                    (expected, None) => {
                        self.push_err(
                            Some(*span),
                            format!("function '{}' must return {expected:?}", func.name),
                        );
                    }
                    (expected, Some(expr)) => {
                        if let Some(actual) = self.check_expr(expr, scopes, *span)
                            && !types_compatible(expected, &actual, is_int_literal(expr))
                        {
                            self.push_err(
                                Some(*span),
                                format!(
                                    "return type mismatch in '{}': expected {expected:?}, got {actual:?}",
                                    func.name
                                ),
                            );
                        }
                    }
                },
            }
        }
    }

    fn resolve_decl_type(
        &mut self,
        ann: Option<&Type>,
        inf: Option<Type>,
        init: &Expr,
        span: SourceSpan,
    ) -> Type {
        match (ann, inf) {
            (Some(a), Some(i)) => {
                self.check_type_defined(a, Some(span));
                if !types_compatible(a, &i, is_int_literal(init)) {
                    self.push_err(
                        Some(span),
                        format!("binding type mismatch: expected {a:?}, got {i:?}"),
                    );
                }
                a.clone()
            }
            (Some(a), None) => {
                self.check_type_defined(a, Some(span));
                a.clone()
            }
            (None, Some(i)) => i,
            (None, None) => Type::Scalar(ScalarType::F32),
        }
    }

    fn lookup_var<'b>(
        &'b self,
        name: &str,
        scopes: &'b [HashMap<String, VarBinding>],
    ) -> Option<&'b VarBinding> {
        for scope in scopes.iter().rev() {
            if let Some(v) = scope.get(name) {
                return Some(v);
            }
        }
        self.globals.get(name)
    }

    fn is_assignable(&self, target: &Expr, scopes: &[HashMap<String, VarBinding>]) -> bool {
        match target {
            Expr::Ident(name) => self.lookup_var(name, scopes).is_some_and(|v| v.mutable),
            Expr::Member { base, .. } | Expr::Index { base, .. } => {
                self.is_assignable(base, scopes)
            }
            _ => false,
        }
    }

    fn check_expr(
        &mut self,
        expr: &Expr,
        scopes: &[HashMap<String, VarBinding>],
        span: SourceSpan,
    ) -> Option<Type> {
        match expr {
            Expr::BoolLit(_) => Some(Type::Scalar(ScalarType::Bool)),
            Expr::IntLit(_) => Some(Type::Scalar(ScalarType::I32)),
            Expr::UintLit(_) => Some(Type::Scalar(ScalarType::U32)),
            Expr::FloatLit(_) => Some(Type::Scalar(ScalarType::F32)),
            Expr::Ident(name) => {
                if let Some(v) = self.lookup_var(name, scopes) {
                    return Some(v.ty.clone());
                }
                if let Some(c) = self.consts.get(name.as_str()) {
                    return Some(c.clone());
                }
                self.push_err(Some(span), format!("undeclared identifier '{name}'"));
                None
            }
            Expr::Unary { op, expr: inner } => {
                let inner_ty = self.check_expr(inner, scopes, span)?;
                match op {
                    UnaryOp::Neg => {
                        if inner_ty.scalar().is_none_or(|s| !s.is_numeric()) {
                            self.push_err(
                                Some(span),
                                format!("unary '-' requires numeric operand, got {inner_ty:?}"),
                            );
                        }
                        if inner_ty.scalar() == Some(ScalarType::U32) {
                            self.push_err(
                                Some(span),
                                format!("unary '-' is not defined for unsigned integer operand {inner_ty:?}"),
                            );
                        }
                        Some(inner_ty)
                    }
                    UnaryOp::Not => {
                        if inner_ty.scalar() != Some(ScalarType::Bool) {
                            self.push_err(
                                Some(span),
                                format!("unary '!' requires bool operand, got {inner_ty:?}"),
                            );
                        }
                        Some(inner_ty)
                    }
                    UnaryOp::BitNot => {
                        if inner_ty.scalar().is_none_or(|s| !s.is_integer()) {
                            self.push_err(
                                Some(span),
                                format!("unary '~' requires integer operand, got {inner_ty:?}"),
                            );
                        }
                        Some(inner_ty)
                    }
                }
            }
            Expr::Binary { op, lhs, rhs } => {
                let lt = self.check_expr(lhs, scopes, span)?;
                let rt = self.check_expr(rhs, scopes, span)?;
                self.check_binary_op(
                    *op,
                    &lt,
                    &rt,
                    is_int_literal(lhs),
                    is_int_literal(rhs),
                    span,
                )
            }
            Expr::Member { base, field } => {
                let bty = self.check_expr(base, scopes, span)?;
                self.check_member(&bty, field, span)
            }
            Expr::Index { base, index } => {
                let bty = self.check_expr(base, scopes, span)?;
                if let Some(ity) = self.check_expr(index, scopes, span)
                    && ity.scalar().is_none_or(|s| !s.is_integer())
                {
                    self.push_err(Some(span), format!("index must be integer, got {ity:?}"));
                }
                match bty {
                    Type::Array { elem, .. } => Some(*elem),
                    Type::Vector { scalar, .. } => Some(Type::Scalar(scalar)),
                    Type::Matrix { rows, scalar, .. } => Some(Type::Vector { size: rows, scalar }),
                    other => {
                        self.push_err(Some(span), format!("cannot index type {other:?}"));
                        None
                    }
                }
            }
            Expr::TypeConstruct { ty, args } => {
                self.check_type_defined(ty, Some(span));
                let mut arg_types = Vec::with_capacity(args.len());
                for arg in args {
                    arg_types.push(self.check_expr(arg, scopes, span));
                }
                self.check_type_constructor(ty, args, &arg_types, span);
                Some(ty.clone())
            }
            Expr::Call { callee, args } => self.check_call(callee, args, scopes, span),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn check_binary_op(
        &mut self,
        op: crate::ir::BinaryOp,
        lt: &Type,
        rt: &Type,
        l_int_lit: bool,
        r_int_lit: bool,
        span: SourceSpan,
    ) -> Option<Type> {
        use crate::ir::BinaryOp;
        match op {
            BinaryOp::And | BinaryOp::Or => {
                if *lt != Type::Scalar(ScalarType::Bool) || *rt != Type::Scalar(ScalarType::Bool) {
                    self.push_err(
                        Some(span),
                        format!("logical op {op:?} requires bool operands, got {lt:?} and {rt:?}"),
                    );
                }
                Some(Type::Scalar(ScalarType::Bool))
            }
            BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge => {
                if !types_compatible(lt, rt, r_int_lit) && !types_compatible(rt, lt, l_int_lit) {
                    self.push_err(
                        Some(span),
                        format!("incompatible comparison operands {lt:?} and {rt:?}"),
                    );
                }
                match lt {
                    Type::Vector { size, .. } => Some(Type::Vector {
                        size: *size,
                        scalar: ScalarType::Bool,
                    }),
                    _ => Some(Type::Scalar(ScalarType::Bool)),
                }
            }
            BinaryOp::BitAnd
            | BinaryOp::BitOr
            | BinaryOp::BitXor
            | BinaryOp::Shl
            | BinaryOp::Shr => {
                if lt.scalar().is_none_or(|s| !s.is_integer())
                    || rt.scalar().is_none_or(|s| !s.is_integer())
                {
                    self.push_err(
                        Some(span),
                        format!(
                            "bitwise op {op:?} requires integer operands, got {lt:?} and {rt:?}"
                        ),
                    );
                }
                Some(if l_int_lit && !r_int_lit {
                    rt.clone()
                } else {
                    lt.clone()
                })
            }
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => {
                if lt.scalar().is_none_or(|s| !s.is_numeric())
                    || rt.scalar().is_none_or(|s| !s.is_numeric())
                {
                    self.push_err(
                        Some(span),
                        format!(
                            "arithmetic op {op:?} requires numeric operands, got {lt:?} and {rt:?}"
                        ),
                    );
                    return None;
                }
                // Matrix * Vector or Vector * Matrix or Matrix * Matrix
                if op == BinaryOp::Mul {
                    match (lt, rt) {
                        (
                            Type::Matrix { cols, rows, scalar },
                            Type::Vector {
                                size,
                                scalar: vscalar,
                            },
                        ) if cols == size && scalar == vscalar => {
                            return Some(Type::Vector {
                                size: *rows,
                                scalar: *scalar,
                            });
                        }
                        (
                            Type::Matrix {
                                cols: c1,
                                rows: r1,
                                scalar: s1,
                            },
                            Type::Matrix {
                                cols: c2,
                                rows: r2,
                                scalar: s2,
                            },
                        ) if c1 == r2 && s1 == s2 => {
                            return Some(Type::Matrix {
                                cols: *c2,
                                rows: *r1,
                                scalar: *s1,
                            });
                        }
                        _ => {}
                    }
                }
                // Vector op Scalar or Scalar op Vector
                match (lt, rt) {
                    (Type::Vector { size, scalar }, Type::Scalar(rs))
                        if *scalar == *rs || (r_int_lit && scalar.is_integer()) =>
                    {
                        Some(Type::Vector {
                            size: *size,
                            scalar: *scalar,
                        })
                    }
                    (Type::Scalar(ls), Type::Vector { size, scalar })
                        if *ls == *scalar || (l_int_lit && scalar.is_integer()) =>
                    {
                        Some(Type::Vector {
                            size: *size,
                            scalar: *scalar,
                        })
                    }
                    _ if types_compatible(lt, rt, r_int_lit) => Some(lt.clone()),
                    _ if types_compatible(rt, lt, l_int_lit) => Some(rt.clone()),
                    _ => {
                        self.push_err(
                            Some(span),
                            format!("incompatible arithmetic operands {lt:?} and {rt:?}"),
                        );
                        None
                    }
                }
            }
        }
    }

    fn check_member(&mut self, base_ty: &Type, field: &str, span: SourceSpan) -> Option<Type> {
        match base_ty {
            Type::Struct(name) => {
                let sdef = self.structs.get(name.as_str())?;
                if let Some(f) = sdef.fields.iter().find(|f| f.name == field) {
                    return Some(f.ty.clone());
                }
                self.push_err(
                    Some(span),
                    format!("struct '{name}' has no field '{field}'"),
                );
                None
            }
            Type::Vector { size, scalar } => {
                let len = field.len();
                if len == 0 || len > 4 {
                    self.push_err(Some(span), format!("invalid vector swizzle '.{field}'"));
                    return None;
                }
                let xyzw = field
                    .bytes()
                    .all(|b| matches!(b, b'x' | b'y' | b'z' | b'w'));
                let rgba = field
                    .bytes()
                    .all(|b| matches!(b, b'r' | b'g' | b'b' | b'a'));
                if !xyzw && !rgba {
                    self.push_err(Some(span), format!("invalid vector swizzle '.{field}'"));
                    return None;
                }
                for b in field.bytes() {
                    let comp = match b {
                        b'x' | b'r' => 0,
                        b'y' | b'g' => 1,
                        b'z' | b'b' => 2,
                        _ => 3,
                    };
                    if comp >= *size {
                        self.push_err(
                            Some(span),
                            format!("swizzle '.{field}' out of range for vec{size}"),
                        );
                        return None;
                    }
                }
                if len == 1 {
                    Some(Type::Scalar(*scalar))
                } else {
                    Some(Type::Vector {
                        size: u8::try_from(len).unwrap_or(4),
                        scalar: *scalar,
                    })
                }
            }
            other => {
                self.push_err(
                    Some(span),
                    format!("cannot access member '.{field}' on type {other:?}"),
                );
                None
            }
        }
    }

    fn check_call(
        &mut self,
        callee: &str,
        args: &[Expr],
        scopes: &[HashMap<String, VarBinding>],
        span: SourceSpan,
    ) -> Option<Type> {
        let mut arg_types = Vec::with_capacity(args.len());
        for arg in args {
            arg_types.push(self.check_expr(arg, scopes, span));
        }

        // Struct constructor call (WGSL `MyStruct(f0, f1)`).
        if let Some(sdef) = self.structs.get(callee).copied() {
            if !args.is_empty() && args.len() != sdef.fields.len() {
                self.push_err(
                    Some(span),
                    format!(
                        "struct '{}' constructor expects {} args, got {}",
                        callee,
                        sdef.fields.len(),
                        args.len()
                    ),
                );
            }
            if args.len() == sdef.fields.len() {
                for ((field, actual), arg) in sdef.fields.iter().zip(&arg_types).zip(args) {
                    if let Some(actual) = actual
                        && !types_compatible(&field.ty, actual, is_int_literal(arg))
                    {
                        self.push_err(
                            Some(span),
                            format!(
                                "struct '{}' field '{}' expects {:?}, got {actual:?}",
                                callee, field.name, field.ty
                            ),
                        );
                    }
                }
            }
            return Some(Type::Struct(callee.to_owned()));
        }

        // User-defined function call.
        if let Some(func) = self.functions.get(callee).copied() {
            if func.stage.is_some() {
                self.push_err(
                    Some(span),
                    format!("entry-point function '{callee}' cannot be called"),
                );
            }
            if args.len() != func.params.len() {
                self.push_err(
                    Some(span),
                    format!(
                        "function '{}' expects {} args, got {}",
                        callee,
                        func.params.len(),
                        args.len()
                    ),
                );
            }
            for ((param, actual), arg) in func.params.iter().zip(&arg_types).zip(args) {
                if let Some(actual) = actual
                    && !types_compatible(&param.ty, actual, is_int_literal(arg))
                {
                    self.push_err(
                        Some(span),
                        format!(
                            "function '{}' parameter '{}' expects {:?}, got {actual:?}",
                            callee, param.name, param.ty
                        ),
                    );
                }
            }
            return Some(func.return_type.clone());
        }

        // Built-in functions.
        self.check_builtin_call(callee, &arg_types, span)
    }

    #[allow(clippy::too_many_lines)]
    fn check_type_constructor(
        &mut self,
        ty: &Type,
        args: &[Expr],
        arg_types: &[Option<Type>],
        span: SourceSpan,
    ) {
        match ty {
            Type::Scalar(target) => {
                if args.len() != 1 {
                    self.push_err(
                        Some(span),
                        format!(
                            "scalar constructor {ty:?} expects exactly 1 argument, got {}",
                            args.len()
                        ),
                    );
                    return;
                }
                if let Some(Some(actual)) = arg_types.first() {
                    let valid = match (target, actual) {
                        (ScalarType::Bool, Type::Scalar(ScalarType::Bool)) => true,
                        (target, Type::Scalar(source))
                            if target.is_numeric() && source.is_numeric() =>
                        {
                            true
                        }
                        _ => false,
                    };
                    if !valid {
                        self.push_err(
                            Some(span),
                            format!("cannot construct {ty:?} from {actual:?}"),
                        );
                    }
                }
            }
            Type::Vector { size, scalar } => {
                if args.is_empty() {
                    return;
                }
                let mut components = 0_u32;
                for (actual, arg) in arg_types.iter().zip(args) {
                    let Some(actual) = actual else { continue };
                    match actual {
                        Type::Scalar(source) => {
                            if !constructor_scalar_compatible(*scalar, *source) {
                                self.push_err(
                                    Some(span),
                                    format!(
                                        "vector constructor {ty:?} cannot use scalar component {actual:?}"
                                    ),
                                );
                            }
                            components += 1;
                        }
                        Type::Vector {
                            size: source_size,
                            scalar: source,
                        } => {
                            if !constructor_scalar_compatible(*scalar, *source) {
                                self.push_err(
                                    Some(span),
                                    format!(
                                        "vector constructor {ty:?} cannot use vector component {actual:?}"
                                    ),
                                );
                            }
                            components += u32::from(*source_size);
                        }
                        _ => {
                            self.push_err(
                                Some(span),
                                format!("vector constructor {ty:?} cannot use {actual:?}"),
                            );
                        }
                    }
                    if is_int_literal(arg) && scalar.is_numeric() {
                        // Integer literals in WGSL are abstract before concretization and may be
                        // used as exact components of an explicitly typed constructor.
                    }
                }
                let exact_scalar_splat =
                    args.len() == 1 && matches!(arg_types.first(), Some(Some(Type::Scalar(_))));
                if components != u32::from(*size) && !exact_scalar_splat {
                    self.push_err(
                        Some(span),
                        format!(
                            "vector constructor {ty:?} needs exactly {} components or one scalar splat, got {components}",
                            u32::from(*size)
                        ),
                    );
                }
            }
            Type::Matrix { cols, rows, scalar } => {
                if args.is_empty() {
                    return;
                }
                let mut components = 0_u32;
                for actual in arg_types.iter().flatten() {
                    match actual {
                        Type::Scalar(source) => {
                            if !constructor_scalar_compatible(*scalar, *source) {
                                self.push_err(
                                    Some(span),
                                    format!("matrix constructor {ty:?} cannot use {actual:?}"),
                                );
                            }
                            components += 1;
                        }
                        Type::Vector {
                            size,
                            scalar: source,
                        } => {
                            if size != rows || !constructor_scalar_compatible(*scalar, *source) {
                                self.push_err(
                                    Some(span),
                                    format!(
                                        "matrix constructor {ty:?} columns must be vec{rows} of {scalar:?}, got {actual:?}"
                                    ),
                                );
                            }
                            components += u32::from(*size);
                        }
                        _ => self.push_err(
                            Some(span),
                            format!("matrix constructor {ty:?} cannot use {actual:?}"),
                        ),
                    }
                }
                let expected = u32::from(*cols) * u32::from(*rows);
                if components != expected {
                    self.push_err(
                        Some(span),
                        format!(
                            "matrix constructor {ty:?} needs exactly {expected} components, got {components}"
                        ),
                    );
                }
            }
            Type::Array { elem, count } => {
                if args.is_empty() {
                    return;
                }
                if let Some(count) = count
                    && args.len() != usize::try_from(*count).unwrap_or(usize::MAX)
                {
                    self.push_err(
                        Some(span),
                        format!(
                            "array constructor expects {count} elements, got {}",
                            args.len()
                        ),
                    );
                }
                for (actual, arg) in arg_types.iter().zip(args) {
                    if let Some(actual) = actual
                        && !types_compatible(elem, actual, is_int_literal(arg))
                    {
                        self.push_err(
                            Some(span),
                            format!("array constructor element expects {elem:?}, got {actual:?}"),
                        );
                    }
                }
            }
            Type::Struct(_) => self.push_err(
                Some(span),
                "struct values must be constructed through their struct constructor call",
            ),
            Type::Void | Type::Texture2d(_) | Type::Sampler => self.push_err(
                Some(span),
                format!("type {ty:?} does not have a value constructor"),
            ),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn check_builtin_call(
        &mut self,
        callee: &str,
        arg_types: &[Option<Type>],
        span: SourceSpan,
    ) -> Option<Type> {
        let first_ty = arg_types.first().and_then(Option::as_ref);
        let require_arity = |validator: &mut Self, expected: usize| {
            let matches = arg_types.len() == expected;
            if !matches {
                validator.push_err(
                    Some(span),
                    format!(
                        "builtin '{callee}' expects {expected} arguments, got {}",
                        arg_types.len()
                    ),
                );
            }
            matches
        };
        let same_shapes = |validator: &mut Self, upto: usize| {
            let Some(first) = first_ty.cloned() else {
                return false;
            };
            let mut valid = true;
            for actual in arg_types.iter().take(upto).skip(1).flatten() {
                if *actual != first {
                    validator.push_err(
                        Some(span),
                        format!(
                            "builtin '{callee}' requires matching operand shapes/types, got {first:?} and {actual:?}"
                        ),
                    );
                    valid = false;
                }
            }
            valid
        };

        match callee {
            "abs" | "sign" => {
                require_arity(self, 1);
                if let Some(ty) = first_ty
                    && ty.scalar().is_none_or(|scalar| !scalar.is_numeric())
                {
                    self.push_err(
                        Some(span),
                        format!("builtin '{callee}' requires numeric scalar/vector, got {ty:?}"),
                    );
                }
                first_ty.cloned()
            }
            "sqrt" | "sin" | "cos" | "tan" | "atan" | "floor" | "ceil" | "round" | "fract"
            | "exp" | "log" => {
                require_arity(self, 1);
                if let Some(ty) = first_ty
                    && ty.scalar() != Some(ScalarType::F32)
                {
                    self.push_err(
                        Some(span),
                        format!("builtin '{callee}' requires floating scalar/vector, got {ty:?}"),
                    );
                }
                first_ty.cloned()
            }
            "normalize" => {
                require_arity(self, 1);
                match first_ty {
                    Some(Type::Vector {
                        scalar: ScalarType::F32,
                        ..
                    }) => first_ty.cloned(),
                    Some(ty) => {
                        self.push_err(
                            Some(span),
                            format!("builtin 'normalize' requires float vector, got {ty:?}"),
                        );
                        first_ty.cloned()
                    }
                    None => None,
                }
            }
            "min" | "max" => {
                require_arity(self, 2);
                same_shapes(self, 2);
                if let Some(ty) = first_ty
                    && ty.scalar().is_none_or(|scalar| !scalar.is_numeric())
                {
                    self.push_err(
                        Some(span),
                        format!("builtin '{callee}' requires numeric operands, got {ty:?}"),
                    );
                }
                first_ty.cloned()
            }
            "pow" | "atan2" | "step" => {
                require_arity(self, 2);
                same_shapes(self, 2);
                if let Some(ty) = first_ty
                    && ty.scalar() != Some(ScalarType::F32)
                {
                    self.push_err(
                        Some(span),
                        format!("builtin '{callee}' requires floating operands, got {ty:?}"),
                    );
                }
                first_ty.cloned()
            }
            "reflect" => {
                require_arity(self, 2);
                same_shapes(self, 2);
                if !matches!(
                    first_ty,
                    Some(Type::Vector {
                        scalar: ScalarType::F32,
                        ..
                    })
                ) {
                    self.push_err(
                        Some(span),
                        format!(
                            "builtin 'reflect' requires matching float vectors, got {first_ty:?}"
                        ),
                    );
                }
                first_ty.cloned()
            }
            "cross" => {
                require_arity(self, 2);
                same_shapes(self, 2);
                if !matches!(
                    first_ty,
                    Some(Type::Vector {
                        size: 3,
                        scalar: ScalarType::F32,
                    })
                ) {
                    self.push_err(
                        Some(span),
                        format!(
                            "builtin 'cross' requires two vec3<f32> operands, got {first_ty:?}"
                        ),
                    );
                }
                first_ty.cloned()
            }
            "clamp" => {
                require_arity(self, 3);
                same_shapes(self, 3);
                if let Some(ty) = first_ty
                    && ty.scalar().is_none_or(|scalar| !scalar.is_numeric())
                {
                    self.push_err(
                        Some(span),
                        format!("builtin 'clamp' requires numeric operands, got {ty:?}"),
                    );
                }
                first_ty.cloned()
            }
            "fma" | "smoothstep" => {
                require_arity(self, 3);
                same_shapes(self, 3);
                if let Some(ty) = first_ty
                    && ty.scalar() != Some(ScalarType::F32)
                {
                    self.push_err(
                        Some(span),
                        format!("builtin '{callee}' requires floating operands, got {ty:?}"),
                    );
                }
                first_ty.cloned()
            }
            "mix" => {
                require_arity(self, 3);
                same_shapes(self, 2);
                if let Some(ty) = first_ty
                    && ty.scalar() != Some(ScalarType::F32)
                {
                    self.push_err(
                        Some(span),
                        format!("builtin 'mix' requires floating operands, got {ty:?}"),
                    );
                }
                if let (Some(first), Some(Some(third))) = (first_ty, arg_types.get(2)) {
                    let valid = *third == *first
                        || matches!(
                            (&first, third),
                            (Type::Vector { .. }, Type::Scalar(ScalarType::F32))
                        );
                    if !valid {
                        self.push_err(
                            Some(span),
                            format!("builtin 'mix' interpolation operand must be f32 or match {first:?}, got {third:?}"),
                        );
                    }
                }
                first_ty.cloned()
            }
            "select" => {
                require_arity(self, 3);
                same_shapes(self, 2);
                if let (Some(first), Some(Some(cond_ty))) = (first_ty, arg_types.get(2)) {
                    let valid = match (&first, cond_ty) {
                        (Type::Scalar(_), Type::Scalar(ScalarType::Bool)) => true,
                        (
                            Type::Vector { size, .. },
                            Type::Vector {
                                size: cond_size,
                                scalar: ScalarType::Bool,
                            },
                        ) if size == cond_size => true,
                        _ => false,
                    };
                    if !valid {
                        self.push_err(
                            Some(span),
                            format!("select condition must be bool-shaped like {first:?}, got {cond_ty:?}"),
                        );
                    }
                }
                first_ty.cloned()
            }
            "dot" | "distance" => {
                require_arity(self, 2);
                same_shapes(self, 2);
                if !matches!(
                    first_ty,
                    Some(Type::Vector {
                        scalar: ScalarType::F32,
                        ..
                    })
                ) {
                    self.push_err(
                        Some(span),
                        format!(
                            "builtin '{callee}' requires matching float vectors, got {first_ty:?}"
                        ),
                    );
                }
                Some(Type::Scalar(ScalarType::F32))
            }
            "length" => {
                require_arity(self, 1);
                if !matches!(
                    first_ty,
                    Some(
                        Type::Scalar(ScalarType::F32)
                            | Type::Vector {
                                scalar: ScalarType::F32,
                                ..
                            }
                    )
                ) {
                    self.push_err(
                        Some(span),
                        format!("builtin 'length' requires float scalar/vector, got {first_ty:?}"),
                    );
                }
                Some(Type::Scalar(ScalarType::F32))
            }
            "textureSample" => {
                require_arity(self, 3);
                let valid_texture = matches!(first_ty, Some(Type::Texture2d(ScalarType::F32)));
                let valid_sampler = matches!(arg_types.get(1), Some(Some(Type::Sampler)));
                let valid_coords = matches!(
                    arg_types.get(2),
                    Some(Some(Type::Vector {
                        size: 2,
                        scalar: ScalarType::F32,
                    }))
                );
                if !valid_texture || !valid_sampler || !valid_coords {
                    self.push_err(
                        Some(span),
                        "textureSample requires (texture_2d<f32>, sampler, vec2<f32>)",
                    );
                }
                Some(Type::vec_f32(4))
            }
            "textureLoad" => {
                require_arity(self, 3);
                let valid_texture = matches!(first_ty, Some(Type::Texture2d(ScalarType::F32)));
                let valid_coords = matches!(
                    arg_types.get(1),
                    Some(Some(Type::Vector {
                        size: 2,
                        scalar: ScalarType::I32 | ScalarType::U32,
                    }))
                );
                let valid_lod = matches!(
                    arg_types.get(2),
                    Some(Some(Type::Scalar(ScalarType::I32 | ScalarType::U32)))
                );
                if !valid_texture || !valid_coords || !valid_lod {
                    self.push_err(
                        Some(span),
                        "textureLoad requires (texture_2d<f32>, vec2<integer>, integer lod)",
                    );
                }
                Some(Type::vec_f32(4))
            }
            "textureDimensions" => {
                if !matches!(first_ty, Some(Type::Texture2d(_)))
                    || !(1..=2).contains(&arg_types.len())
                {
                    self.push_err(
                        Some(span),
                        "textureDimensions requires a texture and optional integer LOD",
                    );
                }
                if arg_types.len() == 2
                    && !matches!(
                        arg_types.get(1),
                        Some(Some(Type::Scalar(ScalarType::I32 | ScalarType::U32)))
                    )
                {
                    self.push_err(
                        Some(span),
                        "textureDimensions LOD must be an integer scalar",
                    );
                }
                Some(Type::vec_u32(2))
            }
            "arrayLength" => {
                require_arity(self, 1);
                if !matches!(first_ty, Some(Type::Array { count: None, .. })) {
                    self.push_err(
                        Some(span),
                        format!(
                            "arrayLength requires runtime-sized array reference, got {first_ty:?}"
                        ),
                    );
                }
                Some(Type::Scalar(ScalarType::U32))
            }
            _ => {
                self.push_err(Some(span), format!("unknown function '{callee}'"));
                None
            }
        }
    }
}

const fn is_int_literal(expr: &Expr) -> bool {
    matches!(expr, Expr::IntLit(_))
}

fn statement_guarantees_value_return(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Return { value, .. } => value.is_some(),
        Stmt::If {
            then_block,
            else_block,
            ..
        } => {
            statements_guarantee_value_return(then_block)
                && statements_guarantee_value_return(else_block)
        }
        // Loops and non-control statements do not by themselves establish a
        // conservative all-paths return proof; a later statement can still do so.
        _ => false,
    }
}

fn statements_guarantee_value_return(stmts: &[Stmt]) -> bool {
    stmts.iter().any(statement_guarantees_value_return)
}

fn constructor_scalar_compatible(target: ScalarType, source: ScalarType) -> bool {
    target == source || (target.is_numeric() && source.is_numeric())
}

fn types_compatible(expected: &Type, actual: &Type, actual_is_int_lit: bool) -> bool {
    if expected == actual {
        return true;
    }
    if actual_is_int_lit
        && matches!(
            (expected, actual),
            (Type::Scalar(ScalarType::U32), Type::Scalar(ScalarType::I32))
        )
    {
        return true;
    }
    false
}

/// Validates a [`ShaderModule`], returning verified metadata or structured diagnostics.
///
/// # Errors
/// Returns [`ShaderError`] containing all detected semantic/type violations.
pub fn validate_module(module: &ShaderModule) -> Result<ValidatedModule, ShaderError> {
    Validator::new(module).validate()
}
