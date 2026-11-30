//! Clean-room `SPIR-V 1.5` binary emitter and structural binary validator.
//!
//! Spec: Khronos SPIR-V Specification Version 1.5, Revision 4

use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::ir::{
    AddressSpace, AssignOp, BinaryOp, Builtin, DiagnosticKind, Expr, Function, GlobalVar,
    Interpolation, IoBinding, ScalarType, ShaderDiagnostic, ShaderError, ShaderModule, ShaderStage,
    Stmt, StructDef, Type, UnaryOp,
};
use crate::validate::validate_module;

/// Standard SPIR-V binary magic number (`0x07230203`).
pub const SPIRV_MAGIC: u32 = 0x0723_0203;
/// Emitted SPIR-V version word (`1.5`).
pub const SPIRV_VERSION_1_5: u32 = 0x0001_0500;
const AE_GENERATOR_ID: u32 = 0x0041_4501;

// SPIR-V opcodes
const OP_NAME: u16 = 5;
const OP_EXT_INST_IMPORT: u16 = 11;
const OP_EXT_INST: u16 = 12;
const OP_MEMORY_MODEL: u16 = 14;
const OP_ENTRY_POINT: u16 = 15;
const OP_EXECUTION_MODE: u16 = 16;
const OP_CAPABILITY: u16 = 17;
const OP_TYPE_VOID: u16 = 19;
const OP_TYPE_BOOL: u16 = 20;
const OP_TYPE_INT: u16 = 21;
const OP_TYPE_FLOAT: u16 = 22;
const OP_TYPE_VECTOR: u16 = 23;
const OP_TYPE_MATRIX: u16 = 24;
const OP_TYPE_IMAGE: u16 = 25;
const OP_TYPE_SAMPLER: u16 = 26;
const OP_TYPE_SAMPLED_IMAGE: u16 = 27;
const OP_TYPE_ARRAY: u16 = 28;
const OP_TYPE_RUNTIME_ARRAY: u16 = 29;
const OP_TYPE_STRUCT: u16 = 30;
const OP_TYPE_POINTER: u16 = 32;
const OP_TYPE_FUNCTION: u16 = 33;
const OP_CONSTANT_TRUE: u16 = 41;
const OP_CONSTANT_FALSE: u16 = 42;
const OP_CONSTANT: u16 = 43;
const OP_CONSTANT_COMPOSITE: u16 = 44;
const OP_CONSTANT_NULL: u16 = 46;
const OP_FUNCTION: u16 = 54;
const OP_FUNCTION_PARAMETER: u16 = 55;
const OP_FUNCTION_END: u16 = 56;
const OP_FUNCTION_CALL: u16 = 57;
const OP_VARIABLE: u16 = 59;
const OP_LOAD: u16 = 61;
const OP_STORE: u16 = 62;
const OP_ACCESS_CHAIN: u16 = 65;
const OP_DECORATE: u16 = 71;
const OP_MEMBER_DECORATE: u16 = 72;
const OP_VECTOR_EXTRACT_DYNAMIC: u16 = 77;
const OP_VECTOR_SHUFFLE: u16 = 79;
const OP_COMPOSITE_CONSTRUCT: u16 = 80;
const OP_COMPOSITE_EXTRACT: u16 = 81;
const OP_SAMPLED_IMAGE: u16 = 86;
const OP_IMAGE_SAMPLE_IMPLICIT_LOD: u16 = 87;
const OP_IMAGE_FETCH: u16 = 95;
const OP_CONVERT_F_TO_U: u16 = 109;
const OP_CONVERT_F_TO_S: u16 = 110;
const OP_CONVERT_S_TO_F: u16 = 111;
const OP_CONVERT_U_TO_F: u16 = 112;
const OP_BITCAST: u16 = 124;
const OP_S_NEGATE: u16 = 126;
const OP_F_NEGATE: u16 = 127;
const OP_I_ADD: u16 = 128;
const OP_F_ADD: u16 = 129;
const OP_I_SUB: u16 = 130;
const OP_F_SUB: u16 = 131;
const OP_I_MUL: u16 = 132;
const OP_F_MUL: u16 = 133;
const OP_U_DIV: u16 = 134;
const OP_S_DIV: u16 = 135;
const OP_F_DIV: u16 = 136;
const OP_U_MOD: u16 = 137;
const OP_S_REM: u16 = 138;
const OP_F_MOD: u16 = 141;
const OP_VECTOR_TIMES_SCALAR: u16 = 142;
const OP_MATRIX_TIMES_VECTOR: u16 = 145;
const OP_MATRIX_TIMES_MATRIX: u16 = 146;
const OP_DOT: u16 = 148;
const OP_LOGICAL_OR: u16 = 166;
const OP_LOGICAL_AND: u16 = 167;
const OP_LOGICAL_NOT: u16 = 168;
const OP_SELECT: u16 = 169;
const OP_I_EQUAL: u16 = 170;
const OP_I_NOT_EQUAL: u16 = 171;
const OP_U_GREATER_THAN: u16 = 172;
const OP_S_GREATER_THAN: u16 = 173;
const OP_U_GREATER_THAN_EQUAL: u16 = 174;
const OP_S_GREATER_THAN_EQUAL: u16 = 175;
const OP_U_LESS_THAN: u16 = 176;
const OP_S_LESS_THAN: u16 = 177;
const OP_U_LESS_THAN_EQUAL: u16 = 178;
const OP_S_LESS_THAN_EQUAL: u16 = 179;
const OP_F_ORD_EQUAL: u16 = 180;
const OP_F_ORD_NOT_EQUAL: u16 = 182;
const OP_F_ORD_LESS_THAN: u16 = 184;
const OP_F_ORD_GREATER_THAN: u16 = 186;
const OP_F_ORD_LESS_THAN_EQUAL: u16 = 188;
const OP_F_ORD_GREATER_THAN_EQUAL: u16 = 190;
const OP_SHIFT_RIGHT_LOGICAL: u16 = 194;
const OP_SHIFT_RIGHT_ARITHMETIC: u16 = 195;
const OP_SHIFT_LEFT_LOGICAL: u16 = 196;
const OP_BITWISE_OR: u16 = 197;
const OP_BITWISE_XOR: u16 = 198;
const OP_BITWISE_AND: u16 = 199;
const OP_NOT: u16 = 200;
const OP_LOOP_MERGE: u16 = 246;
const OP_SELECTION_MERGE: u16 = 247;
const OP_LABEL: u16 = 248;
const OP_BRANCH: u16 = 249;
const OP_BRANCH_CONDITIONAL: u16 = 250;
const OP_SWITCH: u16 = 251;
const OP_KILL: u16 = 252;
const OP_RETURN: u16 = 253;
const OP_RETURN_VALUE: u16 = 254;
const OP_UNREACHABLE: u16 = 255;
const OP_TERMINATE_INVOCATION: u16 = 4416;

// Storage classes
const SC_UNIFORM_CONSTANT: u32 = 0;
const SC_INPUT: u32 = 1;
const SC_UNIFORM: u32 = 2;
const SC_OUTPUT: u32 = 3;
const SC_WORKGROUP: u32 = 4;
const SC_PRIVATE: u32 = 6;
const SC_FUNCTION: u32 = 7;
const SC_STORAGE_BUFFER: u32 = 12;

// Decorations
const DEC_BLOCK: u32 = 2;
const DEC_ARRAY_STRIDE: u32 = 6;
const DEC_BUILTIN: u32 = 11;
const DEC_FLAT: u32 = 14;
const DEC_NON_WRITABLE: u32 = 24;
const DEC_LOCATION: u32 = 30;
const DEC_BINDING: u32 = 33;
const DEC_DESCRIPTOR_SET: u32 = 34;
const DEC_OFFSET: u32 = 35;

/// Summary produced by [`validate_spirv`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpirvSummary {
    /// Major SPIR-V version number.
    pub version_major: u8,
    /// Minor SPIR-V version number.
    pub version_minor: u8,
    /// SSA ID upper bound from header.
    pub bound: u32,
    /// Total number of decoded SPIR-V instructions.
    pub instruction_count: usize,
    /// Declared entry-point names.
    pub entry_points: Vec<String>,
}

/// Structural binary validation error for `SPIR-V` modules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpirvValidationError {
    /// Word offset in the SPIR-V stream where the violation occurred.
    pub word_offset: usize,
    /// Human-readable reason.
    pub message: String,
}

impl fmt::Display for SpirvValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SPIR-V validation error at word {}: {}",
            self.word_offset, self.message
        )
    }
}

impl std::error::Error for SpirvValidationError {}

/// Emits a validated `SPIR-V 1.5` binary word stream from a [`ShaderModule`].
///
/// Spec: Khronos SPIR-V 1.5 §2.3–§2.4
///
/// # Errors
/// Returns [`ShaderError`] if module validation or SPIR-V emission fails.
pub fn emit_spirv(module: &ShaderModule) -> Result<Vec<u32>, ShaderError> {
    let _validated = validate_module(module)?;
    preflight_spirv_codegen(module)?;
    let mut builder = SpirvBuilder::new(module);
    builder.build();
    let words = builder.assemble();
    validate_spirv(&words).map_err(|err| {
        ShaderError::single(ShaderDiagnostic::new(
            DiagnosticKind::Codegen,
            format!("internal SPIR-V self-validation failed: {err}"),
        ))
    })?;
    Ok(words)
}

fn codegen_error(message: impl Into<String>) -> ShaderError {
    ShaderError::single(ShaderDiagnostic::new(DiagnosticKind::Codegen, message))
}

/// Explicitly rejects valid IR forms this backend cannot yet lower correctly.
/// This is deliberately a hard compile error, never silent zero substitution.
fn preflight_spirv_codegen(module: &ShaderModule) -> Result<(), ShaderError> {
    for constant in &module.consts {
        if !supported_const_expr(&constant.init, module) {
            return Err(codegen_error(format!(
                "SPIR-V backend cannot yet constant-evaluate initializer for '{}'; non-literal aggregate/member/index/call const expressions are explicitly unsupported",
                constant.name
            )));
        }
    }
    for global in &module.globals {
        if let Some(init) = &global.init
            && !supported_const_expr(init, module)
        {
            return Err(codegen_error(format!(
                "SPIR-V backend cannot yet constant-evaluate initializer for global '{}'",
                global.name
            )));
        }
    }
    for func in &module.functions {
        preflight_stmts(&func.body, module)?;
    }
    Ok(())
}

fn supported_const_expr(expr: &Expr, module: &ShaderModule) -> bool {
    match expr {
        Expr::BoolLit(_) | Expr::IntLit(_) | Expr::UintLit(_) | Expr::FloatLit(_) => true,
        Expr::Ident(name) => module.consts.iter().any(|constant| constant.name == *name),
        Expr::Unary { expr, .. } => supported_const_expr(expr, module),
        Expr::Binary { lhs, rhs, .. } => scalar_shaped_const(lhs) && scalar_shaped_const(rhs),
        Expr::TypeConstruct { args, .. } => {
            args.iter().all(|arg| supported_const_expr(arg, module))
        }
        _ => false,
    }
}

fn scalar_shaped_const(expr: &Expr) -> bool {
    match expr {
        Expr::BoolLit(_) | Expr::IntLit(_) | Expr::UintLit(_) | Expr::FloatLit(_) => true,
        Expr::Unary { expr, .. } => scalar_shaped_const(expr),
        Expr::Binary { lhs, rhs, .. } => scalar_shaped_const(lhs) && scalar_shaped_const(rhs),
        _ => false,
    }
}

