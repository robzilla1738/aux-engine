#![forbid(unsafe_code)]

use ae_testing::wasm_suite::{AeWasmExecutor, parse_wast, run_wast_directives};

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
fn relaxed_simd_executes_through_the_wat_pipeline() -> Result<(), String> {
    let report = run(r#"
        (module
          (func (export "swz") (result v128)
            (i8x16.relaxed_swizzle
              (v128.const i8x16 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15)
              (v128.const i8x16 15 14 13 12 11 10 9 8 7 6 5 4 3 2 1 -1)))
          (func (export "dot") (result v128)
            (i32x4.relaxed_dot_i8x16_i7x16_add_s
              (v128.const i8x16 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16)
              (v128.const i8x16 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16)
              (v128.const i32x4 0 0 0 0)))
          (func (export "madd") (result v128)
            (f32x4.relaxed_madd
              (v128.const f32x4 2 3 4 5)
              (v128.const f32x4 5 4 3 2)
              (v128.const f32x4 1 1 1 1))))
        (assert_return (invoke "swz") (v128.const i8x16 15 14 13 12 11 10 9 8 7 6 5 4 3 2 1 0))
        (assert_return (invoke "dot") (v128.const i32x4 30 174 446 846))
        (assert_return (invoke "madd") (v128.const f32x4 11 13 13 11))
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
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

#[test]
fn import_type_compatibility_is_enforced() -> Result<(), String> {
    let report = run(r#"
        (module
          (func (export "func"))
          (func (export "func-i32") (param i32))
          (global (export "global-i32") i32 (i32.const 55))
          (table (export "table-10-20") 10 20 funcref)
          (memory (export "memory-2-4") 2 4)
        )
        (register "test")
        (module (import "test" "func" (func)))
        (module (import "test" "func-i32" (func (param i32))))
        (module (import "test" "global-i32" (global i32)))
        (module (import "test" "table-10-20" (table 5 25 funcref)))
        (module (import "test" "memory-2-4" (memory 1 4)))
        (assert_unlinkable
          (module (import "test" "func" (func (param i32))))
          "incompatible import type")
        (assert_unlinkable
          (module (import "test" "global-i32" (global (mut i32))))
          "incompatible import type")
        (assert_unlinkable
          (module (import "test" "table-10-20" (table 12 20 funcref)))
          "incompatible import type")
        (assert_unlinkable
          (module (import "test" "memory-2-4" (memory 3 4)))
          "incompatible import type")
        (assert_unlinkable
          (module (import "spectest" "print_i32" (func (param i64))))
          "incompatible import type")
        (assert_unlinkable
          (module (import "spectest" "table" (table 12 funcref)))
          "incompatible import type")
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn mutable_global_imports_share_the_same_store() -> Result<(), String> {
    let report = run(r#"
        (module $exporter
          (global (export "mut") (mut i32) (i32.const 142))
        )
        (register "exporter" $exporter)
        (module $importer
          (global (export "linked") (import "exporter" "mut") (mut i32))
        )
        (module
          (global (import "exporter" "mut") (mut i32))
          (func (export "write") (param i32)
            (local.get 0) (global.set 0))
        )
        (invoke "write" (i32.const 241))
        (assert_return (get $exporter "mut") (i32.const 241))
        (assert_return (get $importer "linked") (i32.const 241))
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn memory_imports_share_bytes_and_growth() -> Result<(), String> {
    let report = run(r#"
        (module $exporter
          (memory (export "mem") 1 5)
          (data (i32.const 10) "\00\01\02\03")
          (func (export "load") (param i32) (result i32)
            (i32.load8_u (local.get 0)))
        )
        (register "exporter" $exporter)
        (module
          (memory (import "exporter" "mem") 1)
          (data (i32.const 5) "\a0\a1\a2\a3\a4\a5\a6\a7")
          (func (export "grow") (param i32) (result i32)
            (memory.grow (local.get 0)))
        )
        (assert_return (invoke $exporter "load" (i32.const 12)) (i32.const 0xa7))
        (assert_return (invoke "grow" (i32.const 2)) (i32.const 1))
        (assert_return (invoke $exporter "load" (i32.const 65536)) (i32.const 0))
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn active_data_accepts_memory_index_before_plain_offset_expression() -> Result<(), String> {
    let report = run(r#"
        (module
          (memory 1)
          (data (memory 0) (i32.const 10) "\10")
          (func (export "load") (param i32) (result i32) (i32.load (local.get 0)))
        )
        (assert_return (invoke "load" (i32.const 10)) (i32.const 16))
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn shared_tables_preserve_cross_instance_function_identity() -> Result<(), String> {
    let report = run(r#"
        (module $exporter
          (type (func (result i32)))
          (table (export "tab") 10 funcref)
          (elem (i32.const 2) $g $g $g $g)
          (func $g (result i32) (i32.const 4))
          (func (export "h") (result i32) (i32.const -4))
          (func (export "call") (param i32) (result i32)
            (call_indirect (type 0) (local.get 0)))
        )
        (register "exporter" $exporter)
        (module
          (type (func (result i32)))
          (func $h (import "exporter" "h") (result i32))
          (table (import "exporter" "tab") 5 funcref)
          (elem (i32.const 1) $i $h)
          (func $i (result i32) (i32.const 6))
          (func (export "call") (param i32) (result i32)
            (call_indirect (type 0) (local.get 0)))
        )
        (assert_return (invoke $exporter "call" (i32.const 1)) (i32.const 6))
        (assert_return (invoke $exporter "call" (i32.const 2)) (i32.const -4))
        (assert_return (invoke $exporter "call" (i32.const 3)) (i32.const 4))
        (assert_return (invoke "call" (i32.const 1)) (i32.const 6))
        (assert_return (invoke "call" (i32.const 2)) (i32.const -4))
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn spectest_memory_is_shared_across_importing_modules() -> Result<(), String> {
    let report = run(r#"
        (module
          (memory (import "spectest" "memory") 1 2)
          (data (i32.const 8) "shared")
        )
        (module
          (memory (import "spectest" "memory") 1 2)
          (func (export "load") (result i32) (i32.load8_u (i32.const 8)))
          (func (export "size") (result i32) (memory.size))
        )
        (assert_return (invoke "load") (i32.const 115))
        (assert_return (invoke "size") (i32.const 1))
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn table_initializer_expressions_fill_tables_before_elements() -> Result<(), String> {
    let report = run(r#"
        (module
          (type $f (func (result i32)))
          (func $f (type $f) (i32.const 7))
          (table $t 4 (ref null $f) (ref.func $f))
          (elem (table $t) (i32.const 1) (ref $f) (ref.func $f))
          (func (export "call") (param i32) (result i32)
            (call_indirect $t (type $f) (local.get 0)))
        )
        (assert_return (invoke "call" (i32.const 0)) (i32.const 7))
        (assert_return (invoke "call" (i32.const 1)) (i32.const 7))
        (assert_return (invoke "call" (i32.const 3)) (i32.const 7))
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn struct_values_allocate_access_and_compare() -> Result<(), String> {
    let report = run(r#"
        (module
          (type $point (struct (field $x (mut i32)) (field $y (mut i32)) (field i64) (field i8)))
          (type $hidden (struct (field (mut i32))))
          (func (export "make") (param i32 i32) (result (ref $point))
            (struct.new $point (local.get 0) (local.get 1) (i64.const 7) (i32.const 255)))
          (func (export "xy") (param i32 i32) (result i32)
            (local (ref null $point))
            (local.set 2 (struct.new $point (local.get 0) (local.get 1) (i64.const 7) (i32.const 255)))
            (i32.add (struct.get $point $x (local.get 2)) (struct.get $point $y (local.get 2))))
          (func (export "setx") (param i32 i32) (result i32)
            (local (ref null $point))
            (local.set 2 (struct.new $point (local.get 0) (local.get 1) (i64.const 7) (i32.const 255)))
            (struct.set $point $x (local.get 2) (i32.const 99))
            (struct.get $point $x (local.get 2)))
          (func (export "packed") (result i32 i32)
            (local (ref null $point))
            (local.set 0 (struct.new $point (i32.const 0) (i32.const 0) (i64.const 0) (i32.const 0xff)))
            (struct.get_s $point 3 (local.get 0))
            (struct.get_u $point 3 (local.get 0)))
          (func (export "deflt") (result i32)
            (struct.get $hidden 0 (struct.new_default $hidden)))
          (func (export "nullget") (result i32)
            (struct.get $point 0 (ref.null $point)))
          (func (export "selfeq") (result i32)
            (local (ref null $point))
            (local.set 0 (struct.new $point (i32.const 1) (i32.const 2) (i64.const 3) (i32.const 4)))
            (ref.eq (local.get 0) (local.get 0)))
          (func (export "disteq") (result i32)
            (ref.eq
              (struct.new $point (i32.const 1) (i32.const 2) (i64.const 3) (i32.const 4))
              (struct.new $point (i32.const 1) (i32.const 2) (i64.const 3) (i32.const 4))))
        )
        (assert_return (invoke "make" (i32.const 3) (i32.const 4)) (ref.struct))
        (assert_return (invoke "xy" (i32.const 3) (i32.const 4)) (i32.const 7))
        (assert_return (invoke "setx" (i32.const 3) (i32.const 4)) (i32.const 99))
        (assert_return (invoke "packed") (i32.const -1) (i32.const 255))
        (assert_return (invoke "deflt") (i32.const 0))
        (assert_trap (invoke "nullget") "null structure reference")
        (assert_return (invoke "selfeq") (i32.const 1))
        (assert_return (invoke "disteq") (i32.const 0))
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn array_values_allocate_access_and_trap() -> Result<(), String> {
    let report = run(r#"
        (module
          (type $ia (array (mut i32)))
          (type $pa (array (mut i8)))
          (func (export "sum") (param i32) (result i32)
            (local (ref null $ia))
            (local.set 1 (array.new $ia (i32.const 5) (local.get 0)))
            (i32.add (array.get $ia (local.get 1) (i32.const 0)) (array.len (local.get 1))))
          (func (export "fixed") (result i32)
            (array.get $ia (array.new_fixed $ia 3 (i32.const 10) (i32.const 20) (i32.const 30)) (i32.const 2)))
          (func (export "settest") (result i32)
            (local (ref null $ia))
            (local.set 0 (array.new_default $ia (i32.const 2)))
            (array.set $ia (local.get 0) (i32.const 1) (i32.const 42))
            (array.get $ia (local.get 0) (i32.const 1)))
          (func (export "packed") (result i32 i32)
            (local (ref null $pa))
            (local.set 0 (array.new $pa (i32.const 0xff) (i32.const 1)))
            (array.get_s $pa (local.get 0) (i32.const 0))
            (array.get_u $pa (local.get 0) (i32.const 0)))
          (func (export "oob") (result i32)
            (array.get $ia (array.new_fixed $ia 1 (i32.const 1)) (i32.const 5)))
          (func (export "nullget") (result i32)
            (array.get $ia (ref.null $ia) (i32.const 0)))
        )
        (assert_return (invoke "sum" (i32.const 4)) (i32.const 9))
        (assert_return (invoke "fixed") (i32.const 30))
        (assert_return (invoke "settest") (i32.const 42))
        (assert_return (invoke "packed") (i32.const -1) (i32.const 255))
        (assert_trap (invoke "oob") "out of bounds array access")
        (assert_trap (invoke "nullget") "null array reference")
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn extern_any_conversions_move_nulls_across_hierarchies() -> Result<(), String> {
    let report = run(r#"
        (module
          (func (export "nulltest") (result externref)
            (extern.convert_any (ref.null any)))
          (func (export "roundtrip_null") (result i32)
            (ref.is_null (extern.convert_any (any.convert_extern (ref.null extern)))))
          (func (export "ext_null_in") (result i32)
            (ref.is_null (any.convert_extern (extern.convert_any (ref.null i31)))))
          (func (export "nonnull_extern") (param externref) (result i32)
            (ref.is_null (extern.convert_any (any.convert_extern (local.get 0)))))
        )
        (assert_return (invoke "nulltest") (ref.null extern))
        (assert_return (invoke "roundtrip_null") (i32.const 1))
        (assert_return (invoke "ext_null_in") (i32.const 1))
        (assert_return (invoke "nonnull_extern" (ref.extern 1)) (i32.const 0))
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn bulk_array_forms_copy_segments_and_fill_ranges() -> Result<(), String> {
    let report = run(r#"
        (module
          (type $ia (array (mut i32)))
          (type $ba (array (mut i8)))
          (type $fa (array (mut funcref)))
          (memory 1)
          (data $d "\01\00\00\00\02\00\00\00\ff")
          (elem $e funcref (ref.func $f0))
          (func $f0 (result i32) (i32.const 77))
          (func (export "nd") (result i32 i32)
            (local (ref null $ia))
            (local.set 0 (array.new_data $ia $d (i32.const 0) (i32.const 2)))
            (array.get $ia (local.get 0) (i32.const 0))
            (array.get $ia (local.get 0) (i32.const 1)))
          (func (export "fill") (result i32)
            (local (ref null $ia))
            (local.set 0 (array.new_default $ia (i32.const 4)))
            (array.fill $ia (local.get 0) (i32.const 1) (i32.const 9) (i32.const 2))
            (i32.add (array.get $ia (local.get 0) (i32.const 0)) (array.get $ia (local.get 0) (i32.const 1))))
          (func (export "copyfwd") (result i32 i32)
            (local (ref null $ia))
            (local.set 0 (array.new_fixed $ia 4 (i32.const 1) (i32.const 2) (i32.const 3) (i32.const 4)))
            (array.copy $ia $ia (local.get 0) (i32.const 1) (local.get 0) (i32.const 0) (i32.const 3))
            (array.get $ia (local.get 0) (i32.const 1))
            (array.get $ia (local.get 0) (i32.const 3)))
          (func (export "initd") (result i32)
            (local (ref null $ia))
            (local.set 0 (array.new_default $ia (i32.const 3)))
            (array.init_data $ia $d (local.get 0) (i32.const 1) (i32.const 0) (i32.const 2))
            (array.get $ia (local.get 0) (i32.const 2)))
          (func (export "nelem") (result i32)
            (ref.is_null (array.get $fa (array.new_elem $fa $e (i32.const 0) (i32.const 1)) (i32.const 0))))
          (func (export "ndoob") (result (ref null $ia))
            (array.new_data $ia $d (i32.const 4) (i32.const 2)))
          (func (export "neoob") (result (ref null $fa))
            (array.new_elem $fa $e (i32.const 1) (i32.const 1)))
        )
        (assert_return (invoke "nd") (i32.const 1) (i32.const 2))
        (assert_return (invoke "fill") (i32.const 9))
        (assert_return (invoke "copyfwd") (i32.const 1) (i32.const 3))
        (assert_return (invoke "initd") (i32.const 2))
        (assert_return (invoke "nelem") (i32.const 0))
        (assert_trap (invoke "ndoob") "out of bounds memory access")
        (assert_trap (invoke "neoob") "out of bounds table access")
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn ref_test_and_ref_cast_match_runtime_types() -> Result<(), String> {
    let report = run(r#"
        (module
          (type $point (struct (field $x (mut i32))))
          (type $ia (array (mut i32)))
          (func (export "test_struct") (result i32)
            (ref.test (ref $point) (struct.new $point (i32.const 1))))
          (func (export "test_struct_null") (result i32)
            (ref.test (ref $point) (ref.null $point)))
          (func (export "test_struct_nullable") (result i32)
            (ref.test (ref null $point) (ref.null $point)))
          (func (export "test_struct_array") (result i32)
            (ref.test (ref array) (struct.new $point (i32.const 1))))
          (func (export "test_wrong_type") (result i32)
            (ref.test (ref $ia) (struct.new $point (i32.const 1))))
          (func (export "test_i31_eq") (result i32)
            (ref.test (ref eq) (ref.i31 (i32.const 5))))
          (func (export "cast_ok") (result i32)
            (struct.get $point 0
              (ref.cast (ref $point) (struct.new $point (i32.const 42)))))
          (func (export "cast_fail") (result i32)
            (struct.get $point 0
              (ref.cast (ref $point) (array.new $ia (i32.const 0) (i32.const 1)))))
          (func (export "cast_null_fail") (result i32)
            (ref.is_null (ref.cast (ref $point) (ref.null $point))))
        )
        (assert_return (invoke "test_struct") (i32.const 1))
        (assert_return (invoke "test_struct_null") (i32.const 0))
        (assert_return (invoke "test_struct_nullable") (i32.const 1))
        (assert_return (invoke "test_struct_array") (i32.const 0))
        (assert_return (invoke "test_wrong_type") (i32.const 0))
        (assert_return (invoke "test_i31_eq") (i32.const 1))
        (assert_return (invoke "cast_ok") (i32.const 42))
        (assert_trap (invoke "cast_fail") "cast failure")
        (assert_trap (invoke "cast_null_fail") "cast failure")
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn br_on_cast_branches_on_runtime_type_matches() -> Result<(), String> {
    let report = run(r#"
        (module
          (type $point (struct (field $x (mut i32))))
          (type $ia (array (mut i32)))
          (func (export "taken") (result i32)
            (block $b (result (ref $point))
              (struct.new $point (i32.const 7))
              (br_on_cast $b (ref any) (ref $point))
              drop
              (struct.new $point (i32.const 0))
            )
            (struct.get $point 0)
          )
          (func (export "miss") (result i32)
            (block $b (result (ref $point))
              (array.new $ia (i32.const 0) (i32.const 1))
              (br_on_cast $b (ref any) (ref $point))
              drop
              (struct.new $point (i32.const 9))
            )
            (struct.get $point 0)
          )
          (func (export "fail_taken") (result i32)
            (block $b (result (ref null any))
              (array.new $ia (i32.const 0) (i32.const 1))
              (br_on_cast_fail $b (ref any) (ref $point))
              drop
              (ref.null any)
            )
            (ref.is_null)
          )
        )
        (assert_return (invoke "taken") (i32.const 7))
        (assert_return (invoke "miss") (i32.const 9))
        (assert_return (invoke "fail_taken") (i32.const 0))
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn type_identity_is_structural_across_modules() -> Result<(), String> {
    let report = run(r#"
        (module $a
          (type $point (struct (field $x (mut i32))))
          (func (export "make") (result anyref)
            (struct.new $point (i32.const 42)))
          (type $shape (sub (struct)))
          (type $rect (sub $shape (struct (field $w (mut i32)))))
          (func (export "make_rect") (result anyref)
            (struct.new $rect (i32.const 3)))
        )
        (register "a" $a)
        (module $b
          (type $point2 (struct (field $x (mut i32))))
          (type $shape2 (sub (struct)))
          (func (export "test") (param anyref) (result i32)
            (ref.test (ref $point2) (local.get 0)))
          (func (export "test_shape") (param anyref) (result i32)
            (ref.test (ref $shape2) (local.get 0)))
          (func (export "cast_read") (param anyref) (result i32)
            (struct.get $point2 0 (ref.cast (ref $point2) (local.get 0))))
        )
        (register "b" $b)
        (module $c
          (import "a" "make" (func $make (result anyref)))
          (import "a" "make_rect" (func $make_rect (result anyref)))
          (import "b" "test" (func $test (param anyref) (result i32)))
          (import "b" "test_shape" (func $test_shape (param anyref) (result i32)))
          (import "b" "cast_read" (func $cast_read (param anyref) (result i32)))
          (func (export "structural") (result i32)
            (call $test (call $make)))
          (func (export "subtype") (result i32)
            (call $test_shape (call $make_rect)))
          (func (export "read") (result i32)
            (call $cast_read (call $make)))
        )
        (assert_return (invoke "structural") (i32.const 1))
        (assert_return (invoke "subtype") (i32.const 1))
        (assert_return (invoke "read") (i32.const 42))
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn type_tests_honor_width_subtyping_and_function_hierarchy() -> Result<(), String> {
    let report = run(r#"
        (module
          (type $small (sub (struct (field i32))))
          (type $big (sub $small (struct (field i32) (field i32))))
          (type $ft (func))
          (func $f (type $ft))
          (func (export "width") (result i32)
            (ref.test (ref $small) (struct.new $big (i32.const 1) (i32.const 2))))
          (func (export "width_fail") (result i32)
            (ref.test (ref $big) (struct.new $small (i32.const 1))))
          (func (export "functype_test") (result i32)
            (ref.test (ref func) (ref.func $f)))
          (func (export "functype_indexed") (result i32)
            (ref.test (ref $ft) (ref.func $f)))
          (func (export "functype_wrongtype") (result i32)
            (ref.test (ref $ft) (ref.func 1)))
          (elem declare func $f)
          (elem declare func 1)
        )
        (assert_return (invoke "width") (i32.const 1))
        (assert_return (invoke "width_fail") (i32.const 0))
        (assert_return (invoke "functype_test") (i32.const 1))
        (assert_return (invoke "functype_indexed") (i32.const 1))
        (assert_return (invoke "functype_wrongtype") (i32.const 0))
        (assert_invalid
          (module
            (type $st (struct (field i32)))
            (type $ft2 (func))
            (func $g (type $ft2))
            (func (ref.test (ref $st) (ref.func $g)) drop)
            (elem declare func $g))
          "type mismatch")
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn br_on_cast_carries_label_prefixes_and_arrays_covary() -> Result<(), String> {
    let report = run(r#"
        (module
          (type $small (sub (struct (field i32))))
          (type $big (sub $small (struct (field i32) (field i32))))
          (type $arr_small (sub (array (ref $small))))
          (type $arr_big (sub $arr_small (array (ref $big))))
          (func (export "multi_label") (result i32)
            (block $b (result i32 (ref $small))
              (i32.const 40)
              (struct.new $big (i32.const 2) (i32.const 3))
              (br_on_cast $b (ref any) (ref $small))
              drop
              (struct.new $small (i32.const 0))
            )
            (struct.get $small 0)
            (i32.add)
          )
          (func (export "arr_covariant") (result i32)
            (ref.test (ref $arr_small)
              (array.new_fixed $arr_big 1 (struct.new $big (i32.const 1) (i32.const 2)))))
          (func (export "i31_indexed") (result i32)
            (ref.test (ref $small) (ref.i31 (i32.const 1))))
        )
        (assert_return (invoke "multi_label") (i32.const 42))
        (assert_return (invoke "arr_covariant") (i32.const 1))
        (assert_return (invoke "i31_indexed") (i32.const 0))
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn memory64_addresses_and_sizes_are_index_typed() -> Result<(), String> {
    let report = run(r#"
        (module
          (memory i64 1)
          (memory $m32 i32 1)
          (data (i64.const 16) "\2a\2b\2c\2d")
          (data $passive "\01\02\03\04")
          (func (export "size") (result i64)
            (memory.size))
          (func (export "grow") (param i64) (result i64)
            (memory.grow (local.get 0)))
          (func (export "store") (param i64 i64)
            (i64.store (local.get 0) (local.get 1)))
          (func (export "load") (param i64) (result i64)
            (i64.load (local.get 0)))
          (func (export "read_active") (result i32)
            (i32.load8_u (i64.const 16)))
          (func (export "init") (param i64)
            (memory.init $passive (local.get 0) (i32.const 0) (i32.const 4)))
          (func (export "fill") (param i64 i32 i64)
            (memory.fill (local.get 0) (local.get 1) (local.get 2)))
          (func (export "copy") (param i64 i64 i64)
            (memory.copy (local.get 0) (local.get 1) (local.get 2)))
        )
        (assert_return (invoke "size") (i64.const 1))
        (assert_return (invoke "store" (i64.const 0) (i64.const 0x1122334455667788)))
        (assert_return (invoke "load" (i64.const 0)) (i64.const 0x1122334455667788))
        (assert_return (invoke "read_active") (i32.const 42))
        (assert_return (invoke "init" (i64.const 100)))
        (assert_return (invoke "grow" (i64.const 1)) (i64.const 1))
        (assert_return (invoke "size") (i64.const 2))
        (assert_return (invoke "store" (i64.const 65536) (i64.const 42)))
        (assert_return (invoke "load" (i64.const 65536)) (i64.const 42))
        (assert_return (invoke "fill" (i64.const 200) (i32.const 7) (i64.const 10)))
        (assert_return (invoke "copy" (i64.const 300) (i64.const 200) (i64.const 10)))
        (assert_trap (invoke "load" (i64.const 131072)) "out of bounds memory access")
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}

#[test]
fn memory64_validation_keys_on_index_types() -> Result<(), String> {
    let report = run(r#"
        (assert_invalid
          (module
            (memory i64 1)
            (func (result i64) (i64.load (i32.const 0))))
          "type mismatch")
        (assert_invalid
          (module
            (memory 1)
            (func (result i64) (i64.load (i64.const 0))))
          "type mismatch")
        (assert_invalid
          (module
            (memory i64 1)
            (func (result i32) (memory.size)))
          "type mismatch")
        (assert_invalid
          (module
            (memory i64 1)
            (memory $m i32 1)
            (func (memory.copy 0 1 (i64.const 0) (i32.const 0) (i64.const 1))))
          "type mismatch")
        (assert_invalid
          (module
            (memory 1)
            (func (result i64) (i64.load offset=0x100000000 (i32.const 0))))
          "offset out of range")
        "#)?;
    assert_eq!(
        report.matched, report.total,
        "failures: {:?}",
        report.failures
    );
    Ok(())
}
