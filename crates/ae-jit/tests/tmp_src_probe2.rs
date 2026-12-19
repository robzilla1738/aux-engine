//! Scratch probe: dump bytecode of one source.
#![allow(clippy::print_stdout, clippy::cast_possible_truncation)]

#[test]
fn probe() -> Result<(), Box<dyn std::error::Error>> {
    let source = std::env::var("SRC")
        .unwrap_or_else(|_| "function f(x) { return -x; } String(f(1n))".to_owned());
    let script = ae_js_syntax::parse_script(&source)?;
    let program = ae_js_bytecode::compile_script(&script)?;
    for (index, func) in program.functions.iter().enumerate() {
        println!("== f{index} name={:?}", func.name);
        for (pc, op) in func.ops.iter().enumerate() {
            println!("  {pc}: {op:?}");
        }
    }
    Ok(())
}
