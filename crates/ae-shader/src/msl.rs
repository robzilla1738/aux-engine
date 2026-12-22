//! Clean-room Metal Shading Language (MSL 3.x) code generator.
//!
//! Spec: Apple Metal Shading Language Specification Version 3.x

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::ir::{
    AddressSpace, AssignOp, BinaryOp, Builtin, Expr, Function, GlobalVar, Interpolation, IoBinding,
    ScalarType, ShaderError, ShaderModule, ShaderStage, Stmt, StructDef, Type, UnaryOp,
};
use crate::validate::validate_module;

/// Emits valid Metal Shading Language (MSL 3.x) source from a validated [`ShaderModule`].
///
/// # Errors
/// Returns [`ShaderError`] if module validation fails.
pub fn emit_msl(module: &ShaderModule) -> Result<String, ShaderError> {
    let _validated = validate_module(module)?;
    reject_metal_resource_slot_collisions(module)?;
    let mut emitter = MslEmitter::new(module);
    emitter.emit_module();
    Ok(emitter.out)
}

fn reject_metal_resource_slot_collisions(module: &ShaderModule) -> Result<(), ShaderError> {
    // Metal has independent buffer/texture/sampler index spaces but no bind-group
    // concept. The current backend lowering uses `group * 8 + binding` inside each
    // space. Until structured resource-interface metadata and dense backend slot
    // allocation are implemented, any collision must be a compile error rather
    // than silently aliasing two distinct WGSL resources to the same Metal slot.
    let mut seen: HashMap<(u8, u32), (u32, u32)> = HashMap::new();
    for global in &module.globals {
        let Some(binding) = global.binding else {
            continue;
        };
        let namespace = match global.ty {
            Type::Texture2d(_) => 1_u8,
            Type::Sampler => 2_u8,
            _ => 0_u8,
        };
        let flat = binding
            .group
            .saturating_mul(8)
            .saturating_add(binding.binding);
        let pair = (binding.group, binding.binding);
        if let Some(previous) = seen.insert((namespace, flat), pair)
            && previous != pair
        {
            return Err(ShaderError::single(crate::ir::ShaderDiagnostic::new(
                crate::ir::DiagnosticKind::Codegen,
                format!(
                    "Metal resource slot collision: group {} binding {} and group {} binding {} both map to namespace {} slot {}; structured resource-interface remapping is not yet implemented",
                    previous.0, previous.1, pair.0, pair.1, namespace, flat
                ),
            )));
        }
    }
    Ok(())
}

struct MslEmitter<'a> {
    module: &'a ShaderModule,
    struct_names: HashSet<&'a str>,
    globals_by_name: HashMap<&'a str, &'a GlobalVar>,
    fn_globals: HashMap<&'a str, Vec<&'a str>>,
    stage_in_substitutions: HashMap<String, String>,
    stage_member_substitutions: HashMap<(String, String), String>,
    local_type_scopes: Vec<HashMap<String, Type>>,
    out: String,
}

impl<'a> MslEmitter<'a> {
    fn new(module: &'a ShaderModule) -> Self {
        let struct_names = module.structs.iter().map(|s| s.name.as_str()).collect();
        let globals_by_name = module
            .globals
            .iter()
            .map(|g| (g.name.as_str(), g))
            .collect();
        let fn_globals = compute_transitive_globals(module);
        Self {
            module,
            struct_names,
            globals_by_name,
            fn_globals,
            stage_in_substitutions: HashMap::new(),
            stage_member_substitutions: HashMap::new(),
            local_type_scopes: Vec::new(),
            out: String::with_capacity(2048),
        }
    }

    fn emit_module(&mut self) {
        self.out.push_str("#include <metal_stdlib>\n");
        self.out.push_str("using namespace metal;\n\n");

        for s in &self.module.structs {
            self.emit_struct(s);
        }
        for c in &self.module.consts {
            let inferred_ty =
                c.ty.clone()
                    .or_else(|| self.infer_expr_type(&c.init, 0))
                    .unwrap_or(Type::Scalar(ScalarType::F32));
            let ty_str = msl_type(&inferred_ty);
            let _ = write!(self.out, "constant {ty_str} {} = ", msl_ident(&c.name));
            self.emit_expr(&c.init, None);
            self.out.push_str(";\n");
        }
        if !self.module.consts.is_empty() {
            self.out.push('\n');
        }

        for func in &self.module.functions {
            if func.stage.is_none() {
                self.emit_helper_prototype(func);
            }
        }
        if self
            .module
            .functions
            .iter()
            .any(|func| func.stage.is_none())
        {
            self.out.push('\n');
        }

        for func in &self.module.functions {
            self.emit_function(func);
        }
    }

    fn emit_helper_prototype(&mut self, func: &Function) {
        let ret_ty = msl_type(&func.return_type);
        let mut param_parts: Vec<String> = func
            .params
            .iter()
            .map(|param| format!("{} {}", msl_type(&param.ty), msl_ident(&param.name)))
            .collect();
        let used_globals = self
            .fn_globals
            .get(func.name.as_str())
            .cloned()
            .unwrap_or_default();
        for gname in &used_globals {
            if let Some(g) = self.globals_by_name.get(gname) {
                param_parts.push(msl_global_param(g, false));
            }
        }
        let _ = writeln!(
            self.out,
            "{ret_ty} {}({});",
            msl_ident(&func.name),
            param_parts.join(", ")
        );
    }

