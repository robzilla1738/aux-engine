//! Scratch probe: dump the function behind a call-inlining refusal.
#![allow(clippy::print_stdout, clippy::cast_possible_truncation)]

use ae_jit::tier2_regions;

#[test]
fn probe() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = std::env::var("CASE")
        .unwrap_or_else(|_| "built-ins/Array/from/Array.from-descriptor.js".to_owned());
    let mut source = String::new();
    for helper in ["harness/assert.js", "harness/propertyHelper.js"] {
        source.push_str(&std::fs::read_to_string(
            root.join(".corpora/test262").join(helper),
        )?);
        source.push('\n');
    }
    source.push_str(&std::fs::read_to_string(
        root.join(".corpora/test262/test").join(&path),
    )?);
    let script = ae_js_syntax::parse_script(&source)?;
    let program = ae_js_bytecode::compile_script(&script)?;
    let (_, refusals) = tier2_regions(&source)?;
    for refusal in &refusals {
        println!("REFUSED f{}: {}", refusal.function, refusal.reason);
        if let Some(func) = program.functions.get(refusal.function as usize) {
            for (pc, op) in func.ops.iter().enumerate() {
                println!("   {pc}: {op:?}");
            }
        }
    }
    for (index, constant) in program.constants.iter().enumerate() {
        println!("c{index}: {constant:?}");
    }
    Ok(())
}
