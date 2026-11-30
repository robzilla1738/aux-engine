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
    let mut emitter = MslEmitter::new(module);
    emitter.emit_module();
    Ok(emitter.out)
}

struct MslEmitter<'a> {
    module: &'a ShaderModule,
    struct_names: HashSet<&'a str>,
    globals_by_name: HashMap<&'a str, &'a GlobalVar>,
    fn_globals: HashMap<&'a str, Vec<&'a str>>,
    stage_in_substitutions: HashMap<String, String>,
    stage_member_substitutions: HashMap<(String, String), String>,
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
            let ty_str =
                c.ty.as_ref()
                    .map_or_else(|| infer_const_msl_type(&c.init), msl_type);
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
                param_parts.push(msl_global_param(g, func.stage.is_some()));
            }
        }

        self.out.push_str(&param_parts.join(", "));
        self.out.push_str(") {\n");
        self.emit_stmts(&func.body, 1);
        self.out.push_str("}\n\n");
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
            }
            Stmt::Assign {
                target, op, value, ..
            } => {
                self.out.push_str(&pad);
                self.emit_expr(target, None);
                let _ = write!(self.out, " {} ", msl_assign_op(*op));
                self.emit_expr(value, None);
                self.out.push_str(";\n");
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
                self.emit_stmts(then_block, indent + 1);
                if else_block.is_empty() {
                    let _ = writeln!(self.out, "{pad}}}");
                } else {
                    let _ = writeln!(self.out, "{pad}}} else {{");
                    self.emit_stmts(else_block, indent + 1);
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
                self.emit_stmts(body, indent + 1);
                let _ = writeln!(self.out, "{pad}}}");
            }
            Stmt::While { cond, body, .. } => {
                let _ = write!(self.out, "{pad}while (");
                self.emit_expr(cond, None);
                self.out.push_str(") {\n");
                self.emit_stmts(body, indent + 1);
                let _ = writeln!(self.out, "{pad}}}");
            }
            Stmt::Loop { body, .. } => {
                let _ = writeln!(self.out, "{pad}while (true) {{");
                self.emit_stmts(body, indent + 1);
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
                let _ = write!(self.out, "{ty_str} {name}");
                if let Some(init_expr) = init {
                    self.out.push_str(" = ");
                    self.emit_expr(init_expr, None);
                }
            }
            Stmt::Let { name, ty, init, .. } => {
                let ty_str = ty.as_ref().map_or_else(|| "auto".to_owned(), msl_type);
                let _ = write!(self.out, "const {ty_str} {name} = ");
                self.emit_expr(init, None);
            }
            Stmt::Assign {
                target, op, value, ..
            } => {
                self.emit_expr(target, None);
                let _ = write!(self.out, " {} ", msl_assign_op(*op));
                self.emit_expr(value, None);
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
                if *op == BinaryOp::Mod && (looks_float(lhs) || looks_float(rhs)) {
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
            self.out.push_str(".get_width(), ");
            self.emit_expr(&args[0], None);
            self.out.push_str(".get_height())");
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

fn infer_const_msl_type(expr: &Expr) -> String {
    match expr {
        Expr::BoolLit(_) => "bool".to_owned(),
        Expr::IntLit(_) => "int".to_owned(),
        Expr::UintLit(_) => "uint".to_owned(),
        Expr::TypeConstruct { ty, .. } => msl_type(ty),
        _ => "float".to_owned(),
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
        collect_refs_in_stmts(&func.body, &global_set, &fn_set, &mut g_used, &mut f_called);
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
                .map(|s| s.iter().copied().collect())
                .unwrap_or_default();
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