    fn emit_struct(&mut self, s: &StructDef) {
        let _ = writeln!(self.out, "struct {} {{", msl_ident(&s.name));
        for field in &s.fields {
            let ty_str = msl_type(&field.ty);
            let attr = field
                .binding
                .map_or_else(String::new, msl_struct_field_attr);
            let _ = writeln!(self.out, "    {ty_str} {}{attr};", msl_ident(&field.name));
        }
        self.out.push_str("};\n\n");
    }

    #[allow(clippy::too_many_lines)]
    fn emit_function(&mut self, func: &Function) {
        self.stage_in_substitutions.clear();
        self.stage_member_substitutions.clear();

        let mut consumed_params = HashSet::new();
        let mut wrapper_fields = Vec::new();
        let mut generated_builtin_params = Vec::new();
        if matches!(
            func.stage,
            Some(ShaderStage::Vertex | ShaderStage::Fragment)
        ) {
            let mut next_input = 0_u32;
            for param in &func.params {
                if let Some(IoBinding::Location {
                    index,
                    interpolation,
                }) = param.binding
                {
                    let field_name = format!("in{next_input}");
                    next_input += 1;
                    let attr = stage_in_location_attr(func.stage, index, interpolation);
                    wrapper_fields.push((field_name.clone(), param.ty.clone(), attr));
                    self.stage_in_substitutions
                        .insert(param.name.clone(), format!("__ae_stage_in.{field_name}"));
                    consumed_params.insert(param.name.clone());
                    continue;
                }

                if func.stage == Some(ShaderStage::Vertex)
                    && param.binding.is_none()
                    && let Type::Struct(struct_name) = &param.ty
                    && let Some(sdef) = self.module.find_struct(struct_name)
                {
                    consumed_params.insert(param.name.clone());
                    for field in &sdef.fields {
                        match field.binding {
                            Some(IoBinding::Location {
                                index,
                                interpolation,
                            }) => {
                                let field_name = format!("in{next_input}");
                                next_input += 1;
                                let attr = stage_in_location_attr(func.stage, index, interpolation);
                                wrapper_fields.push((field_name.clone(), field.ty.clone(), attr));
                                self.stage_member_substitutions.insert(
                                    (param.name.clone(), field.name.clone()),
                                    format!("__ae_stage_in.{field_name}"),
                                );
                            }
                            Some(IoBinding::Builtin(builtin)) => {
                                let generated = format!("__ae_builtin_{next_input}");
                                next_input += 1;
                                generated_builtin_params.push(format!(
                                    "{} {} [[{}]]",
                                    msl_type(&field.ty),
                                    generated,
                                    msl_builtin(builtin)
                                ));
                                self.stage_member_substitutions
                                    .insert((param.name.clone(), field.name.clone()), generated);
                            }
                            None => {}
                        }
                    }
                }
            }
        }

        if !wrapper_fields.is_empty() {
            let wrapper_name = stage_in_wrapper_name(func);
            let _ = writeln!(self.out, "struct {wrapper_name} {{");
            for (field_name, ty, attr) in &wrapper_fields {
                let _ = writeln!(self.out, "    {} {} {};", msl_type(ty), field_name, attr);
            }
            self.out.push_str("};\n\n");
        }

        let stage_kw = match func.stage {
            Some(ShaderStage::Vertex) => "vertex ",
            Some(ShaderStage::Fragment) => "fragment ",
            Some(ShaderStage::Compute) => "kernel ",
            None => "",
        };
        let ret_ty = msl_type(&func.return_type);
        let _ = write!(self.out, "{stage_kw}{ret_ty} {}(", msl_ident(&func.name));

        let mut param_parts = Vec::new();
        if !wrapper_fields.is_empty() {
            param_parts.push(format!(
                "{} __ae_stage_in [[stage_in]]",
                stage_in_wrapper_name(func)
            ));
        }
        for p in &func.params {
            if consumed_params.contains(&p.name) {
                continue;
            }
            let ty_str = msl_type(&p.ty);
            let attr = match (func.stage, p.binding) {
                (Some(ShaderStage::Fragment), None) if matches!(p.ty, Type::Struct(_)) => {
                    " [[stage_in]]".to_owned()
                }
                (Some(stage), Some(binding)) => msl_param_attr(stage, binding),
                _ => String::new(),
            };
            param_parts.push(format!("{ty_str} {}{attr}", msl_ident(&p.name)));
        }
        param_parts.extend(generated_builtin_params);

        let used_globals = self
            .fn_globals
            .get(func.name.as_str())
            .cloned()
            .unwrap_or_default();
        for gname in &used_globals {
            if let Some(g) = self.globals_by_name.get(gname) {
                // Metal forbids `thread` address-space parameters on entry points;
                // `var<private>` globals are declared as thread-local variables
                // inside entry points and threaded as `thread T&` to helpers only.
                if func.stage.is_some() && g.address_space == AddressSpace::Private {
                    continue;
                }
                param_parts.push(msl_global_param(g, func.stage.is_some()));
            }
        }

        self.out.push_str(&param_parts.join(", "));
        self.out.push_str(") {\n");
        if func.stage.is_some() {
            for gname in &used_globals {
                if let Some(g) = self.globals_by_name.get(gname)
                    && g.address_space == AddressSpace::Private
                {
                    let ty_str = msl_type(&g.ty);
                    if let Some(init_expr) = &g.init {
                        let _ = write!(self.out, "    thread {ty_str} {} = ", msl_ident(&g.name));
                        self.emit_expr(init_expr, None);
                        self.out.push_str(";\n");
                    } else {
                        let _ = writeln!(
                            self.out,
                            "    thread {ty_str} {} = {{}};",
                            msl_ident(&g.name)
                        );
                    }
                }
            }
        }
        self.local_type_scopes.clear();
        self.local_type_scopes.push(
            func.params
                .iter()
                .map(|param| (param.name.clone(), param.ty.clone()))
                .collect(),
        );
        self.emit_stmts(&func.body, 1);
        self.local_type_scopes.clear();
        self.out.push_str("}\n\n");
    }

