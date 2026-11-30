#![forbid(unsafe_code)]

//! Clean-room shader compiler for Aux Engine (`ae-shader`).
//!
//! Parses `WGSL` and `GLSL ES 3.00` into a unified typed Shader IR, validates
//! types, bindings, entry points, and workgroup limits without panicking, and
//! emits Metal Shading Language (`MSL 3.x`) and binary `SPIR-V 1.5`.

pub mod glsl;
pub mod ir;
pub mod msl;
pub mod spirv;
pub mod validate;
pub mod wgsl;

pub use glsl::parse_glsl;
pub use ir::{
    AddressSpace, AssignOp, BinaryOp, Builtin, ConstDecl, DiagnosticKind, Expr, Function,
    GlobalVar, Interpolation, IoBinding, Param, ResourceBinding, ScalarType, ShaderDiagnostic,
    ShaderError, ShaderModule, ShaderStage, SourceSpan, Stmt, StructDef, StructField, Type,
    UnaryOp,
};
pub use msl::emit_msl;
pub use spirv::{
    SPIRV_MAGIC, SPIRV_VERSION_1_5, SpirvSummary, SpirvValidationError, emit_spirv, validate_spirv,
};
pub use validate::{ValidatedModule, validate_module};
pub use wgsl::parse_wgsl;

/// Compiles `WGSL` source into validated Metal Shading Language (`MSL 3.x`).
///
/// # Errors
/// Returns [`ShaderError`] if parsing or validation fails.
pub fn compile_wgsl_to_msl(source: &str) -> Result<String, ShaderError> {
    let module = parse_wgsl(source)?;
    emit_msl(&module)
}

/// Compiles `WGSL` source into a validated `SPIR-V 1.5` binary word stream.
///
/// # Errors
/// Returns [`ShaderError`] if parsing, validation, or SPIR-V emission fails.
pub fn compile_wgsl_to_spirv(source: &str) -> Result<Vec<u32>, ShaderError> {
    let module = parse_wgsl(source)?;
    emit_spirv(&module)
}

/// Compiles `GLSL ES 3.00` source for `stage` into validated `MSL 3.x`.
///
/// # Errors
/// Returns [`ShaderError`] if parsing or validation fails.
pub fn compile_glsl_to_msl(source: &str, stage: ShaderStage) -> Result<String, ShaderError> {
    let module = parse_glsl(source, stage)?;
    emit_msl(&module)
}

