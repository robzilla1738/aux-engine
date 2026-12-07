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
    clippy::return_self_not_must_use,
    clippy::elidable_lifetime_names,
    clippy::match_overlapping_arm,
    clippy::manual_map,
    clippy::needless_raw_string_hashes,
    clippy::unused_peekable,
    clippy::range_plus_one
)]

//! Streaming ECMAScript lexer and parser.
//!
//! Spec: ECMA-262 §12 (lexical grammar, ASI §12.9, hashbang §12.5), §13–§15
//! (expressions, statements, functions, classes), and Annex B.1.1–B.1.3
//! (legacy octal, non-octal decimal integers, HTML-like comments, sloppy block functions).
//!
//! Untrusted source produces [`SyntaxError`]. The parser does not panic on script text.
//! Modules, async iteration/generators, private fields, decorators, and `using`
//! are rejected with an explicit syntax error rather than parsed and dropped.
//! Async functions, methods, arrows, and `await` are represented explicitly.

mod ast;
mod lex;
mod parse;

pub use ast::*;
pub use parse::{
    SyntaxError, parse_dynamic_function, parse_module, parse_script, parse_script_with_strict,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn script(source: &str) -> Result<Script, SyntaxError> {
        parse_script(source)
    }

    #[test]
    fn parses_arithmetic_and_legacy_octal() -> Result<(), SyntaxError> {
        let parsed = script("1 + 2 * 3;")?;
        assert!(matches!(parsed.body.first(), Some(Stmt::Expr(_))));
        let legacy = script("077;")?;
        match legacy.body.first() {
            Some(Stmt::Expr(Expr::Number {
                value,
                legacy: NumericLegacy::Octal,
            })) => {
                assert!((*value - 63.0).abs() < f64::EPSILON);
            }
            _ => {
                return Err(SyntaxError {
                    message: "expected legacy octal".to_owned(),
                    line: 1,
                    column: 1,
                });
            }
        }
        let non_octal = script("08;")?;
        match non_octal.body.first() {
            Some(Stmt::Expr(Expr::Number {
                value,
                legacy: NumericLegacy::NonOctalDecimal,
            })) => {
                assert!((*value - 8.0).abs() < f64::EPSILON);
            }
            _ => {
                return Err(SyntaxError {
                    message: "expected non-octal decimal".to_owned(),
                    line: 1,
                    column: 1,
                });
            }
        }
        assert!(script("\"use strict\"; 08;").is_err());
        assert!(script("\"use strict\"; 077;").is_err());
        Ok(())
    }

    #[test]
    fn template_substitutions_use_expression_lexing() -> Result<(), SyntaxError> {
        // Spec: ECMA-262 §12.8.6. The closing brace of a substitution is the
        // first unmatched `}` in expression mode; template scanning resumes only after it.
        let parsed = script("const prefix = message ? `${message}: ` : '';")?;
        assert!(matches!(parsed.body.first(), Some(Stmt::Var { .. })));
        script("`${`${a}`}`;")?;
        script("`${{ a: 1 }.a}`;")?;
        script("`${a ? { b: 1 }.b : '}'}`;")?;
        Ok(())
    }

    #[test]
    fn annex_b_comments_hashbang_and_rejected_syntax() -> Result<(), SyntaxError> {
        let commented = script("#!shebang\n<!-- html\nvar x = 1;\n-->\nx;")?;
        assert!(matches!(commented.body.first(), Some(Stmt::Var { .. })));
        assert!(script("function* g() {}").is_ok());
        assert!(script("async function* g() {}").is_ok());
        assert!(script("class C { #x = 1 }").is_ok());
        assert!(script("import 'x';").is_err());
        let arrow = script("let f = (a, b) => a + b;")?;
        assert!(matches!(arrow.body.first(), Some(Stmt::Var { .. })));
        Ok(())
    }

    #[test]
    fn async_functions_methods_arrows_and_await() -> Result<(), SyntaxError> {
        let decl = script("async function f(x) { return await x; }")?;
        let Some(Stmt::Function { func, .. }) = decl.body.first() else {
            return Err(SyntaxError {
                message: "expected async declaration".to_owned(),
                line: 1,
                column: 1,
            });
        };
        assert!(func.is_async);
        assert!(matches!(
            func.body.first(),
            Some(Stmt::Return(Some(Expr::Await(_))))
        ));
        script("var f = async function() { await Promise.resolve(1); };")?;
        script("var o = { async m() { await 1; }, async async() {} };")?;
        script("class C { async m() { return await 1; } static async s() {} }")?;
        script("var a = async x => await x;")?;
        script("var b = async (x, y) => await x + y;")?;
        assert!(
            script("async function f() { function g() { var await = 1; return await; } }").is_ok()
        );
        assert!(script("class C { async constructor() {} }").is_err());
        assert!(script("async function* g() {}").is_ok());
        assert!(script("async function await() {}").is_ok());
        assert!(script("async function f() { function await() {} }").is_err());
        assert!(script(r"void \u0061sync function f() {}").is_err());
        assert!(script("async function f(await) {}").is_err());
        assert!(script("async function f(x = await) {}").is_err());
        assert!(script("var bad = async (await) => 1;").is_err());
        Ok(())
    }

    #[test]
    fn bigint_literals() -> Result<(), SyntaxError> {
        // Spec: ECMA-262 §12.8.3.
        let decimal = script("123_456n;")?;
        assert!(matches!(
            decimal.body.first(),
            Some(Stmt::Expr(Expr::BigInt(text))) if text == "123456"
        ));
        let hex = script("0xFFn;")?;
        assert!(matches!(
            hex.body.first(),
            Some(Stmt::Expr(Expr::BigInt(text))) if text == "0xFF"
        ));
        assert!(script("0n;").is_ok());
        assert!(script("1.0n;").is_err());
        assert!(script("1e3n;").is_err());
        assert!(script("077n;").is_err());
        assert!(script("0b12n;").is_err());
        assert!(script("1nx;").is_err());
        Ok(())
    }

    #[test]
    fn module_for_await_using_is_a_for_of_declaration() -> Result<(), SyntaxError> {
        let parsed = parse_module("for (await using x of y) {}")?;
        assert!(matches!(
            parsed.body.first(),
            Some(Stmt::ForOf {
                is_await: false,
                left: ForLeft::Decl {
                    kind: VarKind::AwaitUsing,
                    binding: Binding::Ident(name),
                },
                ..
            }) if name == "x"
        ));
        assert!(parse_module("function f() { for (await using x of y) {} }").is_err());
        assert!(parse_script("for (await using x of y) {}").is_err());
        let looped = parse_module(
            "function resource(id) { return { id: id }; }
            for (await using x of [resource(1)]) { x; }",
        )?;
        assert!(
            looped.body.iter().any(|stmt| matches!(
                stmt,
                Stmt::ForOf {
                    is_await: false,
                    left: ForLeft::Decl {
                        kind: VarKind::AwaitUsing,
                        ..
                    },
                    ..
                }
            )),
            "module for-await-using parsed as {looped:?}"
        );
        Ok(())
    }
}