    fn emit_scoped_stmts(&mut self, stmts: &[Stmt], indent: usize) {
        self.local_type_scopes.push(HashMap::new());
        self.emit_stmts(stmts, indent);
        let _ = self.local_type_scopes.pop();
    }

    fn remember_local_type(&mut self, name: &str, explicit: Option<&Type>, init: Option<&Expr>) {
        let ty = explicit
            .cloned()
            .or_else(|| init.and_then(|expr| self.infer_expr_type(expr, 0)));
        if let (Some(scope), Some(ty)) = (self.local_type_scopes.last_mut(), ty) {
            scope.insert(name.to_owned(), ty);
        }
    }

    #[allow(clippy::too_many_lines)]
    fn infer_expr_type(&self, expr: &Expr, depth: u32) -> Option<Type> {
        if depth > 16 {
            return None;
        }
        match expr {
            Expr::BoolLit(_) => Some(Type::Scalar(ScalarType::Bool)),
            Expr::IntLit(_) => Some(Type::Scalar(ScalarType::I32)),
            Expr::UintLit(_) => Some(Type::Scalar(ScalarType::U32)),
            Expr::FloatLit(_) => Some(Type::Scalar(ScalarType::F32)),
            Expr::Ident(name) => {
                for scope in self.local_type_scopes.iter().rev() {
                    if let Some(ty) = scope.get(name) {
                        return Some(ty.clone());
                    }
                }
                if let Some(global) = self.globals_by_name.get(name.as_str()) {
                    return Some(global.ty.clone());
                }
                let constant = self
                    .module
                    .consts
                    .iter()
                    .find(|constant| constant.name == *name)?;
                constant
                    .ty
                    .clone()
                    .or_else(|| self.infer_expr_type(&constant.init, depth + 1))
            }
            Expr::Unary { op, expr } => {
                if *op == UnaryOp::Not {
                    self.infer_expr_type(expr, depth + 1).map(|ty| match ty {
                        Type::Vector { size, .. } => Type::Vector {
                            size,
                            scalar: ScalarType::Bool,
                        },
                        _ => Type::Scalar(ScalarType::Bool),
                    })
                } else {
                    self.infer_expr_type(expr, depth + 1)
                }
            }
            Expr::Binary { op, lhs, rhs } => {
                let lt = self.infer_expr_type(lhs, depth + 1)?;
                let rt = self.infer_expr_type(rhs, depth + 1)?;
                if matches!(
                    op,
                    BinaryOp::Eq
                        | BinaryOp::Ne
                        | BinaryOp::Lt
                        | BinaryOp::Le
                        | BinaryOp::Gt
                        | BinaryOp::Ge
                        | BinaryOp::And
                        | BinaryOp::Or
                ) {
                    return Some(match lt {
                        Type::Vector { size, .. } => Type::Vector {
                            size,
                            scalar: ScalarType::Bool,
                        },
                        _ => Type::Scalar(ScalarType::Bool),
                    });
                }
                match (&lt, &rt) {
                    (Type::Vector { .. }, _) => Some(lt),
                    (_, Type::Vector { .. }) => Some(rt),
                    (Type::Matrix { .. }, _) => Some(lt),
                    (_, Type::Matrix { .. }) => Some(rt),
                    (Type::Scalar(ScalarType::F32), _) => Some(lt),
                    (_, Type::Scalar(ScalarType::F32)) => Some(rt),
                    _ => Some(lt),
                }
            }
            Expr::Member { base, field } => {
                let base_ty = self.infer_expr_type(base, depth + 1)?;
                match base_ty {
                    Type::Struct(name) => self
                        .module
                        .find_struct(&name)
                        .and_then(|sdef| sdef.fields.iter().find(|f| f.name == *field))
                        .map(|f| f.ty.clone()),
                    Type::Vector { scalar, .. } => {
                        if field.len() == 1 {
                            Some(Type::Scalar(scalar))
                        } else if (2..=4).contains(&field.len()) {
                            Some(Type::Vector {
                                size: u8::try_from(field.len()).ok()?,
                                scalar,
                            })
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            }
            Expr::Index { base, .. } => match self.infer_expr_type(base, depth + 1)? {
                Type::Array { elem, .. } => Some(*elem),
                Type::Vector { scalar, .. } => Some(Type::Scalar(scalar)),
                Type::Matrix { rows, scalar, .. } => Some(Type::Vector { size: rows, scalar }),
                _ => None,
            },
            Expr::TypeConstruct { ty, .. } => Some(ty.clone()),
            Expr::Call { callee, args } => {
                if let Some(func) = self.module.find_function(callee) {
                    return Some(func.return_type.clone());
                }
                if self.struct_names.contains(callee.as_str()) {
                    return Some(Type::Struct(callee.clone()));
                }
                match callee.as_str() {
                    "textureSample" | "textureLoad" => Some(Type::vec_f32(4)),
                    "textureDimensions" => Some(Type::vec_u32(2)),
                    "dot" | "distance" | "length" => Some(Type::Scalar(ScalarType::F32)),
                    "arrayLength" => Some(Type::Scalar(ScalarType::U32)),
                    "select" => args
                        .first()
                        .and_then(|arg| self.infer_expr_type(arg, depth + 1)),
                    _ => args
                        .first()
                        .and_then(|arg| self.infer_expr_type(arg, depth + 1)),
                }
            }
        }
    }

    fn expr_is_float(&self, expr: &Expr) -> bool {
        self.infer_expr_type(expr, 0)
            .is_some_and(|ty| ty.scalar() == Some(ScalarType::F32))
    }

    fn emit_stmts(&mut self, stmts: &[Stmt], indent: usize) {
        for stmt in stmts {
            self.emit_stmt(stmt, indent);
        }
    }

    #[allow(clippy::too_many_lines)]
    fn emit_stmt(&mut self, stmt: &Stmt, indent: usize) {
        let pad = "    ".repeat(indent);
        match stmt {
            Stmt::Let { name, ty, init, .. } => {
                let ty_str = ty.as_ref().map_or_else(|| "auto".to_owned(), msl_type);
                let _ = write!(self.out, "{pad}const {ty_str} {} = ", msl_ident(name));
                self.emit_expr(init, None);
                self.out.push_str(";\n");
                self.remember_local_type(name, ty.as_ref(), Some(init));
            }
            Stmt::Var { name, ty, init, .. } => {
                let ty_str = ty.as_ref().map_or_else(|| "auto".to_owned(), msl_type);
                if let Some(init_expr) = init {
                    let _ = write!(self.out, "{pad}{ty_str} {} = ", msl_ident(name));
                    self.emit_expr(init_expr, None);
                    self.out.push_str(";\n");
                } else {
                    let _ = writeln!(self.out, "{pad}{ty_str} {} = {{}};", msl_ident(name));
                }
                self.remember_local_type(name, ty.as_ref(), init.as_ref());
            }
            Stmt::Assign {
                target, op, value, ..
            } => {
                self.out.push_str(&pad);
                if *op == AssignOp::ModAssign
                    && (self.expr_is_float(target)
                        || self.expr_is_float(value)
                        || looks_float(target)
                        || looks_float(value))
                {
                    self.emit_expr(target, None);
                    self.out.push_str(" = fmod(");
                    self.emit_expr(target, None);
                    self.out.push_str(", ");
                    self.emit_expr(value, None);
                    self.out.push_str(");\n");
                } else {
                    self.emit_expr(target, None);
                    let _ = write!(self.out, " {} ", msl_assign_op(*op));
                    self.emit_expr(value, None);
                    self.out.push_str(";\n");
                }
            }
            Stmt::Expr { expr, .. } => {
                self.out.push_str(&pad);
                self.emit_expr(expr, None);
                self.out.push_str(";\n");
            }
            Stmt::If {
                cond,
                then_block,
                else_block,
                ..
            } => {
                let _ = write!(self.out, "{pad}if (");
                self.emit_expr(cond, None);
                self.out.push_str(") {\n");
                self.emit_scoped_stmts(then_block, indent + 1);
                if else_block.is_empty() {
                    let _ = writeln!(self.out, "{pad}}}");
                } else {
                    let _ = writeln!(self.out, "{pad}}} else {{");
                    self.emit_scoped_stmts(else_block, indent + 1);
                    let _ = writeln!(self.out, "{pad}}}");
                }
            }
            Stmt::For {
                init,
                cond,
                update,
                body,
                ..
            } => {
                self.local_type_scopes.push(HashMap::new());
                let _ = write!(self.out, "{pad}for (");
                if let Some(init_stmt) = init {
                    self.emit_inline_stmt(init_stmt);
                }
                self.out.push_str("; ");
                if let Some(c) = cond {
                    self.emit_expr(c, None);
                }
                self.out.push_str("; ");
                if let Some(upd_stmt) = update {
                    self.emit_inline_stmt(upd_stmt);
                }
                self.out.push_str(") {\n");
                self.emit_scoped_stmts(body, indent + 1);
                let _ = writeln!(self.out, "{pad}}}");
                let _ = self.local_type_scopes.pop();
            }
            Stmt::While { cond, body, .. } => {
                let _ = write!(self.out, "{pad}while (");
                self.emit_expr(cond, None);
                self.out.push_str(") {\n");
                self.emit_scoped_stmts(body, indent + 1);
                let _ = writeln!(self.out, "{pad}}}");
            }
            Stmt::Loop { body, .. } => {
                let _ = writeln!(self.out, "{pad}while (true) {{");
                self.emit_scoped_stmts(body, indent + 1);
                let _ = writeln!(self.out, "{pad}}}");
            }
            Stmt::Break(_) => {
                let _ = writeln!(self.out, "{pad}break;");
            }
            Stmt::Continue(_) => {
                let _ = writeln!(self.out, "{pad}continue;");
            }
            Stmt::Discard(_) => {
                let _ = writeln!(self.out, "{pad}discard_fragment();");
            }
            Stmt::Return { value, .. } => {
                if let Some(expr) = value {
                    let _ = write!(self.out, "{pad}return ");
                    self.emit_expr(expr, None);
                    self.out.push_str(";\n");
                } else {
                    let _ = writeln!(self.out, "{pad}return;");
                }
            }
        }
    }

    fn emit_inline_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Var { name, ty, init, .. } => {
                let ty_str = ty.as_ref().map_or_else(|| "auto".to_owned(), msl_type);
                let _ = write!(self.out, "{ty_str} {}", msl_ident(name));
                if let Some(init_expr) = init {
                    self.out.push_str(" = ");
                    self.emit_expr(init_expr, None);
                }
                self.remember_local_type(name, ty.as_ref(), init.as_ref());
            }
            Stmt::Let { name, ty, init, .. } => {
                let ty_str = ty.as_ref().map_or_else(|| "auto".to_owned(), msl_type);
                let _ = write!(self.out, "const {ty_str} {} = ", msl_ident(name));
                self.emit_expr(init, None);
                self.remember_local_type(name, ty.as_ref(), Some(init));
            }
            Stmt::Assign {
                target, op, value, ..
            } => {
                if *op == AssignOp::ModAssign
                    && (self.expr_is_float(target)
                        || self.expr_is_float(value)
                        || looks_float(target)
                        || looks_float(value))
                {
                    self.emit_expr(target, None);
                    self.out.push_str(" = fmod(");
                    self.emit_expr(target, None);
                    self.out.push_str(", ");
                    self.emit_expr(value, None);
                    self.out.push(')');
                } else {
                    self.emit_expr(target, None);
                    let _ = write!(self.out, " {} ", msl_assign_op(*op));
                    self.emit_expr(value, None);
                }
            }
            Stmt::Expr { expr, .. } => self.emit_expr(expr, None),
            _ => {}
        }
    }

    fn emit_expr(&mut self, expr: &Expr, _hint: Option<&Type>) {
        match expr {
            Expr::BoolLit(v) => self.out.push_str(if *v { "true" } else { "false" }),
            Expr::IntLit(v) => {
                let _ = write!(self.out, "{v}");
            }
            Expr::UintLit(v) => {
                let _ = write!(self.out, "{v}u");
            }
            Expr::FloatLit(v) => {
                let _ = write!(self.out, "{}f", format_f32(*v));
            }
            Expr::Ident(name) => {
                if let Some(substitution) = self.stage_in_substitutions.get(name) {
                    self.out.push_str(substitution);
                } else {
                    self.out.push_str(&msl_ident(name));
                }
            }
            Expr::Unary { op, expr: inner } => {
                let sym = match op {
                    UnaryOp::Neg => "-",
                    UnaryOp::Not => "!",
                    UnaryOp::BitNot => "~",
                };
                self.out.push('(');
                self.out.push_str(sym);
                self.emit_expr(inner, None);
                self.out.push(')');
            }
            Expr::Binary { op, lhs, rhs } => {
                if *op == BinaryOp::Mod
                    && (self.expr_is_float(lhs)
                        || self.expr_is_float(rhs)
                        || looks_float(lhs)
                        || looks_float(rhs))
                {
                    self.out.push_str("fmod(");
                    self.emit_expr(lhs, None);
                    self.out.push_str(", ");
                    self.emit_expr(rhs, None);
                    self.out.push(')');
                    return;
                }
                self.out.push('(');
                self.emit_expr(lhs, None);
                let _ = write!(self.out, " {} ", msl_binop(*op));
                self.emit_expr(rhs, None);
                self.out.push(')');
            }
            Expr::Member { base, field } => {
                if let Expr::Ident(base_name) = base.as_ref()
                    && let Some(substitution) = self
                        .stage_member_substitutions
                        .get(&(base_name.clone(), field.clone()))
                {
                    self.out.push_str(substitution);
                    return;
                }
                self.emit_expr(base, None);
                self.out.push('.');
                self.out.push_str(&msl_ident(field));
            }
            Expr::Index { base, index } => {
                self.emit_expr(base, None);
                self.out.push('[');
                self.emit_expr(index, None);
                self.out.push(']');
            }
            Expr::TypeConstruct { ty, args } => {
                if let Type::Array { .. } = ty {
                    let ty_str = msl_type(ty);
                    let _ = write!(self.out, "{ty_str}{{{{");
                    for (i, arg) in args.iter().enumerate() {
                        if i > 0 {
                            self.out.push_str(", ");
                        }
                        self.emit_expr(arg, None);
                    }
                    self.out.push_str("}}");
                    return;
                }
                let ty_str = msl_type(ty);
                let _ = write!(self.out, "{ty_str}(");
                for (i, arg) in args.iter().enumerate() {
                    if i > 0 {
                        self.out.push_str(", ");
                    }
                    self.emit_expr(arg, None);
                }
                self.out.push(')');
            }
            Expr::Call { callee, args } => self.emit_call(callee, args),
        }
    }

    fn emit_call(&mut self, callee: &str, args: &[Expr]) {
        if callee == "textureSample" && args.len() == 3 {
            self.emit_expr(&args[0], None);
            self.out.push_str(".sample(");
            self.emit_expr(&args[1], None);
            self.out.push_str(", ");
            self.emit_expr(&args[2], None);
            self.out.push(')');
            return;
        }
        if callee == "textureLoad" && args.len() == 3 {
            self.emit_expr(&args[0], None);
            self.out.push_str(".read(uint2(");
            self.emit_expr(&args[1], None);
            self.out.push_str("), uint(");
            self.emit_expr(&args[2], None);
            self.out.push_str("))");
            return;
        }
        if callee == "textureDimensions" && !args.is_empty() {
            self.out.push_str("uint2(");
            self.emit_expr(&args[0], None);
            if let Some(lod) = args.get(1) {
                self.out.push_str(".get_width(uint(");
                self.emit_expr(lod, None);
                self.out.push_str(")), ");
                self.emit_expr(&args[0], None);
                self.out.push_str(".get_height(uint(");
                self.emit_expr(lod, None);
                self.out.push_str(")))");
            } else {
                self.out.push_str(".get_width(), ");
                self.emit_expr(&args[0], None);
                self.out.push_str(".get_height())");
            }
            return;
        }
        if callee == "select" && args.len() == 3 {
            self.out.push_str("metal::select(");
            for (i, arg) in args.iter().enumerate() {
                if i > 0 {
                    self.out.push_str(", ");
                }
                self.emit_expr(arg, None);
            }
            self.out.push(')');
            return;
        }
        if self.struct_names.contains(callee) {
            let _ = write!(self.out, "{}{{", msl_ident(callee));
            for (i, arg) in args.iter().enumerate() {
                if i > 0 {
                    self.out.push_str(", ");
                }
                self.emit_expr(arg, None);
            }
            self.out.push('}');
            return;
        }

        let _ = write!(self.out, "{}(", msl_ident(callee));
        let mut first = true;
        for arg in args {
            if !first {
                self.out.push_str(", ");
            }
            first = false;
            self.emit_expr(arg, None);
        }
        if let Some(extra_globals) = self.fn_globals.get(callee) {
            for gname in extra_globals {
                if !first {
                    self.out.push_str(", ");
                }
                first = false;
                self.out.push_str(&msl_ident(gname));
            }
        }
        self.out.push(')');
    }
}

fn stage_in_wrapper_name(func: &Function) -> String {
    format!("__AeStageIn_{}", msl_ident(&func.name))
}

fn stage_in_location_attr(
    stage: Option<ShaderStage>,
    index: u32,
    interpolation: Option<Interpolation>,
) -> String {
    if stage == Some(ShaderStage::Vertex) {
        format!("[[attribute({index})]]")
    } else {
        let interp = match interpolation {
            Some(Interpolation::Flat) => " [[flat]]",
            Some(Interpolation::Linear) => " [[center_no_perspective]]",
            Some(Interpolation::Perspective) | None => "",
        };
        format!("[[user(loc{index})]]{interp}")
    }
}

/// Emits a deterministic Metal-safe identifier. Normal ASCII identifiers are
/// preserved for readable entry-point lookup; reserved words, leading-underscore
/// identifiers, and non-ASCII WGSL identifiers use an injective hexadecimal
/// escaping. In particular the valid WGSL entry-point name `main` never collides
/// with Metal's reserved `main` symbol.
fn msl_ident(name: &str) -> String {
    let normal_ascii = name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let reserved = matches!(
        name,
        "main"
            | "template"
            | "class"
            | "namespace"
            | "union"
            | "enum"
            | "operator"
            | "friend"
            | "this"
            | "new"
            | "delete"
            | "const"
            | "constexpr"
            | "auto"
            | "inline"
            | "static"
            | "extern"
            | "virtual"
            | "using"
            | "metal"
    );
    if normal_ascii && !reserved {
        return name.to_owned();
    }
    let mut out = String::from("_ae");
    for byte in name.as_bytes() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn msl_scalar(s: ScalarType) -> &'static str {
    match s {
        ScalarType::Bool => "bool",
        ScalarType::I32 => "int",
        ScalarType::U32 => "uint",
        ScalarType::F32 => "float",
    }
}

fn msl_type(ty: &Type) -> String {
    match ty {
        Type::Void => "void".to_owned(),
        Type::Scalar(s) => msl_scalar(*s).to_owned(),
        Type::Vector { size, scalar } => format!("{}{size}", msl_scalar(*scalar)),
        Type::Matrix { cols, rows, scalar } => format!("{}{cols}x{rows}", msl_scalar(*scalar)),
        Type::Array { elem, count } => {
            let e = msl_type(elem);
            if let Some(n) = count {
                format!("array<{e}, {n}>")
            } else {
                e
            }
        }
        Type::Struct(name) => msl_ident(name),
        Type::Texture2d(s) => format!("texture2d<{}>", msl_scalar(*s)),
        Type::Sampler => "sampler".to_owned(),
    }
}

fn msl_struct_field_attr(binding: IoBinding) -> String {
    match binding {
        IoBinding::Builtin(b) => format!(" [[{}]]", msl_builtin(b)),
        IoBinding::Location {
            index,
            interpolation,
        } => {
            let interp = match interpolation {
                Some(Interpolation::Flat) => " [[flat]]",
                Some(Interpolation::Linear) => " [[center_no_perspective]]",
                Some(Interpolation::Perspective) | None => "",
            };
            format!(" [[user(loc{index})]]{interp}")
        }
    }
}

fn msl_param_attr(stage: ShaderStage, binding: IoBinding) -> String {
    match binding {
        IoBinding::Builtin(b) => format!(" [[{}]]", msl_builtin(b)),
        IoBinding::Location {
            index,
            interpolation,
        } => {
            if stage == ShaderStage::Vertex {
                format!(" [[attribute({index})]]")
            } else {
                let interp = match interpolation {
                    Some(Interpolation::Flat) => " [[flat]]",
                    Some(Interpolation::Linear) => " [[center_no_perspective]]",
                    Some(Interpolation::Perspective) | None => "",
                };
                format!(" [[user(loc{index})]]{interp}")
            }
        }
    }
}

const fn msl_builtin(b: Builtin) -> &'static str {
    match b {
        Builtin::VertexIndex => "vertex_id",
        Builtin::InstanceIndex => "instance_id",
        Builtin::Position => "position",
        Builtin::FrontFacing => "front_facing",
        Builtin::FragDepth => "depth(any)",
        Builtin::LocalInvocationId => "thread_position_in_threadgroup",
        Builtin::GlobalInvocationId => "thread_position_in_grid",
        Builtin::WorkgroupId => "threadgroup_position_in_grid",
        Builtin::NumWorkgroups => "threadgroups_per_grid",
        Builtin::LocalInvocationIndex => "thread_index_in_threadgroup",
    }
}