fn preflight_stmts(stmts: &[Stmt], module: &ShaderModule) -> Result<(), ShaderError> {
    for stmt in stmts {
        match stmt {
            Stmt::Let { init, .. } => preflight_expr(init, module)?,
            Stmt::Var { init, .. } => {
                if let Some(init) = init {
                    preflight_expr(init, module)?;
                }
            }
            Stmt::Assign { target, value, .. } => {
                preflight_expr(target, module)?;
                preflight_expr(value, module)?;
            }
            Stmt::Expr { expr, .. } => preflight_expr(expr, module)?,
            Stmt::If {
                cond,
                then_block,
                else_block,
                ..
            } => {
                preflight_expr(cond, module)?;
                preflight_stmts(then_block, module)?;
                preflight_stmts(else_block, module)?;
            }
            Stmt::For {
                init,
                cond,
                update,
                body,
                ..
            } => {
                if let Some(init) = init {
                    preflight_stmts(std::slice::from_ref(init), module)?;
                }
                if let Some(cond) = cond {
                    preflight_expr(cond, module)?;
                }
                if let Some(update) = update {
                    preflight_stmts(std::slice::from_ref(update), module)?;
                }
                preflight_stmts(body, module)?;
            }
            Stmt::While { cond, body, .. } => {
                preflight_expr(cond, module)?;
                preflight_stmts(body, module)?;
            }
            Stmt::Loop { body, .. } => preflight_stmts(body, module)?,
            Stmt::Return { value, .. } => {
                if let Some(value) = value {
                    preflight_expr(value, module)?;
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
        }
    }
    Ok(())
}

fn preflight_expr(expr: &Expr, module: &ShaderModule) -> Result<(), ShaderError> {
    match expr {
        Expr::Index { base, index } => {
            let rvalue_array_or_matrix = match base.as_ref() {
                Expr::TypeConstruct { ty, .. } => {
                    matches!(ty, Type::Array { .. } | Type::Matrix { .. })
                }
                Expr::Call { callee, .. } => module.find_function(callee).is_some_and(|func| {
                    matches!(func.return_type, Type::Array { .. } | Type::Matrix { .. })
                }),
                _ => false,
            };
            if rvalue_array_or_matrix {
                return Err(codegen_error(
                    "SPIR-V backend explicitly rejects dynamic/constant indexing of rvalue arrays and matrices until temporary composite lowering is implemented",
                ));
            }
            preflight_expr(base, module)?;
            preflight_expr(index, module)?;
        }
        Expr::Unary { expr, .. } => preflight_expr(expr, module)?,
        Expr::Binary { lhs, rhs, .. } => {
            preflight_expr(lhs, module)?;
            preflight_expr(rhs, module)?;
        }
        Expr::Member { base, .. } => preflight_expr(base, module)?,
        Expr::TypeConstruct { args, .. } | Expr::Call { args, .. } => {
            for arg in args {
                preflight_expr(arg, module)?;
            }
        }
        Expr::BoolLit(_)
        | Expr::IntLit(_)
        | Expr::UintLit(_)
        | Expr::FloatLit(_)
        | Expr::Ident(_) => {}
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TypeKey {
    Void,
    Bool,
    I32,
    U32,
    F32,
    Vector(u8, ScalarType),
    Matrix(u8, u8, ScalarType),
    Array(Box<Self>, u32),
    RuntimeArray(Box<Self>),
    Struct(String),
    WrapperStruct(String),
    Image2d(ScalarType),
    Sampler,
    SampledImage(ScalarType),
    Pointer(u32, Box<Self>),
    Function(Box<Self>, Vec<Self>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ConstKey {
    Bool(bool),
    I32(i32),
    U32(u32),
    F32(u32),
}

#[derive(Debug, Clone)]
struct LocalSlot {
    ptr_id: u32,
    ty: Type,
    storage_class: u32,
    wrapped_in_struct: bool,
}

#[derive(Debug, Clone)]
struct EntryIoVar {
    var_id: u32,
    ty: Type,
    field_name: Option<String>,
}

struct SpirvBuilder<'a> {
    module: &'a ShaderModule,
    next_id: u32,
    glsl_ext_id: u32,
    entries: Vec<u32>,
    exec_modes: Vec<u32>,
    names: Vec<u32>,
    annotations: Vec<u32>,
    types_consts_globals: Vec<u32>,
    functions: Vec<u32>,
    type_cache: HashMap<TypeKey, u32>,
    const_cache: HashMap<ConstKey, u32>,
    struct_defs: HashMap<&'a str, &'a StructDef>,
    global_slots: HashMap<String, LocalSlot>,
    const_values: HashMap<String, (u32, Type)>,
    fn_ids: HashMap<String, u32>,
    fn_sigs: HashMap<String, (Type, Vec<Type>)>,
}

impl<'a> SpirvBuilder<'a> {
    fn new(module: &'a ShaderModule) -> Self {
        let struct_defs = module
            .structs
            .iter()
            .map(|s| (s.name.as_str(), s))
            .collect();
        Self {
            module,
            next_id: 1,
            glsl_ext_id: 0,
            entries: Vec::new(),
            exec_modes: Vec::new(),
            names: Vec::new(),
            annotations: Vec::new(),
            types_consts_globals: Vec::new(),
            functions: Vec::new(),
            type_cache: HashMap::new(),
            const_cache: HashMap::new(),
            struct_defs,
            global_slots: HashMap::new(),
            const_values: HashMap::new(),
            fn_ids: HashMap::new(),
            fn_sigs: HashMap::new(),
        }
    }

    const fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn build(&mut self) {
        self.glsl_ext_id = self.alloc_id();

        // Pre-declare structs and constants.
        for s in &self.module.structs {
            let _ = self.type_id(&Type::Struct(s.name.clone()));
        }
        for c in &self.module.consts {
            let (cid, cty) = self.eval_const_expr(&c.init, c.ty.as_ref());
            self.const_values.insert(c.name.clone(), (cid, cty));
        }

        // Emit module-scope resource/global variables.
        for g in &self.module.globals {
            self.emit_global_var(g);
        }

        // Pre-allocate function IDs so calls work regardless of declaration order.
        for func in &self.module.functions {
            let fid = self.alloc_id();
            self.fn_ids.insert(func.name.clone(), fid);
            let param_tys = func.params.iter().map(|p| p.ty.clone()).collect();
            self.fn_sigs
                .insert(func.name.clone(), (func.return_type.clone(), param_tys));
        }

        for func in &self.module.functions {
            self.emit_function(func);
        }
    }

    fn assemble(self) -> Vec<u32> {
        let mut out = Vec::with_capacity(
            32 + self.entries.len()
                + self.exec_modes.len()
                + self.names.len()
                + self.annotations.len()
                + self.types_consts_globals.len()
                + self.functions.len(),
        );
        // Header
        out.push(SPIRV_MAGIC);
        out.push(SPIRV_VERSION_1_5);
        out.push(AE_GENERATOR_ID);
        out.push(self.next_id);
        out.push(0);

        // Capability + ExtInstImport + MemoryModel
        push_inst(&mut out, OP_CAPABILITY, &[1]); // Capability Shader
        let mut ext_ops = vec![self.glsl_ext_id];
        encode_string_words("GLSL.std.450", &mut ext_ops);
        push_inst(&mut out, OP_EXT_INST_IMPORT, &ext_ops);
        push_inst(&mut out, OP_MEMORY_MODEL, &[0, 1]); // Logical, GLSL450

        out.extend_from_slice(&self.entries);
        out.extend_from_slice(&self.exec_modes);
        out.extend_from_slice(&self.names);
        out.extend_from_slice(&self.annotations);
        out.extend_from_slice(&self.types_consts_globals);
        out.extend_from_slice(&self.functions);
        out
    }

    fn emit_global_var(&mut self, g: &GlobalVar) {
        let storage_class = match g.address_space {
            AddressSpace::Uniform => SC_UNIFORM,
            AddressSpace::Storage { .. } => SC_STORAGE_BUFFER,
            AddressSpace::Handle => SC_UNIFORM_CONSTANT,
            AddressSpace::Workgroup => SC_WORKGROUP,
            AddressSpace::Private => SC_PRIVATE,
        };

        // Uniform/Storage buffers require a Block-decorated struct in SPIR-V.
        let needs_block_wrap = matches!(
            g.address_space,
            AddressSpace::Uniform | AddressSpace::Storage { .. }
        );
        let (pointee_key, wrapped) = if needs_block_wrap {
            if let Type::Struct(ref sname) = g.ty {
                let sid = self.type_id(&g.ty);
                self.decorate_block_struct(sid, sname);
                (TypeKey::Struct(sname.clone()), false)
            } else {
                let wrap_name = format!("_ae_block_{}", g.name);
                let inner_id = self.type_id(&g.ty);
                let wrap_id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_STRUCT,
                    &[wrap_id, inner_id],
                );
                push_inst(&mut self.annotations, OP_DECORATE, &[wrap_id, DEC_BLOCK]);
                push_inst(
                    &mut self.annotations,
                    OP_MEMBER_DECORATE,
                    &[wrap_id, 0, DEC_OFFSET, 0],
                );
                let key = TypeKey::WrapperStruct(wrap_name);
                self.type_cache.insert(key.clone(), wrap_id);
                (key, true)
            }
        } else {
            let _ = self.type_id(&g.ty);
            (type_to_key(&g.ty), false)
        };

        let ptr_ty_id = self.ptr_type_id_from_key(storage_class, pointee_key);
        let var_id = self.alloc_id();
        push_inst(
            &mut self.types_consts_globals,
            OP_VARIABLE,
            &[ptr_ty_id, var_id, storage_class],
        );
        self.emit_name(var_id, &g.name);

        if let Some(binding) = g.binding {
            push_inst(
                &mut self.annotations,
                OP_DECORATE,
                &[var_id, DEC_DESCRIPTOR_SET, binding.group],
            );
            push_inst(
                &mut self.annotations,
                OP_DECORATE,
                &[var_id, DEC_BINDING, binding.binding],
            );
        }
        if matches!(g.address_space, AddressSpace::Storage { read_write: false }) {
            push_inst(
                &mut self.annotations,
                OP_DECORATE,
                &[var_id, DEC_NON_WRITABLE],
            );
        }

        self.global_slots.insert(
            g.name.clone(),
            LocalSlot {
                ptr_id: var_id,
                ty: g.ty.clone(),
                storage_class,
                wrapped_in_struct: wrapped,
            },
        );
    }

    fn decorate_block_struct(&mut self, struct_id: u32, sname: &str) {
        push_inst(&mut self.annotations, OP_DECORATE, &[struct_id, DEC_BLOCK]);
        if let Some(sdef) = self.struct_defs.get(sname).copied() {
            let mut offset = 0u32;
            for (idx, field) in sdef.fields.iter().enumerate() {
                let align = std430_align(&field.ty, &self.struct_defs);
                offset = align_up(offset, align);
                let member_idx = u32::try_from(idx).unwrap_or(0);
                push_inst(
                    &mut self.annotations,
                    OP_MEMBER_DECORATE,
                    &[struct_id, member_idx, DEC_OFFSET, offset],
                );
                offset = offset.saturating_add(std430_size(&field.ty, &self.struct_defs));
            }
        }
    }

    fn emit_function(&mut self, func: &Function) {
        let Some(&fid) = self.fn_ids.get(&func.name) else {
            return;
        };
        self.emit_name(fid, &func.name);

        if let Some(stage) = func.stage {
            self.emit_entry_function(func, fid, stage);
            return;
        }

        let ret_ty_id = self.type_id(&func.return_type);
        let param_keys: Vec<TypeKey> = func.params.iter().map(|p| type_to_key(&p.ty)).collect();
        let ret_key = type_to_key(&func.return_type);
        let fn_ty_id = self.fn_type_id(ret_key, param_keys);

        let mut fn_body_pre = Vec::new();
        let mut fn_locals = Vec::new();
        let mut fn_insts = Vec::new();

        push_inst(
            &mut fn_body_pre,
            OP_FUNCTION,
            &[ret_ty_id, fid, 0, fn_ty_id],
        );

        let mut scope = HashMap::new();
        for p in &func.params {
            let p_ty_id = self.type_id(&p.ty);
            let p_id = self.alloc_id();
            push_inst(&mut fn_body_pre, OP_FUNCTION_PARAMETER, &[p_ty_id, p_id]);
            let local_ptr = self.alloc_local_var(&p.ty, &mut fn_locals);
            push_inst(&mut fn_insts, OP_STORE, &[local_ptr, p_id]);
            scope.insert(
                p.name.clone(),
                LocalSlot {
                    ptr_id: local_ptr,
                    ty: p.ty.clone(),
                    storage_class: SC_FUNCTION,
                    wrapped_in_struct: false,
                },
            );
        }

        let entry_label = self.alloc_id();
        let mut scopes = vec![scope];
        let mut terminated = false;
        self.emit_stmts(
            &func.body,
            &mut scopes,
            &mut fn_locals,
            &mut fn_insts,
            &func.return_type,
            None,
            None,
            &mut terminated,
        );
        if !terminated {
            if func.return_type == Type::Void {
                push_inst(&mut fn_insts, OP_RETURN, &[]);
            } else {
                let zero = self.zero_value(&func.return_type, &mut fn_insts);
                push_inst(&mut fn_insts, OP_RETURN_VALUE, &[zero]);
            }
        }

        self.functions.extend_from_slice(&fn_body_pre);
        push_inst(&mut self.functions, OP_LABEL, &[entry_label]);
        self.functions.extend_from_slice(&fn_locals);
        self.functions.extend_from_slice(&fn_insts);
        push_inst(&mut self.functions, OP_FUNCTION_END, &[]);
    }

    #[allow(clippy::too_many_lines)]
    fn emit_entry_function(&mut self, func: &Function, fid: u32, stage: ShaderStage) {
        let void_id = self.type_id(&Type::Void);
        let fn_ty_id = self.fn_type_id(TypeKey::Void, Vec::new());

        let mut interface_ids = Vec::new();
        let mut fn_locals = Vec::new();
        let mut fn_insts = Vec::new();
        let mut scope = HashMap::new();

        // Create Input interface variables for entry parameters.
        for p in &func.params {
            if let Type::Struct(sname) = &p.ty
                && p.binding.is_none()
            {
                let local_ptr = self.alloc_local_var(&p.ty, &mut fn_locals);
                if let Some(sdef) = self.struct_defs.get(sname.as_str()).copied() {
                    let fields = sdef.fields.clone();
                    for (idx, field) in fields.iter().enumerate() {
                        let iv = self.alloc_interface_var(SC_INPUT, &field.ty, field.binding);
                        interface_ids.push(iv);
                        let field_ty_id = self.type_id(&field.ty);
                        let loaded = self.alloc_id();
                        push_inst(&mut fn_insts, OP_LOAD, &[field_ty_id, loaded, iv]);
                        let idx_const = self.const_i32(i32::try_from(idx).unwrap_or(0));
                        let f_ptr_ty = self.ptr_type_id(SC_FUNCTION, &field.ty);
                        let gep = self.alloc_id();
                        push_inst(
                            &mut fn_insts,
                            OP_ACCESS_CHAIN,
                            &[f_ptr_ty, gep, local_ptr, idx_const],
                        );
                        push_inst(&mut fn_insts, OP_STORE, &[gep, loaded]);
                    }
                }
                scope.insert(
                    p.name.clone(),
                    LocalSlot {
                        ptr_id: local_ptr,
                        ty: p.ty.clone(),
                        storage_class: SC_FUNCTION,
                        wrapped_in_struct: false,
                    },
                );
            } else {
                let iv = self.alloc_interface_var(SC_INPUT, &p.ty, p.binding);
                interface_ids.push(iv);
                scope.insert(
                    p.name.clone(),
                    LocalSlot {
                        ptr_id: iv,
                        ty: p.ty.clone(),
                        storage_class: SC_INPUT,
                        wrapped_in_struct: false,
                    },
                );
            }
        }

        // Create Output interface variables for entry return value.
        let mut output_vars = Vec::new();
        if func.return_type != Type::Void {
            if let Type::Struct(sname) = &func.return_type
                && func.return_binding.is_none()
            {
                if let Some(sdef) = self.struct_defs.get(sname.as_str()).copied() {
                    let fields = sdef.fields.clone();
                    for field in fields {
                        let ov = self.alloc_interface_var(SC_OUTPUT, &field.ty, field.binding);
                        interface_ids.push(ov);
                        output_vars.push(EntryIoVar {
                            var_id: ov,
                            ty: field.ty,
                            field_name: Some(field.name),
                        });
                    }
                }
            } else {
                let ov =
                    self.alloc_interface_var(SC_OUTPUT, &func.return_type, func.return_binding);
                interface_ids.push(ov);
                output_vars.push(EntryIoVar {
                    var_id: ov,
                    ty: func.return_type.clone(),
                    field_name: None,
                });
            }
        }

        // OpEntryPoint + OpExecutionMode
        let exec_model = match stage {
            ShaderStage::Vertex => 0,
            ShaderStage::Fragment => 4,
            ShaderStage::Compute => 5,
        };
        let mut ep_ops = vec![exec_model, fid];
        encode_string_words(&func.name, &mut ep_ops);
        ep_ops.extend_from_slice(&interface_ids);
        push_inst(&mut self.entries, OP_ENTRY_POINT, &ep_ops);

        match stage {
            ShaderStage::Fragment => {
                push_inst(&mut self.exec_modes, OP_EXECUTION_MODE, &[fid, 7]); // OriginUpperLeft
            }
            ShaderStage::Compute => {
                let [x, y, z] = func.workgroup_size.unwrap_or([1, 1, 1]);
                push_inst(&mut self.exec_modes, OP_EXECUTION_MODE, &[fid, 17, x, y, z]);
            }
            ShaderStage::Vertex => {}
        }

        let entry_label = self.alloc_id();
        let mut scopes = vec![scope];
        let mut terminated = false;
        self.emit_stmts(
            &func.body,
            &mut scopes,
            &mut fn_locals,
            &mut fn_insts,
            &func.return_type,
            Some(&output_vars),
            None,
            &mut terminated,
        );
        if !terminated {
            push_inst(&mut fn_insts, OP_RETURN, &[]);
        }

        push_inst(
            &mut self.functions,
            OP_FUNCTION,
            &[void_id, fid, 0, fn_ty_id],
        );
        push_inst(&mut self.functions, OP_LABEL, &[entry_label]);
        self.functions.extend_from_slice(&fn_locals);
        self.functions.extend_from_slice(&fn_insts);
        push_inst(&mut self.functions, OP_FUNCTION_END, &[]);
    }

    fn alloc_interface_var(
        &mut self,
        storage_class: u32,
        ty: &Type,
        binding: Option<IoBinding>,
    ) -> u32 {
        let ptr_ty = self.ptr_type_id(storage_class, ty);
        let var_id = self.alloc_id();
        push_inst(
            &mut self.types_consts_globals,
            OP_VARIABLE,
            &[ptr_ty, var_id, storage_class],
        );
        if let Some(b) = binding {
            match b {
                IoBinding::Builtin(builtin) => {
                    push_inst(
                        &mut self.annotations,
                        OP_DECORATE,
                        &[var_id, DEC_BUILTIN, spirv_builtin_id(builtin)],
                    );
                }
                IoBinding::Location {
                    index,
                    interpolation,
                } => {
                    push_inst(
                        &mut self.annotations,
                        OP_DECORATE,
                        &[var_id, DEC_LOCATION, index],
                    );
                    if interpolation == Some(Interpolation::Flat) {
                        push_inst(&mut self.annotations, OP_DECORATE, &[var_id, DEC_FLAT]);
                    }
                }
            }
        }
        var_id
    }

    fn alloc_local_var(&mut self, ty: &Type, fn_locals: &mut Vec<u32>) -> u32 {
        let ptr_ty = self.ptr_type_id(SC_FUNCTION, ty);
        let id = self.alloc_id();
        push_inst(fn_locals, OP_VARIABLE, &[ptr_ty, id, SC_FUNCTION]);
        id
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_stmts(
        &mut self,
        stmts: &[Stmt],
        scopes: &mut Vec<HashMap<String, LocalSlot>>,
        fn_locals: &mut Vec<u32>,
        insts: &mut Vec<u32>,
        ret_ty: &Type,
        entry_outputs: Option<&[EntryIoVar]>,
        loop_targets: Option<(u32, u32)>,
        terminated: &mut bool,
    ) {
        for stmt in stmts {
            if *terminated {
                break;
            }
            self.emit_stmt(
                stmt,
                scopes,
                fn_locals,
                insts,
                ret_ty,
                entry_outputs,
                loop_targets,
                terminated,
            );
        }
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn emit_stmt(
        &mut self,
        stmt: &Stmt,
        scopes: &mut Vec<HashMap<String, LocalSlot>>,
        fn_locals: &mut Vec<u32>,
        insts: &mut Vec<u32>,
        ret_ty: &Type,
        entry_outputs: Option<&[EntryIoVar]>,
        loop_targets: Option<(u32, u32)>,
        terminated: &mut bool,
    ) {
        match stmt {
            Stmt::Let { name, ty, init, .. } => {
                let (val_id, val_ty) = self.emit_expr(init, scopes, insts);
                let final_ty = ty.clone().unwrap_or(val_ty.clone());
                let coerced = self.coerce_scalar(val_id, &val_ty, &final_ty, insts);
                let ptr = self.alloc_local_var(&final_ty, fn_locals);
                push_inst(insts, OP_STORE, &[ptr, coerced]);
                if let Some(scope) = scopes.last_mut() {
                    scope.insert(
                        name.clone(),
                        LocalSlot {
                            ptr_id: ptr,
                            ty: final_ty,
                            storage_class: SC_FUNCTION,
                            wrapped_in_struct: false,
                        },
                    );
                }
            }
            Stmt::Var { name, ty, init, .. } => {
                let (init_val, final_ty) = if let Some(expr) = init {
                    let (v, vt) = self.emit_expr(expr, scopes, insts);
                    let target = ty.clone().unwrap_or(vt.clone());
                    let coerced = self.coerce_scalar(v, &vt, &target, insts);
                    (Some(coerced), target)
                } else {
                    let target = ty.clone().unwrap_or(Type::Scalar(ScalarType::F32));
                    (None, target)
                };
                let ptr = self.alloc_local_var(&final_ty, fn_locals);
                let v = init_val.unwrap_or_else(|| self.zero_value(&final_ty, insts));
                push_inst(insts, OP_STORE, &[ptr, v]);
                if let Some(scope) = scopes.last_mut() {
                    scope.insert(
                        name.clone(),
                        LocalSlot {
                            ptr_id: ptr,
                            ty: final_ty,
                            storage_class: SC_FUNCTION,
                            wrapped_in_struct: false,
                        },
                    );
                }
            }
            Stmt::Assign {
                target, op, value, ..
            } => {
                if let Some((ptr_id, target_ty)) = self.emit_lvalue(target, scopes, insts) {
                    let (rhs_id, rhs_ty) = self.emit_expr(value, scopes, insts);
                    let rhs_coerced = self.coerce_scalar(rhs_id, &rhs_ty, &target_ty, insts);
                    let store_val = if *op == AssignOp::Assign {
                        rhs_coerced
                    } else {
                        let ty_id = self.type_id(&target_ty);
                        let lhs_val = self.alloc_id();
                        push_inst(insts, OP_LOAD, &[ty_id, lhs_val, ptr_id]);
                        let binop = assign_to_binop(*op);
                        self.emit_binop(binop, lhs_val, &target_ty, rhs_coerced, &target_ty, insts)
                            .0
                    };
                    push_inst(insts, OP_STORE, &[ptr_id, store_val]);
                }
            }
            Stmt::Expr { expr, .. } => {
                let _ = self.emit_expr(expr, scopes, insts);
            }
            Stmt::If {
                cond,
                then_block,
                else_block,
                ..
            } => {
                let (cond_id, _) = self.emit_expr(cond, scopes, insts);
                let then_lbl = self.alloc_id();
                let merge_lbl = self.alloc_id();
                let else_lbl = if else_block.is_empty() {
                    merge_lbl
                } else {
                    self.alloc_id()
                };
                push_inst(insts, OP_SELECTION_MERGE, &[merge_lbl, 0]);
                push_inst(insts, OP_BRANCH_CONDITIONAL, &[cond_id, then_lbl, else_lbl]);

                push_inst(insts, OP_LABEL, &[then_lbl]);
                scopes.push(HashMap::new());
                let mut then_term = false;
                self.emit_stmts(
                    then_block,
                    scopes,
                    fn_locals,
                    insts,
                    ret_ty,
                    entry_outputs,
                    loop_targets,
                    &mut then_term,
                );
                scopes.pop();
                if !then_term {
                    push_inst(insts, OP_BRANCH, &[merge_lbl]);
                }

                if !else_block.is_empty() {
                    push_inst(insts, OP_LABEL, &[else_lbl]);
                    scopes.push(HashMap::new());
                    let mut else_term = false;
                    self.emit_stmts(
                        else_block,
                        scopes,
                        fn_locals,
                        insts,
                        ret_ty,
                        entry_outputs,
                        loop_targets,
                        &mut else_term,
                    );
                    scopes.pop();
                    if !else_term {
                        push_inst(insts, OP_BRANCH, &[merge_lbl]);
                    }
                }
                push_inst(insts, OP_LABEL, &[merge_lbl]);
            }
            Stmt::For {
                init,
                cond,
                update,
                body,
                ..
            } => {
                scopes.push(HashMap::new());
                if let Some(init_stmt) = init {
                    self.emit_stmt(
                        init_stmt,
                        scopes,
                        fn_locals,
                        insts,
                        ret_ty,
                        entry_outputs,
                        loop_targets,
                        terminated,
                    );
                }
                let header_lbl = self.alloc_id();
                let body_lbl = self.alloc_id();
                let cont_lbl = self.alloc_id();
                let merge_lbl = self.alloc_id();

                push_inst(insts, OP_BRANCH, &[header_lbl]);
                push_inst(insts, OP_LABEL, &[header_lbl]);
                push_inst(insts, OP_LOOP_MERGE, &[merge_lbl, cont_lbl, 0]);
                if let Some(c) = cond {
                    let (cid, _) = self.emit_expr(c, scopes, insts);
                    push_inst(insts, OP_BRANCH_CONDITIONAL, &[cid, body_lbl, merge_lbl]);
                } else {
                    push_inst(insts, OP_BRANCH, &[body_lbl]);
                }

                push_inst(insts, OP_LABEL, &[body_lbl]);
                let mut body_term = false;
                self.emit_stmts(
                    body,
                    scopes,
                    fn_locals,
                    insts,
                    ret_ty,
                    entry_outputs,
                    Some((merge_lbl, cont_lbl)),
                    &mut body_term,
                );
                if !body_term {
                    push_inst(insts, OP_BRANCH, &[cont_lbl]);
                }

                push_inst(insts, OP_LABEL, &[cont_lbl]);
                if let Some(upd) = update {
                    let mut upd_term = false;
                    self.emit_stmt(
                        upd,
                        scopes,
                        fn_locals,
                        insts,
                        ret_ty,
                        entry_outputs,
                        Some((merge_lbl, cont_lbl)),
                        &mut upd_term,
                    );
                }
                push_inst(insts, OP_BRANCH, &[header_lbl]);

                push_inst(insts, OP_LABEL, &[merge_lbl]);
                scopes.pop();
            }
            Stmt::While { cond, body, .. } => {
                let header_lbl = self.alloc_id();
                let body_lbl = self.alloc_id();
                let cont_lbl = self.alloc_id();
                let merge_lbl = self.alloc_id();

                push_inst(insts, OP_BRANCH, &[header_lbl]);
                push_inst(insts, OP_LABEL, &[header_lbl]);
                push_inst(insts, OP_LOOP_MERGE, &[merge_lbl, cont_lbl, 0]);
                let (cid, _) = self.emit_expr(cond, scopes, insts);
                push_inst(insts, OP_BRANCH_CONDITIONAL, &[cid, body_lbl, merge_lbl]);

                push_inst(insts, OP_LABEL, &[body_lbl]);
                scopes.push(HashMap::new());
                let mut body_term = false;
                self.emit_stmts(
                    body,
                    scopes,
                    fn_locals,
                    insts,
                    ret_ty,
                    entry_outputs,
                    Some((merge_lbl, cont_lbl)),
                    &mut body_term,
                );
                scopes.pop();
                if !body_term {
                    push_inst(insts, OP_BRANCH, &[cont_lbl]);
                }
                push_inst(insts, OP_LABEL, &[cont_lbl]);
                push_inst(insts, OP_BRANCH, &[header_lbl]);
                push_inst(insts, OP_LABEL, &[merge_lbl]);
            }
            Stmt::Loop { body, .. } => {
                let header_lbl = self.alloc_id();
                let body_lbl = self.alloc_id();
                let cont_lbl = self.alloc_id();
                let merge_lbl = self.alloc_id();

                push_inst(insts, OP_BRANCH, &[header_lbl]);
                push_inst(insts, OP_LABEL, &[header_lbl]);
                push_inst(insts, OP_LOOP_MERGE, &[merge_lbl, cont_lbl, 0]);
                push_inst(insts, OP_BRANCH, &[body_lbl]);

                push_inst(insts, OP_LABEL, &[body_lbl]);
                scopes.push(HashMap::new());
                let mut body_term = false;
                self.emit_stmts(
                    body,
                    scopes,
                    fn_locals,
                    insts,
                    ret_ty,
                    entry_outputs,
                    Some((merge_lbl, cont_lbl)),
                    &mut body_term,
                );
                scopes.pop();
                if !body_term {
                    push_inst(insts, OP_BRANCH, &[cont_lbl]);
                }
                push_inst(insts, OP_LABEL, &[cont_lbl]);
                push_inst(insts, OP_BRANCH, &[header_lbl]);
                push_inst(insts, OP_LABEL, &[merge_lbl]);
            }
            Stmt::Break(_) => {
                if let Some((merge_lbl, _)) = loop_targets {
                    push_inst(insts, OP_BRANCH, &[merge_lbl]);
                    *terminated = true;
                }
            }
            Stmt::Continue(_) => {
                if let Some((_, cont_lbl)) = loop_targets {
                    push_inst(insts, OP_BRANCH, &[cont_lbl]);
                    *terminated = true;
                }
            }
            Stmt::Discard(_) => {
                push_inst(insts, OP_KILL, &[]);
                *terminated = true;
            }
            Stmt::Return { value, .. } => {
                if let Some(outputs) = entry_outputs {
                    if let Some(expr) = value {
                        let (val_id, _) = self.emit_expr(expr, scopes, insts);
                        if outputs.len() == 1 && outputs[0].field_name.is_none() {
                            push_inst(insts, OP_STORE, &[outputs[0].var_id, val_id]);
                        } else {
                            for (idx, ov) in outputs.iter().enumerate() {
                                let ty_id = self.type_id(&ov.ty);
                                let extracted = self.alloc_id();
                                let member_idx = u32::try_from(idx).unwrap_or(0);
                                push_inst(
                                    insts,
                                    OP_COMPOSITE_EXTRACT,
                                    &[ty_id, extracted, val_id, member_idx],
                                );
                                push_inst(insts, OP_STORE, &[ov.var_id, extracted]);
                            }
                        }
                    }
                    push_inst(insts, OP_RETURN, &[]);
                } else if let Some(expr) = value {
                    let (val_id, val_ty) = self.emit_expr(expr, scopes, insts);
                    let coerced = self.coerce_scalar(val_id, &val_ty, ret_ty, insts);
                    push_inst(insts, OP_RETURN_VALUE, &[coerced]);
                } else {
                    push_inst(insts, OP_RETURN, &[]);
                }
                *terminated = true;
            }
        }
    }

    fn lookup_slot(&self, name: &str, scopes: &[HashMap<String, LocalSlot>]) -> Option<LocalSlot> {
        for scope in scopes.iter().rev() {
            if let Some(s) = scope.get(name) {
                return Some(s.clone());
            }
        }
        self.global_slots.get(name).cloned()
    }

    fn emit_lvalue(
        &mut self,
        expr: &Expr,
        scopes: &[HashMap<String, LocalSlot>],
        insts: &mut Vec<u32>,
    ) -> Option<(u32, Type)> {
        match expr {
            Expr::Ident(name) => {
                let slot = self.lookup_slot(name, scopes)?;
                if slot.wrapped_in_struct {
                    let zero = self.const_i32(0);
                    let ptr_ty = self.ptr_type_id(slot.storage_class, &slot.ty);
                    let gep = self.alloc_id();
                    push_inst(insts, OP_ACCESS_CHAIN, &[ptr_ty, gep, slot.ptr_id, zero]);
                    Some((gep, slot.ty))
                } else {
                    Some((slot.ptr_id, slot.ty))
                }
            }
            Expr::Member { base, field } => {
                let (base_ptr, base_ty) = self.emit_lvalue(base, scopes, insts)?;
                let sc = self.lvalue_storage_class(base, scopes);
                match base_ty {
                    Type::Struct(sname) => {
                        let sdef = self.struct_defs.get(sname.as_str()).copied()?;
                        let (idx, f) = sdef
                            .fields
                            .iter()
                            .enumerate()
                            .find(|(_, f)| f.name == *field)?;
                        let f_ty = f.ty.clone();
                        let idx_const = self.const_i32(i32::try_from(idx).unwrap_or(0));
                        let ptr_ty = self.ptr_type_id(sc, &f_ty);
                        let gep = self.alloc_id();
                        push_inst(insts, OP_ACCESS_CHAIN, &[ptr_ty, gep, base_ptr, idx_const]);
                        Some((gep, f_ty))
                    }
                    Type::Vector { scalar, .. } if field.len() == 1 => {
                        let comp = swizzle_index(field.as_bytes()[0])?;
                        let idx_const = self.const_i32(i32::from(comp));
                        let elem_ty = Type::Scalar(scalar);
                        let ptr_ty = self.ptr_type_id(sc, &elem_ty);
                        let gep = self.alloc_id();
                        push_inst(insts, OP_ACCESS_CHAIN, &[ptr_ty, gep, base_ptr, idx_const]);
                        Some((gep, elem_ty))
                    }
                    _ => None,
                }
            }
            Expr::Index { base, index } => {
                let (base_ptr, base_ty) = self.emit_lvalue(base, scopes, insts)?;
                let sc = self.lvalue_storage_class(base, scopes);
                let (idx_id, _) = self.emit_expr(index, scopes, insts);
                let elem_ty = match base_ty {
                    Type::Array { elem, .. } => *elem,
                    Type::Vector { scalar, .. } => Type::Scalar(scalar),
                    Type::Matrix { rows, scalar, .. } => Type::Vector { size: rows, scalar },
                    _ => return None,
                };
                let ptr_ty = self.ptr_type_id(sc, &elem_ty);
                let gep = self.alloc_id();
                push_inst(insts, OP_ACCESS_CHAIN, &[ptr_ty, gep, base_ptr, idx_id]);
                Some((gep, elem_ty))
            }
            _ => None,
        }
    }

    fn lvalue_storage_class(&self, expr: &Expr, scopes: &[HashMap<String, LocalSlot>]) -> u32 {
        match expr {
            Expr::Ident(name) => self
                .lookup_slot(name, scopes)
                .map_or(SC_FUNCTION, |s| s.storage_class),
            Expr::Member { base, .. } | Expr::Index { base, .. } => {
                self.lvalue_storage_class(base, scopes)
            }
            _ => SC_FUNCTION,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn emit_expr(
        &mut self,
        expr: &Expr,
        scopes: &[HashMap<String, LocalSlot>],
        insts: &mut Vec<u32>,
    ) -> (u32, Type) {
        match expr {
            Expr::BoolLit(v) => (self.const_bool(*v), Type::Scalar(ScalarType::Bool)),
            Expr::IntLit(v) => (self.const_i32(*v), Type::Scalar(ScalarType::I32)),
            Expr::UintLit(v) => (self.const_u32(*v), Type::Scalar(ScalarType::U32)),
            Expr::FloatLit(v) => (self.const_f32(*v), Type::Scalar(ScalarType::F32)),
            Expr::Ident(name) => {
                if let Some((cid, cty)) = self.const_values.get(name) {
                    return (*cid, cty.clone());
                }
                if let Some((ptr, ty)) = self.emit_lvalue(expr, scopes, insts) {
                    let ty_id = self.type_id(&ty);
                    let id = self.alloc_id();
                    push_inst(insts, OP_LOAD, &[ty_id, id, ptr]);
                    return (id, ty);
                }
                (self.const_f32(0.0), Type::Scalar(ScalarType::F32))
            }
            Expr::Unary { op, expr: inner } => {
                let (val, ty) = self.emit_expr(inner, scopes, insts);
                let ty_id = self.type_id(&ty);
                let res = self.alloc_id();
                let opcode = match op {
                    UnaryOp::Neg => {
                        if ty.scalar() == Some(ScalarType::F32) {
                            OP_F_NEGATE
                        } else {
                            OP_S_NEGATE
                        }
                    }
                    UnaryOp::Not => OP_LOGICAL_NOT,
                    UnaryOp::BitNot => OP_NOT,
                };
                push_inst(insts, opcode, &[ty_id, res, val]);
                (res, ty)
            }
            Expr::Binary { op, lhs, rhs } => {
                let (lv, lt) = self.emit_expr(lhs, scopes, insts);
                let (rv, rt) = self.emit_expr(rhs, scopes, insts);
                self.emit_binop(*op, lv, &lt, rv, &rt, insts)
            }
            Expr::Member { base, field } => {
                let (bv, bt) = self.emit_expr(base, scopes, insts);
                match bt {
                    Type::Struct(sname) => {
                        if let Some(sdef) = self.struct_defs.get(sname.as_str()).copied()
                            && let Some((idx, f)) = sdef
                                .fields
                                .iter()
                                .enumerate()
                                .find(|(_, f)| f.name == *field)
                        {
                            let f_ty = f.ty.clone();
                            let f_ty_id = self.type_id(&f_ty);
                            let id = self.alloc_id();
                            let member_idx = u32::try_from(idx).unwrap_or(0);
                            push_inst(insts, OP_COMPOSITE_EXTRACT, &[f_ty_id, id, bv, member_idx]);
                            return (id, f_ty);
                        }
                        (self.const_f32(0.0), Type::Scalar(ScalarType::F32))
                    }
                    Type::Vector { scalar, .. } => {
                        let indices: Vec<u32> = field
                            .bytes()
                            .filter_map(swizzle_index)
                            .map(u32::from)
                            .collect();
                        if indices.len() == 1 {
                            let res_ty = Type::Scalar(scalar);
                            let res_ty_id = self.type_id(&res_ty);
                            let id = self.alloc_id();
                            push_inst(
                                insts,
                                OP_COMPOSITE_EXTRACT,
                                &[res_ty_id, id, bv, indices[0]],
                            );
                            (id, res_ty)
                        } else {
                            let sz = u8::try_from(indices.len()).unwrap_or(2).clamp(2, 4);
                            let res_ty = Type::Vector { size: sz, scalar };
                            let res_ty_id = self.type_id(&res_ty);
                            let id = self.alloc_id();
                            let mut ops = vec![res_ty_id, id, bv, bv];
                            ops.extend_from_slice(&indices);
                            push_inst(insts, OP_VECTOR_SHUFFLE, &ops);
                            (id, res_ty)
                        }
                    }
                    _ => (self.const_f32(0.0), Type::Scalar(ScalarType::F32)),
                }
            }
            Expr::Index { base, index } => {
                if let Some((ptr, elem_ty)) = self.emit_lvalue(expr, scopes, insts) {
                    let ty_id = self.type_id(&elem_ty);
                    let id = self.alloc_id();
                    push_inst(insts, OP_LOAD, &[ty_id, id, ptr]);
                    return (id, elem_ty);
                }
                let (bv, bt) = self.emit_expr(base, scopes, insts);
                let _ = self.emit_expr(index, scopes, insts);
                let base_is_vector = matches!(&bt, Type::Vector { .. });
                let elem_ty = match bt {
                    Type::Array { elem, .. } => *elem,
                    Type::Vector { scalar, .. } => Type::Scalar(scalar),
                    Type::Matrix { rows, scalar, .. } => Type::Vector { size: rows, scalar },
                    _ => Type::Scalar(ScalarType::F32),
                };
                let ty_id = self.type_id(&elem_ty);
                let id = self.alloc_id();
                if base_is_vector {
                    let (index_id, _) = self.emit_expr(index, scopes, insts);
                    push_inst(insts, OP_VECTOR_EXTRACT_DYNAMIC, &[ty_id, id, bv, index_id]);
                } else {
                    // Arrays and matrices that are genuine rvalues are rejected by the
                    // SPIR-V preflight below. Addressable array/matrix indexing has
                    // already been handled through OpAccessChain above.
                    push_inst(insts, OP_COMPOSITE_EXTRACT, &[ty_id, id, bv, 0]);
                }
                (id, elem_ty)
            }
            Expr::TypeConstruct { ty, args } => self.emit_type_construct(ty, args, scopes, insts),
            Expr::Call { callee, args } => self.emit_call(callee, args, scopes, insts),
        }
    }

    fn emit_type_construct(
        &mut self,
        ty: &Type,
        args: &[Expr],
        scopes: &[HashMap<String, LocalSlot>],
        insts: &mut Vec<u32>,
    ) -> (u32, Type) {
        if args.is_empty() {
            return (self.zero_value(ty, insts), ty.clone());
        }
        let evaluated: Vec<(u32, Type)> = args
            .iter()
            .map(|a| self.emit_expr(a, scopes, insts))
            .collect();

        if let Type::Scalar(target_s) = ty {
            let (v, vt) = &evaluated[0];
            let conv = self.convert_scalar(*v, vt.scalar().unwrap_or(*target_s), *target_s, insts);
            return (conv, ty.clone());
        }

        if let Type::Vector { size, scalar } = ty {
            let mut comps = Vec::new();
            for (v, vt) in &evaluated {
                match vt {
                    Type::Scalar(s) => {
                        comps.push(self.convert_scalar(*v, *s, *scalar, insts));
                    }
                    Type::Vector {
                        size: vsz,
                        scalar: vs,
                    } => {
                        let s_ty_id = self.type_id(&Type::Scalar(*vs));
                        for i in 0..*vsz {
                            let ext = self.alloc_id();
                            push_inst(
                                insts,
                                OP_COMPOSITE_EXTRACT,
                                &[s_ty_id, ext, *v, u32::from(i)],
                            );
                            comps.push(self.convert_scalar(ext, *vs, *scalar, insts));
                        }
                    }
                    _ => comps.push(*v),
                }
            }
            // Splat single scalar `vec4<f32>(1.0)`
            if comps.len() == 1 {
                let first = comps[0];
                comps.resize(usize::from(*size), first);
            }
            let ty_id = self.type_id(ty);
            let id = self.alloc_id();
            let mut ops = vec![ty_id, id];
            ops.extend_from_slice(&comps[..usize::from(*size).min(comps.len())]);
            push_inst(insts, OP_COMPOSITE_CONSTRUCT, &ops);
            return (id, ty.clone());
        }

        let ty_id = self.type_id(ty);
        let id = self.alloc_id();
        let mut ops = vec![ty_id, id];
        for (v, _) in evaluated {
            ops.push(v);
        }
        push_inst(insts, OP_COMPOSITE_CONSTRUCT, &ops);
        (id, ty.clone())
    }

    fn emit_call(
        &mut self,
        callee: &str,
        args: &[Expr],
        scopes: &[HashMap<String, LocalSlot>],
        insts: &mut Vec<u32>,
    ) -> (u32, Type) {
        if self.struct_defs.contains_key(callee) {
            let st_ty = Type::Struct(callee.to_owned());
            if args.is_empty() {
                return (self.zero_value(&st_ty, insts), st_ty);
            }
            let ty_id = self.type_id(&st_ty);
            let id = self.alloc_id();
            let mut ops = vec![ty_id, id];
            for arg in args {
                let (v, _) = self.emit_expr(arg, scopes, insts);
                ops.push(v);
            }
            push_inst(insts, OP_COMPOSITE_CONSTRUCT, &ops);
            return (id, st_ty);
        }

        if let Some(&fid) = self.fn_ids.get(callee)
            && let Some((ret_ty, param_tys)) = self.fn_sigs.get(callee).cloned()
        {
            let ret_id = self.type_id(&ret_ty);
            let res = self.alloc_id();
            let mut ops = vec![ret_id, res, fid];
            for (idx, arg) in args.iter().enumerate() {
                let (v, vt) = self.emit_expr(arg, scopes, insts);
                let coerced = param_tys
                    .get(idx)
                    .map_or(v, |pt| self.coerce_scalar(v, &vt, pt, insts));
                ops.push(coerced);
            }
            push_inst(insts, OP_FUNCTION_CALL, &ops);
            return (res, ret_ty);
        }

        self.emit_builtin_call(callee, args, scopes, insts)
    }

    #[allow(clippy::too_many_lines)]
    fn emit_builtin_call(
        &mut self,
        callee: &str,
        args: &[Expr],
        scopes: &[HashMap<String, LocalSlot>],
        insts: &mut Vec<u32>,
    ) -> (u32, Type) {
        let eval: Vec<(u32, Type)> = args
            .iter()
            .map(|a| self.emit_expr(a, scopes, insts))
            .collect();

        if callee == "textureSample" && eval.len() == 3 {
            let samp_img_ty = self.sampled_image_type_id(ScalarType::F32);
            let si_id = self.alloc_id();
            push_inst(
                insts,
                OP_SAMPLED_IMAGE,
                &[samp_img_ty, si_id, eval[0].0, eval[1].0],
            );
            let res_ty = Type::vec_f32(4);
            let res_ty_id = self.type_id(&res_ty);
            let res_id = self.alloc_id();
            push_inst(
                insts,
                OP_IMAGE_SAMPLE_IMPLICIT_LOD,
                &[res_ty_id, res_id, si_id, eval[2].0],
            );
            return (res_id, res_ty);
        }
        if callee == "textureLoad" && eval.len() == 3 {
            let res_ty = Type::vec_f32(4);
            let res_ty_id = self.type_id(&res_ty);
            let res_id = self.alloc_id();
            push_inst(
                insts,
                OP_IMAGE_FETCH,
                &[res_ty_id, res_id, eval[0].0, eval[1].0, 1, eval[2].0],
            );
            return (res_id, res_ty);
        }
        if callee == "select" && eval.len() == 3 {
            // WGSL: select(false_val, true_val, cond); SPIR-V: OpSelect(cond, true_val, false_val)
            let res_ty = eval[0].1.clone();
            let res_ty_id = self.type_id(&res_ty);
            let res_id = self.alloc_id();
            push_inst(
                insts,
                OP_SELECT,
                &[res_ty_id, res_id, eval[2].0, eval[1].0, eval[0].0],
            );
            return (res_id, res_ty);
        }
        if callee == "dot" && eval.len() == 2 {
            let res_ty = Type::Scalar(ScalarType::F32);
            let res_ty_id = self.type_id(&res_ty);
            let res_id = self.alloc_id();
            push_inst(insts, OP_DOT, &[res_ty_id, res_id, eval[0].0, eval[1].0]);
            return (res_id, res_ty);
        }

        let first_ty = eval
            .first()
            .map_or(Type::Scalar(ScalarType::F32), |(_, t)| t.clone());
        let is_float = first_ty.scalar() == Some(ScalarType::F32);
        let is_unsigned = first_ty.scalar() == Some(ScalarType::U32);

        let ext_op = match callee {
            "round" => Some(1),
            "abs" => Some(if is_float { 4 } else { 5 }),
            "sign" => Some(6),
            "floor" => Some(8),
            "ceil" => Some(9),
            "fract" => Some(10),
            "sin" => Some(13),
            "cos" => Some(14),
            "tan" => Some(15),
            "atan" => Some(19),
            "atan2" => Some(25),
            "pow" => Some(26),
            "exp" => Some(27),
            "log" => Some(28),
            "sqrt" => Some(31),
            "min" => Some(if is_float {
                37
            } else if is_unsigned {
                38
            } else {
                39
            }),
            "max" => Some(if is_float {
                40
            } else if is_unsigned {
                41
            } else {
                42
            }),
            "clamp" => Some(if is_float {
                43
            } else if is_unsigned {
                44
            } else {
                45
            }),
            "mix" => Some(46),
            "step" => Some(48),
            "smoothstep" => Some(49),
            "fma" => Some(50),
            "length" => Some(66),
            "distance" => Some(67),
            "cross" => Some(68),
            "normalize" => Some(69),
            "reflect" => Some(71),
            _ => None,
        };

        if let Some(op_num) = ext_op {
            let res_ty = if matches!(callee, "length" | "distance") {
                Type::Scalar(ScalarType::F32)
            } else {
                first_ty
            };
            let res_ty_id = self.type_id(&res_ty);
            let res_id = self.alloc_id();
            let mut ops = vec![res_ty_id, res_id, self.glsl_ext_id, op_num];
            for (v, _) in eval {
                ops.push(v);
            }
            push_inst(insts, OP_EXT_INST, &ops);
            return (res_id, res_ty);
        }

        (self.const_f32(0.0), Type::Scalar(ScalarType::F32))
    }

    #[allow(clippy::too_many_lines)]
    fn emit_binop(
        &mut self,
        op: BinaryOp,
        lv: u32,
        lt: &Type,
        rv: u32,
        rt: &Type,
        insts: &mut Vec<u32>,
    ) -> (u32, Type) {
        // Matrix * Vector / Matrix * Matrix
        if op == BinaryOp::Mul {
            if let (Type::Matrix { rows, scalar, .. }, Type::Vector { .. }) = (lt, rt) {
                let res_ty = Type::Vector {
                    size: *rows,
                    scalar: *scalar,
                };
                let ty_id = self.type_id(&res_ty);
                let id = self.alloc_id();
                push_inst(insts, OP_MATRIX_TIMES_VECTOR, &[ty_id, id, lv, rv]);
                return (id, res_ty);
            }
            if let (Type::Matrix { rows, scalar, .. }, Type::Matrix { cols, .. }) = (lt, rt) {
                let res_ty = Type::Matrix {
                    cols: *cols,
                    rows: *rows,
                    scalar: *scalar,
                };
                let ty_id = self.type_id(&res_ty);
                let id = self.alloc_id();
                push_inst(insts, OP_MATRIX_TIMES_MATRIX, &[ty_id, id, lv, rv]);
                return (id, res_ty);
            }
            if let (Type::Vector { .. }, Type::Scalar(ScalarType::F32)) = (lt, rt) {
                let ty_id = self.type_id(lt);
                let id = self.alloc_id();
                push_inst(insts, OP_VECTOR_TIMES_SCALAR, &[ty_id, id, lv, rv]);
                return (id, lt.clone());
            }
            if let (Type::Scalar(ScalarType::F32), Type::Vector { .. }) = (lt, rt) {
                let ty_id = self.type_id(rt);
                let id = self.alloc_id();
                push_inst(insts, OP_VECTOR_TIMES_SCALAR, &[ty_id, id, rv, lv]);
                return (id, rt.clone());
            }
        }

        // Splat scalar to match vector when needed.
        let (lhs_id, rhs_id, common_ty) = match (lt, rt) {
            (Type::Vector { size, scalar }, Type::Scalar(rs)) => {
                let coerced = self.convert_scalar(rv, *rs, *scalar, insts);
                let splat = self.splat_scalar(coerced, *size, *scalar, insts);
                (lv, splat, lt.clone())
            }
            (Type::Scalar(ls), Type::Vector { size, scalar }) => {
                let coerced = self.convert_scalar(lv, *ls, *scalar, insts);
                let splat = self.splat_scalar(coerced, *size, *scalar, insts);
                (splat, rv, rt.clone())
            }
            _ => {
                let rhs = self.coerce_scalar(rv, rt, lt, insts);
                (lv, rhs, lt.clone())
            }
        };

        let scalar = common_ty.scalar().unwrap_or(ScalarType::F32);
        let res_ty = match op {
            BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge
            | BinaryOp::And
            | BinaryOp::Or => match common_ty {
                Type::Vector { size, .. } => Type::Vector {
                    size,
                    scalar: ScalarType::Bool,
                },
                _ => Type::Scalar(ScalarType::Bool),
            },
            _ => common_ty,
        };

        let opcode = match (op, scalar) {
            (BinaryOp::Add, ScalarType::F32) => OP_F_ADD,
            (BinaryOp::Add, _) => OP_I_ADD,
            (BinaryOp::Sub, ScalarType::F32) => OP_F_SUB,
            (BinaryOp::Sub, _) => OP_I_SUB,
            (BinaryOp::Mul, ScalarType::F32) => OP_F_MUL,
            (BinaryOp::Mul, _) => OP_I_MUL,
            (BinaryOp::Div, ScalarType::F32) => OP_F_DIV,
            (BinaryOp::Div, ScalarType::U32) => OP_U_DIV,
            (BinaryOp::Div, _) => OP_S_DIV,
            (BinaryOp::Mod, ScalarType::F32) => OP_F_MOD,
            (BinaryOp::Mod, ScalarType::U32) => OP_U_MOD,
            (BinaryOp::Mod, _) => OP_S_REM,
            (BinaryOp::Eq, ScalarType::F32) => OP_F_ORD_EQUAL,
            (BinaryOp::Eq, _) => OP_I_EQUAL,
            (BinaryOp::Ne, ScalarType::F32) => OP_F_ORD_NOT_EQUAL,
            (BinaryOp::Ne, _) => OP_I_NOT_EQUAL,
            (BinaryOp::Lt, ScalarType::F32) => OP_F_ORD_LESS_THAN,
            (BinaryOp::Lt, ScalarType::U32) => OP_U_LESS_THAN,
            (BinaryOp::Lt, _) => OP_S_LESS_THAN,
            (BinaryOp::Le, ScalarType::F32) => OP_F_ORD_LESS_THAN_EQUAL,
            (BinaryOp::Le, ScalarType::U32) => OP_U_LESS_THAN_EQUAL,
            (BinaryOp::Le, _) => OP_S_LESS_THAN_EQUAL,
            (BinaryOp::Gt, ScalarType::F32) => OP_F_ORD_GREATER_THAN,
            (BinaryOp::Gt, ScalarType::U32) => OP_U_GREATER_THAN,
            (BinaryOp::Gt, _) => OP_S_GREATER_THAN,
            (BinaryOp::Ge, ScalarType::F32) => OP_F_ORD_GREATER_THAN_EQUAL,
            (BinaryOp::Ge, ScalarType::U32) => OP_U_GREATER_THAN_EQUAL,
            (BinaryOp::Ge, _) => OP_S_GREATER_THAN_EQUAL,
            (BinaryOp::And, _) => OP_LOGICAL_AND,
            (BinaryOp::Or, _) => OP_LOGICAL_OR,
            (BinaryOp::BitAnd, _) => OP_BITWISE_AND,
            (BinaryOp::BitOr, _) => OP_BITWISE_OR,
            (BinaryOp::BitXor, _) => OP_BITWISE_XOR,
            (BinaryOp::Shl, _) => OP_SHIFT_LEFT_LOGICAL,
            (BinaryOp::Shr, ScalarType::U32) => OP_SHIFT_RIGHT_LOGICAL,
            (BinaryOp::Shr, _) => OP_SHIFT_RIGHT_ARITHMETIC,
        };

        let ty_id = self.type_id(&res_ty);
        let id = self.alloc_id();
        push_inst(insts, opcode, &[ty_id, id, lhs_id, rhs_id]);
        (id, res_ty)
    }

    fn splat_scalar(
        &mut self,
        val: u32,
        size: u8,
        scalar: ScalarType,
        insts: &mut Vec<u32>,
    ) -> u32 {
        let vec_ty = Type::Vector { size, scalar };
        let ty_id = self.type_id(&vec_ty);
        let id = self.alloc_id();
        let mut ops = vec![ty_id, id];
        for _ in 0..size {
            ops.push(val);
        }
        push_inst(insts, OP_COMPOSITE_CONSTRUCT, &ops);
        id
    }

    fn coerce_scalar(&mut self, val: u32, from: &Type, to: &Type, insts: &mut Vec<u32>) -> u32 {
        if from == to {
            return val;
        }
        if let (Type::Scalar(fs), Type::Scalar(ts)) = (from, to) {
            return self.convert_scalar(val, *fs, *ts, insts);
        }
        val
    }

    fn convert_scalar(
        &mut self,
        val: u32,
        from: ScalarType,
        to: ScalarType,
        insts: &mut Vec<u32>,
    ) -> u32 {
        if from == to {
            return val;
        }
        let target_ty_id = self.type_id(&Type::Scalar(to));
        let id = self.alloc_id();
        let opcode = match (from, to) {
            (ScalarType::F32, ScalarType::U32) => OP_CONVERT_F_TO_U,
            (ScalarType::F32, ScalarType::I32) => OP_CONVERT_F_TO_S,
            (ScalarType::I32, ScalarType::F32) => OP_CONVERT_S_TO_F,
            (ScalarType::U32, ScalarType::F32) => OP_CONVERT_U_TO_F,
            _ => OP_BITCAST,
        };
        push_inst(insts, opcode, &[target_ty_id, id, val]);
        id
    }

    fn zero_value(&mut self, ty: &Type, _insts: &mut Vec<u32>) -> u32 {
        match ty {
            Type::Scalar(ScalarType::Bool) => self.const_bool(false),
            Type::Scalar(ScalarType::I32) => self.const_i32(0),
            Type::Scalar(ScalarType::U32) => self.const_u32(0),
            Type::Vector { .. } | Type::Matrix { .. } | Type::Array { .. } | Type::Struct(_) => {
                self.const_null(ty)
            }
            _ => self.const_f32(0.0),
        }
    }

    fn const_null(&mut self, ty: &Type) -> u32 {
        let ty_id = self.type_id(ty);
        let id = self.alloc_id();
        push_inst(
            &mut self.types_consts_globals,
            OP_CONSTANT_NULL,
            &[ty_id, id],
        );
        id
    }

    fn eval_const_expr(&mut self, expr: &Expr, hint: Option<&Type>) -> (u32, Type) {
        match expr {
            Expr::BoolLit(v) => (self.const_bool(*v), Type::Scalar(ScalarType::Bool)),
            Expr::IntLit(v) => {
                if hint == Some(&Type::Scalar(ScalarType::U32)) {
                    let u = u32::try_from(*v).unwrap_or(0);
                    (self.const_u32(u), Type::Scalar(ScalarType::U32))
                } else {
                    (self.const_i32(*v), Type::Scalar(ScalarType::I32))
                }
            }
            Expr::UintLit(v) => (self.const_u32(*v), Type::Scalar(ScalarType::U32)),
            Expr::FloatLit(v) => (self.const_f32(*v), Type::Scalar(ScalarType::F32)),
            Expr::Ident(name) => {
                if let Some((id, ty)) = self.const_values.get(name).cloned() {
                    (id, ty)
                } else {
                    (self.const_f32(0.0), Type::Scalar(ScalarType::F32))
                }
            }
            Expr::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => match inner.as_ref() {
                Expr::FloatLit(v) => (self.const_f32(-*v), Type::Scalar(ScalarType::F32)),
                Expr::IntLit(v) => (
                    self.const_i32(v.wrapping_neg()),
                    Type::Scalar(ScalarType::I32),
                ),
                _ => {
                    let (inner_id, inner_ty) = self.eval_const_expr(inner, hint);
                    (inner_id, inner_ty)
                }
            },
            Expr::Binary { op, lhs, rhs } => {
                if let Some((id, ty)) = self.fold_scalar_const_binary(*op, lhs, rhs, hint) {
                    (id, ty)
                } else {
                    (self.const_f32(0.0), Type::Scalar(ScalarType::F32))
                }
            }
            Expr::TypeConstruct { ty, args } => {
                if args.is_empty() {
                    return (self.const_null(ty), ty.clone());
                }
                if matches!(
                    ty,
                    Type::Vector { .. } | Type::Array { .. } | Type::Matrix { .. }
                ) {
                    let ty_id = self.type_id(ty);
                    let mut ids = Vec::new();
                    for arg in args {
                        ids.push(self.eval_const_expr(arg, None).0);
                    }
                    let id = self.alloc_id();
                    let mut ops = vec![ty_id, id];
                    ops.extend(ids);
                    push_inst(&mut self.types_consts_globals, OP_CONSTANT_COMPOSITE, &ops);
                    (id, ty.clone())
                } else {
                    self.eval_const_expr(&args[0], Some(ty))
                }
            }
            _ => (self.const_f32(0.0), Type::Scalar(ScalarType::F32)),
        }
    }

    fn fold_scalar_const_binary(
        &mut self,
        op: BinaryOp,
        lhs: &Expr,
        rhs: &Expr,
        hint: Option<&Type>,
    ) -> Option<(u32, Type)> {
        let lv = scalar_const_value(lhs)?;
        let rv = scalar_const_value(rhs)?;
        let value = match (op, lv, rv) {
            (BinaryOp::Add, ConstScalar::F32(a), ConstScalar::F32(b)) => ConstScalar::F32(a + b),
            (BinaryOp::Sub, ConstScalar::F32(a), ConstScalar::F32(b)) => ConstScalar::F32(a - b),
            (BinaryOp::Mul, ConstScalar::F32(a), ConstScalar::F32(b)) => ConstScalar::F32(a * b),
            (BinaryOp::Div, ConstScalar::F32(a), ConstScalar::F32(b)) => ConstScalar::F32(a / b),
            (BinaryOp::Add, ConstScalar::I32(a), ConstScalar::I32(b)) => {
                ConstScalar::I32(a.wrapping_add(b))
            }
            (BinaryOp::Sub, ConstScalar::I32(a), ConstScalar::I32(b)) => {
                ConstScalar::I32(a.wrapping_sub(b))
            }
            (BinaryOp::Mul, ConstScalar::I32(a), ConstScalar::I32(b)) => {
                ConstScalar::I32(a.wrapping_mul(b))
            }
            (BinaryOp::Add, ConstScalar::U32(a), ConstScalar::U32(b)) => {
                ConstScalar::U32(a.wrapping_add(b))
            }
            (BinaryOp::Sub, ConstScalar::U32(a), ConstScalar::U32(b)) => {
                ConstScalar::U32(a.wrapping_sub(b))
            }
            (BinaryOp::Mul, ConstScalar::U32(a), ConstScalar::U32(b)) => {
                ConstScalar::U32(a.wrapping_mul(b))
            }
            _ => return None,
        };
        let ty = match value {
            ConstScalar::F32(_) => Type::Scalar(ScalarType::F32),
            ConstScalar::I32(_) => {
                if hint == Some(&Type::Scalar(ScalarType::U32)) {
                    Type::Scalar(ScalarType::U32)
                } else {
                    Type::Scalar(ScalarType::I32)
                }
            }
            ConstScalar::U32(_) => Type::Scalar(ScalarType::U32),
            ConstScalar::Bool(_) => Type::Scalar(ScalarType::Bool),
        };
        let id = match value {
            ConstScalar::F32(v) => self.const_f32(v),
            ConstScalar::I32(v) => {
                if ty == Type::Scalar(ScalarType::U32) {
                    self.const_u32(u32::try_from(v).unwrap_or(0))
                } else {
                    self.const_i32(v)
                }
            }
            ConstScalar::U32(v) => self.const_u32(v),
            ConstScalar::Bool(v) => self.const_bool(v),
        };
        Some((id, ty))
    }

    fn const_bool(&mut self, v: bool) -> u32 {
        let key = ConstKey::Bool(v);
        if let Some(&id) = self.const_cache.get(&key) {
            return id;
        }
        let ty_id = self.type_id(&Type::Scalar(ScalarType::Bool));
        let id = self.alloc_id();
        push_inst(
            &mut self.types_consts_globals,
            if v {
                OP_CONSTANT_TRUE
            } else {
                OP_CONSTANT_FALSE
            },
            &[ty_id, id],
        );
        self.const_cache.insert(key, id);
        id
    }

    fn const_i32(&mut self, v: i32) -> u32 {
        let key = ConstKey::I32(v);
        if let Some(&id) = self.const_cache.get(&key) {
            return id;
        }
        let ty_id = self.type_id(&Type::Scalar(ScalarType::I32));
        let id = self.alloc_id();
        push_inst(
            &mut self.types_consts_globals,
            OP_CONSTANT,
            &[ty_id, id, u32::from_ne_bytes(v.to_ne_bytes())],
        );
        self.const_cache.insert(key, id);
        id
    }

    fn const_u32(&mut self, v: u32) -> u32 {
        let key = ConstKey::U32(v);
        if let Some(&id) = self.const_cache.get(&key) {
            return id;
        }
        let ty_id = self.type_id(&Type::Scalar(ScalarType::U32));
        let id = self.alloc_id();
        push_inst(&mut self.types_consts_globals, OP_CONSTANT, &[ty_id, id, v]);
        self.const_cache.insert(key, id);
        id
    }

    fn const_f32(&mut self, v: f32) -> u32 {
        let bits = v.to_bits();
        let key = ConstKey::F32(bits);
        if let Some(&id) = self.const_cache.get(&key) {
            return id;
        }
        let ty_id = self.type_id(&Type::Scalar(ScalarType::F32));
        let id = self.alloc_id();
        push_inst(
            &mut self.types_consts_globals,
            OP_CONSTANT,
            &[ty_id, id, bits],
        );
        self.const_cache.insert(key, id);
        id
    }

    fn type_id(&mut self, ty: &Type) -> u32 {
        let key = type_to_key(ty);
        self.type_id_from_key(key)
    }

    #[allow(clippy::too_many_lines)]
    fn type_id_from_key(&mut self, key: TypeKey) -> u32 {
        if let Some(&id) = self.type_cache.get(&key) {
            return id;
        }
        let id = match &key {
            TypeKey::Void => {
                let id = self.alloc_id();
                push_inst(&mut self.types_consts_globals, OP_TYPE_VOID, &[id]);
                id
            }
            TypeKey::Bool => {
                let id = self.alloc_id();
                push_inst(&mut self.types_consts_globals, OP_TYPE_BOOL, &[id]);
                id
            }
            TypeKey::I32 => {
                let id = self.alloc_id();
                push_inst(&mut self.types_consts_globals, OP_TYPE_INT, &[id, 32, 1]);
                id
            }
            TypeKey::U32 => {
                let id = self.alloc_id();
                push_inst(&mut self.types_consts_globals, OP_TYPE_INT, &[id, 32, 0]);
                id
            }
            TypeKey::F32 => {
                let id = self.alloc_id();
                push_inst(&mut self.types_consts_globals, OP_TYPE_FLOAT, &[id, 32]);
                id
            }
            TypeKey::Vector(size, scalar) => {
                let comp = self.type_id(&Type::Scalar(*scalar));
                let id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_VECTOR,
                    &[id, comp, u32::from(*size)],
                );
                id
            }
            TypeKey::Matrix(cols, rows, scalar) => {
                let col_ty = self.type_id(&Type::Vector {
                    size: *rows,
                    scalar: *scalar,
                });
                let id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_MATRIX,
                    &[id, col_ty, u32::from(*cols)],
                );
                id
            }
            TypeKey::Array(elem, count) => {
                let elem_id = self.type_id_from_key((**elem).clone());
                let len_id = self.const_u32(*count);
                let id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_ARRAY,
                    &[id, elem_id, len_id],
                );
                let stride = key_std430_size(elem, &self.struct_defs).max(4);
                push_inst(
                    &mut self.annotations,
                    OP_DECORATE,
                    &[id, DEC_ARRAY_STRIDE, stride],
                );
                id
            }
            TypeKey::RuntimeArray(elem) => {
                let elem_id = self.type_id_from_key((**elem).clone());
                let id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_RUNTIME_ARRAY,
                    &[id, elem_id],
                );
                let stride = key_std430_size(elem, &self.struct_defs).max(4);
                push_inst(
                    &mut self.annotations,
                    OP_DECORATE,
                    &[id, DEC_ARRAY_STRIDE, stride],
                );
                id
            }
            TypeKey::Struct(name) => {
                let field_tys: Vec<Type> = self
                    .struct_defs
                    .get(name.as_str())
                    .map(|s| s.fields.iter().map(|f| f.ty.clone()).collect())
                    .unwrap_or_default();
                let mut member_ids = Vec::with_capacity(field_tys.len() + 1);
                let mut resolved = Vec::with_capacity(field_tys.len());
                for ft in &field_tys {
                    resolved.push(self.type_id(ft));
                }
                let id = self.alloc_id();
                member_ids.push(id);
                member_ids.extend(resolved);
                push_inst(&mut self.types_consts_globals, OP_TYPE_STRUCT, &member_ids);
                self.emit_name(id, name);
                id
            }
            TypeKey::Image2d(s) => {
                let st = self.type_id(&Type::Scalar(*s));
                let id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_IMAGE,
                    &[id, st, 1, 0, 0, 0, 1, 0],
                );
                id
            }
            TypeKey::Sampler => {
                let id = self.alloc_id();
                push_inst(&mut self.types_consts_globals, OP_TYPE_SAMPLER, &[id]);
                id
            }
            TypeKey::SampledImage(s) => {
                let img = self.type_id(&Type::Texture2d(*s));
                let id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_SAMPLED_IMAGE,
                    &[id, img],
                );
                id
            }
            TypeKey::Pointer(sc, pointee) => {
                let p_id = self.type_id_from_key((**pointee).clone());
                let id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_POINTER,
                    &[id, *sc, p_id],
                );
                id
            }
            TypeKey::Function(ret, params) => {
                let r_id = self.type_id_from_key((**ret).clone());
                let p_ids: Vec<u32> = params
                    .iter()
                    .map(|pk| self.type_id_from_key(pk.clone()))
                    .collect();
                let id = self.alloc_id();
                let mut ops = vec![id, r_id];
                ops.extend_from_slice(&p_ids);
                push_inst(&mut self.types_consts_globals, OP_TYPE_FUNCTION, &ops);
                id
            }
            TypeKey::WrapperStruct(_) => self.alloc_id(),
        };
        self.type_cache.insert(key, id);
        id
    }

    fn ptr_type_id(&mut self, storage_class: u32, pointee: &Type) -> u32 {
        let key = type_to_key(pointee);
        self.ptr_type_id_from_key(storage_class, key)
    }

    fn ptr_type_id_from_key(&mut self, storage_class: u32, pointee: TypeKey) -> u32 {
        self.type_id_from_key(TypeKey::Pointer(storage_class, Box::new(pointee)))
    }

    fn fn_type_id(&mut self, ret: TypeKey, params: Vec<TypeKey>) -> u32 {
        self.type_id_from_key(TypeKey::Function(Box::new(ret), params))
    }

    fn sampled_image_type_id(&mut self, scalar: ScalarType) -> u32 {
        self.type_id_from_key(TypeKey::SampledImage(scalar))
    }

    fn emit_name(&mut self, target_id: u32, name: &str) {
        let mut ops = vec![target_id];
        encode_string_words(name, &mut ops);
        push_inst(&mut self.names, OP_NAME, &ops);
    }
}

#[derive(Debug, Clone, Copy)]
enum ConstScalar {
    Bool(bool),
    I32(i32),
    U32(u32),
    F32(f32),
}

fn scalar_const_value(expr: &Expr) -> Option<ConstScalar> {
    match expr {
        Expr::BoolLit(v) => Some(ConstScalar::Bool(*v)),
        Expr::IntLit(v) => Some(ConstScalar::I32(*v)),
        Expr::UintLit(v) => Some(ConstScalar::U32(*v)),
        Expr::FloatLit(v) => Some(ConstScalar::F32(*v)),
        Expr::Unary {
            op: UnaryOp::Neg,
            expr,
        } => match scalar_const_value(expr)? {
            ConstScalar::I32(v) => Some(ConstScalar::I32(v.wrapping_neg())),
            ConstScalar::F32(v) => Some(ConstScalar::F32(-v)),
            _ => None,
        },
        Expr::Binary { op, lhs, rhs } => {
            let l = scalar_const_value(lhs)?;
            let r = scalar_const_value(rhs)?;
            match (op, l, r) {
                (BinaryOp::Add, ConstScalar::F32(a), ConstScalar::F32(b)) => {
                    Some(ConstScalar::F32(a + b))
                }
                (BinaryOp::Sub, ConstScalar::F32(a), ConstScalar::F32(b)) => {
                    Some(ConstScalar::F32(a - b))
                }
                (BinaryOp::Mul, ConstScalar::F32(a), ConstScalar::F32(b)) => {
                    Some(ConstScalar::F32(a * b))
                }
                (BinaryOp::Div, ConstScalar::F32(a), ConstScalar::F32(b)) => {
                    Some(ConstScalar::F32(a / b))
                }
                (BinaryOp::Add, ConstScalar::I32(a), ConstScalar::I32(b)) => {
                    Some(ConstScalar::I32(a.wrapping_add(b)))
                }
                (BinaryOp::Sub, ConstScalar::I32(a), ConstScalar::I32(b)) => {
                    Some(ConstScalar::I32(a.wrapping_sub(b)))
                }
                (BinaryOp::Mul, ConstScalar::I32(a), ConstScalar::I32(b)) => {
                    Some(ConstScalar::I32(a.wrapping_mul(b)))
                }
                (BinaryOp::Add, ConstScalar::U32(a), ConstScalar::U32(b)) => {
                    Some(ConstScalar::U32(a.wrapping_add(b)))
                }
                (BinaryOp::Sub, ConstScalar::U32(a), ConstScalar::U32(b)) => {
                    Some(ConstScalar::U32(a.wrapping_sub(b)))
                }
                (BinaryOp::Mul, ConstScalar::U32(a), ConstScalar::U32(b)) => {
                    Some(ConstScalar::U32(a.wrapping_mul(b)))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn type_to_key(ty: &Type) -> TypeKey {
    match ty {
        Type::Void => TypeKey::Void,
        Type::Scalar(ScalarType::Bool) => TypeKey::Bool,
        Type::Scalar(ScalarType::I32) => TypeKey::I32,
        Type::Scalar(ScalarType::U32) => TypeKey::U32,
        Type::Scalar(ScalarType::F32) => TypeKey::F32,
        Type::Vector { size, scalar } => TypeKey::Vector(*size, *scalar),
        Type::Matrix { cols, rows, scalar } => TypeKey::Matrix(*cols, *rows, *scalar),
        Type::Array { elem, count } => {
            let ek = Box::new(type_to_key(elem));
            if let Some(n) = count {
                TypeKey::Array(ek, *n)
            } else {
                TypeKey::RuntimeArray(ek)
            }
        }
        Type::Struct(name) => TypeKey::Struct(name.clone()),
        Type::Texture2d(s) => TypeKey::Image2d(*s),
        Type::Sampler => TypeKey::Sampler,
    }
}

fn push_inst(buf: &mut Vec<u32>, opcode: u16, operands: &[u32]) {
    let word_count = u32::try_from(operands.len() + 1).unwrap_or(1);
    buf.push((word_count << 16) | u32::from(opcode));
    buf.extend_from_slice(operands);
}

fn encode_string_words(s: &str, out: &mut Vec<u32>) {
    let bytes = s.as_bytes();
    let total = bytes.len() + 1;
    let words = total.div_ceil(4);
    for w in 0..words {
        let mut chunk = [0u8; 4];
        for (i, slot) in chunk.iter_mut().enumerate() {
            let idx = w * 4 + i;
            if idx < bytes.len() {
                *slot = bytes[idx];
            }
        }
        out.push(u32::from_le_bytes(chunk));
    }
}

fn decode_string_words(words: &[u32]) -> String {
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for &w in words {
        for b in w.to_le_bytes() {
            if b == 0 {
                return String::from_utf8_lossy(&bytes).into_owned();
            }
            bytes.push(b);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

const fn spirv_builtin_id(b: Builtin) -> u32 {
    match b {
        Builtin::Position => 0,
        Builtin::FrontFacing => 17,
        Builtin::FragDepth => 22,
        Builtin::NumWorkgroups => 24,
        Builtin::WorkgroupId => 26,
        Builtin::LocalInvocationId => 27,
        Builtin::GlobalInvocationId => 28,
        Builtin::LocalInvocationIndex => 29,
        Builtin::VertexIndex => 42,
        Builtin::InstanceIndex => 43,
    }
}

const fn assign_to_binop(op: AssignOp) -> BinaryOp {
    match op {
        AssignOp::AddAssign | AssignOp::Assign => BinaryOp::Add,
        AssignOp::SubAssign => BinaryOp::Sub,
        AssignOp::MulAssign => BinaryOp::Mul,
        AssignOp::DivAssign => BinaryOp::Div,
        AssignOp::ModAssign => BinaryOp::Mod,
        AssignOp::BitAndAssign => BinaryOp::BitAnd,
        AssignOp::BitOrAssign => BinaryOp::BitOr,
        AssignOp::BitXorAssign => BinaryOp::BitXor,
        AssignOp::ShlAssign => BinaryOp::Shl,
        AssignOp::ShrAssign => BinaryOp::Shr,
    }
}

const fn swizzle_index(b: u8) -> Option<u8> {
    match b {
        b'x' | b'r' => Some(0),
        b'y' | b'g' => Some(1),
        b'z' | b'b' => Some(2),
        b'w' | b'a' => Some(3),
        _ => None,
    }
}

fn std430_align(ty: &Type, structs: &HashMap<&str, &StructDef>) -> u32 {
    match ty {
        Type::Vector { size: 2, .. } => 8,
        Type::Vector { size: 3 | 4, .. } | Type::Matrix { .. } => 16,
        Type::Array { elem, .. } => std430_align(elem, structs),
        Type::Struct(name) => structs
            .get(name.as_str())
            .and_then(|s| s.fields.iter().map(|f| std430_align(&f.ty, structs)).max())
            .unwrap_or(4),
        _ => 4,
    }
}

fn std430_size(ty: &Type, structs: &HashMap<&str, &StructDef>) -> u32 {
    match ty {
        Type::Vector { size, .. } => u32::from(*size) * 4,
        Type::Matrix { cols, rows, .. } => u32::from(*cols) * align_up(u32::from(*rows) * 4, 16),
        Type::Array { elem, count } => {
            std430_size(elem, structs).saturating_mul(count.unwrap_or(1))
        }
        Type::Struct(name) => {
            let Some(sdef) = structs.get(name.as_str()) else {
                return 4;
            };
            let mut off = 0u32;
            let mut max_a = 4u32;
            for f in &sdef.fields {
                let a = std430_align(&f.ty, structs);
                max_a = max_a.max(a);
                off = align_up(off, a).saturating_add(std430_size(&f.ty, structs));
            }
            align_up(off, max_a)
        }
        _ => 4,
    }
}

fn key_std430_size(key: &TypeKey, structs: &HashMap<&str, &StructDef>) -> u32 {
    match key {
        TypeKey::Vector(sz, _) => u32::from(*sz) * 4,
        TypeKey::Struct(name) => std430_size(&Type::Struct(name.clone()), structs),
        _ => 4,
    }
}

const fn align_up(value: u32, align: u32) -> u32 {
    if align <= 1 {
        return value;
    }
    let rem = value % align;
    if rem == 0 {
        value
    } else {
        value.saturating_add(align - rem)
    }
}

/// Structurally validates a binary `SPIR-V` module stream.
///
/// Verifies header magic, version, SSA ID bounds, uniqueness of result IDs,
/// instruction word lengths, mandatory capability/memory-model/entry-point
/// instructions, and basic-block termination inside every function.
///
/// Spec: Khronos SPIR-V 1.5 §2.3–§2.16
///
/// # Errors
/// Returns [`SpirvValidationError`] describing the first structural violation.
#[allow(clippy::too_many_lines)]
pub fn validate_spirv(words: &[u32]) -> Result<SpirvSummary, SpirvValidationError> {
    if words.len() < 5 {
        return Err(SpirvValidationError {
            word_offset: 0,
            message: format!("SPIR-V stream too short ({} words, need >= 5)", words.len()),
        });
    }
    if words[0] != SPIRV_MAGIC {
        return Err(SpirvValidationError {
            word_offset: 0,
            message: format!("invalid SPIR-V magic 0x{:08x}", words[0]),
        });
    }
    let version = words[1];
    let version_major = u8::try_from((version >> 16) & 0xFF).unwrap_or(0);
    let version_minor = u8::try_from((version >> 8) & 0xFF).unwrap_or(0);
    if version_major != 1 || version_minor > 6 {
        return Err(SpirvValidationError {
            word_offset: 1,
            message: format!("unsupported SPIR-V version {version_major}.{version_minor}"),
        });
    }
    let bound = words[3];
    if bound == 0 {
        return Err(SpirvValidationError {
            word_offset: 3,
            message: "SPIR-V ID bound must be > 0".to_owned(),
        });
    }
    if words[4] != 0 {
        return Err(SpirvValidationError {
            word_offset: 4,
            message: format!("reserved SPIR-V schema word must be 0, got {}", words[4]),
        });
    }

    let mut pos = 5usize;
    let mut instruction_count = 0usize;
    let mut has_shader_cap = false;
    let mut has_memory_model = false;
    let mut entry_points = Vec::new();
    let mut defined_ids = HashSet::new();
    let mut in_function = false;
    let mut in_block = false;
    let mut block_terminated = false;

    while pos < words.len() {
        let header = words[pos];
        let word_count = (header >> 16) as usize;
        let opcode = u16::try_from(header & 0xFFFF).unwrap_or(0);
        if word_count == 0 || pos + word_count > words.len() {
            return Err(SpirvValidationError {
                word_offset: pos,
                message: format!(
                    "truncated or zero-length instruction (opcode={opcode}, word_count={word_count})"
                ),
            });
        }
        let ops = &words[pos + 1..pos + word_count];

        if let Some(res_id) = instruction_result_id(opcode, ops) {
            if res_id == 0 || res_id >= bound {
                return Err(SpirvValidationError {
                    word_offset: pos,
                    message: format!("result ID %{res_id} out of bounds (bound={bound})"),
                });
            }
            if !defined_ids.insert(res_id) {
                return Err(SpirvValidationError {
                    word_offset: pos,
                    message: format!("duplicate SSA result ID %{res_id}"),
                });
            }
        }

        match opcode {
            OP_CAPABILITY => {
                if ops.first() == Some(&1) {
                    has_shader_cap = true;
                }
            }
            OP_MEMORY_MODEL => {
                if ops.len() < 2 {
                    return Err(SpirvValidationError {
                        word_offset: pos,
                        message: "OpMemoryModel requires 2 operands".to_owned(),
                    });
                }
                has_memory_model = true;
            }
            OP_ENTRY_POINT => {
                if ops.len() < 3 {
                    return Err(SpirvValidationError {
                        word_offset: pos,
                        message: "OpEntryPoint requires at least 3 operands".to_owned(),
                    });
                }
                entry_points.push(decode_string_words(&ops[2..]));
            }
            OP_FUNCTION => {
                if in_function {
                    return Err(SpirvValidationError {
                        word_offset: pos,
                        message: "nested OpFunction without OpFunctionEnd".to_owned(),
                    });
                }
                in_function = true;
                in_block = false;
                block_terminated = false;
            }
            OP_LABEL => {
                if !in_function {
                    return Err(SpirvValidationError {
                        word_offset: pos,
                        message: "OpLabel outside function".to_owned(),
                    });
                }
                if in_block && !block_terminated {
                    return Err(SpirvValidationError {
                        word_offset: pos,
                        message: "previous basic block was not terminated before OpLabel"
                            .to_owned(),
                    });
                }
                in_block = true;
                block_terminated = false;
            }
            OP_BRANCH
            | OP_BRANCH_CONDITIONAL
            | OP_SWITCH
            | OP_KILL
            | OP_RETURN
            | OP_RETURN_VALUE
            | OP_UNREACHABLE
            | OP_TERMINATE_INVOCATION => {
                if !in_block {
                    return Err(SpirvValidationError {
                        word_offset: pos,
                        message: "block terminator outside basic block".to_owned(),
                    });
                }
                block_terminated = true;
            }
            OP_FUNCTION_END => {
                if !in_function {
                    return Err(SpirvValidationError {
                        word_offset: pos,
                        message: "OpFunctionEnd without matching OpFunction".to_owned(),
                    });
                }
                if in_block && !block_terminated {
                    return Err(SpirvValidationError {
                        word_offset: pos,
                        message: "final basic block in function lacks a terminator".to_owned(),
                    });
                }
                in_function = false;
                in_block = false;
                block_terminated = false;
            }
            _ => {}
        }

        instruction_count += 1;
        pos += word_count;
    }

    if in_function {
        return Err(SpirvValidationError {
            word_offset: words.len(),
            message: "unterminated OpFunction at end of module".to_owned(),
        });
    }
    if !has_shader_cap {
        return Err(SpirvValidationError {
            word_offset: 5,
            message: "missing OpCapability Shader".to_owned(),
        });
    }
    if !has_memory_model {
        return Err(SpirvValidationError {
            word_offset: 5,
            message: "missing OpMemoryModel".to_owned(),
        });
    }
    if entry_points.is_empty() {
        return Err(SpirvValidationError {
            word_offset: 5,
            message: "SPIR-V module has no OpEntryPoint".to_owned(),
        });
    }

    Ok(SpirvSummary {
        version_major,
        version_minor,
        bound,
        instruction_count,
        entry_points,
    })
}

fn instruction_result_id(opcode: u16, ops: &[u32]) -> Option<u32> {
    match opcode {
        // Result ID is operand 0 (no result type)
        OP_EXT_INST_IMPORT
        | OP_TYPE_VOID
        | OP_TYPE_BOOL
        | OP_TYPE_INT
        | OP_TYPE_FLOAT
        | OP_TYPE_VECTOR
        | OP_TYPE_MATRIX
        | OP_TYPE_IMAGE
        | OP_TYPE_SAMPLER
        | OP_TYPE_SAMPLED_IMAGE
        | OP_TYPE_ARRAY
        | OP_TYPE_RUNTIME_ARRAY
        | OP_TYPE_STRUCT
        | OP_TYPE_POINTER
        | OP_TYPE_FUNCTION
        | OP_LABEL => ops.first().copied(),
        // Result ID is operand 1 (operand 0 is Result Type)
        OP_EXT_INST
        | OP_CONSTANT_TRUE
        | OP_CONSTANT_FALSE
        | OP_CONSTANT
        | OP_FUNCTION
        | OP_FUNCTION_PARAMETER
        | OP_FUNCTION_CALL
        | OP_VARIABLE
        | OP_LOAD
        | OP_ACCESS_CHAIN
        | OP_VECTOR_SHUFFLE
        | OP_COMPOSITE_CONSTRUCT
        | OP_COMPOSITE_EXTRACT
        | OP_SAMPLED_IMAGE
        | OP_IMAGE_SAMPLE_IMPLICIT_LOD
        | OP_IMAGE_FETCH
        | OP_CONVERT_F_TO_U
        | OP_CONVERT_F_TO_S
        | OP_CONVERT_S_TO_F
        | OP_CONVERT_U_TO_F
        | OP_BITCAST
        | OP_S_NEGATE
        | OP_F_NEGATE
        | OP_I_ADD
        | OP_F_ADD
        | OP_I_SUB
        | OP_F_SUB
        | OP_I_MUL
        | OP_F_MUL
        | OP_U_DIV
        | OP_S_DIV
        | OP_F_DIV
        | OP_U_MOD
        | OP_S_REM
        | OP_F_MOD
        | OP_VECTOR_TIMES_SCALAR
        | OP_MATRIX_TIMES_VECTOR
        | OP_MATRIX_TIMES_MATRIX
        | OP_DOT
        | OP_LOGICAL_OR
        | OP_LOGICAL_AND
        | OP_LOGICAL_NOT
        | OP_SELECT
        | OP_I_EQUAL
        | OP_I_NOT_EQUAL
        | OP_U_GREATER_THAN
        | OP_S_GREATER_THAN
        | OP_U_GREATER_THAN_EQUAL
        | OP_S_GREATER_THAN_EQUAL
        | OP_U_LESS_THAN
        | OP_S_LESS_THAN
        | OP_U_LESS_THAN_EQUAL
        | OP_S_LESS_THAN_EQUAL
        | OP_F_ORD_EQUAL
        | OP_F_ORD_NOT_EQUAL
        | OP_F_ORD_LESS_THAN
        | OP_F_ORD_GREATER_THAN
        | OP_F_ORD_LESS_THAN_EQUAL
        | OP_F_ORD_GREATER_THAN_EQUAL
        | OP_SHIFT_RIGHT_LOGICAL
        | OP_SHIFT_RIGHT_ARITHMETIC
        | OP_SHIFT_LEFT_LOGICAL
        | OP_BITWISE_OR
        | OP_BITWISE_XOR
        | OP_BITWISE_AND
        | OP_NOT => ops.get(1).copied(),
        _ => None,
    }
}
