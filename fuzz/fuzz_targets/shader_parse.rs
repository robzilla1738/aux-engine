#![no_main]
#![forbid(unsafe_code)]

//! Totality target for WGSL, GLSL ES 3.00, and SPIR-V parsers and validators.

use ae_shader::{
    ShaderStage, compile_glsl_to_msl, compile_wgsl_to_msl, compile_wgsl_to_spirv, parse_glsl,
    parse_wgsl, validate_spirv,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = parse_wgsl(&text);
    let _ = compile_wgsl_to_msl(&text);
    let _ = compile_wgsl_to_spirv(&text);

    for stage in [
        ShaderStage::Vertex,
        ShaderStage::Fragment,
        ShaderStage::Compute,
    ] {
        let _ = parse_glsl(&text, stage);
        let _ = compile_glsl_to_msl(&text, stage);
    }

    let (chunks, _) = data.as_chunks::<4>();
    let words: Vec<u32> = chunks.iter().map(|c| u32::from_le_bytes(*c)).collect();
    let _ = validate_spirv(&words);
});
