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
    SyntaxError, WALK_BYTES_PER_LEVEL, parse_dynamic_function, parse_module, parse_script,
    parse_script_units, parse_script_with_strict,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn script(source: &str) -> Result<Script, SyntaxError> {
        parse_script(source)
    }

    #[test]
    fn units_parse_keeps_unpaired_surrogates_in_literals() -> Result<(), SyntaxError> {
        let mut units = "'".encode_utf16().collect::<Vec<u16>>();
        units.push(0xD800);
        units.extend("';/".encode_utf16());
        units.push(0xDC00);
        units.extend("/".encode_utf16());
        let parsed = parse_script_units(&units, false)?;
        let Some(Stmt::Expr(Expr::String { units: text, .. })) = parsed.body.first() else {
            unreachable!("first statement is a string literal");
        };
        assert_eq!(text.as_deref(), Some(&[0xD800u16][..]));
        let Some(Stmt::Expr(Expr::Regex { units: pattern, .. })) = parsed.body.get(1) else {
            unreachable!("second statement is a regexp literal");
        };
        assert_eq!(pattern.as_deref(), Some(&[0xDC00u16][..]));
        Ok(())
    }

    #[test]
    fn units_parse_matches_string_parse_for_well_formed_source() -> Result<(), SyntaxError> {
        let source = "let x = 'é😀'; /[a-z]+/gu.test(x);";
        let units: Vec<u16> = source.encode_utf16().collect();
        assert_eq!(parse_script_units(&units, false)?, parse_script(source)?);
        Ok(())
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
    fn function_nodes_carry_exact_source_text() -> Result<(), SyntaxError> {
        // Spec: ECMA-262 §20.2.3.5 — a function's `[[SourceText]]` is the
        // exact text of its own production, comments and all, starting at the
        // first token (`static` excluded from a class method) and ending at the
        // closing brace; trailing trivia never belongs to it.
        let parsed = script(
            "/*a*/function /*b*/ f /*c*/ ( ) /*d*/ { /*e*/ }/*f*/\
             class C { static /*g*/ s ( ) { } }\n\
             var arrow = ( x ) /*h*/ => x/*i*/;",
        )?;
        let Some(Stmt::Function { func, .. }) = parsed.body.first() else {
            return Err(SyntaxError {
                message: "expected a function declaration".to_owned(),
                line: 1,
                column: 1,
            });
        };
        assert_eq!(
            func.source.as_deref().map(String::as_str),
            Some("function /*b*/ f /*c*/ ( ) /*d*/ { /*e*/ }")
        );
        let Some(Stmt::Class(class)) = parsed.body.get(1) else {
            return Err(SyntaxError {
                message: "expected a class declaration".to_owned(),
                line: 1,
                column: 1,
            });
        };
        let Some(ClassElement::Method { func, .. }) = class.elements.first() else {
            return Err(SyntaxError {
                message: "expected a class method".to_owned(),
                line: 1,
                column: 1,
            });
        };
        assert_eq!(
            func.source.as_deref().map(String::as_str),
            Some("s ( ) { }")
        );
        assert_eq!(
            class.source.as_deref().map(String::as_str),
            Some("class C { static /*g*/ s ( ) { } }")
        );
        let Some(Stmt::Var { decls, .. }) = parsed.body.get(2) else {
            return Err(SyntaxError {
                message: "expected a variable statement".to_owned(),
                line: 1,
                column: 1,
            });
        };
        let Some(Expr::Arrow(func)) = decls.first().and_then(|decl| decl.init.as_ref()) else {
            return Err(SyntaxError {
                message: "expected an arrow function".to_owned(),
                line: 1,
                column: 1,
            });
        };
        assert_eq!(
            func.source.as_deref().map(String::as_str),
            Some("( x ) /*h*/ => x")
        );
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
    fn module_import_and_export_parse() -> Result<(), SyntaxError> {
        let parsed = parse_module(
            "import def, { a as b, c } from './m.js';\nexport { b };\nexport default 1;\n",
        )?;
        assert!(matches!(
            parsed.body.first(),
            Some(Stmt::Module(ModuleItem::Import {
                default_bind: Some(name),
                specifier,
                ..
            })) if name == "def" && specifier == "./m.js"
        ));
        assert!(parse_module("export {} \\u0066rom './m.js';").is_err());
        assert!(parse_script("import x from './m.js';").is_err());
        assert!(parse_module("/*\n*/-->").is_err());
        assert!(parse_module("{ export default null; }").is_err());
        let awaited = parse_module("await /1/;")?;
        assert!(matches!(
            awaited.body.first(),
            Some(Stmt::Expr(Expr::Await(inner)))
                if matches!(inner.as_ref(), Expr::Regex { pattern, .. } if pattern == "1")
        ));
        assert!(parse_module("\\u0061wait 0;").is_err());
        assert!(parse_module("export { x as \"\\uD800\" };").is_err());
        assert!(matches!(
            parse_script("import('./m.js');")?.body.first(),
            Some(Stmt::Expr(Expr::ImportCall { .. }))
        ));
        assert!(parse_script("new import('./m.js');").is_err());
        assert!(parse_script("new import('').prop;").is_err());
        assert!(parse_script("import.meta;").is_err());
        assert!(parse_module("import.meta;").is_ok());
        assert!(parse_module("function f() { return import.meta; }").is_ok());
        assert!(parse_module("import.meta = 0;").is_err());
        assert!(parse_module("import.meta++;").is_err());
        assert!(parse_module("import.m\\u0065ta;").is_err());
        assert!(matches!(
            parse_module("import defer * as ns from './m.js';")?.body.first(),
            Some(Stmt::Module(ModuleItem::Import {
                namespace: Some(name),
                deferred: true,
                ..
            })) if name == "ns"
        ));
        assert!(matches!(
            parse_module("import defer from './m.js';")?.body.first(),
            Some(Stmt::Module(ModuleItem::Import {
                default_bind: Some(name),
                deferred: false,
                ..
            })) if name == "defer"
        ));
        assert!(parse_module("import defer { x } from './m.js';").is_err());
        assert!(matches!(
            parse_script("import.defer('./m.js');")?.body.first(),
            Some(Stmt::Expr(Expr::ImportCall {
                defer_phase: true,
                ..
            }))
        ));
        assert!(parse_script("import.defer();").is_err());
        assert!(parse_script("new import.defer('./m.js');").is_err());
        assert!(parse_module("im\\u0070ort.meta;").is_err());
        assert!(matches!(
            parse_module("import.meta;")?.body.first(),
            Some(Stmt::Expr(Expr::ImportMeta))
        ));
        assert!(parse_script("new import.source('');").is_err());
        assert!(parse_script("import.source();").is_err());
        assert!(parse_script("import.source(...['x']);").is_err());
        assert!(matches!(
            parse_script("import.source('./m.js');")?.body.first(),
            Some(Stmt::Expr(Expr::ImportCall {
                source_phase: true,
                ..
            }))
        ));
        let with_empty = parse_module("import x from './m.js' with {};")?;
        assert!(matches!(
            with_empty.body.first(),
            Some(Stmt::Module(ModuleItem::Import {
                default_bind: Some(name),
                attributes,
                source_phase: false,
                ..
            })) if name == "x" && attributes.is_empty()
        ));
        assert!(
            parse_module("export * from './m.js' with { type: 'json', 'typ\\u0065': '' };")
                .is_err()
        );
        let source = parse_module("import source y from './m.js';")?;
        assert!(matches!(
            source.body.first(),
            Some(Stmt::Module(ModuleItem::Import {
                default_bind: Some(name),
                source_phase: true,
                ..
            })) if name == "y"
        ));
        let named_source = parse_module("import source from './m.js';")?;
        assert!(matches!(
            named_source.body.first(),
            Some(Stmt::Module(ModuleItem::Import {
                default_bind: Some(name),
                source_phase: false,
                ..
            })) if name == "source"
        ));
        let named = parse_module("export { x as \"ok\" } from \"./m.js\";")?;
        assert!(matches!(
            named.body.first(),
            Some(Stmt::Module(ModuleItem::ExportNames { names, from: Some(_), .. }))
                if names.first().is_some_and(|(local, exported)| local == "x" && exported == "ok")
        ));
        Ok(())
    }

    #[test]
    fn module_for_await_using_is_a_for_of_declaration() -> Result<(), SyntaxError> {
        // `for (await using x of y)` is a for-of declaration at module top
        // level. It is not `for await`, and `of` is not a missing semicolon.
        let parsed = parse_module("for (await using x of y) {}")?;
        assert!(matches!(
            parsed.body.first(),
            Some(Stmt::ForOf {
                is_await: false,
                left: ForLeft::Decl {
                    kind: VarKind::AwaitUsing,
                    binding: Binding::Ident(name),
                    ..
                },
                ..
            }) if name == "x"
        ));
        let awaited = parse_module("for await (using x of y) {}")?;
        assert!(matches!(
            awaited.body.first(),
            Some(Stmt::ForOf {
                is_await: true,
                left: ForLeft::Decl {
                    kind: VarKind::Using,
                    ..
                },
                ..
            })
        ));
        assert!(script("for (var a = 1 in {}) {}").is_ok());
        assert!(script("for (var a = 1 of {}) {}").is_err());
        assert!(script("f() &&= 1;").is_err());
        assert!(script("(f()) ||= 1;").is_err());
        assert!(script("f() ??= 1;").is_err());
        assert!(script("f() += 1;").is_ok());
        assert!(script("f() = 1;").is_ok());
        assert!(script("'use strict'; for (var a = 1 in {}) {}").is_err());
        let declared = script("async function f() { for (await using x of y) {} }")?;
        assert!(matches!(
            declared.body.first(),
            Some(Stmt::Function { func, .. }) if matches!(
                func.body.first(),
                Some(Stmt::ForOf {
                    is_await: false,
                    left: ForLeft::Decl { kind: VarKind::AwaitUsing, .. },
                    ..
                })
            )
        ));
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

#[cfg(test)]
mod lexlangprobe {
    use super::*;

    fn script(source: &str) -> Result<Script, SyntaxError> {
        parse_script(source)
    }

    #[test]
    fn grandfathered_identifier_code_points() -> Result<(), SyntaxError> {
        // Other_ID_Start / Other_ID_Continue are identifiers even though the
        // XID properties do not cover them (ECMA-262 §12.7.1).
        script("var \u{2118}; var \u{212e}; var \u{309b}; var \u{309c};")?;
        script("var a\u{2118}; var a\u{1369}; var a\u{00b7}; var a\u{19da};")?;
        Ok(())
    }

    #[test]
    fn every_line_terminator_ends_a_hashbang() -> Result<(), SyntaxError> {
        for terminator in ['\n', '\r', '\u{2028}', '\u{2029}'] {
            let source = format!("#! comment{terminator}{{}}");
            script(&source)?;
        }
        Ok(())
    }

    #[test]
    fn string_literals_hold_ls_ps_and_non_octal_escapes() -> Result<(), SyntaxError> {
        // U+2028/U+2029 are ordinary code points inside string literals
        // (Annex B "JSON superset").
        script("\"a\u{2028}b\";")?;
        script("\"a\u{2029}b\";")?;
        let parsed = script(r"'\8\9';")?;
        let Some(Stmt::Expr(Expr::String { value, escaped, .. })) = parsed.body.first() else {
            return Err(SyntaxError {
                message: "expected string literal".to_owned(),
                line: 1,
                column: 1,
            });
        };
        assert_eq!(value, "89");
        assert!(escaped);
        Ok(())
    }

    #[test]
    fn directives_require_unescaped_spelling() -> Result<(), SyntaxError> {
        // A StringLiteral containing an escape is not a Directive, so the
        // function stays sloppy and `with` is legal (ECMA-262 §11.8.4).
        script("function f() { 'use str\\ict'; with ({}) {} }")?;
        script("function f() { 'use\\u0020strict'; with ({}) {} }")?;
        assert!(script("function f() { 'use strict'; with ({}) {} }").is_err());
        Ok(())
    }

    #[test]
    fn regexp_literal_follows_a_block_statement() -> Result<(), SyntaxError> {
        // A block is a statement: `/` after its closing brace opens a
        // RegularExpressionLiteral, while a function expression divides.
        script("{}/1/;")?;
        script("if (true) {} /1/.test('1');")?;
        script("if (true) /1/.test('1');")?;
        script("else_check: if (false) ; else /1/.test('1');")?;
        script("while (false) /1/.test('1');")?;
        script("for (let i = 0; i < 1; i++) /1/.test('1');")?;
        script("for (let k in { a: 1 }) /1/.test(k);")?;
        script("do {} while (false) /1/.test('1');")?;
        script("function w(o) { with (o) /1/.test('1'); }")?;
        script("var x = function(){} / 2;")?;
        script("var y = (class {}) / 2;")?;
        script("var z = cond ? a + p++ / Math.max(1, 2) * 4 : m-- / Math.max(1, 2);")?;
        Ok(())
    }

    #[test]
    fn block_var_may_not_redeclare_a_lexical_name() -> Result<(), SyntaxError> {
        for source in [
            "{ function f() {} var f; }",
            "{ var f; function f() {} }",
            "{ { var f; } function f() {} }",
            "function g() { { function f() {} { var f; } } }",
            "{ class C {} var C; }",
        ] {
            assert!(script(source).is_err(), "accepted: {source}");
        }
        // Function-body top level keeps the Annex B var/function allowance.
        script("function h() { function f() {} var f; }")?;
        script("{ function f() {} } var f;")?;
        Ok(())
    }

    #[test]
    fn numeric_separator_must_sit_between_digits() -> Result<(), SyntaxError> {
        script(".0_1e1;")?;
        script("1_0.0_1e1_0;")?;
        assert!(script(".0_e1;").is_err());
        assert!(script(".0e_1;").is_err());
        Ok(())
    }

    #[test]
    fn single_statement_body_resets_inside_nested_bodies() -> Result<(), SyntaxError> {
        // Spec: ECMA-262 §14.6, §14.7, §14.11, §14.12, §15.2, §15.3, §15.7.14.
        // Single-statement restrictions must not leak into nested function,
        // arrow, block, switch, or class static-block statement lists.
        script("if (1) throw Error(function(e) { let n = 1; return n; }(1));")?;
        script("if (1) for (let n of [1]) x && function(e) { let t = 1; }(n);")?;
        script("if (1) (() => { let t = 1; function inner() {} })();")?;
        script("if (1) switch (1) { case 1: let y = 2; }")?;
        script("if (1) (class C { static { let s = 1; function f() {} } });")?;
        script("with ({}) { function allowedInBlock() {} let x = 1; }")?;
        // Single-statement direct lexical/function/class restrictions still hold.
        assert!(script("if (1) let x = 1;").is_err());
        assert!(script("if (1) class C {}").is_err());
        assert!(script("with ({}) function f() {}").is_err());
        Ok(())
    }
}

#[cfg(test)]
mod module_import_early_errors {
    use super::*;

    #[test]
    fn duplicate_import_bound_names_are_parse_errors() -> Result<(), SyntaxError> {
        // ECMA-262 §16.2.1.1: BoundNames of an ImportDeclaration are unique.
        for source in [
            "import { x, y as x } from 'z';",
            "import x, { y as x } from 'z';",
            "import x, * as x from 'z';",
            "import { a as b, c as b } from 'z';",
        ] {
            assert!(parse_module(source).is_err(), "accepted: {source}");
        }
        parse_module("import { x, y as z } from 'z';")?;
        parse_module("import d, { a as b } from 'z';")?;
        Ok(())
    }
}

#[cfg(test)]
mod nesting_limits {
    use super::*;

    /// Every way source text can nest, or grow a tree taller than the parser
    /// recurses. A failure here is a stack overflow, which ends the process.
    fn nested(depth: usize) -> Vec<(&'static str, String)> {
        let wrap = |open: &str, middle: &str, close: &str| {
            format!("{}{middle}{}", open.repeat(depth), close.repeat(depth))
        };
        vec![
            ("parentheses", wrap("(", "1", ")")),
            ("array", wrap("[", "", "]")),
            ("object", format!("({})", wrap("{a:", "1", "}"))),
            ("function", wrap("(function(){", "", "})")),
            ("arrow", wrap("a=>", "1", "")),
            ("class", wrap("(class extends ", "Object", "{})")),
            ("template", wrap("`${", "1", "}`")),
            ("unary", wrap("!", "1", "")),
            ("new", wrap("new ", "Object", "")),
            ("assignment", wrap("x=", "1", "")),
            ("conditional", wrap("1?1:", "1", "")),
            ("exponent", wrap("1**", "1", "")),
            ("block", wrap("{", "", "}")),
            ("if", wrap("if(1)", ";", "")),
            ("else if", wrap("if(0){}else ", ";", "")),
            ("pattern", wrap("[", "a", "]") + "=0"),
            ("binding pattern", format!("var {}=0", wrap("[", "a", "]"))),
            ("sum", wrap("1+", "1", "")),
            ("logical", wrap("1&&", "1", "")),
            ("member", format!("a{}", ".b".repeat(depth))),
            ("optional member", format!("a{}", "?.b".repeat(depth))),
            ("call", format!("a{}", "()".repeat(depth))),
            ("tagged template", format!("a{}", "``".repeat(depth))),
        ]
    }

    #[test]
    fn source_nested_past_the_stack_is_refused_as_such() {
        for (name, source) in nested(100_000) {
            assert!(
                matches!(parse_script(&source), Err(error) if error.is_stack_exhausted()),
                "{name}"
            );
        }
    }

    #[test]
    fn source_nested_as_real_code_nests_still_parses() -> Result<(), String> {
        use ae_base::stack::{PAGE_THREAD_BYTES, declare_thread};
        let parse_all = || {
            declare_thread(PAGE_THREAD_BYTES);
            for (name, source) in nested(24) {
                let script = parse_script(&source).map_err(|err| format!("{name}: {err}"))?;
                if script.height < 24 {
                    return Err(format!("{name} has height {}", script.height));
                }
            }
            // Generated code joins far more operands than it nests brackets.
            parse_script(&format!("{}1", "1+".repeat(4_000))).map_err(|err| err.to_string())?;
            Ok(())
        };
        std::thread::Builder::new()
            .stack_size(PAGE_THREAD_BYTES)
            .spawn(parse_all)
            .map_err(|err| err.to_string())?
            .join()
            .map_err(|_| "the parser panicked".to_owned())?
    }

    #[test]
    fn a_grammar_error_is_not_reported_as_an_exhausted_stack() {
        assert!(matches!(parse_script("var 1"), Err(error) if !error.is_stack_exhausted()));
    }

    #[test]
    fn dynamic_functions_are_bounded_through_parameters_and_body() {
        let deep = format!("{}1", "!".repeat(100_000));
        for (parameters, body) in [("", deep.as_str()), (&format!("a={deep}"), "")] {
            assert!(matches!(
                parse_dynamic_function(parameters, body, false, false),
                Err(error) if error.is_stack_exhausted()
            ));
        }
    }
}