#[cfg(test)]
mod escprobe {
    fn ok(src: &str) -> bool {
        crate::parse_script(src).is_ok()
    }

    #[test]
    fn escaped_keyword_positions() {
        // Escaped reserved words are never identifiers.
        assert!(!ok("var bre\\u0061k = 1;"));
        assert!(!ok("bre\\u0061k = 1;"));
        assert!(!ok("var x = { bre\\u0061k } = { break: 1 };"));
        // Escape-written future-reserved and contextual words are valid sloppy
        // identifiers — exactly where the plain spellings are (V8 agrees).
        assert!(ok("var yi\\u0065ld = 1;"));
        assert!(ok("var impl\\u0065ments = 1;"));
        assert!(ok("var l\\u0065t = 1;"));
        // But they are valid IdentifierName property keys and member names.
        assert!(ok("var o = { bre\\u0061k: 1 };"));
        assert!(ok("var o = {}; o.bre\\u0061k = 1;"));
        assert!(ok("var o = { yi\\u0065ld: 1 };"));
        // Escaped non-keywords are ordinary identifiers everywhere.
        assert!(ok("var f\\u006fo = 1;"));
        // Unescaped keywords as property keys still parse.
        assert!(ok("var o = { break: 1 };"));
    }
}

#[cfg(test)]
mod keyprobe {
    #[test]
    fn sloppy_keywords_are_property_names() {
        for src in [
            "var o = {static: 1};",
            "var o = {yield: 1};",
            "var o = {let: 1};",
            "var o = {implements: 1};",
            "var o = {a: 1};",
        ] {
            assert!(
                crate::parse_script(src).is_ok(),
                "sloppy keyword property name rejected: {src}"
            );
        }
    }
}
