#![allow(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::items_after_statements,
    clippy::struct_excessive_bools,
    clippy::fn_params_excessive_bools,
    clippy::doc_markdown,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::too_many_arguments,
    clippy::single_match_else,
    clippy::match_same_arms,
    clippy::must_use_candidate,
    clippy::missing_const_for_fn,
    clippy::needless_pass_by_value,
    clippy::option_if_let_else,
    clippy::redundant_closure_for_method_calls,
    clippy::cloned_instead_of_copied,
    clippy::implicit_clone,
    clippy::if_not_else,
    clippy::redundant_else,
    clippy::unreadable_literal,
    clippy::match_wildcard_for_single_variants,
    clippy::needless_range_loop,
    clippy::manual_let_else,
    clippy::semicolon_if_nothing_returned,
    clippy::unused_self,
    clippy::redundant_closure,
    clippy::collapsible_if,
    clippy::collapsible_else_if,
    clippy::needless_collect,
    clippy::map_unwrap_or,
    clippy::wildcard_imports,
    clippy::struct_field_names,
    clippy::trivially_copy_pass_by_ref,
    clippy::return_self_not_must_use,
    clippy::bool_to_int_with_if,
    clippy::unnecessary_wraps,
    clippy::range_plus_one,
    clippy::float_cmp
)]

//! Tier 0 JavaScript interpreter.
//!
//! Spec: ECMA-262 §6.1 (types), §7 (abstract operations), §9.1 (environments),
//! §10.2 (functions), §13–§15 (evaluation), §19–§22 (core builtins), Annex B.2.
//! Values are NaN-boxed. Objects live in the `ae-gc` cage; a slot's compressed
//! bits are rebuilt from its [`ae_gc::GcField`] after a moving collection.
//!
//! Absent from this tier: modules, `async`, generators, `Proxy`, `WeakMap`,
//! typed arrays, `BigInt`, `Promise`, `Intl`, `Temporal`, `Date`, `Map`/`Set`,
//! direct `eval` into the caller environment, and an x86-64 or executing JIT.
//! The arm64 image from `ae-jit-masm` is not mapped or run.

mod cell;
mod exec;
mod native;
mod value;

pub use exec::{EvalOutcome, Realm, RealmSnapshot, VmError};

/// Small cage for tests. Nursery is one 32 KiB chunk; the reservation clears the guard page.
#[cfg(test)]
fn test_config() -> ae_gc::GcConfig {
    ae_gc::GcConfig {
        reserved_bytes: 16 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}

#[cfg(test)]
mod tests {
    use super::{Realm, VmError, test_config};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    #[test]
    fn arithmetic_closure_object_array_class_and_regexp() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(eval(&mut realm, "1+2*3")?, "7");
        assert_eq!(
            eval(
                &mut realm,
                "function f(a){return function(b){return a+b}} f(1)(2)"
            )?,
            "3"
        );
        assert_eq!(
            eval(&mut realm, "function F(){} F.prototype.x=1; (new F).x")?,
            "1"
        );
        assert_eq!(
            eval(&mut realm, "[1,2,3].map(x => x+1).join('-')")?,
            "2-3-4"
        );
        assert_eq!(
            eval(
                &mut realm,
                "new (class C { constructor(n){ this.n = n } get v(){ return this.n } })(3).v",
            )?,
            "3"
        );
        assert_eq!(eval(&mut realm, "/a+/.test('aaa')")?, "true");
        let strict = realm.eval("'use strict'; undeclared = 1");
        match strict {
            Err(VmError::Exception { name, .. }) if name == "ReferenceError" => {}
            other => {
                return Err(VmError::Host(format!(
                    "expected ReferenceError, got {other:?}"
                )));
            }
        }
        Ok(())
    }

    #[test]
    fn snapshot_and_minor_gc_keep_bindings() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(&mut realm, "let x = 1")?;
        let saved = realm.snapshot()?;
        eval(&mut realm, "x = 2")?;
        realm.restore(&saved)?;
        assert_eq!(eval(&mut realm, "x")?, "1");
        eval(&mut realm, "let o = {a:1}")?;
        realm.collect_minor()?;
        assert_eq!(eval(&mut realm, "o.a")?, "1");
        assert_eq!(
            eval(
                &mut realm,
                "let fs = []; for (let i = 0; i < 3; i++) fs.push(() => i); fs[0]()+fs[2]()",
            )?,
            "2"
        );
        Ok(())
    }
}
