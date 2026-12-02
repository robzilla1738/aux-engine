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
fn simd_is_reported_as_unimplemented_not_faked() -> Result<(), String> {
    let report = run(r#"
        (module (func (export "x") (result v128) (v128.const i32x4 0 0 0 0)))
        "#)?;
    assert_eq!(report.failures.len(), 1);
    assert!(matches!(
        report.failures[0].status,
        WastCommandStatus::Unimplemented(_)
    ));
    Ok(())
}

#[test]
fn guest_recursion_exhausts_at_documented_activation_guard() -> Result<(), String> {
    let report = run(r#"
        (module
          (func $runaway (export "runaway") (call $runaway))
          (func $tail (export "tail") (param i64) (result i64)
            (if (result i64) (i64.eqz (local.get 0))
              (then (i64.const 0))
              (else (return_call $tail (i64.sub (local.get 0) (i64.const 1))))))
        )
        (assert_exhaustion (invoke "runaway") "call stack exhausted")
        (assert_return (invoke "tail" (i64.const 1000000)) (i64.const 0))
        "#)?;
    assert_eq!(report.matched, 3, "failures: {:?}", report.failures);
    Ok(())
}

#[test]
fn typed_function_references_use_reference_subtyping() -> Result<(), String> {
    let report = run(r#"
        (module
          (type $t (func))
          (func $tf)
          (table $t0 (ref null $t) (elem $tf))
          (func (export "meet") (param i32) (result (ref null func))
            (block $l1 (result (ref null func))
              (block $l2 (result (ref null $t))
                (br_table $l1 $l2 $l1 (table.get $t0 (i32.const 0)) (local.get 0))))
          )
          (func $nulls (result (ref null $t)) (ref.null $t))
          (func (export "tail-null") (result funcref) (return_call $nulls))
        )
        (assert_return (invoke "meet" (i32.const 0)) (ref.func))
        (assert_return (invoke "meet" (i32.const 1)) (ref.func))
        (assert_return (invoke "tail-null") (ref.null func))
        "#)?;
    assert_eq!(report.matched, 4, "failures: {:?}", report.failures);
    Ok(())
}

#[test]
fn declarative_legacy_elements_and_tag_sections_compile() -> Result<(), String> {
    let report = run(r#"
        (module
          (tag (export "tag"))
          (func $f)
          (elem declare func $f)
          (table funcref (elem $f))
          (func (export "select-ref") (param funcref funcref i32) (result funcref)
            (select (result funcref) (local.get 0) (local.get 1) (local.get 2)))
        )
        (assert_return (invoke "select-ref" (ref.null func) (ref.null func) (i32.const 1)) (ref.null func))
        "#)?;
    assert_eq!(report.matched, 2, "failures: {:?}", report.failures);
    Ok(())
}