fn msl_global_param(g: &GlobalVar, include_slot_attr: bool) -> String {
    let slot = g.binding.map_or(0, crate::ir::ResourceBinding::flat_slot);
    let name = msl_ident(&g.name);
    match g.address_space {
        AddressSpace::Uniform => {
            let ty = msl_type(&g.ty);
            if include_slot_attr {
                format!("constant {ty}& {name} [[buffer({slot})]]")
            } else {
                format!("constant {ty}& {name}")
            }
        }
        AddressSpace::Storage { read_write } => {
            let qual = if read_write { "device" } else { "const device" };
            let (ty, sigil) = match &g.ty {
                Type::Array { elem, count: None } => (msl_type(elem), "*"),
                other => (msl_type(other), "&"),
            };
            if include_slot_attr {
                format!("{qual} {ty}{sigil} {name} [[buffer({slot})]]")
            } else {
                format!("{qual} {ty}{sigil} {name}")
            }
        }
        AddressSpace::Handle => match &g.ty {
            Type::Texture2d(s) => {
                let st = msl_scalar(*s);
                if include_slot_attr {
                    format!("texture2d<{st}> {name} [[texture({slot})]]")
                } else {
                    format!("texture2d<{st}> {name}")
                }
            }
            Type::Sampler => {
                if include_slot_attr {
                    format!("sampler {name} [[sampler({slot})]]")
                } else {
                    format!("sampler {name}")
                }
            }
            _ => format!("{} {name}", msl_type(&g.ty)),
        },
        AddressSpace::Workgroup => {
            let ty = msl_type(&g.ty);
            format!("threadgroup {ty}& {name}")
        }
        AddressSpace::Private => {
            let ty = msl_type(&g.ty);
            format!("thread {ty}& {name}")
        }
    }
}

