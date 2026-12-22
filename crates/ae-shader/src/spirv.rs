//! Clean-room `SPIR-V 1.5` binary emitter plus bounded structural/semantic
//! binary validation. The validator is not a replacement for `spirv-val`.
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
const MAX_TYPE_RECURSION_DEPTH: u32 = 64;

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
const OP_IMAGE_QUERY_SIZE_LOD: u16 = 103;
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
const OP_LOGICAL_EQUAL: u16 = 164;
const OP_LOGICAL_NOT_EQUAL: u16 = 165;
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
const DEC_COL_MAJOR: u32 = 5;
const DEC_ARRAY_STRIDE: u32 = 6;
const DEC_MATRIX_STRIDE: u32 = 7;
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
    if scalar_const_value(expr, module, 0).is_some() {
        return true;
    }
    match expr {
        Expr::TypeConstruct { ty, args } => match ty {
            Type::Vector { size, .. } => {
                (args.len() == 1 || args.len() == usize::from(*size))
                    && args
                        .iter()
                        .all(|arg| scalar_const_value(arg, module, 0).is_some())
            }
            Type::Array { elem, count } => {
                count.is_some_and(|count| args.len() == usize::try_from(count).unwrap_or(0))
                    && args.iter().all(|arg| match elem.as_ref() {
                        Type::Scalar(_) => scalar_const_value(arg, module, 0).is_some(),
                        _ => supported_const_expr(arg, module),
                    })
            }
            Type::Scalar(_) => scalar_const_value(expr, module, 0).is_some(),
            _ => false,
        },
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
    ssa_value: Option<u32>,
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
    block_decorated_structs: HashSet<u32>,
    layout_decorated_structs: HashSet<u32>,
    visiting_structs: HashSet<String>,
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
            block_decorated_structs: HashSet::new(),
            layout_decorated_structs: HashSet::new(),
            visiting_structs: HashSet::new(),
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
                // Recursively decorate any structs reachable inside `g.ty`
                // (e.g. `array<Item>`, `array<Item, N>`, and nested structs).
                self.decorate_buffer_reachable_structs(&g.ty, 0);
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
                ssa_value: None,
            },
        );
    }

    fn decorate_block_struct(&mut self, struct_id: u32, sname: &str) {
        if self.block_decorated_structs.insert(struct_id) {
            push_inst(&mut self.annotations, OP_DECORATE, &[struct_id, DEC_BLOCK]);
        }
        self.decorate_struct_layout(struct_id, sname, 0);
    }

    fn decorate_buffer_reachable_structs(&mut self, ty: &Type, depth: u32) {
        if depth >= MAX_TYPE_RECURSION_DEPTH {
            return;
        }
        match ty {
            Type::Struct(sname) => {
                let struct_id = self.type_id(ty);
                self.decorate_struct_layout(struct_id, sname, depth + 1);
            }
            Type::Array { elem, .. } => {
                // Ensure the array type itself is materialized with its `ArrayStride`
                // decoration, then recurse into its element type.
                let _ = self.type_id(ty);
                self.decorate_buffer_reachable_structs(elem, depth + 1);
            }
            _ => {}
        }
    }

    fn decorate_struct_layout(&mut self, struct_id: u32, sname: &str, depth: u32) {
        if depth >= MAX_TYPE_RECURSION_DEPTH || !self.layout_decorated_structs.insert(struct_id) {
            return;
        }
        let field_tys: Vec<Type> = self
            .struct_defs
            .get(sname)
            .map_or_default(|sdef| sdef.fields.iter().map(|f| f.ty.clone()).collect());
        let mut offset = 0u32;
        for (idx, field_ty) in field_tys.iter().enumerate() {
            let align = std430_align(field_ty, &self.struct_defs);
            offset = align_up(offset, align);
            let member_idx = u32::try_from(idx).unwrap_or(0);
            push_inst(
                &mut self.annotations,
                OP_MEMBER_DECORATE,
                &[struct_id, member_idx, DEC_OFFSET, offset],
            );
            if let Some(stride) = matrix_column_stride(field_ty) {
                push_inst(
                    &mut self.annotations,
                    OP_MEMBER_DECORATE,
                    &[struct_id, member_idx, DEC_COL_MAJOR],
                );
                push_inst(
                    &mut self.annotations,
                    OP_MEMBER_DECORATE,
                    &[struct_id, member_idx, DEC_MATRIX_STRIDE, stride],
                );
            }
            self.decorate_buffer_reachable_structs(field_ty, depth + 1);
            offset = offset.saturating_add(std430_size(field_ty, &self.struct_defs));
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
                    ssa_value: None,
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
                        let iv =
                            self.alloc_interface_var(SC_INPUT, stage, &field.ty, field.binding);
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
                        ssa_value: None,
                    },
                );
            } else {
                let iv = self.alloc_interface_var(SC_INPUT, stage, &p.ty, p.binding);
                interface_ids.push(iv);
                scope.insert(
                    p.name.clone(),
                    LocalSlot {
                        ptr_id: iv,
                        ty: p.ty.clone(),
                        storage_class: SC_INPUT,
                        wrapped_in_struct: false,
                        ssa_value: None,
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
                        let ov =
                            self.alloc_interface_var(SC_OUTPUT, stage, &field.ty, field.binding);
                        interface_ids.push(ov);
                        output_vars.push(EntryIoVar {
                            var_id: ov,
                            ty: field.ty,
                            field_name: Some(field.name),
                        });
                    }
                }
            } else {
                let ov = self.alloc_interface_var(
                    SC_OUTPUT,
                    stage,
                    &func.return_type,
                    func.return_binding,
                );
                interface_ids.push(ov);
                output_vars.push(EntryIoVar {
                    var_id: ov,
                    ty: func.return_type.clone(),
                    field_name: None,
                });
            }
        }

        // SPIR-V 1.4+ requires every global variable referenced by an entry point
        // (including storage/uniform buffers, not just Input/Output) to appear in
        // `OpEntryPoint`'s interface operand list. Sort by id for determinism.
        let mut extra_globals: Vec<u32> = self
            .global_slots
            .values()
            .map(|slot| slot.ptr_id)
            .filter(|id| !interface_ids.contains(id))
            .collect();
        extra_globals.sort_unstable();
        interface_ids.extend(extra_globals);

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
        stage: ShaderStage,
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
                    let id = if builtin == Builtin::Position
                        && stage == ShaderStage::Fragment
                        && storage_class == SC_INPUT
                    {
                        // SPIR-V BuiltIn FragCoord (15) replaces Position (0) for fragment inputs.
                        15
                    } else {
                        spirv_builtin_id(builtin)
                    };
                    push_inst(
                        &mut self.annotations,
                        OP_DECORATE,
                        &[var_id, DEC_BUILTIN, id],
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
                // Bind immutable `let` directly as an SSA value so structs loaded from
                // layout-decorated storage/uniform buffers never create illegal
                // `OpVariable Function` declarations (VUID-StandaloneSpirv-None-10684).
                if let Some(scope) = scopes.last_mut() {
                    if matches!(final_ty, Type::Struct(_)) {
                        scope.insert(
                            name.clone(),
                            LocalSlot {
                                ptr_id: 0,
                                ty: final_ty,
                                storage_class: SC_FUNCTION,
                                wrapped_in_struct: false,
                                ssa_value: Some(coerced),
                            },
                        );
                    } else {
                        let ptr = self.alloc_local_var(&final_ty, fn_locals);
                        push_inst(insts, OP_STORE, &[ptr, coerced]);
                        scope.insert(
                            name.clone(),
                            LocalSlot {
                                ptr_id: ptr,
                                ty: final_ty,
                                storage_class: SC_FUNCTION,
                                wrapped_in_struct: false,
                                ssa_value: None,
                            },
                        );
                    }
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
                            ssa_value: None,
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
                let check_lbl = self.alloc_id();
                let body_lbl = self.alloc_id();
                let cont_lbl = self.alloc_id();
                let merge_lbl = self.alloc_id();

                push_inst(insts, OP_BRANCH, &[header_lbl]);
                push_inst(insts, OP_LABEL, &[header_lbl]);
                push_inst(insts, OP_LOOP_MERGE, &[merge_lbl, cont_lbl, 0]);
                if let Some(c) = cond {
                    // Place condition evaluation in its own block after the merge
                    // instruction so `OpLoopMerge` immediately precedes the branch
                    // even when `cond` contains short-circuit CFG.
                    push_inst(insts, OP_BRANCH, &[check_lbl]);
                    push_inst(insts, OP_LABEL, &[check_lbl]);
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
                let check_lbl = self.alloc_id();
                let body_lbl = self.alloc_id();
                let cont_lbl = self.alloc_id();
                let merge_lbl = self.alloc_id();

                push_inst(insts, OP_BRANCH, &[header_lbl]);
                push_inst(insts, OP_LABEL, &[header_lbl]);
                push_inst(insts, OP_LOOP_MERGE, &[merge_lbl, cont_lbl, 0]);
                push_inst(insts, OP_BRANCH, &[check_lbl]);
                push_inst(insts, OP_LABEL, &[check_lbl]);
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
                if slot.ssa_value.is_some() {
                    return None;
                }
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
                if let Some(slot) = self.lookup_slot(name, scopes)
                    && let Some(val_id) = slot.ssa_value
                {
                    return (val_id, slot.ty);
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
        if callee == "textureDimensions" && !eval.is_empty() {
            let res_ty = Type::vec_u32(2);
            let res_ty_id = self.type_id(&res_ty);
            let lod = eval
                .get(1)
                .map_or_else(|| self.const_u32(0), |(lod, _)| *lod);
            let res_id = self.alloc_id();
            push_inst(
                insts,
                OP_IMAGE_QUERY_SIZE_LOD,
                &[res_ty_id, res_id, eval[0].0, lod],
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
            for (v, ty) in eval {
                let operand = match (&res_ty, &ty) {
                    (Type::Vector { size, scalar }, Type::Scalar(_))
                        if !matches!(callee, "length" | "distance") =>
                    {
                        let coerced = self.coerce_scalar(v, &ty, &Type::Scalar(*scalar), insts);
                        self.splat_scalar(coerced, *size, *scalar, insts)
                    }
                    _ => v,
                };
                ops.push(operand);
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
            (BinaryOp::Eq, ScalarType::Bool) => OP_LOGICAL_EQUAL,
            (BinaryOp::Eq, ScalarType::F32) => OP_F_ORD_EQUAL,
            (BinaryOp::Eq, _) => OP_I_EQUAL,
            (BinaryOp::Ne, ScalarType::Bool) => OP_LOGICAL_NOT_EQUAL,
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

    fn materialize_const_scalar(&mut self, value: ConstScalar, hint: Option<&Type>) -> (u32, Type) {
        let (value, ty) = if let Some(Type::Scalar(target)) = hint {
            convert_const_scalar(value, *target).map_or_else(
                || (value, const_scalar_type(value)),
                |converted| (converted, Type::Scalar(*target)),
            )
        } else {
            (value, const_scalar_type(value))
        };
        let id = match value {
            ConstScalar::Bool(v) => self.const_bool(v),
            ConstScalar::I32(v) => self.const_i32(v),
            ConstScalar::U32(v) => self.const_u32(v),
            ConstScalar::F32(v) => self.const_f32(v),
        };
        (id, ty)
    }

    fn eval_const_expr(&mut self, expr: &Expr, hint: Option<&Type>) -> (u32, Type) {
        if let Some(value) = scalar_const_value(expr, self.module, 0) {
            return self.materialize_const_scalar(value, hint);
        }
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
                        let scalar_hint = match ty {
                            Type::Vector { scalar, .. } => Some(Type::Scalar(*scalar)),
                            Type::Array { elem, .. } => Some((**elem).clone()),
                            _ => None,
                        };
                        ids.push(self.eval_const_expr(arg, scalar_hint.as_ref()).0);
                    }
                    if let Type::Vector { size, scalar } = ty
                        && ids.len() == 1
                        && args
                            .first()
                            .is_some_and(|arg| scalar_const_value(arg, self.module, 0).is_some())
                    {
                        let scalar_ty = Type::Scalar(*scalar);
                        let mut splatted = Vec::new();
                        for _ in 0..usize::from(*size) {
                            splatted.push(ids[0]);
                        }
                        ids = splatted;
                        let _ = scalar_ty;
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
        let lv = scalar_const_value(lhs, self.module, 0)?;
        let rv = scalar_const_value(rhs, self.module, 0)?;
        let value = eval_const_binary(op, lv, rv)?;
        Some(self.materialize_const_scalar(value, hint))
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
        self.type_id_from_key_depth(key, 0)
    }

    fn type_id_from_key(&mut self, key: TypeKey) -> u32 {
        self.type_id_from_key_depth(key, 0)
    }

    #[allow(clippy::too_many_lines)]
    fn type_id_from_key_depth(&mut self, key: TypeKey, depth: u32) -> u32 {
        if let Some(&id) = self.type_cache.get(&key) {
            return id;
        }
        if depth >= MAX_TYPE_RECURSION_DEPTH {
            return self.type_id_from_key_depth(TypeKey::U32, 0);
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
                let comp =
                    self.type_id_from_key_depth(type_to_key(&Type::Scalar(*scalar)), depth + 1);
                let id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_VECTOR,
                    &[id, comp, u32::from(*size)],
                );
                id
            }
            TypeKey::Matrix(cols, rows, scalar) => {
                let col_ty =
                    self.type_id_from_key_depth(TypeKey::Vector(*rows, *scalar), depth + 1);
                let id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_MATRIX,
                    &[id, col_ty, u32::from(*cols)],
                );
                id
            }
            TypeKey::Array(elem, count) => {
                let elem_id = self.type_id_from_key_depth((**elem).clone(), depth + 1);
                let len_id = self.const_u32(*count);
                let id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_ARRAY,
                    &[id, elem_id, len_id],
                );
                let stride = key_std430_array_stride(elem, &self.struct_defs);
                push_inst(
                    &mut self.annotations,
                    OP_DECORATE,
                    &[id, DEC_ARRAY_STRIDE, stride],
                );
                id
            }
            TypeKey::RuntimeArray(elem) => {
                let elem_id = self.type_id_from_key_depth((**elem).clone(), depth + 1);
                let id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_RUNTIME_ARRAY,
                    &[id, elem_id],
                );
                let stride = key_std430_array_stride(elem, &self.struct_defs);
                push_inst(
                    &mut self.annotations,
                    OP_DECORATE,
                    &[id, DEC_ARRAY_STRIDE, stride],
                );
                id
            }
            TypeKey::Struct(name) => {
                if !self.visiting_structs.insert(name.clone()) {
                    // Defense in depth: validator already rejects cyclic structs,
                    // but never stack-overflow even if invoked directly.
                    return self.type_id_from_key_depth(TypeKey::U32, 0);
                }
                let field_tys: Vec<Type> = self
                    .struct_defs
                    .get(name.as_str())
                    .map_or_default(|s| s.fields.iter().map(|f| f.ty.clone()).collect());
                let mut member_ids = Vec::with_capacity(field_tys.len() + 1);
                let mut resolved = Vec::with_capacity(field_tys.len());
                for ft in &field_tys {
                    resolved.push(self.type_id_from_key_depth(type_to_key(ft), depth + 1));
                }
                self.visiting_structs.remove(name.as_str());
                let id = self.alloc_id();
                member_ids.push(id);
                member_ids.extend(resolved);
                push_inst(&mut self.types_consts_globals, OP_TYPE_STRUCT, &member_ids);
                self.emit_name(id, name);
                id
            }
            TypeKey::Image2d(s) => {
                let st = self.type_id_from_key_depth(type_to_key(&Type::Scalar(*s)), depth + 1);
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
                let img = self.type_id_from_key_depth(TypeKey::Image2d(*s), depth + 1);
                let id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_SAMPLED_IMAGE,
                    &[id, img],
                );
                id
            }
            TypeKey::Pointer(sc, pointee) => {
                let p_id = self.type_id_from_key_depth((**pointee).clone(), depth + 1);
                let id = self.alloc_id();
                push_inst(
                    &mut self.types_consts_globals,
                    OP_TYPE_POINTER,
                    &[id, *sc, p_id],
                );
                id
            }
            TypeKey::Function(ret, params) => {
                let r_id = self.type_id_from_key_depth((**ret).clone(), depth + 1);
                let p_ids: Vec<u32> = params
                    .iter()
                    .map(|pk| self.type_id_from_key_depth(pk.clone(), depth + 1))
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

fn scalar_const_value(expr: &Expr, module: &ShaderModule, depth: u32) -> Option<ConstScalar> {
    if depth > 32 {
        return None;
    }
    match expr {
        Expr::BoolLit(v) => Some(ConstScalar::Bool(*v)),
        Expr::IntLit(v) => Some(ConstScalar::I32(*v)),
        Expr::UintLit(v) => Some(ConstScalar::U32(*v)),
        Expr::FloatLit(v) => Some(ConstScalar::F32(*v)),
        Expr::Ident(name) => {
            let constant = module
                .consts
                .iter()
                .find(|constant| constant.name == *name)?;
            scalar_const_value(&constant.init, module, depth + 1)
        }
        Expr::Unary { op, expr } => {
            let value = scalar_const_value(expr, module, depth + 1)?;
            match (op, value) {
                (UnaryOp::Neg, ConstScalar::I32(v)) => Some(ConstScalar::I32(v.wrapping_neg())),
                (UnaryOp::Neg, ConstScalar::F32(v)) => Some(ConstScalar::F32(-v)),
                (UnaryOp::BitNot, ConstScalar::I32(v)) => Some(ConstScalar::I32(!v)),
                (UnaryOp::BitNot, ConstScalar::U32(v)) => Some(ConstScalar::U32(!v)),
                (UnaryOp::Not, ConstScalar::Bool(v)) => Some(ConstScalar::Bool(!v)),
                _ => None,
            }
        }
        Expr::TypeConstruct { ty, args } => {
            let Type::Scalar(target) = ty else {
                return None;
            };
            let value = scalar_const_value(args.first()?, module, depth + 1)?;
            convert_const_scalar(value, *target)
        }
        Expr::Binary { op, lhs, rhs } => {
            let l = scalar_const_value(lhs, module, depth + 1)?;
            let r = scalar_const_value(rhs, module, depth + 1)?;
            eval_const_binary(*op, l, r)
        }
        _ => None,
    }
}

// WGSL numeric conversion semantics intentionally include rounding/truncation
// where the source cannot be represented exactly. These casts are explicit
// shader-language conversions, not accidental Rust numeric narrowing.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn convert_const_scalar(value: ConstScalar, target: ScalarType) -> Option<ConstScalar> {
    match (value, target) {
        (ConstScalar::Bool(v), ScalarType::Bool) => Some(ConstScalar::Bool(v)),
        (ConstScalar::I32(v), ScalarType::I32) => Some(ConstScalar::I32(v)),
        (ConstScalar::U32(v), ScalarType::U32) => Some(ConstScalar::U32(v)),
        (ConstScalar::F32(v), ScalarType::F32) => Some(ConstScalar::F32(v)),
        (ConstScalar::I32(v), ScalarType::U32) => u32::try_from(v).ok().map(ConstScalar::U32),
        (ConstScalar::U32(v), ScalarType::I32) => i32::try_from(v).ok().map(ConstScalar::I32),
        (ConstScalar::I32(v), ScalarType::F32) => Some(ConstScalar::F32(v as f32)),
        (ConstScalar::U32(v), ScalarType::F32) => Some(ConstScalar::F32(v as f32)),
        (ConstScalar::F32(v), ScalarType::I32) => Some(ConstScalar::I32(v as i32)),
        (ConstScalar::F32(v), ScalarType::U32) => Some(ConstScalar::U32(v as u32)),
        _ => None,
    }
}

#[allow(clippy::too_many_lines, clippy::float_cmp)]
fn eval_const_binary(op: BinaryOp, l: ConstScalar, r: ConstScalar) -> Option<ConstScalar> {
    use BinaryOp as B;
    use ConstScalar as C;
    match (op, l, r) {
        (B::Add, C::F32(a), C::F32(b)) => Some(C::F32(a + b)),
        (B::Sub, C::F32(a), C::F32(b)) => Some(C::F32(a - b)),
        (B::Mul, C::F32(a), C::F32(b)) => Some(C::F32(a * b)),
        (B::Div, C::F32(a), C::F32(b)) => Some(C::F32(a / b)),
        (B::Mod, C::F32(a), C::F32(b)) => Some(C::F32(a % b)),
        (B::Add, C::I32(a), C::I32(b)) => Some(C::I32(a.wrapping_add(b))),
        (B::Sub, C::I32(a), C::I32(b)) => Some(C::I32(a.wrapping_sub(b))),
        (B::Mul, C::I32(a), C::I32(b)) => Some(C::I32(a.wrapping_mul(b))),
        (B::Div, C::I32(a), C::I32(b)) if b != 0 => Some(C::I32(a.wrapping_div(b))),
        (B::Mod, C::I32(a), C::I32(b)) if b != 0 => Some(C::I32(a.wrapping_rem(b))),
        (B::Add, C::U32(a), C::U32(b)) => Some(C::U32(a.wrapping_add(b))),
        (B::Sub, C::U32(a), C::U32(b)) => Some(C::U32(a.wrapping_sub(b))),
        (B::Mul, C::U32(a), C::U32(b)) => Some(C::U32(a.wrapping_mul(b))),
        (B::Div, C::U32(a), C::U32(b)) if b != 0 => Some(C::U32(a / b)),
        (B::Mod, C::U32(a), C::U32(b)) if b != 0 => Some(C::U32(a % b)),
        (B::BitAnd, C::I32(a), C::I32(b)) => Some(C::I32(a & b)),
        (B::BitOr, C::I32(a), C::I32(b)) => Some(C::I32(a | b)),
        (B::BitXor, C::I32(a), C::I32(b)) => Some(C::I32(a ^ b)),
        (B::BitAnd, C::U32(a), C::U32(b)) => Some(C::U32(a & b)),
        (B::BitOr, C::U32(a), C::U32(b)) => Some(C::U32(a | b)),
        (B::BitXor, C::U32(a), C::U32(b)) => Some(C::U32(a ^ b)),
        (B::Shl, C::I32(a), C::I32(b)) if b >= 0 => u32::try_from(b)
            .ok()
            .map(|shift| C::I32(a.wrapping_shl(shift))),
        (B::Shl, C::I32(a), C::U32(b)) => Some(C::I32(a.wrapping_shl(b))),
        (B::Shr, C::I32(a), C::I32(b)) if b >= 0 => u32::try_from(b)
            .ok()
            .map(|shift| C::I32(a.wrapping_shr(shift))),
        (B::Shr, C::I32(a), C::U32(b)) => Some(C::I32(a.wrapping_shr(b))),
        (B::Shl, C::U32(a), C::I32(b)) if b >= 0 => u32::try_from(b)
            .ok()
            .map(|shift| C::U32(a.wrapping_shl(shift))),
        (B::Shl, C::U32(a), C::U32(b)) => Some(C::U32(a.wrapping_shl(b))),
        (B::Shr, C::U32(a), C::I32(b)) if b >= 0 => u32::try_from(b)
            .ok()
            .map(|shift| C::U32(a.wrapping_shr(shift))),
        (B::Shr, C::U32(a), C::U32(b)) => Some(C::U32(a.wrapping_shr(b))),
        (B::And, C::Bool(a), C::Bool(b)) => Some(C::Bool(a && b)),
        (B::Or, C::Bool(a), C::Bool(b)) => Some(C::Bool(a || b)),
        (B::Eq, C::Bool(a), C::Bool(b)) => Some(C::Bool(a == b)),
        (B::Ne, C::Bool(a), C::Bool(b)) => Some(C::Bool(a != b)),
        (B::Eq, C::I32(a), C::I32(b)) => Some(C::Bool(a == b)),
        (B::Ne, C::I32(a), C::I32(b)) => Some(C::Bool(a != b)),
        (B::Lt, C::I32(a), C::I32(b)) => Some(C::Bool(a < b)),
        (B::Le, C::I32(a), C::I32(b)) => Some(C::Bool(a <= b)),
        (B::Gt, C::I32(a), C::I32(b)) => Some(C::Bool(a > b)),
        (B::Ge, C::I32(a), C::I32(b)) => Some(C::Bool(a >= b)),
        (B::Eq, C::U32(a), C::U32(b)) => Some(C::Bool(a == b)),
        (B::Ne, C::U32(a), C::U32(b)) => Some(C::Bool(a != b)),
        (B::Lt, C::U32(a), C::U32(b)) => Some(C::Bool(a < b)),
        (B::Le, C::U32(a), C::U32(b)) => Some(C::Bool(a <= b)),
        (B::Gt, C::U32(a), C::U32(b)) => Some(C::Bool(a > b)),
        (B::Ge, C::U32(a), C::U32(b)) => Some(C::Bool(a >= b)),
        (B::Eq, C::F32(a), C::F32(b)) => Some(C::Bool(a == b)),
        (B::Ne, C::F32(a), C::F32(b)) => Some(C::Bool(a != b)),
        (B::Lt, C::F32(a), C::F32(b)) => Some(C::Bool(a < b)),
        (B::Le, C::F32(a), C::F32(b)) => Some(C::Bool(a <= b)),
        (B::Gt, C::F32(a), C::F32(b)) => Some(C::Bool(a > b)),
        (B::Ge, C::F32(a), C::F32(b)) => Some(C::Bool(a >= b)),
        _ => None,
    }
}

fn const_scalar_type(value: ConstScalar) -> Type {
    match value {
        ConstScalar::Bool(_) => Type::Scalar(ScalarType::Bool),
        ConstScalar::I32(_) => Type::Scalar(ScalarType::I32),
        ConstScalar::U32(_) => Type::Scalar(ScalarType::U32),
        ConstScalar::F32(_) => Type::Scalar(ScalarType::F32),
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

/// WGSL §14.4.4 column stride: column `i` of `matCxR<f32>` is at `i * AlignOf(vecR)`.
const fn std430_matrix_column_stride(rows: u8) -> u32 {
    match rows {
        2 => 8,
        _ => 16,
    }
}

fn matrix_column_stride(ty: &Type) -> Option<u32> {
    match ty {
        Type::Matrix { rows, .. } => Some(std430_matrix_column_stride(*rows)),
        Type::Array { elem, .. } => matrix_column_stride(elem),
        _ => None,
    }
}

fn std430_align(ty: &Type, structs: &HashMap<&str, &StructDef>) -> u32 {
    std430_align_depth(ty, structs, 0)
}

fn std430_align_depth(ty: &Type, structs: &HashMap<&str, &StructDef>, depth: u32) -> u32 {
    if depth >= MAX_TYPE_RECURSION_DEPTH {
        return 4;
    }
    match ty {
        Type::Vector { size: 2, .. } => 8,
        Type::Vector { size: 3 | 4, .. } => 16,
        Type::Matrix { rows, .. } => std430_matrix_column_stride(*rows),
        Type::Array { elem, .. } => std430_align_depth(elem, structs, depth + 1),
        Type::Struct(name) => structs
            .get(name.as_str())
            .and_then(|s| {
                s.fields
                    .iter()
                    .map(|f| std430_align_depth(&f.ty, structs, depth + 1))
                    .max()
            })
            .unwrap_or(4),
        _ => 4,
    }
}

fn std430_size(ty: &Type, structs: &HashMap<&str, &StructDef>) -> u32 {
    std430_size_depth(ty, structs, 0)
}

fn std430_size_depth(ty: &Type, structs: &HashMap<&str, &StructDef>, depth: u32) -> u32 {
    if depth >= MAX_TYPE_RECURSION_DEPTH {
        return 4;
    }
    match ty {
        Type::Vector { size, .. } => u32::from(*size) * 4,
        Type::Matrix { cols, rows, .. } => u32::from(*cols) * std430_matrix_column_stride(*rows),
        Type::Array { elem, count } => {
            let stride = align_up(
                std430_size_depth(elem, structs, depth + 1),
                std430_align_depth(elem, structs, depth + 1),
            )
            .max(4);
            stride.saturating_mul(count.unwrap_or(1))
        }
        Type::Struct(name) => {
            let Some(sdef) = structs.get(name.as_str()) else {
                return 4;
            };
            let mut off = 0u32;
            let mut max_a = 4u32;
            for f in &sdef.fields {
                let a = std430_align_depth(&f.ty, structs, depth + 1);
                max_a = max_a.max(a);
                off = align_up(off, a).saturating_add(std430_size_depth(&f.ty, structs, depth + 1));
            }
            align_up(off, max_a)
        }
        _ => 4,
    }
}

fn key_std430_size_depth(key: &TypeKey, structs: &HashMap<&str, &StructDef>, depth: u32) -> u32 {
    if depth >= MAX_TYPE_RECURSION_DEPTH {
        return 4;
    }
    match key {
        TypeKey::Vector(sz, _) => u32::from(*sz) * 4,
        TypeKey::Matrix(cols, rows, _) => u32::from(*cols) * std430_matrix_column_stride(*rows),
        TypeKey::Struct(name) => std430_size_depth(&Type::Struct(name.clone()), structs, depth + 1),
        TypeKey::Array(elem, count) => {
            key_std430_array_stride_depth(elem, structs, depth + 1).saturating_mul(*count)
        }
        TypeKey::RuntimeArray(elem) => key_std430_array_stride_depth(elem, structs, depth + 1),
        _ => 4,
    }
}

fn key_std430_align_depth(key: &TypeKey, structs: &HashMap<&str, &StructDef>, depth: u32) -> u32 {
    if depth >= MAX_TYPE_RECURSION_DEPTH {
        return 4;
    }
    match key {
        TypeKey::Vector(2, _) => 8,
        TypeKey::Vector(3 | 4, _) => 16,
        TypeKey::Matrix(_, rows, _) => std430_matrix_column_stride(*rows),
        TypeKey::Array(elem, _) | TypeKey::RuntimeArray(elem) => {
            key_std430_align_depth(elem, structs, depth + 1)
        }
        TypeKey::Struct(name) => structs
            .get(name.as_str())
            .and_then(|sdef| {
                sdef.fields
                    .iter()
                    .map(|field| {
                        key_std430_align_depth(&type_to_key(&field.ty), structs, depth + 1)
                    })
                    .max()
            })
            .unwrap_or(4),
        _ => 4,
    }
}

fn key_std430_array_stride(key: &TypeKey, structs: &HashMap<&str, &StructDef>) -> u32 {
    key_std430_array_stride_depth(key, structs, 0)
}

fn key_std430_array_stride_depth(
    key: &TypeKey,
    structs: &HashMap<&str, &StructDef>,
    depth: u32,
) -> u32 {
    align_up(
        key_std430_size_depth(key, structs, depth),
        key_std430_align_depth(key, structs, depth),
    )
    .max(4)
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum SpvTypeKind {
    Void,
    Bool,
    Int { width: u32, signed: bool },
    Float { width: u32 },
    Vector { component: u32, size: u32 },
    Matrix { column_type: u32, columns: u32 },
    Image,
    Sampler,
    SampledImage,
    Array { element: u32, length: u32 },
    RuntimeArray { element: u32 },
    Struct { members: Vec<u32> },
    Pointer { pointee: u32 },
    Function,
}

fn spv_scalar_kind(
    type_id: u32,
    types: &HashMap<u32, SpvTypeKind>,
    depth: u32,
) -> Option<SpvTypeKind> {
    if depth > 8 {
        return None;
    }
    match types.get(&type_id)? {
        SpvTypeKind::Vector { component, .. } => spv_scalar_kind(*component, types, depth + 1),
        kind => Some(kind.clone()),
    }
}

fn spv_bool_shaped(type_id: u32, types: &HashMap<u32, SpvTypeKind>) -> bool {
    matches!(spv_scalar_kind(type_id, types, 0), Some(SpvTypeKind::Bool))
}

fn spv_int_shaped(type_id: u32, types: &HashMap<u32, SpvTypeKind>) -> bool {
    matches!(
        spv_scalar_kind(type_id, types, 0),
        Some(SpvTypeKind::Int { .. })
    )
}

fn spv_float_shaped(type_id: u32, types: &HashMap<u32, SpvTypeKind>) -> bool {
    matches!(
        spv_scalar_kind(type_id, types, 0),
        Some(SpvTypeKind::Float { .. })
    )
}

fn spv_type_size_align(
    type_id: u32,
    types: &HashMap<u32, SpvTypeKind>,
    depth: u32,
) -> Option<(u32, u32)> {
    if depth > 16 {
        return None;
    }
    match types.get(&type_id)? {
        SpvTypeKind::Bool => Some((4, 4)),
        SpvTypeKind::Int { width, .. } | SpvTypeKind::Float { width } => {
            Some((width.div_ceil(8), width.div_ceil(8)))
        }
        SpvTypeKind::Vector { component, size } => {
            let (component_size, _) = spv_type_size_align(*component, types, depth + 1)?;
            let align = match size {
                2 => component_size.saturating_mul(2),
                3 | 4 => 16,
                _ => return None,
            };
            Some((component_size.saturating_mul(*size), align.max(4)))
        }
        SpvTypeKind::Matrix {
            column_type,
            columns,
        } => {
            let (column_size, column_align) = spv_type_size_align(*column_type, types, depth + 1)?;
            let stride = align_up(column_size, column_align).max(4);
            Some((stride.saturating_mul(*columns), column_align.max(4)))
        }
        SpvTypeKind::Array { element, length } => {
            let (size, align) = spv_type_size_align(*element, types, depth + 1)?;
            let stride = align_up(size, align).max(4);
            Some((stride.saturating_mul(*length), align))
        }
        SpvTypeKind::RuntimeArray { element } => {
            let (size, align) = spv_type_size_align(*element, types, depth + 1)?;
            Some((align_up(size, align).max(4), align))
        }
        SpvTypeKind::Struct { members } => {
            let mut offset = 0_u32;
            let mut max_align = 4_u32;
            for member in members {
                let (size, align) = spv_type_size_align(*member, types, depth + 1)?;
                max_align = max_align.max(align);
                offset = align_up(offset, align).saturating_add(size);
            }
            Some((align_up(offset, max_align), max_align))
        }
        _ => None,
    }
}

#[allow(clippy::too_many_lines)]
fn semantic_instruction_error(
    opcode: u16,
    ops: &[u32],
    types: &HashMap<u32, SpvTypeKind>,
    value_types: &HashMap<u32, u32>,
) -> Option<String> {
    let binary_type_error = |integer: bool, float: bool, boolean: bool, name: &str| {
        if ops.len() < 4 {
            return Some(format!(
                "{name} requires result type, result id, and two operands"
            ));
        }
        let result_type = ops[0];
        let lhs_type = value_types.get(&ops[2]).copied();
        let rhs_type = value_types.get(&ops[3]).copied();
        if lhs_type.is_none() || rhs_type.is_none() {
            return Some(format!(
                "{name} references operands with unknown result types"
            ));
        }
        if lhs_type != rhs_type {
            return Some(format!(
                "{name} operand types differ ({lhs_type:?} vs {rhs_type:?})"
            ));
        }
        let valid_category = (integer && spv_int_shaped(result_type, types))
            || (float && spv_float_shaped(result_type, types))
            || (boolean && spv_bool_shaped(result_type, types));
        if !valid_category {
            return Some(format!("{name} result type has invalid scalar category"));
        }
        if lhs_type != Some(result_type) {
            return Some(format!(
                "{name} operand type {lhs_type:?} does not match result type {result_type:?}"
            ));
        }
        None
    };

    match opcode {
        OP_CONSTANT => {
            if ops.len() < 3 {
                return Some("OpConstant requires type, result id, and literal words".into());
            }
            match types.get(&ops[0]) {
                Some(SpvTypeKind::Int { width: 32, .. } | SpvTypeKind::Float { width: 32 })
                    if ops.len() == 3 =>
                {
                    None
                }
                Some(SpvTypeKind::Int { .. } | SpvTypeKind::Float { .. }) => {
                    Some("only 32-bit scalar constants are supported by this validator".into())
                }
                _ => Some("OpConstant result type must be scalar integer or float".into()),
            }
        }
        OP_CONSTANT_TRUE | OP_CONSTANT_FALSE => {
            if types.get(&ops[0]) == Some(&SpvTypeKind::Bool) {
                None
            } else {
                Some("boolean constant result type must be OpTypeBool".into())
            }
        }
        OP_CONSTANT_COMPOSITE => {
            if ops.len() < 3 {
                return Some("OpConstantComposite requires at least one constituent".into());
            }
            match types.get(&ops[0]) {
                Some(SpvTypeKind::Vector { size, .. })
                    if ops.len() == usize::try_from(*size).unwrap_or(0) + 2 =>
                {
                    None
                }
                Some(SpvTypeKind::Array { length, .. })
                    if ops.len() == usize::try_from(*length).unwrap_or(0) + 2 =>
                {
                    None
                }
                Some(SpvTypeKind::Struct { members }) if ops.len() == members.len() + 2 => None,
                Some(
                    SpvTypeKind::Vector { .. }
                    | SpvTypeKind::Array { .. }
                    | SpvTypeKind::Struct { .. },
                ) => Some(
                    "OpConstantComposite constituent count does not match result composite type"
                        .into(),
                ),
                _ => {
                    Some("OpConstantComposite result type must be vector, array, or struct".into())
                }
            }
        }
        OP_CONSTANT_NULL => match types.get(&ops[0]) {
            Some(SpvTypeKind::Void) | None => {
                Some("OpConstantNull requires a non-void result type".into())
            }
            _ => None,
        },
        OP_LOGICAL_EQUAL | OP_LOGICAL_NOT_EQUAL | OP_LOGICAL_AND | OP_LOGICAL_OR => {
            binary_type_error(false, false, true, "logical binary instruction")
        }
        OP_I_EQUAL | OP_I_NOT_EQUAL => {
            if ops.len() < 4 {
                return Some("integer equality requires two operands".into());
            }
            let result_type = ops[0];
            if !spv_bool_shaped(result_type, types) {
                return Some("integer equality result type must be bool-shaped".into());
            }
            let lhs_type = value_types.get(&ops[2]).copied();
            let rhs_type = value_types.get(&ops[3]).copied();
            if lhs_type != rhs_type || lhs_type.is_none() {
                return Some("integer equality operands must have the same known type".into());
            }
            if !lhs_type.is_some_and(|ty| spv_int_shaped(ty, types)) {
                return Some(
                    "OpIEqual/OpINotEqual operands must be integer, not bool or float".into(),
                );
            }
            None
        }
        OP_F_ORD_EQUAL
        | OP_F_ORD_NOT_EQUAL
        | OP_F_ORD_LESS_THAN
        | OP_F_ORD_GREATER_THAN
        | OP_F_ORD_LESS_THAN_EQUAL
        | OP_F_ORD_GREATER_THAN_EQUAL => {
            if ops.len() < 4 {
                return Some("floating comparison requires two operands".into());
            }
            if !spv_bool_shaped(ops[0], types) {
                return Some("floating comparison result type must be bool-shaped".into());
            }
            let lhs_type = value_types.get(&ops[2]).copied();
            let rhs_type = value_types.get(&ops[3]).copied();
            if lhs_type != rhs_type || lhs_type.is_none() {
                return Some("floating comparison operands must have the same known type".into());
            }
            if !lhs_type.is_some_and(|ty| spv_float_shaped(ty, types)) {
                return Some("floating comparison operands must be float-shaped".into());
            }
            None
        }
        OP_U_GREATER_THAN
        | OP_S_GREATER_THAN
        | OP_U_GREATER_THAN_EQUAL
        | OP_S_GREATER_THAN_EQUAL
        | OP_U_LESS_THAN
        | OP_S_LESS_THAN
        | OP_U_LESS_THAN_EQUAL
        | OP_S_LESS_THAN_EQUAL => {
            if ops.len() < 4 {
                return Some("integer comparison requires two operands".into());
            }
            if !spv_bool_shaped(ops[0], types) {
                return Some("integer comparison result type must be bool-shaped".into());
            }
            let lhs_type = value_types.get(&ops[2]).copied();
            let rhs_type = value_types.get(&ops[3]).copied();
            if lhs_type != rhs_type || lhs_type.is_none() {
                return Some("integer comparison operands must have the same known type".into());
            }
            if !lhs_type.is_some_and(|ty| spv_int_shaped(ty, types)) {
                return Some("integer comparison operands must be integer-shaped".into());
            }
            None
        }
        OP_I_ADD | OP_I_SUB | OP_I_MUL | OP_U_DIV | OP_S_DIV | OP_U_MOD | OP_S_REM => {
            binary_type_error(true, false, false, "integer arithmetic instruction")
        }
        OP_F_ADD | OP_F_SUB | OP_F_MUL | OP_F_DIV | OP_F_MOD => {
            binary_type_error(false, true, false, "floating arithmetic instruction")
        }
        OP_BITWISE_OR | OP_BITWISE_XOR | OP_BITWISE_AND => {
            binary_type_error(true, false, false, "bitwise instruction")
        }
        OP_LOAD => {
            if ops.len() < 3 {
                return Some("OpLoad requires result type, result id, and pointer".into());
            }
            let pointer_type = value_types.get(&ops[2]).and_then(|ty| types.get(ty));
            match pointer_type {
                Some(SpvTypeKind::Pointer { pointee }) if *pointee == ops[0] => None,
                Some(SpvTypeKind::Pointer { .. }) => {
                    Some("OpLoad result type differs from pointer pointee type".into())
                }
                _ => Some("OpLoad operand is not a known pointer".into()),
            }
        }
        OP_IMAGE_QUERY_SIZE_LOD => {
            if ops.len() < 4 {
                return Some("OpImageQuerySizeLod requires result type/id/image/lod".into());
            }
            match types.get(&ops[0]) {
                Some(SpvTypeKind::Vector { component, .. })
                    if matches!(
                        types.get(component),
                        Some(SpvTypeKind::Int {
                            width: 32,
                            signed: false
                        })
                    ) =>
                {
                    None
                }
                _ => Some("OpImageQuerySizeLod result type must be a vec of u32".into()),
            }
        }
        _ => None,
    }
}

/// Validates a binary `SPIR-V` module stream structurally plus a bounded set of
/// semantic type/layout invariants. This is not a replacement for `spirv-val`.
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
    let mut spv_types = HashMap::new();
    let mut value_types = HashMap::new();
    let mut literal_constants = HashMap::new();
    let mut array_stride_decorations = Vec::new();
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

        if let Some((result_type, res_id)) = instruction_result_type_and_id(opcode, ops) {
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
            if let Some(result_type) = result_type {
                value_types.insert(res_id, result_type);
            }
        }

        match opcode {
            OP_TYPE_VOID => {
                if ops.len() == 1 {
                    spv_types.insert(ops[0], SpvTypeKind::Void);
                }
            }
            OP_TYPE_BOOL => {
                if ops.len() == 1 {
                    spv_types.insert(ops[0], SpvTypeKind::Bool);
                }
            }
            OP_TYPE_INT => {
                if ops.len() == 3 {
                    spv_types.insert(
                        ops[0],
                        SpvTypeKind::Int {
                            width: ops[1],
                            signed: ops[2] != 0,
                        },
                    );
                }
            }
            OP_TYPE_FLOAT => {
                if ops.len() == 2 {
                    spv_types.insert(ops[0], SpvTypeKind::Float { width: ops[1] });
                }
            }
            OP_TYPE_VECTOR => {
                if ops.len() == 3 {
                    spv_types.insert(
                        ops[0],
                        SpvTypeKind::Vector {
                            component: ops[1],
                            size: ops[2],
                        },
                    );
                }
            }
            OP_TYPE_MATRIX => {
                if ops.len() == 3 {
                    spv_types.insert(
                        ops[0],
                        SpvTypeKind::Matrix {
                            column_type: ops[1],
                            columns: ops[2],
                        },
                    );
                }
            }
            OP_TYPE_IMAGE => {
                if !ops.is_empty() {
                    spv_types.insert(ops[0], SpvTypeKind::Image);
                }
            }
            OP_TYPE_SAMPLER => {
                if ops.len() == 1 {
                    spv_types.insert(ops[0], SpvTypeKind::Sampler);
                }
            }
            OP_TYPE_SAMPLED_IMAGE => {
                if ops.len() >= 2 {
                    spv_types.insert(ops[0], SpvTypeKind::SampledImage);
                }
            }
            OP_TYPE_ARRAY => {
                if ops.len() == 3 {
                    let length = literal_constants.get(&ops[2]).copied().unwrap_or(1);
                    spv_types.insert(
                        ops[0],
                        SpvTypeKind::Array {
                            element: ops[1],
                            length,
                        },
                    );
                }
            }
            OP_TYPE_RUNTIME_ARRAY => {
                if ops.len() == 2 {
                    spv_types.insert(ops[0], SpvTypeKind::RuntimeArray { element: ops[1] });
                }
            }
            OP_TYPE_STRUCT => {
                if !ops.is_empty() {
                    spv_types.insert(
                        ops[0],
                        SpvTypeKind::Struct {
                            members: ops[1..].to_vec(),
                        },
                    );
                }
            }
            OP_TYPE_POINTER => {
                if ops.len() == 3 {
                    spv_types.insert(ops[0], SpvTypeKind::Pointer { pointee: ops[2] });
                }
            }
            OP_TYPE_FUNCTION => {
                if ops.len() >= 2 {
                    spv_types.insert(ops[0], SpvTypeKind::Function);
                }
            }
            OP_CONSTANT => {
                if ops.len() == 3 {
                    literal_constants.insert(ops[1], ops[2]);
                }
            }
            OP_DECORATE => {
                if ops.len() >= 3 && ops[1] == DEC_ARRAY_STRIDE {
                    array_stride_decorations.push((ops[0], ops[2], pos));
                }
            }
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

        if let Some(message) = semantic_instruction_error(opcode, ops, &spv_types, &value_types) {
            return Err(SpirvValidationError {
                word_offset: pos,
                message,
            });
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

    for (target, stride, word_offset) in array_stride_decorations {
        let Some(array_type) = spv_types.get(&target) else {
            return Err(SpirvValidationError {
                word_offset,
                message: format!("ArrayStride decoration target %{target} is not a known type"),
            });
        };
        let element = match array_type {
            SpvTypeKind::Array { element, .. } | SpvTypeKind::RuntimeArray { element } => *element,
            _ => {
                return Err(SpirvValidationError {
                    word_offset,
                    message: format!(
                        "ArrayStride decoration target %{target} is not an array type"
                    ),
                });
            }
        };
        let Some((element_size, element_align)) = spv_type_size_align(element, &spv_types, 0)
        else {
            return Err(SpirvValidationError {
                word_offset,
                message: format!("cannot determine layout of array element type %{element}"),
            });
        };
        let minimum_stride = align_up(element_size, element_align).max(4);
        if stride < minimum_stride || !stride.is_multiple_of(element_align.max(4)) {
            return Err(SpirvValidationError {
                word_offset,
                message: format!(
                    "ArrayStride {stride} is invalid for element size {element_size}, alignment {element_align}; expected at least aligned stride {minimum_stride}"
                ),
            });
        }
    }

    Ok(SpirvSummary {
        version_major,
        version_minor,
        bound,
        instruction_count,
        entry_points,
    })
}

fn instruction_result_type_and_id(opcode: u16, ops: &[u32]) -> Option<(Option<u32>, u32)> {
    match opcode {
        // Result ID is operand 0 and these instructions do not produce typed values.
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
        | OP_LABEL => ops.first().copied().map(|id| (None, id)),
        // Result Type is operand 0 and Result ID is operand 1.
        OP_EXT_INST
        | OP_CONSTANT_TRUE
        | OP_CONSTANT_FALSE
        | OP_CONSTANT
        | OP_CONSTANT_COMPOSITE
        | OP_CONSTANT_NULL
        | OP_FUNCTION
        | OP_FUNCTION_PARAMETER
        | OP_FUNCTION_CALL
        | OP_VARIABLE
        | OP_LOAD
        | OP_ACCESS_CHAIN
        | OP_VECTOR_EXTRACT_DYNAMIC
        | OP_VECTOR_SHUFFLE
        | OP_COMPOSITE_CONSTRUCT
        | OP_COMPOSITE_EXTRACT
        | OP_SAMPLED_IMAGE
        | OP_IMAGE_SAMPLE_IMPLICIT_LOD
        | OP_IMAGE_FETCH
        | OP_IMAGE_QUERY_SIZE_LOD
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
        | OP_LOGICAL_EQUAL
        | OP_LOGICAL_NOT_EQUAL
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
        | OP_NOT => ops.get(1).copied().map(|id| (ops.first().copied(), id)),
        _ => None,
    }
}
