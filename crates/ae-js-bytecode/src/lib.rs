#![forbid(unsafe_code)]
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
    clippy::return_self_not_must_use
)]

//! Register bytecode and the compiler that produces it from an ECMAScript script.
//!
//! Spec: ECMA-262 §13–§15 (evaluation of statements, functions, and classes) lowered
//! to a register machine. Every statement the parser accepts is either emitted or
//! rejected with [`CompileError`]. Nothing is dropped on the floor.

mod compile;
mod op;

pub use compile::{
    CompileError, CompiledModule, compile_module, compile_script, compile_script_eval,
    compile_script_with_super, eval_var_declared_names, script_contains_arguments,
};
pub use op::{
    BIN_ADD, BIN_AND, BIN_BIT_AND, BIN_BIT_OR, BIN_BIT_XOR, BIN_DIV, BIN_EQ, BIN_GT, BIN_GTE,
    BIN_IN, BIN_INSTANCEOF, BIN_LT, BIN_LTE, BIN_MUL, BIN_NE, BIN_NULLISH, BIN_OR, BIN_POW,
    BIN_REM, BIN_SEQ, BIN_SHL, BIN_SHR, BIN_SNE, BIN_SUB, BIN_USHR, ByteFunc, CALL, CALL_EVAL,
    CALL_METHOD, CALL_NEW, Constant, DECL_CONST, DECL_FNNAME, DECL_FUNCTION, DECL_GLOBAL, DECL_LET,
    DECL_VAR, DecodeError, Op, Program, UN_BITNOT, UN_DEC, UN_INC, UN_MINUS, UN_NOT, UN_NUMERIC,
    UN_PLUS, UN_STR, UN_TYPEOF, UN_VOID, WHEN_DEF, WHEN_FALSY, WHEN_NOT_NULLISH, WHEN_NULLISH,
    WHEN_TRUTHY, WHEN_UNDEF, rebase,
};

#[cfg(test)]
mod tests {
    use super::{Constant, Op, Program, compile_script};
    use ae_js_syntax::parse_script;

    #[test]
    fn bytecode_round_trip() -> Result<(), String> {
        let script = parse_script("1 + 2 * 3;").map_err(|err| err.to_string())?;
        let program = compile_script(&script).map_err(|err| err.to_string())?;
        let decoded = Program::from_bytes(&program.to_bytes()).map_err(|err| err.to_string())?;
        if program != decoded {
            return Err("bytecode image did not round-trip".to_owned());
        }
        if program.functions.is_empty() {
            return Err("script produced no function".to_owned());
        }
        Ok(())
    }

    #[test]
    fn uninitialized_let_compiles_to_undefined_initialization() -> Result<(), String> {
        let script = parse_script("let value; value;").map_err(|err| err.to_string())?;
        compile_script(&script).map_err(|err| err.to_string())?;
        Ok(())
    }

    #[test]
    fn direct_eval_call_mode_distinguishes_exact_identifier_reference() -> Result<(), String> {
        use super::{CALL_EVAL, Op};
        let direct = parse_script("eval('1')").map_err(|err| err.to_string())?;
        let direct = compile_script(&direct).map_err(|err| err.to_string())?;
        if !direct.functions[0]
            .ops
            .iter()
            .any(|op| matches!(op, Op::Call { mode, .. } if *mode == CALL_EVAL))
        {
            return Err("exact eval identifier call did not use CALL_EVAL".to_owned());
        }
        for source in ["(0, eval)('1')", "var e = eval; e('1')", "eval.x('1')"] {
            let indirect = parse_script(source).map_err(|err| err.to_string())?;
            let indirect = compile_script(&indirect).map_err(|err| err.to_string())?;
            if indirect.functions[0]
                .ops
                .iter()
                .any(|op| matches!(op, Op::Call { mode, .. } if *mode == CALL_EVAL))
            {
                return Err(format!("indirect eval form used CALL_EVAL: {source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn bigint_constants_round_trip() -> Result<(), String> {
        let script = parse_script("1n + 0xFFn;").map_err(|err| err.to_string())?;
        let program = compile_script(&script).map_err(|err| err.to_string())?;
        let decoded = Program::from_bytes(&program.to_bytes()).map_err(|err| err.to_string())?;
        if program != decoded {
            return Err("BigInt bytecode image did not round-trip".to_owned());
        }
        let bigints: Vec<&str> = program
            .constants
            .iter()
            .filter_map(|constant| match constant {
                Constant::BigInt(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        if bigints != ["1", "0xFF"] {
            return Err(format!("unexpected BigInt constants: {bigints:?}"));
        }
        Ok(())
    }

    #[test]
    fn function_source_text_round_trips() -> Result<(), String> {
        let script = parse_script("function f() { return 1; }").map_err(|err| err.to_string())?;
        let program = compile_script(&script).map_err(|err| err.to_string())?;
        let decoded = Program::from_bytes(&program.to_bytes()).map_err(|err| err.to_string())?;
        if program != decoded {
            return Err("function source text did not round-trip".to_owned());
        }
        let source = decoded
            .functions
            .iter()
            .find_map(|func| func.source.as_deref().map(String::as_str));
        if source != Some("function f() { return 1; }") {
            return Err(format!("unexpected function source text: {source:?}"));
        }
        Ok(())
    }

    /// ECMA-262 §10.2.11 steps 15–22: the arguments object may be left out only
    /// when no reference and no direct eval can reach it.
    #[test]
    fn arguments_object_is_created_only_when_it_can_be_reached() -> Result<(), String> {
        let cases = [
            ("function f(a, b) { return a + b; }", false),
            ("function f(a, b = a) { return () => a + b; }", false),
            ("function f(a) { return `${a}`; }", false),
            ("function f(a) { return arguments; }", true),
            ("function f(a = arguments) { return a; }", true),
            ("function f(a) { return `${arguments.length}`; }", true),
            (r"function f(a) { return \u0061rguments; }", true),
            ("function f(a) { return () => arguments; }", true),
            ("function f(a) { return eval('argu' + 'ments'); }", true),
            ("function f(a) { return () => eval(a); }", true),
            (
                "function f(a) { return class { [arguments[0]]() {} }; }",
                true,
            ),
            ("function f(a) { var arguments; return a; }", true),
            ("function f(a) { { function arguments() {} } }", true),
            ("function f(a) { return a; } f(); arguments = 1;", false),
            ("function f(arguments) { return arguments; }", false),
        ];
        for (source, expected) in cases {
            let script = parse_script(source).map_err(|err| err.to_string())?;
            let program = compile_script(&script).map_err(|err| err.to_string())?;
            let function = program
                .functions
                .iter()
                .find(|func| func.name.as_deref() == Some("f"))
                .ok_or_else(|| format!("no function f in {source}"))?;
            let created = function
                .ops
                .iter()
                .any(|op| matches!(op, Op::MakeArguments { .. }));
            if created != expected {
                return Err(format!("arguments object created = {created}: {source}"));
            }
        }
        Ok(())
    }
}