const fn msl_assign_op(op: AssignOp) -> &'static str {
    match op {
        AssignOp::Assign => "=",
        AssignOp::AddAssign => "+=",
        AssignOp::SubAssign => "-=",
        AssignOp::MulAssign => "*=",
        AssignOp::DivAssign => "/=",
        AssignOp::ModAssign => "%=",
        AssignOp::BitAndAssign => "&=",
        AssignOp::BitOrAssign => "|=",
        AssignOp::BitXorAssign => "^=",
        AssignOp::ShlAssign => "<<=",
        AssignOp::ShrAssign => ">>=",
    }
}

const fn msl_binop(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Mod => "%",
        BinaryOp::Eq => "==",
        BinaryOp::Ne => "!=",
        BinaryOp::Lt => "<",
        BinaryOp::Le => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::Ge => ">=",
        BinaryOp::And => "&&",
        BinaryOp::Or => "||",
        BinaryOp::BitAnd => "&",
        BinaryOp::BitOr => "|",
        BinaryOp::BitXor => "^",
        BinaryOp::Shl => "<<",
        BinaryOp::Shr => ">>",
    }
}

fn looks_float(expr: &Expr) -> bool {
    match expr {
        Expr::FloatLit(_) => true,
        Expr::TypeConstruct { ty, .. } => ty.scalar() == Some(ScalarType::F32),
        Expr::Unary { expr: inner, .. } => looks_float(inner),
        Expr::Binary { lhs, rhs, .. } => looks_float(lhs) || looks_float(rhs),
        _ => false,
    }
}

