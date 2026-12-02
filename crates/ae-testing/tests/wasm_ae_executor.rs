#![forbid(unsafe_code)]

use ae_testing::wasm_suite::{AeWasmExecutor, WastCommandStatus, parse_wast, run_wast_directives};

fn run(source: &str) -> Result<ae_testing::wasm_suite::WastRunReport, String> {
    let directives = parse_wast(source).map_err(|err| err.to_string())?;
    let executor = AeWasmExecutor::new();
    Ok(run_wast_directives(&directives, &executor))
}

#[test]
fn executes_folded_and_flat_numeric_modules() -> Result<(), String> {
    let report = run(r#"
        (module
          (func (export "add") (param i32 i32) (result i32)
            (local.get 0) (local.get 1) (i32.add))
          (func (export "forty-two") (result i32)
            i32.const 40 i32.const 2 i32.add)
        )
        (assert_return (invoke "add" (i32.const 20) (i32.const 22)) (i32.const 42))
        (assert_return (invoke "forty-two") (i32.const 42))
        "#)?;
    assert_eq!(report.total, 3);
    assert_eq!(report.matched, 3, "failures: {:?}", report.failures);
    Ok(())
}

#[test]
fn executes_inline_memory_data() -> Result<(), String> {
    let report = run(r#"
        (module
          (memory (data "x"))
          (func (export "size") (result i32) (memory.size))
          (func (export "load") (result i32) (i32.load8_u (i32.const 0)))
        )
        (assert_return (invoke "size") (i32.const 1))
        (assert_return (invoke "load") (i32.const 120))
        "#)?;
    assert_eq!(report.matched, 3, "failures: {:?}", report.failures);
    Ok(())
}

#[test]
fn spectest_imports_are_linked() -> Result<(), String> {
    let report = run(r#"
        (module
          (global (import "spectest" "global_i32") i32)
          (func (export "read") (result i32) (global.get 0))
        )
        (assert_return (invoke "read") (i32.const 666))
        "#)?;
    assert_eq!(report.matched, 2, "failures: {:?}", report.failures);
    Ok(())
}

#[test]
fn executes_fixed_width_simd_forms() -> Result<(), String> {
    let report = run(r#"
        (module
          (memory 1)
          (func (export "replace") (result i32)
            (i8x16.extract_lane_s 1
              (i8x16.replace_lane 1
                (v128.const i8x16 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0)
                (i32.const -2))))
          (func (export "flat") (result i32)
            v128.const i32x4 1 2 3 4
            i32x4.extract_lane 2)
          (func (export "shuffle") (result i32)
            (i8x16.extract_lane_u 1
              (i8x16.shuffle 16 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15
                (v128.const i8x16 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15)
                (v128.const i8x16 100 101 102 103 104 105 106 107 108 109 110 111 112 113 114 115))))
          (func (export "lane-memory") (result i32)
            (v128.store8_lane offset=0 3
              (i32.const 8)
              (v128.const i8x16 0 0 0 77 0 0 0 0 0 0 0 0 0 0 0 0))
            (i8x16.extract_lane_u 4
              (v128.load8_lane 4
                (i32.const 8)
                (v128.const i8x16 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0)))))
        (assert_return (invoke "replace") (i32.const -2))
        (assert_return (invoke "flat") (i32.const 3))
        (assert_return (invoke "shuffle") (i32.const 1))
        (assert_return (invoke "lane-memory") (i32.const 77))
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn simd_text_diagnostics_are_precise() -> Result<(), String> {
    let report = run(r#"
        (assert_malformed
          (module quote "(func (v128.const i32x4 1 2 3) drop)")
          "wrong number of lane literals")
        (assert_malformed
          (module quote "(func (v128.const i8x16 256 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0) drop)")
          "constant out of range")
        (assert_malformed
          (module quote "(func (drop (i8x16.extract_lane_s -1 (v128.const i8x16 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0))))")
          "unexpected token")
        (assert_invalid
          (module (func (result i32)
            (i32x4.extract_lane 4 (v128.const i32x4 0 0 0 0))))
          "invalid lane index")
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn relaxed_simd_is_reported_as_unimplemented_not_faked() -> Result<(), String> {
    let report = run(r"
        (module (func (result v128)
          (i8x16.relaxed_swizzle
            (v128.const i8x16 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0)
            (v128.const i8x16 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0))))
        ")?;
    assert_eq!(report.failures.len(), 1);
    assert!(matches!(
        report.failures[0].status,
        WastCommandStatus::Unimplemented(_)
    ));
    Ok(())
}
