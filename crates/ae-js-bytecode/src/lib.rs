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
    use super::{CompileError, Constant, Op, Program, compile_script};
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
    fn wtf16_length_beyond_the_image_is_a_decode_error() -> Result<(), String> {
        // `AEJSBC01` magic, main = 0, one constant tagged 4 (Wtf16) whose
        // count claims `u32::MAX` units with no payload bytes behind it.
        let mut image = Vec::new();
        image.extend_from_slice(b"AEJSBC01");
        image.extend_from_slice(&0u32.to_le_bytes());
        image.extend_from_slice(&1u32.to_le_bytes());
        image.push(4);
        image.extend_from_slice(&u32::MAX.to_le_bytes());
        if image.len() != 21 {
            return Err("unexpected synthetic image length".to_owned());
        }
        match Program::from_bytes(&image) {
            Err(error) if error.message.contains("truncated") => Ok(()),
            other => Err(format!(
                "malformed Wtf16 length was not rejected: {other:?}"
            )),
        }
    }

    #[test]
    fn wtf16_constant_round_trips() -> Result<(), String> {
        let program = Program {
            constants: vec![Constant::Wtf16(vec![0xD800, 0x0041])],
            functions: Vec::new(),
            main: 0,
        };
        let decoded = Program::from_bytes(&program.to_bytes()).map_err(|err| err.to_string())?;
        if decoded != program {
            return Err("Wtf16 constant did not round-trip".to_owned());
        }
        Ok(())
    }

    /// Parses `source` on a roomy thread, then compiles it on one with the
    /// stack a test thread has, so only the compiler can run out.
    fn compile_on_a_small_stack(source: String) -> Result<Result<(), CompileError>, String> {
        const PARSE_STACK: usize = 256 * 1024 * 1024;
        let parse = move || {
            ae_base::stack::declare_thread(PARSE_STACK);
            let script = parse_script(&source).map_err(|err| err.to_string())?;
            let compiled = std::thread::scope(|scope| {
                scope
                    .spawn(|| compile_script(&script).map(drop))
                    .join()
                    .map_err(|_| "the compiler panicked".to_owned())
            })?;
            drop(script);
            Ok(compiled)
        };
        std::thread::Builder::new()
            .stack_size(PARSE_STACK)
            .spawn(parse)
            .map_err(|err| err.to_string())?
            .join()
            .map_err(|_| "the parser panicked".to_owned())?
    }

    /// Compiles a class with `fields` private fields and returns the program
    /// plus its encoded image length.
    fn private_field_class(fields: usize) -> Result<(Program, usize), String> {
        use std::fmt::Write as _;
        let mut source = String::from("class C {\n");
        for i in 0..fields {
            writeln!(source, "  #field{i} = {i};").map_err(|err| err.to_string())?;
        }
        source.push_str("}\n");
        let script = parse_script(&source).map_err(|err| err.to_string())?;
        let program = compile_script(&script).map_err(|err| err.to_string())?;
        let len = program.to_bytes().len();
        Ok((program, len))
    }

    #[test]
    fn private_field_chain_is_shared_not_copied_per_initializer() -> Result<(), String> {
        let (program, _) = private_field_class(128)?;
        // Every function defined under the class body captures the same
        // chain allocation; a per-function copy made N fields cost O(N^2).
        let mut chains = program
            .functions
            .iter()
            .filter(|func| !func.private_names.is_empty())
            .map(|func| std::sync::Arc::as_ptr(&func.private_names));
        let first = chains.next().ok_or("no function captured the chain")?;
        if !chains.all(|ptr| ptr == first) {
            return Err("field initializers hold separate private-name chain copies".to_owned());
        }
        let decoded = Program::from_bytes(&program.to_bytes()).map_err(|err| err.to_string())?;
        if decoded != program {
            return Err("private-chain image did not round-trip".to_owned());
        }
        Ok(())
    }

    #[test]
    fn private_field_compile_cost_is_linear() -> Result<(), String> {
        // 4x the fields must cost about 4x the image, not about 16x: both
        // the compiler's capture and the encoded image share one chain.
        let (_, small) = private_field_class(128)?;
        let (_, large) = private_field_class(512)?;
        if large > small.saturating_mul(8) {
            return Err(format!(
                "bytecode image grows superlinearly with private fields: {small} -> {large}"
            ));
        }
        Ok(())
    }

    #[test]
    fn a_tree_too_tall_for_the_stack_is_a_compile_error() -> Result<(), String> {
        // Optimized walks use less stack for each level, so it takes more of
        // them to outgrow the same thread.
        let (depth, links) = if cfg!(debug_assertions) {
            (1_000, 6_000)
        } else {
            (10_000, 20_000)
        };
        for source in [
            format!("{}1{}", "(a=>".repeat(depth), ")".repeat(depth)),
            format!("{}1{}", "[".repeat(depth), "]".repeat(depth)),
            format!("{}1", "!".repeat(depth)),
            format!("{};", "if(1)".repeat(depth)),
            format!("{}1", "1+".repeat(links)),
            format!("a{}", ".b".repeat(links)),
        ] {
            let compiled = compile_on_a_small_stack(source.clone())?;
            if !matches!(&compiled, Err(error) if error.is_stack_exhausted()) {
                return Err(format!("{}: {compiled:?}", &source[..20]));
            }
        }
        Ok(())
    }

    /// Only the outermost statement list of a body is checked for early
    /// errors, so that check has to reach every nested statement list.
    #[test]
    fn a_redeclaration_is_an_early_error_at_any_statement_depth() -> Result<(), String> {
        for source in [
            "{ { let a; let a; } }",
            "function f() { for (;;) { { let a; var a; } } }",
            "if (0) { switch (1) { case 1: let a; case 2: let a; } }",
            "switch (1) { case 1: { const a = 1; var a; } }",
            "class C { static { let a; var a; } }",
            "class C { static { { let a; let a; } } }",
            "try {} catch (e) { { let b; var b; } }",
            "while (0) label: with (o) try { let c; let c; } finally {}",
            "(() => { do { let d; class d {} } while (0); })",
        ] {
            // The parser reports some of these itself; either is an early error.
            let outcome = parse_script(source)
                .map_err(|err| err.to_string())
                .and_then(|script| compile_script(&script).map_err(|err| err.to_string()));
            match outcome {
                Err(message) if message.contains("declare") => {}
                other => return Err(format!("{source}: {:?}", other.map(drop))),
            }
        }
        Ok(())
    }

    #[test]
    fn a_long_sum_compiles_operand_by_operand_from_the_left() -> Result<(), String> {
        let compiled = compile_on_a_small_stack(format!("{}1", "1+".repeat(1_500)))?;
        compiled.map_err(|err| err.to_string())?;
        // `a - b - c` is `(a - b) - c`: both operators read what is on their left.
        let script = parse_script("a - b * d - c").map_err(|err| err.to_string())?;
        let program = compile_script(&script).map_err(|err| err.to_string())?;
        let operators: Vec<u8> = program.functions[0]
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Bin { op, .. } => Some(*op),
                _ => None,
            })
            .collect();
        assert_eq!(operators, [super::BIN_MUL, super::BIN_SUB, super::BIN_SUB]);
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