fn format_f32(v: f32) -> String {
    let s = format!("{v:?}");
    if s.contains('.') || s.contains('e') || s.contains('E') {
        s
    } else {
        format!("{s}.0")
    }
}

fn compute_transitive_globals(module: &ShaderModule) -> HashMap<&str, Vec<&str>> {
    let global_set: HashSet<&str> = module.globals.iter().map(|g| g.name.as_str()).collect();
    let fn_set: HashSet<&str> = module.functions.iter().map(|f| f.name.as_str()).collect();

    let mut direct_globals: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut direct_calls: HashMap<&str, HashSet<&str>> = HashMap::new();

    for func in &module.functions {
        let mut g_used = HashSet::new();
        let mut f_called = HashSet::new();
        let mut visible_globals = global_set.clone();
        for param in &func.params {
            visible_globals.remove(param.name.as_str());
        }
        collect_refs_in_stmts(
            &func.body,
            &visible_globals,
            &fn_set,
            &mut g_used,
            &mut f_called,
        );
        direct_globals.insert(func.name.as_str(), g_used);
        direct_calls.insert(func.name.as_str(), f_called);
    }

    // Fixed-point transitive closure.
    let mut changed = true;
    while changed {
        changed = false;
        for func in &module.functions {
            let fname = func.name.as_str();
            let callees: Vec<&str> = direct_calls
                .get(fname)
                .map_or_default(|s| s.iter().copied().collect());
            let mut to_add = Vec::new();
            for callee in callees {
                if let Some(cg) = direct_globals.get(callee) {
                    to_add.extend(cg.iter().copied());
                }
            }
            if let Some(entry) = direct_globals.get_mut(fname) {
                for g in to_add {
                    if entry.insert(g) {
                        changed = true;
                    }
                }
            }
        }
    }

    // Preserve deterministic declaration order from `module.globals`.
    let mut ordered = HashMap::new();
    for func in &module.functions {
        let used = direct_globals.get(func.name.as_str());
        let list: Vec<&str> = module
            .globals
            .iter()
            .map(|g| g.name.as_str())
            .filter(|name| used.is_some_and(|set| set.contains(name)))
            .collect();
        ordered.insert(func.name.as_str(), list);
    }
    ordered
}