/// Compiles `GLSL ES 3.00` source for `stage` into validated `SPIR-V 1.5` words.
///
/// # Errors
/// Returns [`ShaderError`] if parsing, validation, or SPIR-V emission fails.
pub fn compile_glsl_to_spirv(source: &str, stage: ShaderStage) -> Result<Vec<u32>, ShaderError> {
    let module = parse_glsl(source, stage)?;
    emit_spirv(&module)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_WGSL_COMPUTE: &str = r"
        struct Params {
            scale: f32,
            bias: f32,
        };

        @group(0) @binding(0) var<uniform> params: Params;
        @group(0) @binding(1) var<storage, read> input_data: array<f32>;
        @group(0) @binding(2) var<storage, read_write> output_data: array<f32>;

        fn apply_curve(v: f32) -> f32 {
            let clamped = clamp(v * params.scale + params.bias, 0.0, 1.0);
            return smoothstep(0.0, 1.0, clamped);
        }

        @compute @workgroup_size(64, 1, 1)
        fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
            let idx = gid.x;
            output_data[idx] = apply_curve(input_data[idx]);
        }
    ";

    const SAMPLE_WGSL_RENDER: &str = r"
        struct VertexOut {
            @builtin(position) pos: vec4<f32>,
            @location(0) uv: vec2<f32>,
            @location(1) @interpolate(flat) prim_idx: u32,
        };

        @group(0) @binding(0) var tex: texture_2d<f32>;
        @group(0) @binding(1) var samp: sampler;

        @vertex
        fn vs_main(
            @builtin(vertex_index) vid: u32,
            @builtin(instance_index) iid: u32,
        ) -> VertexOut {
            var x: f32 = -1.0;
            var y: f32 = -1.0;
            if (vid == 1u) {
                x = 3.0;
            } else if (vid == 2u) {
                y = 3.0;
            }
            return VertexOut(vec4<f32>(x, y, 0.0, 1.0), vec2<f32>(x * 0.5 + 0.5, y * 0.5 + 0.5), iid);
        }

        @fragment
        fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
            let sampled = textureSample(tex, samp, in.uv);
            let boost = select(0.5, 1.0, in.prim_idx == 0u);
            return vec4<f32>(sampled.rgb * boost, sampled.a);
        }
    ";

    const SAMPLE_GLSL_VERT: &str = r"
        #version 300 es
        precision highp float;
        layout(location = 0) in vec2 a_pos;
        layout(location = 1) in vec2 a_uv;
        uniform mat4 u_mvp;
        out vec2 v_uv;

        void main() {
            v_uv = a_uv;
            gl_Position = u_mvp * vec4(a_pos, 0.0, 1.0);
        }
    ";

    const SAMPLE_GLSL_FRAG: &str = r"
        #version 300 es
        precision mediump float;
        in vec2 v_uv;
        uniform sampler2D u_tex;
        uniform vec4 u_tint;
        out vec4 frag_color;

        void main() {
            vec4 c = texture(u_tex, v_uv);
            float lum = dot(c.rgb, vec3(0.299, 0.587, 0.114));
            vec3 mixed = mix(c.rgb, vec3(lum), 0.25);
            frag_color = vec4(mixed, c.a) * u_tint;
        }
    ";

    #[test]
    fn wgsl_compute_compiles_to_msl_and_spirv() -> Result<(), ShaderError> {
        let msl = compile_wgsl_to_msl(SAMPLE_WGSL_COMPUTE)?;
        assert!(msl.contains("#include <metal_stdlib>"));
        assert!(msl.contains("kernel void cs_main("));
        assert!(msl.contains("[[thread_position_in_grid]]"));
        assert!(msl.contains("[[buffer(0)]]"));
        assert!(msl.contains("[[buffer(1)]]"));
        assert!(msl.contains("[[buffer(2)]]"));

        let spv = compile_wgsl_to_spirv(SAMPLE_WGSL_COMPUTE)?;
        assert_eq!(spv[0], SPIRV_MAGIC);
        assert_eq!(spv[1], SPIRV_VERSION_1_5);
        let summary = validate_spirv(&spv).map_err(|e| {
            ShaderError::single(ShaderDiagnostic::new(
                DiagnosticKind::Codegen,
                e.to_string(),
            ))
        })?;
        assert_eq!(summary.entry_points, vec!["cs_main"]);
        assert!(summary.instruction_count > 20);
        Ok(())
    }

    #[test]
    fn wgsl_render_pipeline_compiles_to_msl_and_spirv() -> Result<(), ShaderError> {
        let msl = compile_wgsl_to_msl(SAMPLE_WGSL_RENDER)?;
        assert!(msl.contains("vertex VertexOut vs_main("));
        assert!(msl.contains("fragment float4 fs_main("));
        assert!(msl.contains("[[position]]"));
        assert!(msl.contains("[[flat]]"));
        assert!(msl.contains("[[texture(0)]]"));
        assert!(msl.contains("[[sampler(1)]]"));
        assert!(msl.contains("tex.sample(samp, in.uv)"));
        assert!(msl.contains("metal::select("));

        let spv = compile_wgsl_to_spirv(SAMPLE_WGSL_RENDER)?;
        let summary = validate_spirv(&spv).map_err(|e| {
            ShaderError::single(ShaderDiagnostic::new(
                DiagnosticKind::Codegen,
                e.to_string(),
            ))
        })?;
        assert_eq!(summary.entry_points, vec!["vs_main", "fs_main"]);
        Ok(())
    }

    #[test]
    fn glsl_vertex_and_fragment_lower_to_msl_and_spirv() -> Result<(), ShaderError> {
        let vert_msl = compile_glsl_to_msl(SAMPLE_GLSL_VERT, ShaderStage::Vertex)?;
        assert!(vert_msl.contains("vertex GlslVertexOut vs_main("));
        assert!(vert_msl.contains("[[position]]"));

        let vert_spv = compile_glsl_to_spirv(SAMPLE_GLSL_VERT, ShaderStage::Vertex)?;
        let vert_summary = validate_spirv(&vert_spv).map_err(|e| {
            ShaderError::single(ShaderDiagnostic::new(
                DiagnosticKind::Codegen,
                e.to_string(),
            ))
        })?;
        assert_eq!(vert_summary.entry_points, vec!["vs_main"]);

        let frag_msl = compile_glsl_to_msl(SAMPLE_GLSL_FRAG, ShaderStage::Fragment)?;
        assert!(frag_msl.contains("fragment float4 fs_main("));
        assert!(frag_msl.contains("u_tex_tex.sample(u_tex_sampler, __ae_stage_in.in0)"));
        assert!(frag_msl.contains("__AeStageIn_fs_main __ae_stage_in [[stage_in]]"));

        let frag_spv = compile_glsl_to_spirv(SAMPLE_GLSL_FRAG, ShaderStage::Fragment)?;
        let frag_summary = validate_spirv(&frag_spv).map_err(|e| {
            ShaderError::single(ShaderDiagnostic::new(
                DiagnosticKind::Codegen,
                e.to_string(),
            ))
        })?;
        assert_eq!(frag_summary.entry_points, vec!["fs_main"]);
        Ok(())
    }

    #[test]
    fn vertex_location_inputs_are_wrapped_in_metal_stage_in_struct() -> Result<(), ShaderError> {
        let source = r"
            struct VertexOut {
                @builtin(position) position: vec4<f32>,
                @location(0) color: vec4<f32>,
            };

            @vertex
            fn vs_main(@location(0) position: vec2<f32>, @location(1) color: vec4<f32>) -> VertexOut {
                return VertexOut(vec4<f32>(position, 0.0, 1.0), color);
            }

            @fragment
            fn fs_main(input: VertexOut) -> @location(0) vec4<f32> {
                return input.color;
            }
        ";
        let msl = compile_wgsl_to_msl(source)?;
        assert!(msl.contains("struct __AeStageIn_vs_main"));
        assert!(msl.contains("float2 in0 [[attribute(0)]];"));
        assert!(msl.contains("float4 in1 [[attribute(1)]];"));
        assert!(msl.contains("__AeStageIn_vs_main __ae_stage_in [[stage_in]]"));
        assert!(msl.contains("__ae_stage_in.in0"));
        assert!(msl.contains("__ae_stage_in.in1"));
        assert!(!msl.contains("float2 in0 [[attribute(0)]],"));
        Ok(())
    }

    #[test]
    fn rejects_invalid_shaders_with_structured_diagnostics() {
        // Binding collision
        let collision = r"
            @group(0) @binding(1) var<uniform> a: vec4<f32>;
            @group(0) @binding(1) var<uniform> b: vec4<f32>;
            @compute @workgroup_size(1) fn main() {}
        ";
        assert!(compile_wgsl_to_msl(collision).is_err());

        // Oversized workgroup
        let bad_wg = r"
            @compute @workgroup_size(64, 64, 1)
            fn main() {}
        ";
        assert!(compile_wgsl_to_msl(bad_wg).is_err());

        // Type mismatch (bool + f32)
        let bad_types = r"
            @compute @workgroup_size(1)
            fn main() {
                let x = true + 1.0;
            }
        ";
        assert!(compile_wgsl_to_msl(bad_types).is_err());

        // Mutation of immutable `let`
        let bad_assign = r"
            @compute @workgroup_size(1)
            fn main() {
                let x = 1.0;
                x = 2.0;
            }
        ";
        assert!(compile_wgsl_to_msl(bad_assign).is_err());

        // Invalid swizzle
        let bad_swizzle = r"
            @compute @workgroup_size(1)
            fn main() {
                let v = vec2<f32>(1.0, 2.0);
                let z = v.z;
            }
        ";
        assert!(compile_wgsl_to_msl(bad_swizzle).is_err());

        // Malformed SPIR-V binary rejected by validator
        assert!(validate_spirv(&[0xDEAD_BEEF, SPIRV_VERSION_1_5, 0, 10, 0]).is_err());
        assert!(validate_spirv(&[SPIRV_MAGIC, SPIRV_VERSION_1_5, 0, 0, 0]).is_err());
    }

    #[test]
    fn fragment_location_inputs_are_wrapped_in_metal_stage_in_struct() -> Result<(), ShaderError> {
        let source = r"
            @fragment
            fn fs_main(@location(0) color: vec4<f32>, @location(1) @interpolate(flat) index: u32) -> @location(0) vec4<f32> {
                return color + vec4<f32>(f32(index), 0.0, 0.0, 0.0);
            }
        ";
        let msl = compile_wgsl_to_msl(source)?;
        assert!(msl.contains("__AeStageIn_fs_main __ae_stage_in [[stage_in]]"));
        assert!(msl.contains("[[user(loc0)]]"));
        assert!(msl.contains("[[user(loc1)]] [[flat]]"));
        assert!(msl.contains("__ae_stage_in.in1"));
        assert!(msl.contains("__ae_stage_in.in1"));
        Ok(())
    }

    #[test]
    fn validator_rejects_constructor_and_call_type_errors() {
        let bad_constructor = r"
            @compute @workgroup_size(1)
            fn cs_main() {
                let value = vec4<f32>(1.0, 2.0);
            }
        ";
        assert!(compile_wgsl_to_msl(bad_constructor).is_err());

        let bad_call = r"
            fn takes_scalar(x: f32) -> f32 { return x; }
            @compute @workgroup_size(1)
            fn cs_main() {
                let value = takes_scalar(vec4<f32>(1.0, 1.0, 1.0, 1.0));
            }
        ";
        assert!(compile_wgsl_to_msl(bad_call).is_err());

        let bad_builtin = r"
            @compute @workgroup_size(1)
            fn cs_main() {
                let value = sqrt(1u);
            }
        ";
        assert!(compile_wgsl_to_msl(bad_builtin).is_err());

        let bad_texture = r"
            @group(0) @binding(0) var tex: texture_2d<f32>;
            @group(0) @binding(1) var samp: sampler;
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                return textureSample(tex, vec2<f32>(0.0, 0.0), vec2<f32>(0.0, 0.0));
            }
        ";
        assert!(compile_wgsl_to_msl(bad_texture).is_err());
    }

    #[test]
    fn spirv_codegen_avoids_zero_fallbacks_for_regressions() -> Result<(), ShaderError> {
        let source = r"
            const scale: f32 = 1.0 + 2.0;
            @group(0) @binding(0) var tex: texture_2d<f32>;
            @group(0) @binding(1) var samp: sampler;
            @fragment
            fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
                var zero_matrix: mat4x4<f32>;
                var zero_array: array<f32, 4>;
                let coord = vec2<u32>(u32(pos.x), u32(pos.y));
                let texel = textureLoad(tex, coord, 0u);
                let dynamic = textureLoad(tex, coord, 0u)[u32(pos.x) & 3u];
                let blended = fma(vec4<f32>(scale), texel, vec4<f32>(dynamic));
                let _z = zero_matrix[0][0] + zero_array[0];
                return blended;
            }
        ";
        let words = compile_wgsl_to_spirv(source)?;
        validate_spirv(&words).map_err(|e| {
            ShaderError::single(ShaderDiagnostic::new(
                DiagnosticKind::Codegen,
                e.to_string(),
            ))
        })?;
        let mut saw_dynamic_extract = false;
        let mut saw_fetch_lod = false;
        let mut saw_fma = false;
        let mut offset = 5_usize;
        while offset < words.len() {
            let word = words[offset];
            let count = usize::try_from(word >> 16).unwrap_or(0);
            let opcode = word & 0xffff;
            if count == 0 || offset + count > words.len() {
                break;
            }
            if opcode == 77 {
                saw_dynamic_extract = true;
            }
            if opcode == 95 && count >= 7 && words[offset + 5] == 1 {
                saw_fetch_lod = true;
            }
            if opcode == 12 && count >= 5 && words[offset + 4] == 50 {
                saw_fma = true;
            }
            offset += count;
        }
        assert!(
            saw_dynamic_extract,
            "dynamic vector index must use OpVectorExtractDynamic"
        );
        assert!(
            saw_fetch_lod,
            "textureLoad must encode its LOD image operand"
        );
        assert!(saw_fma, "fma must use GLSL.std.450 Fma rather than zero");
        assert!(
            words.contains(&3.0_f32.to_bits()),
            "const arithmetic must be folded"
        );
        Ok(())
    }

    fn spirv_instructions(words: &[u32]) -> Vec<(u16, &[u32])> {
        let mut result = Vec::new();
        let mut offset = 5_usize;
        while offset < words.len() {
            let word = words[offset];
            let count = usize::try_from(word >> 16).unwrap_or(0);
            let opcode = u16::try_from(word & 0xffff).unwrap_or(0);
            if count == 0 || offset + count > words.len() {
                break;
            }
            result.push((opcode, &words[offset + 1..offset + count]));
            offset += count;
        }
        result
    }

    #[test]
    fn validator_rejects_unsigned_negation_and_missing_returns() {
        let unsigned_negation = r"
            @compute @workgroup_size(1)
            fn cs_main() {
                let value = -1u;
            }
        ";
        assert!(
            compile_wgsl_to_msl(unsigned_negation).is_err(),
            "unsigned unary minus must be rejected"
        );

        let missing_return = r"
            fn broken(x: f32) -> f32 {
                let value = x * 2.0;
            }
            @compute @workgroup_size(1)
            fn cs_main() {
                let value = broken(1.0);
            }
        ";
        assert!(
            compile_wgsl_to_spirv(missing_return).is_err(),
            "missing non-void return must be rejected before codegen"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn shader_backend_regressions_for_const_modulo_texture_bool_stride_and_slots()
    -> Result<(), ShaderError> {
        let const_negative = r"
            const base: f32 = 5.0;
            const neg: f32 = -base;
            @group(0) @binding(0) var<storage, read_write> output_data: array<f32>;
            @compute @workgroup_size(1)
            fn cs_main() {
                output_data[0] = neg;
            }
        ";
        let words = compile_wgsl_to_spirv(const_negative)?;
        assert!(
            words.contains(&(-5.0_f32).to_bits()),
            "const unary negation through another const must materialize -5.0"
        );
        assert!(!words.contains(&5.0_f32.to_bits().wrapping_neg()));

        let typed_float_modulo = r"
            @group(0) @binding(0) var<storage, read_write> output_data: array<f32>;
            @compute @workgroup_size(1)
            fn cs_main() {
                var a: f32 = 5.5;
                var b: f32 = 2.0;
                output_data[0] = a % b;
            }
        ";
        let msl = compile_wgsl_to_msl(typed_float_modulo)?;
        assert!(msl.contains("fmod(a, b)"), "MSL was:\n{msl}");
        assert!(!msl.contains("a % b"), "MSL was:\n{msl}");

        let texture_dimensions = r"
            @group(0) @binding(0) var tex: texture_2d<f32>;
            @group(0) @binding(1) var<storage, read_write> output_data: array<vec2<u32>>;
            @compute @workgroup_size(1)
            fn cs_main() {
                output_data[0] = textureDimensions(tex, 1u);
            }
        ";
        let msl = compile_wgsl_to_msl(texture_dimensions)?;
        assert!(msl.contains(".get_width(uint(1u))"), "MSL was:\n{msl}");
        assert!(msl.contains(".get_height(uint(1u))"), "MSL was:\n{msl}");
        let words = compile_wgsl_to_spirv(texture_dimensions)?;
        assert!(
            spirv_instructions(&words)
                .iter()
                .any(|(opcode, _)| *opcode == 103),
            "textureDimensions with LOD must emit OpImageQuerySizeLod"
        );

        let bool_equality = r"
            @group(0) @binding(0) var<storage, read_write> output_data: array<u32>;
            @compute @workgroup_size(1)
            fn cs_main() {
                var a = true;
                var b = false;
                if (a == b) {
                    output_data[0] = 1u;
                } else {
                    output_data[0] = 0u;
                }
            }
        ";
        let words = compile_wgsl_to_spirv(bool_equality)?;
        assert!(
            spirv_instructions(&words)
                .iter()
                .any(|(opcode, _)| *opcode == 164),
            "bool equality must emit OpLogicalEqual"
        );
        assert!(
            !spirv_instructions(&words)
                .iter()
                .any(|(opcode, ops)| *opcode == 170 && ops.len() >= 4),
            "Boolean equality must not use OpIEqual"
        );
        let mut corrupted = words.clone();
        let mut changed = false;
        let mut offset = 5_usize;
        while offset < corrupted.len() {
            let count = usize::try_from(corrupted[offset] >> 16).unwrap_or(0);
            if count == 0 || offset + count > corrupted.len() {
                break;
            }
            if !changed && (corrupted[offset] & 0xffff) == 164 {
                corrupted[offset] = (corrupted[offset] & 0xffff_0000) | 0x00aa;
                changed = true;
            }
            offset += count;
        }
        assert!(changed);
        assert!(
            validate_spirv(&corrupted).is_err(),
            "semantic validator must reject OpIEqual on Boolean operands"
        );

        let vec3_runtime_array = r"
            @group(0) @binding(0) var<storage, read_write> output_data: array<vec3<f32>>;
            @compute @workgroup_size(1)
            fn cs_main() {
                output_data[0] = vec3<f32>(1.0, 2.0, 3.0);
            }
        ";
        let words = compile_wgsl_to_spirv(vec3_runtime_array)?;
        assert!(
            spirv_instructions(&words).iter().any(|(opcode, ops)| {
                *opcode == 71 && ops.len() >= 3 && ops[1] == 6 && ops[2] == 16
            }),
            "runtime array<vec3<f32>> must use ArrayStride 16"
        );
        let mut bad_stride = words.clone();
        let mut changed = false;
        let mut offset = 5_usize;
        while offset < bad_stride.len() {
            let count = usize::try_from(bad_stride[offset] >> 16).unwrap_or(0);
            if count == 0 || offset + count > bad_stride.len() {
                break;
            }
            let opcode = bad_stride[offset] & 0xffff;
            if !changed && opcode == 71 && count >= 4 && bad_stride[offset + 2] == 6 {
                bad_stride[offset + 3] = 12;
                changed = true;
            }
            offset += count;
        }
        assert!(changed);
        assert!(
            validate_spirv(&bad_stride).is_err(),
            "semantic validator must reject under-aligned ArrayStride 12 for vec3"
        );

        let colliding_slots = r"
            @group(0) @binding(8) var<storage, read> a_data: array<f32>;
            @group(1) @binding(0) var<storage, read> b_data: array<f32>;
            @compute @workgroup_size(1)
            fn cs_main() {
                let value = a_data[0] + b_data[0];
            }
        ";
        assert!(
            compile_wgsl_to_msl(colliding_slots).is_err(),
            "colliding flattened Metal slots must be rejected"
        );
        Ok(())
    }

    #[test]
    fn validator_rejects_cyclic_struct_graphs() {
        let cases = [
            (
                "direct_self_recursion",
                "struct A { next: A }; @compute @workgroup_size(1) fn cs_main() {}",
            ),
            (
                "mutual_recursion",
                "struct A { b: B }; struct B { a: A }; @compute @workgroup_size(1) fn cs_main() {}",
            ),
            (
                "fixed_array_recursion",
                "struct A { items: array<A, 2> }; @compute @workgroup_size(1) fn cs_main() {}",
            ),
            (
                "runtime_array_mutual_recursion",
                "struct A { items: array<B> }; struct B { a: A }; @compute @workgroup_size(1) fn cs_main() {}",
            ),
        ];
        for (name, source) in cases {
            let msl_err = compile_wgsl_to_msl(source)
                .err()
                .map_or_else(String::new, |err| err.to_string());
            let spv_err = compile_wgsl_to_spirv(source)
                .err()
                .map_or_else(String::new, |err| err.to_string());
            assert!(
                msl_err.contains("cyclic struct dependency"),
                "{name}: expected cyclic struct diagnostic in MSL, got '{msl_err}'"
            );
            assert!(
                spv_err.contains("cyclic struct dependency"),
                "{name}: expected cyclic struct diagnostic in SPIR-V, got '{spv_err}'"
            );
        }
    }

    fn find_spirv_named_id(insts: &[(u16, &[u32])], prefix: [u8; 4]) -> u32 {
        insts
            .iter()
            .find_map(|&(op, ops)| {
                if op == 5 && ops.len() >= 2 && ops[1] == u32::from_le_bytes(prefix) {
                    Some(ops[0])
                } else {
                    None
                }
            })
            .unwrap_or(0)
    }

    fn spirv_member_offsets(insts: &[(u16, &[u32])], struct_id: u32) -> Vec<(u32, u32)> {
        insts
            .iter()
            .filter_map(|&(op, ops)| {
                if op == 72 && ops.len() >= 4 && ops[0] == struct_id && ops[2] == 35 {
                    Some((ops[1], ops[3]))
                } else {
                    None
                }
            })
            .collect()
    }

    #[test]
    fn spirv_decorates_nested_and_array_element_struct_offsets() -> Result<(), ShaderError> {
        let array_of_struct = r"
            struct Item {
                tag: u32,
                pos: vec3<f32>,
                tail: u32,
            };
            @group(0) @binding(0) var<storage, read> items_a: array<Item>;
            @group(0) @binding(1) var<storage, read> items_b: array<Item>;
            @group(0) @binding(2) var<storage, read_write> out: array<f32>;
            @compute @workgroup_size(1)
            fn cs_main() {
                out[0] = items_a[1].pos.z + items_b[0].pos.x;
            }
        ";
        let words = compile_wgsl_to_spirv(array_of_struct)?;
        validate_spirv(&words).map_err(|e| {
            ShaderError::single(ShaderDiagnostic::new(
                DiagnosticKind::Codegen,
                e.to_string(),
            ))
        })?;
        let insts = spirv_instructions(&words);
        let item_id = find_spirv_named_id(&insts, *b"Item");
        assert_ne!(item_id, 0, "Item struct type ID must be present");
        assert_eq!(
            spirv_member_offsets(&insts, item_id),
            vec![(0, 0), (1, 16), (2, 28)],
            "Item element struct must have deduplicated std430 OpMemberDecorate Offsets"
        );
        assert!(
            insts
                .iter()
                .any(|&(op, ops)| op == 71 && ops.len() >= 3 && ops[1] == 6 && ops[2] == 32),
            "array<Item> must carry ArrayStride 32"
        );

        let nested_struct = r"
            struct Inner {
                flag: u32,
                vec_val: vec3<f32>,
            };
            struct Outer {
                head: u32,
                inner: Inner,
                arr: array<Inner, 2>,
            };
            @group(0) @binding(0) var<storage, read> buf: Outer;
            @group(0) @binding(1) var<storage, read_write> out: array<f32>;
            @compute @workgroup_size(1)
            fn cs_main() {
                out[0] = buf.inner.vec_val.x + buf.arr[1].vec_val.y;
            }
        ";
        let nested_words = compile_wgsl_to_spirv(nested_struct)?;
        validate_spirv(&nested_words).map_err(|e| {
            ShaderError::single(ShaderDiagnostic::new(
                DiagnosticKind::Codegen,
                e.to_string(),
            ))
        })?;
        let nested_insts = spirv_instructions(&nested_words);
        let inner_id = find_spirv_named_id(&nested_insts, *b"Inne");
        let outer_id = find_spirv_named_id(&nested_insts, *b"Oute");
        assert_ne!(inner_id, 0);
        assert_ne!(outer_id, 0);
        assert_eq!(
            spirv_member_offsets(&nested_insts, inner_id),
            vec![(0, 0), (1, 16)]
        );
        assert_eq!(
            spirv_member_offsets(&nested_insts, outer_id),
            vec![(0, 0), (1, 16), (2, 48)]
        );
        Ok(())
    }

    #[test]
    fn spirv_std430_vec2_column_matrices_use_column_align_stride() -> Result<(), ShaderError> {
        let source = r"
            struct Mats {
                m22: mat2x2<f32>,
                m32: mat3x2<f32>,
                m42: mat4x2<f32>,
                cols: array<mat2x2<f32>, 2>,
                tail: u32,
            };
            @group(0) @binding(0) var<storage, read> buf: Mats;
            @group(0) @binding(1) var<storage, read_write> out: array<f32>;
            @compute @workgroup_size(1)
            fn cs_main() {
                out[0] = buf.m22[0].x + buf.m32[1].y + buf.m42[3].x + buf.cols[1][0].y + f32(buf.tail);
            }
        ";
        let words = compile_wgsl_to_spirv(source)?;
        validate_spirv(&words).map_err(|e| {
            ShaderError::single(ShaderDiagnostic::new(
                DiagnosticKind::Codegen,
                e.to_string(),
            ))
        })?;
        let insts = spirv_instructions(&words);
        let mats_id = find_spirv_named_id(&insts, *b"Mats");
        assert_ne!(mats_id, 0, "Mats struct type ID must be present");
        assert_eq!(
            spirv_member_offsets(&insts, mats_id),
            vec![(0, 0), (1, 16), (2, 40), (3, 72), (4, 104)],
            "vec2-column matrices are align 8 / stride 8, so mat2x2 is 16 bytes and array<mat2x2, 2> is 32"
        );
        let matrix_strides: Vec<(u32, u32)> = insts
            .iter()
            .filter_map(|&(op, ops)| {
                if op == 72 && ops.len() >= 4 && ops[0] == mats_id && ops[2] == 7 {
                    Some((ops[1], ops[3]))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            matrix_strides,
            vec![(0, 8), (1, 8), (2, 8), (3, 8)],
            "MatrixStride follows AlignOf(vec2), including the array of matrices"
        );
        let col_major: Vec<u32> = insts
            .iter()
            .filter_map(|&(op, ops)| {
                if op == 72 && ops.len() >= 3 && ops[0] == mats_id && ops[2] == 5 {
                    Some(ops[1])
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(col_major, vec![0, 1, 2, 3]);
        assert!(
            insts
                .iter()
                .any(|&(op, ops)| op == 71 && ops.len() >= 3 && ops[1] == 6 && ops[2] == 16),
            "array<mat2x2<f32>, 2> must carry ArrayStride 16"
        );
        Ok(())
    }

    #[test]
    fn msl_handles_float_mod_assign_untyped_consts_and_private_globals() -> Result<(), ShaderError>
    {
        let mod_assign = r"
            @group(0) @binding(0) var<storage, read_write> out: array<f32>;
            @compute @workgroup_size(1)
            fn cs_main() {
                var a: f32 = 5.5;
                a %= 2.0;
                var v = vec2<f32>(5.5, 7.25);
                v %= vec2<f32>(2.0, 3.0);
                var n: u32 = 5u;
                n %= 2u;
                out[0] = a + v.x + f32(n);
            }
        ";
        let msl = compile_wgsl_to_msl(mod_assign)?;
        assert!(msl.contains("a = fmod(a, 2.0f);"), "MSL was:\n{msl}");
        assert!(
            msl.contains("v = fmod(v, float2(2.0f, 3.0f));"),
            "MSL was:\n{msl}"
        );
        assert!(msl.contains("n %= 2u;"), "MSL was:\n{msl}");

        let untyped_consts = r"
            const A = 1u;
            const B = A + 2u;
            const V = vec2<f32>(1.0, 2.0) + vec2<f32>(3.0, 4.0);
            @group(0) @binding(0) var<storage, read_write> out: array<f32>;
            @compute @workgroup_size(1)
            fn cs_main() {
                out[0] = f32(B) + V.x + V.y;
            }
        ";
        let msl = compile_wgsl_to_msl(untyped_consts)?;
        assert!(msl.contains("constant uint A = 1u;"), "MSL was:\n{msl}");
        assert!(
            msl.contains("constant uint B = (A + 2u);"),
            "MSL was:\n{msl}"
        );
        assert!(
            msl.contains("constant float2 V = (float2(1.0f, 2.0f) + float2(3.0f, 4.0f));"),
            "MSL was:\n{msl}"
        );

        let private_globals = r"
            var<private> acc: u32;
            var<private> seed: u32 = 10u;
            fn bump(delta: u32) {
                acc += delta + seed;
            }
            @group(0) @binding(0) var<storage, read_write> out: array<u32>;
            @compute @workgroup_size(1)
            fn cs_main() {
                bump(32u);
                out[0] = acc;
            }
        ";
        let msl = compile_wgsl_to_msl(private_globals)?;
        assert!(
            msl.contains("void bump(uint delta, thread uint& acc, thread uint& seed)"),
            "helper must accept var<private> by thread reference:\n{msl}"
        );
        assert!(
            msl.contains("kernel void cs_main(device uint* out [[buffer(0)]])"),
            "entry point must not have thread address-space params:\n{msl}"
        );
        assert!(
            msl.contains("thread uint acc = {};"),
            "entry point must declare uninitialized var<private> locally:\n{msl}"
        );
        assert!(
            msl.contains("thread uint seed = 10u;"),
            "entry point must declare initialized var<private> locally:\n{msl}"
        );
        Ok(())
    }
}