fn collect_refs_in_stmts<'a>(
    stmts: &'a [Stmt],
    globals: &HashSet<&'a str>,
    funcs: &HashSet<&'a str>,
    g_out: &mut HashSet<&'a str>,
    f_out: &mut HashSet<&'a str>,
) {
    for stmt in stmts {
        match stmt {
            Stmt::Let { init, .. } => collect_refs_in_expr(init, globals, funcs, g_out, f_out),
            Stmt::Var { init, .. } => {
                if let Some(e) = init {
                    collect_refs_in_expr(e, globals, funcs, g_out, f_out);
                }
            }
            Stmt::Assign { target, value, .. } => {
                collect_refs_in_expr(target, globals, funcs, g_out, f_out);
                collect_refs_in_expr(value, globals, funcs, g_out, f_out);
            }
            Stmt::Expr { expr, .. } => collect_refs_in_expr(expr, globals, funcs, g_out, f_out),
            Stmt::If {
                cond,
                then_block,
                else_block,
                ..
            } => {
                collect_refs_in_expr(cond, globals, funcs, g_out, f_out);
                collect_refs_in_stmts(then_block, globals, funcs, g_out, f_out);
                collect_refs_in_stmts(else_block, globals, funcs, g_out, f_out);
            }
            Stmt::For {
                init,
                cond,
                update,
                body,
                ..
            } => {
                if let Some(i) = init {
                    collect_refs_in_stmts(std::slice::from_ref(i), globals, funcs, g_out, f_out);
                }
                if let Some(c) = cond {
                    collect_refs_in_expr(c, globals, funcs, g_out, f_out);
                }
                if let Some(u) = update {
                    collect_refs_in_stmts(std::slice::from_ref(u), globals, funcs, g_out, f_out);
                }
                collect_refs_in_stmts(body, globals, funcs, g_out, f_out);
            }
            Stmt::While { cond, body, .. } => {
                collect_refs_in_expr(cond, globals, funcs, g_out, f_out);
                collect_refs_in_stmts(body, globals, funcs, g_out, f_out);
            }
            Stmt::Loop { body, .. } => collect_refs_in_stmts(body, globals, funcs, g_out, f_out),
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    collect_refs_in_expr(v, globals, funcs, g_out, f_out);
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
        }
    }
}

fn collect_refs_in_expr<'a>(
    expr: &'a Expr,
    globals: &HashSet<&'a str>,
    funcs: &HashSet<&'a str>,
    g_out: &mut HashSet<&'a str>,
    f_out: &mut HashSet<&'a str>,
) {
    match expr {
        Expr::Ident(name) => {
            if let Some(&g) = globals.get(name.as_str()) {
                g_out.insert(g);
            }
        }
        Expr::Unary { expr: inner, .. } => {
            collect_refs_in_expr(inner, globals, funcs, g_out, f_out);
        }
        Expr::Binary { lhs, rhs, .. } => {
            collect_refs_in_expr(lhs, globals, funcs, g_out, f_out);
            collect_refs_in_expr(rhs, globals, funcs, g_out, f_out);
        }
        Expr::Member { base, .. } => collect_refs_in_expr(base, globals, funcs, g_out, f_out),
        Expr::Index { base, index } => {
            collect_refs_in_expr(base, globals, funcs, g_out, f_out);
            collect_refs_in_expr(index, globals, funcs, g_out, f_out);
        }
        Expr::TypeConstruct { args, .. } => {
            for a in args {
                collect_refs_in_expr(a, globals, funcs, g_out, f_out);
            }
        }
        Expr::Call { callee, args } => {
            if let Some(&f) = funcs.get(callee.as_str()) {
                f_out.insert(f);
            }
            for a in args {
                collect_refs_in_expr(a, globals, funcs, g_out, f_out);
            }
        }
        Expr::BoolLit(_) | Expr::IntLit(_) | Expr::UintLit(_) | Expr::FloatLit(_) => {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn helper_param_shadowing_global_is_not_duplicated() {
        let wgsl = r"
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> dst: array<vec4<f32>>;

fn blend(src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
    return src + dst;
}

@compute @workgroup_size(1, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    dst[gid.x] = blend(src[gid.x], dst[gid.x]);
}
";
        let msl = crate::compile_wgsl_to_msl(wgsl).unwrap_or_default();
        assert!(
            msl.contains("float4 blend(float4 src, float4 dst)"),
            "expected shadowed globals not to be appended: {msl}"
        );
    }
}
