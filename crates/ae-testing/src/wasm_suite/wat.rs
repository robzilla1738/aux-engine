//! WebAssembly text-format to binary-format compiler used by the `.wast` harness.
//!
//! This is deliberately a real compiler rather than a test-case special case: it performs the
//! text format's index resolution, inline type expansion, inline import/export lowering, constant
//! expression translation, and structured/folded instruction flattening, then emits a spec-shaped
//! binary module. Validation and execution remain in `ae-wasm`.
//!
//! Spec: WebAssembly Core Text Format §6 (Text Format), especially §6.5 (Modules).

#![allow(
    clippy::cognitive_complexity,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::match_same_arms,
    clippy::needless_pass_by_value,
    clippy::missing_errors_doc,
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::manual_strip,
    clippy::useless_conversion,
    clippy::absurd_extreme_comparisons,
    clippy::cast_possible_wrap,
    clippy::unused_self,
    clippy::unnested_or_patterns,
    clippy::unnecessary_wraps,
    clippy::cloned_instead_of_copied,
    clippy::bool_to_int_with_if,
    clippy::cast_sign_loss,
    clippy::cast_lossless,
    clippy::let_underscore_must_use
)]

use super::{
    Sexp, WastModule, WastModuleBody, custom_section_name_utf8_error, lex_wast, parse_float_bits,
    parse_sexpressions,
};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

/// Diagnostic category produced while compiling text to binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WatErrorKind {
    /// Text syntax or malformed binary input.
    Malformed,
    /// Well-formed input that cannot represent a valid module.
    Invalid,
    /// A spec feature outside ae-wasm's implemented execution surface.
    Unsupported,
}

/// Text compiler diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WatError {
    /// Diagnostic category.
    pub(crate) kind: WatErrorKind,
    /// Spec-style diagnostic message where the text format defines one.
    pub(crate) message: String,
    /// Stable capability name for unsupported-feature reporting.
    pub(crate) capability: Option<&'static str>,
}

impl WatError {
    fn malformed(message: impl Into<String>) -> Self {
        Self {
            kind: WatErrorKind::Malformed,
            message: message.into(),
            capability: None,
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: WatErrorKind::Invalid,
            message: message.into(),
            capability: None,
        }
    }

    fn unsupported(capability: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind: WatErrorKind::Unsupported,
            message: message.into(),
            capability: Some(capability),
        }
    }
}

/// Compile a WAT/quoted/binary module command body to binary bytes.
pub(crate) fn compile_wast_module(module: &WastModule) -> Result<Vec<u8>, WatError> {
    // Unquoted module text is lexed while the script is parsed, so annotation
    // handler diagnostics that classify the module as invalid are raised here,
    // when the executor compiles it. Spec: Custom Annotation Syntax for the
    // Wasm Text Format §Details.
    if let Some(message) = module.annotation_invalid.first() {
        return Err(WatError::invalid(message.clone()));
    }
    match &module.body {
        WastModuleBody::Binary { bytes } => Ok(bytes.clone()),
        WastModuleBody::Text { source } => compile_module_sexp(source),
        WastModuleBody::Quote { source } => compile_quoted(source),
    }
}

fn compile_quoted(source: &[u8]) -> Result<Vec<u8>, WatError> {
    // The annotation handler decodes the `@custom` section name itself, so a
    // failure there is reported as an annotation diagnostic rather than as a
    // module-level encoding failure.
    // Spec: Custom Annotation Syntax for the Wasm Text Format §Details.
    let text = std::str::from_utf8(source).map_err(|error| {
        if custom_section_name_utf8_error(source, error.valid_up_to()) {
            WatError::malformed("@custom annotation: malformed UTF-8 encoding")
        } else {
            WatError::malformed("malformed UTF-8 encoding")
        }
    })?;
    // Annotation handlers classify their own failures: text-format syntax and
    // placement errors are malformed, while instruction-target validation is an
    // invalid module. Spec: Custom Annotation Syntax for the Wasm Text Format
    // §Details.
    let lexed = lex_wast(text).map_err(|err| WatError::malformed(err.message))?;
    let mut sexps =
        parse_sexpressions(&lexed.tokens).map_err(|err| WatError::malformed(err.message))?;
    if let Some((_, message)) = lexed.annotation_invalid.first() {
        return Err(WatError::invalid(message.clone()));
    }
    if sexps.len() == 1 {
        if let Some(items) = sexps[0].as_list() {
            if head(items) == Some("module") {
                return compile_module_sexp(&sexps[0]);
            }
        }
    }
    // The abbreviation for a quoted module is a bare sequence of module fields.
    let mut items = Vec::with_capacity(sexps.len() + 1);
    items.push(Sexp::Atom("module".to_string()));
    items.append(&mut sexps);
    compile_module_sexp(&Sexp::List(items))
}

fn compile_module_sexp(source: &Sexp) -> Result<Vec<u8>, WatError> {
    let items = source
        .as_list()
        .ok_or_else(|| WatError::malformed("unexpected token"))?;
    if head(items) != Some("module") {
        return Err(WatError::malformed("unexpected token"));
    }
    let mut at = 1;
    if let Some(Sexp::Atom(atom)) = items.get(at) {
        if atom == "binary" || atom == "quote" {
            return Err(WatError::malformed(
                "unexpected module wrapper inside text compiler",
            ));
        }
        if atom == "definition" {
            at += 1;
        }
        if matches!(items.get(at), Some(Sexp::Atom(id)) if id.starts_with('$')) {
            read_id(items, &mut at)?;
        }
    }
    let fields: Vec<Sexp> = items[at..].to_vec();
    let mut compiler = Compiler::analyze(&fields)?;
    compiler.encode()
}

fn head(items: &[Sexp]) -> Option<&str> {
    items.first()?.as_atom()
}

fn atom(items: &[Sexp], at: usize) -> Option<&str> {
    items.get(at)?.as_atom()
}

/// Lexical shape of an unsigned integer numeral in the text format: decimal
/// or `0x` hexadecimal digits with underscores between digits. Tokens that
/// merely start with a digit but contain other letters are keywords, not
/// numerals, so they must not be consumed as index operands.
///
/// Spec: WebAssembly 3.0 §6.1.1 (Text Format — Numbers). An underscore is a
/// digit separator only, so it may not lead, trail, or repeat.
fn is_numeral(text: &str) -> bool {
    let (body, hex) = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => (hex, true),
        None => (text, false),
    };
    let mut previous_digit = false;
    for ch in body.chars() {
        if ch == '_' {
            if !previous_digit {
                return false;
            }
            previous_digit = false;
        } else if ch.is_ascii_digit() || (hex && ch.is_ascii_hexdigit()) {
            previous_digit = true;
        } else {
            return false;
        }
    }
    previous_digit
}

fn is_index_atom(atom: &str) -> bool {
    atom.starts_with('$') || is_numeral(atom)
}

fn malformed_integer() -> WatError {
    WatError::malformed("malformed integer")
}

/// Remove digit separators while rejecting quantities outside the numeral
/// grammar. The reference lexer classifies `1_`, `1__0`, and `0x_1` as
/// unknown operators rather than conversion failures.
///
/// Spec: WebAssembly 3.0 §6.1.1 (Text Format — Numbers).
fn clean_numeric_text(text: &str) -> Result<String, WatError> {
    let chars: Vec<char> = text.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        if *ch != '_' {
            continue;
        }
        let before = index
            .checked_sub(1)
            .and_then(|prior| chars.get(prior))
            .is_some_and(char::is_ascii_hexdigit);
        let after = chars.get(index + 1).is_some_and(char::is_ascii_hexdigit);
        if !before || !after {
            return Err(WatError::malformed("unknown operator"));
        }
    }
    Ok(chars.into_iter().filter(|ch| *ch != '_').collect())
}

/// Memory limit numeral: a well-formed numeral that overflows `u64` is a
/// range error, matching the upstream memory64 diagnostic; genuinely
/// malformed text remains a lexical error.
fn parse_memory_limit_text(text: &str) -> Result<u64, WatError> {
    let clean = clean_numeric_text(text)?;
    let numeric = if let Some(hex) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        !hex.is_empty() && hex.chars().all(|ch| ch.is_ascii_hexdigit())
    } else {
        !clean.is_empty() && clean.chars().all(|ch| ch.is_ascii_digit())
    };
    match parse_clean_u64(&clean) {
        Ok(value) => Ok(value),
        Err(_) if numeric => Err(WatError::malformed("i64 constant out of range")),
        Err(err) => Err(err),
    }
}

fn parse_u64_text(text: &str) -> Result<u64, WatError> {
    parse_clean_u64(&clean_numeric_text(text)?)
}

fn parse_clean_u64(clean: &str) -> Result<u64, WatError> {
    if let Some(hex) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).map_err(|_| malformed_integer())
    } else {
        clean.parse::<u64>().map_err(|_| malformed_integer())
    }
}

/// Unsigned 32-bit text numeral. Values outside the range are not grammar
/// errors upstream: the conversion itself fails with a range diagnostic.
fn parse_u32_text(text: &str) -> Result<u32, WatError> {
    let clean = clean_numeric_text(text)?;
    let (digits, radix) = match clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        Some(hex) => (hex, 16),
        None => (clean.as_str(), 10),
    };
    if digits.is_empty() || !digits.chars().all(|ch| ch.is_digit(radix)) {
        return Err(malformed_integer());
    }
    let mut value: u64 = 0;
    for ch in digits.chars() {
        let digit = u64::from(ch.to_digit(radix).ok_or_else(malformed_integer)?);
        value = value
            .checked_mul(u64::from(radix))
            .and_then(|acc| acc.checked_add(digit))
            .unwrap_or(u64::MAX);
    }
    u32::try_from(value).map_err(|_| WatError::malformed("i32 constant out of range"))
}

fn read_id(items: &[Sexp], at: &mut usize) -> Result<Option<String>, WatError> {
    let Some(Sexp::Atom(first)) = items.get(*at) else {
        return Ok(None);
    };
    if !first.starts_with('$') {
        return Ok(None);
    }
    *at += 1;
    if first.len() > 1 {
        return validate_id(&first[1..]).map(Some);
    }
    // A bare `$` is never a valid identifier. Quoted identifiers are decoded
    // into single atoms by the lexer, so no string pairing happens here.
    Err(WatError::malformed("empty identifier"))
}

fn validate_id(text: &str) -> Result<String, WatError> {
    // Control characters are valid here: they can only reach an atom through
    // a quoted identifier, whose entire purpose is carrying otherwise
    // invalid bytes. Bare atoms cannot contain them lexically.
    if text.is_empty() {
        return Err(WatError::malformed("empty identifier"));
    }
    Ok(text.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Ht {
    Type(u32),
    Abs(i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Vt {
    I32,
    I64,
    F32,
    F64,
    V128,
    Ref {
        nullable: bool,
        ht: Ht,
    },
    /// Packed `i8`/`i16` field storage, valid only in struct and array
    /// field positions rather than value-type positions.
    I8,
    I16,
}

impl Vt {
    fn encode(self, out: &mut Vec<u8>) {
        match self {
            Self::I32 => out.push(0x7F),
            Self::I64 => out.push(0x7E),
            Self::F32 => out.push(0x7D),
            Self::F64 => out.push(0x7C),
            Self::V128 => out.push(0x7B),
            Self::I8 => out.push(0x78),
            Self::I16 => out.push(0x77),
            Self::Ref { nullable, ht } => {
                match ht {
                    Ht::Abs(code) => {
                        // All abstract heap types are negative signed LEB values.
                        sleb(out, i64::from(code));
                        if !nullable {
                            // Non-nullable shorthand does not exist for abstract heap types in the
                            // binary format. `ref ht` is the two-byte nullable=false form.
                            // The byte written above therefore must be replaced by the explicit form.
                            out.pop();
                            out.push(0x64);
                            sleb(out, i64::from(code));
                        }
                    }
                    Ht::Type(index) => {
                        out.push(if nullable { 0x63 } else { 0x64 });
                        sleb(out, i64::from(index));
                    }
                }
            }
        }
    }
}

fn abstract_heap_type(name: &str) -> Option<i32> {
    match name {
        "func" => Some(-0x10),
        "extern" => Some(-0x11),
        "any" => Some(-0x12),
        "eq" => Some(-0x13),
        "i31" => Some(-0x14),
        "struct" => Some(-0x15),
        "array" => Some(-0x16),
        "none" => Some(-0x0F),
        "noextern" => Some(-0x0E),
        "nofunc" => Some(-0x0D),
        "exn" => Some(-0x17),
        "noexn" => Some(-0x0C),
        "cont" => Some(-0x18),
        "nocont" => Some(-0x0B),
        _ => None,
    }
}

fn parse_heap_type(
    items: &[Sexp],
    at: &mut usize,
    types: &BTreeMap<String, u32>,
) -> Result<Ht, WatError> {
    let Some(node) = items.get(*at) else {
        return Err(WatError::malformed("unexpected token"));
    };
    *at += 1;
    match node {
        Sexp::Atom(name) => {
            if let Some(index) = name.strip_prefix('$').and_then(|id| types.get(id)) {
                return Ok(Ht::Type(*index));
            }
            if let Some(code) = abstract_heap_type(name) {
                return Ok(Ht::Abs(code));
            }
            if let Ok(index) = parse_u32_text(name) {
                return Ok(Ht::Type(index));
            }
            Err(WatError::malformed("unexpected token"))
        }
        Sexp::String(_) | Sexp::List(_) => Err(WatError::malformed("unexpected token")),
    }
}

fn parse_valtype_node(node: &Sexp, types: &BTreeMap<String, u32>) -> Result<Vt, WatError> {
    match node {
        Sexp::Atom(name) => match name.as_str() {
            "i32" => Ok(Vt::I32),
            "i64" => Ok(Vt::I64),
            "f32" => Ok(Vt::F32),
            "f64" => Ok(Vt::F64),
            "v128" => Ok(Vt::V128),
            "funcref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x10),
            }),
            "externref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x11),
            }),
            "exnref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x17),
            }),
            "contref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x18),
            }),
            "nullcontref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x0B),
            }),
            "anyref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x12),
            }),
            "eqref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x13),
            }),
            "i31ref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x14),
            }),
            "structref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x15),
            }),
            "arrayref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x16),
            }),
            "nullref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x0F),
            }),
            "nullfuncref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x0D),
            }),
            "nullexternref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x0E),
            }),
            "nullexnref" => Ok(Vt::Ref {
                nullable: true,
                ht: Ht::Abs(-0x0C),
            }),
            "anyfunc" => Err(WatError::malformed("unknown operator anyfunc")),
            _ => Err(WatError::malformed("unexpected token")),
        },
        Sexp::List(items) if head(items) == Some("ref") => {
            let mut at = 1;
            let nullable = if atom(items, at) == Some("null") {
                at += 1;
                true
            } else {
                false
            };
            let ht = parse_heap_type(items, &mut at, types)?;
            if at != items.len() {
                return Err(WatError::malformed("unexpected token"));
            }
            Ok(Vt::Ref { nullable, ht })
        }
        _ => Err(WatError::malformed("unexpected token")),
    }
}

/// Field storage types extend value types with the packed `i8`/`i16`
/// encodings, which are valid only in struct and array field positions.
fn parse_storage_node(node: &Sexp, types: &BTreeMap<String, u32>) -> Result<Vt, WatError> {
    if let Some(name) = node.as_atom() {
        match name {
            "i8" => return Ok(Vt::I8),
            "i16" => return Ok(Vt::I16),
            _ => {}
        }
    }
    parse_valtype_node(node, types)
}

fn parse_valtype_list(
    items: &[Sexp],
    at: &mut usize,
    types: &BTreeMap<String, u32>,
) -> Result<Vt, WatError> {
    let Some(node) = items.get(*at) else {
        return Err(WatError::malformed("unexpected token"));
    };
    *at += 1;
    parse_valtype_node(node, types)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Composite {
    Func {
        params: Vec<Vt>,
        results: Vec<Vt>,
    },
    Struct {
        fields: Vec<(bool, Vt)>,
        field_names: Vec<BTreeMap<String, u32>>,
    },
    Array {
        mutable: bool,
        elem: Vt,
    },
    Cont {
        func_type: u32,
    },
}

#[derive(Debug, Clone)]
struct SubType {
    final_: bool,
    supers: Vec<u32>,
    composite: Composite,
}

#[derive(Debug, Clone)]
enum TypeEntry {
    One(SubType),
    Rec(Vec<SubType>),
}

/// Collect explicit type identifiers for forward references. This pass is
/// deliberately non-failing: ordering diagnostics belong to `analyze`, which
/// visits module fields in source order. Otherwise a duplicate or malformed
/// later type field would preempt an earlier unknown operator at the module
/// boundary, unlike the reference reader.
fn scan_type_names(fields: &[Sexp]) -> Result<(BTreeMap<String, u32>, u32), WatError> {
    let mut names = BTreeMap::new();
    let mut count = 0u32;
    for field in fields {
        let Some(items) = field.as_list() else {
            continue;
        };
        match head(items) {
            Some("type") => {
                if let Some(id) = peek_id(items) {
                    names.entry(id.to_string()).or_insert(count);
                }
                count = count
                    .checked_add(1)
                    .ok_or_else(|| WatError::invalid("too many types"))?;
            }
            Some("rec") => {
                for inner in &items[1..] {
                    let Some(inner_items) = inner.as_list() else {
                        continue;
                    };
                    if head(inner_items) != Some("type") {
                        continue;
                    }
                    if let Some(id) = peek_id(inner_items) {
                        names.entry(id.to_string()).or_insert(count);
                    }
                    count = count
                        .checked_add(1)
                        .ok_or_else(|| WatError::invalid("too many types"))?;
                }
            }
            _ => {}
        }
    }
    Ok((names, count))
}

/// Non-failing identifier peek used by the forward-reference pass. A bare `$`
/// stays for `read_id` to reject in source order.
fn peek_id(items: &[Sexp]) -> Option<&str> {
    match items.get(1)? {
        Sexp::Atom(atom) => atom.strip_prefix('$').filter(|id| !id.is_empty()),
        _ => None,
    }
}

fn parse_type_use_index(
    items: &[Sexp],
    at: &mut usize,
    types: &BTreeMap<String, u32>,
) -> Result<u32, WatError> {
    let Some(node) = items.get(*at) else {
        return Err(WatError::malformed("unexpected token"));
    };
    *at += 1;
    match node {
        Sexp::Atom(text) => {
            if let Some(id) = text.strip_prefix('$') {
                types
                    .get(id)
                    .copied()
                    .ok_or_else(|| WatError::malformed("unknown type"))
            } else {
                parse_u32_text(text)
            }
        }
        _ => Err(WatError::malformed("unexpected token")),
    }
}

fn parse_composite(items: &[Sexp], types: &BTreeMap<String, u32>) -> Result<Composite, WatError> {
    match head(items) {
        Some("func") => {
            let mut params = Vec::new();
            let mut results = Vec::new();
            let mut phase = 0;
            for item in &items[1..] {
                let Some(part) = item.as_list() else {
                    return Err(WatError::malformed("unexpected token"));
                };
                match head(part) {
                    Some("param") if phase == 0 => append_params(part, types, &mut params, None)?,
                    Some("result") if phase <= 1 => {
                        phase = 1;
                        for value in &part[1..] {
                            results.push(parse_valtype_node(value, types)?);
                        }
                    }
                    _ => return Err(WatError::malformed("unexpected token")),
                }
            }
            Ok(Composite::Func { params, results })
        }
        Some("struct") => {
            let mut fields = Vec::new();
            let mut field_names = Vec::new();
            for item in &items[1..] {
                let Some(part) = item.as_list() else {
                    return Err(WatError::malformed("unexpected token"));
                };
                if head(part) != Some("field") {
                    return Err(WatError::malformed("unexpected token"));
                }
                let mut at = 1;
                let field_name = read_id(part, &mut at)?;
                let mut local_fields = Vec::new();
                while at < part.len() {
                    let node = part
                        .get(at)
                        .ok_or(WatError::malformed("unexpected token"))?;
                    let mutable_storage = node.as_list().filter(|inner| head(inner) == Some("mut"));
                    if let Some(inner) = mutable_storage {
                        if inner.len() != 2 {
                            return Err(WatError::malformed("unexpected token"));
                        }
                        let storage = inner
                            .get(1)
                            .ok_or(WatError::malformed("unexpected token"))?;
                        at += 1;
                        local_fields.push((true, parse_storage_node(storage, types)?));
                    } else {
                        at += 1;
                        local_fields.push((false, parse_storage_node(node, types)?));
                    }
                }
                if field_name.is_some() && local_fields.len() != 1 {
                    return Err(WatError::malformed("unexpected token"));
                }
                for (mutable_field, vt) in local_fields {
                    if let Some(name) = &field_name {
                        if field_names
                            .iter()
                            .any(|prior: &BTreeMap<String, u32>| prior.contains_key(name))
                        {
                            return Err(WatError::malformed("duplicate field"));
                        }
                        let mut one = BTreeMap::new();
                        one.insert(
                            name.clone(),
                            u32::try_from(fields.len())
                                .map_err(|_| WatError::invalid("too many fields"))?,
                        );
                        field_names.push(one);
                    } else {
                        field_names.push(BTreeMap::new());
                    }
                    fields.push((mutable_field, vt));
                }
            }
            Ok(Composite::Struct {
                fields,
                field_names,
            })
        }
        Some("array") => {
            let mut at = 1;
            let node = items
                .get(at)
                .ok_or(WatError::malformed("unexpected token"))?;
            let (mutable, storage_node) = match node.as_list() {
                Some(inner) if head(inner) == Some("mut") => {
                    if inner.len() != 2 {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    (
                        true,
                        inner
                            .get(1)
                            .ok_or(WatError::malformed("unexpected token"))?,
                    )
                }
                _ => (false, node),
            };
            at += 1;
            let elem = parse_storage_node(storage_node, types)?;
            if at != items.len() {
                return Err(WatError::malformed("unexpected token"));
            }
            Ok(Composite::Array { mutable, elem })
        }
        Some("cont") => {
            if items.len() != 2 {
                return Err(WatError::malformed("unexpected token"));
            }
            let node = items
                .get(1)
                .ok_or(WatError::malformed("unexpected token"))?;
            let name = node
                .as_atom()
                .ok_or(WatError::malformed("unexpected token"))?;
            let func_type = if let Some(index) = name.strip_prefix('$').and_then(|id| types.get(id))
            {
                *index
            } else if let Ok(index) = parse_u32_text(name) {
                index
            } else {
                return Err(WatError::malformed("unexpected token"));
            };
            Ok(Composite::Cont { func_type })
        }
        _ => Err(WatError::malformed("unexpected token")),
    }
}

fn parse_subtype(items: &[Sexp], types: &BTreeMap<String, u32>) -> Result<SubType, WatError> {
    // `items` starts after the `type` keyword and optional id.
    let mut final_ = true;
    let mut supers = Vec::new();
    let comp_node = if let Some(Sexp::List(sub)) = items.first() {
        if head(sub) == Some("sub") {
            let mut sub_at = 1;
            if atom(sub, sub_at) == Some("final") {
                sub_at += 1;
            } else {
                final_ = false;
            }
            while matches!(sub.get(sub_at), Some(Sexp::Atom(_))) {
                supers.push(parse_type_use_index(sub, &mut sub_at, types)?);
            }
            if sub_at + 1 != sub.len() {
                return Err(WatError::malformed("unexpected token"));
            }
            sub.get(sub_at)
                .ok_or_else(|| WatError::malformed("unexpected token"))?
        } else {
            items
                .first()
                .ok_or_else(|| WatError::malformed("unexpected token"))?
        }
    } else {
        items
            .first()
            .ok_or_else(|| WatError::malformed("unexpected token"))?
    };
    let comp_items = comp_node
        .as_list()
        .ok_or_else(|| WatError::malformed("unexpected token"))?;
    let composite = parse_composite(comp_items, types)?;
    Ok(SubType {
        final_,
        supers,
        composite,
    })
}

fn append_params(
    part: &[Sexp],
    types: &BTreeMap<String, u32>,
    params: &mut Vec<Vt>,
    names: Option<&mut BTreeMap<String, u32>>,
) -> Result<(), WatError> {
    let mut at = 1;
    let name = read_id(part, &mut at)?;
    let first_index = params.len();
    let mut count = 0usize;
    while at < part.len() {
        let vt = parse_valtype_list(part, &mut at, types)?;
        params.push(vt);
        count += 1;
    }
    if name.is_some() && count != 1 {
        return Err(WatError::malformed("unexpected token"));
    }
    if let (Some(names), Some(name)) = (names, name) {
        if names
            .insert(
                name,
                u32::try_from(first_index).map_err(|_| WatError::invalid("too many locals"))?,
            )
            .is_some()
        {
            return Err(WatError::malformed("duplicate local"));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntKind {
    Func,
    Table,
    Memory,
    Global,
    Tag,
}

impl EntKind {
    fn export_code(self) -> u8 {
        match self {
            Self::Func => 0,
            Self::Table => 1,
            Self::Memory => 2,
            Self::Global => 3,
            Self::Tag => 4,
        }
    }
}

#[derive(Debug, Clone)]
struct Seed {
    kind: EntKind,
    name: Option<String>,
    imported: bool,
    import_module: Vec<u8>,
    import_name: Vec<u8>,
    exports: Vec<Vec<u8>>,
    items: Vec<Sexp>,
    index: u32,
}

fn string_bytes(node: &Sexp) -> Result<Vec<u8>, WatError> {
    match node {
        Sexp::String(bytes) => Ok(bytes.clone()),
        _ => Err(WatError::malformed("unexpected token")),
    }
}

fn scan_seed(
    kind: EntKind,
    items: &[Sexp],
    outer_import: Option<(Vec<u8>, Vec<u8>)>,
) -> Result<Seed, WatError> {
    let mut at = 1;
    let name = read_id(items, &mut at)?;
    let mut import = outer_import;
    let mut exports = Vec::new();
    for node in &items[at..] {
        if let Sexp::List(part) = node {
            match head(part) {
                Some("import") => {
                    if import.is_some() || part.len() != 3 {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    import = Some((string_bytes(&part[1])?, string_bytes(&part[2])?));
                }
                Some("export") => {
                    if part.len() != 2 {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    exports.push(string_bytes(&part[1])?);
                }
                _ => {}
            }
        }
    }
    Ok(Seed {
        kind,
        name,
        imported: import.is_some(),
        import_module: import.as_ref().map_or_else(Vec::new, |pair| pair.0.clone()),
        import_name: import.map_or_else(Vec::new, |pair| pair.1),
        exports,
        items: items.to_vec(),
        index: 0,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Idx {
    Num(u32),
    Name(String),
}

impl Idx {
    fn parse(node: &Sexp) -> Result<Self, WatError> {
        match node {
            Sexp::Atom(text) => {
                if let Some(name) = text.strip_prefix('$') {
                    // Every bare `$...` atom is validated against the
                    // identifier grammar by the lexer. Anything else arrived
                    // through a quoted identifier, whose whole purpose is
                    // carrying characters the bare grammar cannot spell.
                    // Spec: WebAssembly 3.0 §6.1.1 (Text Format — Names).
                    if name.is_empty() {
                        return Err(WatError::malformed("empty identifier"));
                    }
                    Ok(Self::Name(name.to_string()))
                } else {
                    if !is_numeral(text) {
                        return Err(WatError::malformed("unknown operator"));
                    }
                    parse_u32_text(text).map(Self::Num)
                }
            }
            _ => Err(WatError::malformed("unexpected token")),
        }
    }

    fn resolve(&self, names: &BTreeMap<String, u32>, what: &str) -> Result<u32, WatError> {
        match self {
            Self::Num(index) => Ok(*index),
            Self::Name(name) => names
                .get(name)
                .copied()
                .ok_or_else(|| WatError::invalid(format!("unknown {what}"))),
        }
    }
}

#[derive(Debug, Clone)]
struct FuncDecl {
    type_index: u32,
    locals: Vec<(u32, Vt)>,
    local_names: BTreeMap<String, u32>,
    body: Vec<Sexp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddrType {
    I32,
    I64,
}

#[derive(Debug, Clone)]
struct MemoryDecl {
    addr: AddrType,
    min: u64,
    max: Option<u64>,
    shared: bool,
    pagesize: Option<u32>,
}

#[derive(Debug, Clone)]
struct TableDecl {
    addr: AddrType,
    min: u64,
    max: Option<u64>,
    elem: Vt,
    init: Option<Vec<Sexp>>,
}

#[derive(Debug, Clone)]
struct GlobalDecl {
    mutable: bool,
    vt: Vt,
    init: Vec<Sexp>,
}

#[derive(Debug, Clone)]
struct TagDecl {
    type_index: u32,
}

fn valtype_node(vt: Vt) -> Sexp {
    match vt {
        Vt::I32 => Sexp::Atom("i32".to_string()),
        Vt::I64 => Sexp::Atom("i64".to_string()),
        Vt::F32 => Sexp::Atom("f32".to_string()),
        Vt::F64 => Sexp::Atom("f64".to_string()),
        Vt::V128 => Sexp::Atom("v128".to_string()),
        Vt::I8 => return Sexp::Atom("i8".to_string()),
        Vt::I16 => return Sexp::Atom("i16".to_string()),
        Vt::Ref { nullable, ht } => {
            let heap = match ht {
                Ht::Type(index) => index.to_string(),
                Ht::Abs(code) => match code {
                    -0x10 => "func".to_string(),
                    -0x11 => "extern".to_string(),
                    -0x12 => "any".to_string(),
                    -0x13 => "eq".to_string(),
                    -0x14 => "i31".to_string(),
                    -0x15 => "struct".to_string(),
                    -0x16 => "array".to_string(),
                    -0x0F => "none".to_string(),
                    -0x0E => "noextern".to_string(),
                    -0x18 => "cont".to_string(),
                    -0x0B => "nocont".to_string(),
                    -0x0D => "nofunc".to_string(),
                    -0x17 => "exn".to_string(),
                    -0x0C => "noexn".to_string(),
                    _ => unreachable!("validated abstract heap type"),
                },
            };
            let mut node = vec![Sexp::Atom("ref".to_string())];
            if nullable {
                node.push(Sexp::Atom("null".to_string()));
            }
            node.push(Sexp::Atom(heap));
            Sexp::List(node)
        }
    }
}

/// Field-name resolution map of one subtype: struct types merge their
/// per-field entries, everything else contributes an empty map.
fn struct_field_map(subtype: &SubType) -> BTreeMap<String, u32> {
    match &subtype.composite {
        Composite::Struct { field_names, .. } => {
            let mut merged = BTreeMap::new();
            for entry in field_names {
                for (name, index) in entry {
                    merged.insert(name.clone(), *index);
                }
            }
            merged
        }
        _ => BTreeMap::new(),
    }
}

struct Compiler {
    type_entries: Vec<TypeEntry>,
    explicit_type_count: u32,
    type_names: BTreeMap<String, u32>,
    /// Field-name maps for explicit struct types in type-index order.
    /// Function and array entries contribute empty maps so indices align.
    struct_field_names: Vec<BTreeMap<String, u32>>,
    implicit_func_types: RefCell<Vec<(Vec<Vt>, Vec<Vt>)>>,
    funcs: Vec<Option<FuncDecl>>,
    func_imports: Vec<bool>,
    tables: Vec<Option<TableDecl>>,
    table_imports: Vec<bool>,
    memories: Vec<Option<MemoryDecl>>,
    memory_imports: Vec<bool>,
    globals: Vec<Option<GlobalDecl>>,
    global_imports: Vec<bool>,
    tags: Vec<Option<TagDecl>>,
    tag_imports: Vec<bool>,
    func_names: BTreeMap<String, u32>,
    table_names: BTreeMap<String, u32>,
    memory_names: BTreeMap<String, u32>,
    global_names: BTreeMap<String, u32>,
    tag_names: BTreeMap<String, u32>,
    elem_names: BTreeMap<String, u32>,
    data_names: BTreeMap<String, u32>,
    elems: Vec<Vec<Sexp>>,
    datas: Vec<Vec<Sexp>>,
    exports: Vec<(Vec<u8>, EntKind, Idx)>,
    start: Option<Idx>,
    datacount: Option<u32>,
    uses_data_ops: Cell<bool>,
    imports: Vec<ImportEntry>,
    inline_datas: Vec<(u32, Vec<u8>)>,
    inline_elems: Vec<(u32, Vec<Sexp>)>,
}

impl Compiler {
    fn analyze(fields: &[Sexp]) -> Result<Self, WatError> {
        let (type_names, explicit_type_count) = scan_type_names(fields)?;
        let mut type_entries = Vec::new();
        let mut struct_field_seeds: Vec<BTreeMap<String, u32>> = Vec::new();
        let mut seeds = Vec::new();
        let mut elems = Vec::new();
        let mut datas = Vec::new();
        let mut elem_names = BTreeMap::new();
        let mut data_names = BTreeMap::new();
        let mut exports = Vec::new();
        let mut start = None;
        let mut datacount = None;
        let mut datacount_seen = false;
        let mut seen_type_ids = BTreeSet::new();
        let mut first_definition: Option<&'static str> = None;

        for field in fields {
            let Some(items) = field.as_list() else {
                return Err(WatError::malformed("unexpected token"));
            };
            match head(items) {
                Some("type") => {
                    let mut at = 1;
                    if let Some(id) = read_id(items, &mut at)? {
                        // Duplicate type names are section-local, so they are
                        // diagnosed here in source order rather than by the
                        // forward-reference scan.
                        if !seen_type_ids.insert(id) {
                            return Err(WatError::malformed("duplicate identifier"));
                        }
                    }
                    let subtype = parse_subtype(&items[at..], &type_names)?;
                    struct_field_seeds.push(struct_field_map(&subtype));
                    type_entries.push(TypeEntry::One(subtype));
                }
                Some("rec") => {
                    let mut group = Vec::new();
                    for inner in &items[1..] {
                        let inner_items = inner
                            .as_list()
                            .ok_or_else(|| WatError::malformed("unexpected token"))?;
                        if head(inner_items) != Some("type") {
                            return Err(WatError::malformed("unexpected token"));
                        }
                        let mut at = 1;
                        if let Some(id) = read_id(inner_items, &mut at)? {
                            if !seen_type_ids.insert(id) {
                                return Err(WatError::malformed("duplicate identifier"));
                            }
                        }
                        group.push(parse_subtype(&inner_items[at..], &type_names)?);
                    }
                    // An empty rec group is a no-op in the text format; the
                    // binary format forbids it outright.
                    if !group.is_empty() {
                        for subtype in &group {
                            struct_field_seeds.push(struct_field_map(subtype));
                        }
                        type_entries.push(TypeEntry::Rec(group));
                    }
                }
                Some("func") => {
                    let seed = scan_seed(EntKind::Func, items, None)?;
                    if seed.imported {
                        if let Some(kind) = first_definition {
                            let detail = match kind {
                                "func" => "import after function",
                                "global" => "import after global",
                                "table" => "import after table",
                                "memory" => "import after memory",
                                _ => "import after tag",
                            };
                            return Err(WatError::malformed(detail));
                        }
                    } else if first_definition.is_none() {
                        first_definition = Some("func");
                    }
                    seeds.push(seed);
                }
                Some("table") => {
                    let seed = scan_seed(EntKind::Table, items, None)?;
                    if seed.imported {
                        if let Some(kind) = first_definition {
                            let detail = match kind {
                                "func" => "import after function",
                                "global" => "import after global",
                                "table" => "import after table",
                                "memory" => "import after memory",
                                _ => "import after tag",
                            };
                            return Err(WatError::malformed(detail));
                        }
                    } else if first_definition.is_none() {
                        first_definition = Some("table");
                    }
                    seeds.push(seed);
                }
                Some("memory") => {
                    let seed = scan_seed(EntKind::Memory, items, None)?;
                    if seed.imported {
                        if let Some(kind) = first_definition {
                            let detail = match kind {
                                "func" => "import after function",
                                "global" => "import after global",
                                "table" => "import after table",
                                "memory" => "import after memory",
                                _ => "import after tag",
                            };
                            return Err(WatError::malformed(detail));
                        }
                    } else if first_definition.is_none() {
                        first_definition = Some("memory");
                    }
                    seeds.push(seed);
                }
                Some("global") => {
                    let seed = scan_seed(EntKind::Global, items, None)?;
                    if seed.imported {
                        if let Some(kind) = first_definition {
                            let detail = match kind {
                                "func" => "import after function",
                                "global" => "import after global",
                                "table" => "import after table",
                                "memory" => "import after memory",
                                _ => "import after tag",
                            };
                            return Err(WatError::malformed(detail));
                        }
                    } else if first_definition.is_none() {
                        first_definition = Some("global");
                    }
                    seeds.push(seed);
                }
                Some("tag") => {
                    let seed = scan_seed(EntKind::Tag, items, None)?;
                    if seed.imported {
                        if let Some(kind) = first_definition {
                            let detail = match kind {
                                "func" => "import after function",
                                "global" => "import after global",
                                "table" => "import after table",
                                "memory" => "import after memory",
                                _ => "import after tag",
                            };
                            return Err(WatError::malformed(detail));
                        }
                    } else if first_definition.is_none() {
                        first_definition = Some("tag");
                    }
                    seeds.push(seed);
                }
                Some("import") => {
                    if let Some(kind) = first_definition {
                        let detail = match kind {
                            "func" => "import after function",
                            "global" => "import after global",
                            "table" => "import after table",
                            "memory" => "import after memory",
                            _ => "import after tag",
                        };
                        return Err(WatError::malformed(detail));
                    }
                    if items.len() != 4 {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    let module = string_bytes(&items[1])?;
                    let name = string_bytes(&items[2])?;
                    let Some(desc) = items[3].as_list() else {
                        return Err(WatError::malformed("unexpected token"));
                    };
                    let kind = match head(desc) {
                        Some("func") => EntKind::Func,
                        Some("table") => EntKind::Table,
                        Some("memory") => EntKind::Memory,
                        Some("global") => EntKind::Global,
                        Some("tag") => EntKind::Tag,
                        _ => return Err(WatError::malformed("unexpected token")),
                    };
                    seeds.push(scan_seed(kind, desc, Some((module, name)))?);
                }
                Some("export") => {
                    if items.len() != 3 {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    let name = string_bytes(&items[1])?;
                    let Some(desc) = items[2].as_list() else {
                        return Err(WatError::malformed("unexpected token"));
                    };
                    if desc.len() != 2 {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    let kind = match head(desc) {
                        Some("func") => EntKind::Func,
                        Some("table") => EntKind::Table,
                        Some("memory") => EntKind::Memory,
                        Some("global") => EntKind::Global,
                        Some("tag") => EntKind::Tag,
                        _ => return Err(WatError::malformed("unexpected token")),
                    };
                    exports.push((name, kind, Idx::parse(&desc[1])?));
                }
                Some("elem") => {
                    let mut at = 1;
                    if let Some(id) = read_id(items, &mut at)? {
                        if elem_names
                            .insert(
                                id,
                                u32::try_from(elems.len())
                                    .map_err(|_| WatError::invalid("too many element segments"))?,
                            )
                            .is_some()
                        {
                            return Err(WatError::malformed("duplicate elem segment"));
                        }
                    }
                    elems.push(items.to_vec());
                }
                Some("data") => {
                    let mut at = 1;
                    if let Some(id) = read_id(items, &mut at)? {
                        if data_names
                            .insert(
                                id,
                                u32::try_from(datas.len())
                                    .map_err(|_| WatError::invalid("too many data segments"))?,
                            )
                            .is_some()
                        {
                            return Err(WatError::malformed("duplicate data segment"));
                        }
                    }
                    datas.push(items.to_vec());
                }
                Some("start") => {
                    if start.is_some() {
                        return Err(WatError::malformed("multiple start sections"));
                    }
                    if items.len() != 2 {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    start = Some(Idx::parse(&items[1])?);
                }
                Some("datacount") => {
                    // The binary format has at most one data count section.
                    // A second one is trailing content, matching the decoder's
                    // section-order diagnostic.
                    if datacount_seen {
                        return Err(WatError::malformed("unexpected content after last section"));
                    }
                    datacount_seen = true;
                    if items.len() != 2 {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    datacount = Some(match &items[1] {
                        Sexp::Atom(text) => parse_u32_text(text)?,
                        _ => return Err(WatError::malformed("unexpected token")),
                    });
                }
                Some(_) => return Err(WatError::malformed("unknown operator")),
                None => return Err(WatError::malformed("unexpected token")),
            }
        }

        // Imports are hoisted in each index space while preserving relative order.
        let mut ordered = Vec::new();
        for want_import in [true, false] {
            for seed in seeds.iter().filter(|seed| seed.imported == want_import) {
                ordered.push(seed.clone());
            }
        }

        let mut result = Self {
            type_entries,
            explicit_type_count,
            type_names,
            struct_field_names: struct_field_seeds,
            implicit_func_types: RefCell::new(Vec::new()),
            funcs: Vec::new(),
            func_imports: Vec::new(),
            tables: Vec::new(),
            table_imports: Vec::new(),
            memories: Vec::new(),
            memory_imports: Vec::new(),
            globals: Vec::new(),
            global_imports: Vec::new(),
            tags: Vec::new(),
            tag_imports: Vec::new(),
            func_names: BTreeMap::new(),
            table_names: BTreeMap::new(),
            memory_names: BTreeMap::new(),
            global_names: BTreeMap::new(),
            tag_names: BTreeMap::new(),
            elem_names,
            data_names,
            elems,
            datas,
            exports,
            start,
            datacount,
            uses_data_ops: Cell::new(false),
            imports: Vec::new(),
            inline_datas: Vec::new(),
            inline_elems: Vec::new(),
        };

        for mut seed in ordered {
            let (count, names) = match seed.kind {
                EntKind::Func => (result.funcs.len(), &mut result.func_names),
                EntKind::Table => (result.tables.len(), &mut result.table_names),
                EntKind::Memory => (result.memories.len(), &mut result.memory_names),
                EntKind::Global => (result.globals.len(), &mut result.global_names),
                EntKind::Tag => (result.tags.len(), &mut result.tag_names),
            };
            let index = u32::try_from(count).map_err(|_| WatError::invalid("too many entities"))?;
            seed.index = index;
            if let Some(name) = &seed.name {
                if names.insert(name.clone(), index).is_some() {
                    let what = match seed.kind {
                        EntKind::Func => "duplicate func",
                        EntKind::Table => "duplicate table",
                        EntKind::Memory => "duplicate memory",
                        EntKind::Global => "duplicate global",
                        EntKind::Tag => "duplicate tag",
                    };
                    return Err(WatError::malformed(what));
                }
            }
            for export in seed.exports.clone() {
                result.exports.push((export, seed.kind, Idx::Num(index)));
            }
            match seed.kind {
                EntKind::Func => {
                    result.func_imports.push(seed.imported);
                    result.funcs.push(if seed.imported {
                        None
                    } else {
                        Some(FuncDecl {
                            type_index: 0,
                            locals: Vec::new(),
                            local_names: BTreeMap::new(),
                            body: Vec::new(),
                        })
                    });
                }
                EntKind::Table => {
                    result.table_imports.push(seed.imported);
                    result.tables.push(None);
                }
                EntKind::Memory => {
                    result.memory_imports.push(seed.imported);
                    result.memories.push(None);
                }
                EntKind::Global => {
                    result.global_imports.push(seed.imported);
                    result.globals.push(None);
                }
                EntKind::Tag => {
                    result.tag_imports.push(seed.imported);
                    result.tags.push(None);
                }
            }
            result.parse_entity(seed)?;
        }
        result.finish_function_types()?;
        Ok(result)
    }

    fn func_type_index(
        &self,
        type_use: Option<u32>,
        params: &[Vt],
        results: &[Vt],
    ) -> Result<u32, WatError> {
        if let Some(index) = type_use {
            match self.composite(index) {
                Some(Composite::Func {
                    params: want_params,
                    results: want_results,
                }) => {
                    if (!params.is_empty() || !results.is_empty())
                        && (want_params != params || want_results != results)
                    {
                        return Err(WatError::malformed("inline function type"));
                    }
                }
                Some(_) => return Err(WatError::malformed("inline function type")),
                None if !params.is_empty() || !results.is_empty() => {
                    return Err(WatError::malformed("unknown type"));
                }
                None => {}
            }
            return Ok(index);
        }
        let mut base = 0u32;
        for entry in &self.type_entries {
            let candidates: &[SubType] = match entry {
                TypeEntry::One(one) => std::slice::from_ref(one),
                TypeEntry::Rec(group) => group,
            };
            for (inner, subtype) in candidates.iter().enumerate() {
                if candidates.len() == 1
                    && subtype.supers.is_empty()
                    && matches!(&subtype.composite, Composite::Func { params: p, results: r } if *p == params && *r == results)
                {
                    return Ok(base
                        + u32::try_from(inner)
                            .map_err(|_| WatError::invalid("too many types"))?);
                }
            }
            base = base
                .checked_add(
                    u32::try_from(candidates.len())
                        .map_err(|_| WatError::invalid("too many types"))?,
                )
                .ok_or_else(|| WatError::invalid("too many types"))?;
        }
        {
            let implicit = self.implicit_func_types.borrow();
            for (index, (p, r)) in implicit.iter().enumerate() {
                if p == params && r == results {
                    return Ok(self.explicit_type_count
                        + u32::try_from(index)
                            .map_err(|_| WatError::invalid("too many types"))?);
                }
            }
        }
        let mut implicit = self.implicit_func_types.borrow_mut();
        implicit.push((params.to_vec(), results.to_vec()));
        Ok(self.explicit_type_count
            + u32::try_from(implicit.len() - 1).map_err(|_| WatError::invalid("too many types"))?)
    }

    fn explicit_composite(&self, index: u32) -> Option<&Composite> {
        let mut base = 0u32;
        for entry in &self.type_entries {
            match entry {
                TypeEntry::One(one) => {
                    if base == index {
                        return Some(&one.composite);
                    }
                    base += 1;
                }
                TypeEntry::Rec(group) => {
                    for subtype in group {
                        if base == index {
                            return Some(&subtype.composite);
                        }
                        base += 1;
                    }
                }
            }
        }
        None
    }

    fn parse_entity(&mut self, seed: Seed) -> Result<(), WatError> {
        match seed.kind {
            EntKind::Func => self.parse_func(seed),
            EntKind::Memory => self.parse_memory(seed),
            EntKind::Table => self.parse_table(seed),
            EntKind::Global => self.parse_global(seed),
            EntKind::Tag => self.parse_tag(seed),
        }
    }

    fn strip_prefix<'a>(&self, seed: &Seed, items: &'a [Sexp]) -> Result<&'a [Sexp], WatError> {
        let mut at = 1;
        let _ = read_id(items, &mut at)?;
        while let Some(Sexp::List(part)) = items.get(at) {
            if matches!(head(part), Some("import") | Some("export")) {
                at += 1;
            } else {
                break;
            }
        }
        let _ = seed;
        Ok(&items[at..])
    }

    fn parse_func(&mut self, seed: Seed) -> Result<(), WatError> {
        let rest = self.strip_prefix(&seed, &seed.items)?;
        let mut at = 0;
        let mut type_use = None;
        if let Some(Sexp::List(part)) = rest.get(at) {
            if head(part) == Some("type") {
                if part.len() != 2 {
                    return Err(WatError::malformed("unexpected token"));
                }
                let mut type_at = 1;
                type_use = Some(parse_type_use_index(part, &mut type_at, &self.type_names)?);
                at += 1;
            }
        }
        let type_param_count = type_use
            .and_then(|index| self.explicit_composite(index))
            .and_then(|composite| match composite {
                Composite::Func { params, .. } => Some(params.len()),
                _ => None,
            });
        let mut params = Vec::new();
        let mut results = Vec::new();
        let mut locals = Vec::new();
        let mut local_names = BTreeMap::new();
        let mut phase = 0;
        while let Some(Sexp::List(part)) = rest.get(at) {
            match head(part) {
                Some("param") if phase == 0 => {
                    append_params(part, &self.type_names, &mut params, Some(&mut local_names))?;
                    at += 1;
                }
                Some("result") if phase <= 1 => {
                    phase = 1;
                    for node in &part[1..] {
                        results.push(parse_valtype_node(node, &self.type_names)?);
                    }
                    at += 1;
                }
                Some("local") if !seed.imported => {
                    phase = 2;
                    let mut local_at = 1;
                    let name = read_id(part, &mut local_at)?;
                    let start = type_param_count.unwrap_or(params.len())
                        + locals
                            .iter()
                            .map(|(count, _)| usize::try_from(*count).unwrap_or(usize::MAX))
                            .sum::<usize>();
                    let mut count = 0u32;
                    while local_at < part.len() {
                        let vt = parse_valtype_list(part, &mut local_at, &self.type_names)?;
                        // A binary local entry is one count paired with exactly
                        // one type. Text such as `(local i32 f64)` therefore
                        // becomes two entries; using only the first or last type
                        // would silently mistype every other local.
                        locals.push((1, vt));
                        count = count
                            .checked_add(1)
                            .ok_or_else(|| WatError::invalid("too many locals"))?;
                    }
                    if name.is_some() && count != 1 {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    if let Some(name) = name {
                        if local_names
                            .insert(
                                name,
                                u32::try_from(start)
                                    .map_err(|_| WatError::invalid("too many locals"))?,
                            )
                            .is_some()
                        {
                            return Err(WatError::malformed("duplicate local"));
                        }
                    }
                    at += 1;
                }
                _ => break,
            }
        }
        if let Some(Sexp::List(part)) = rest.get(at)
            && matches!(
                head(part),
                Some("type") | Some("param") | Some("result") | Some("local")
            )
        {
            return Err(WatError::malformed("unexpected token"));
        }
        if seed.imported && at != rest.len() {
            return Err(WatError::malformed("unexpected token"));
        }
        let type_index = self.func_type_index(type_use, &params, &results)?;
        let index =
            usize::try_from(seed.index).map_err(|_| WatError::invalid("too many functions"))?;
        if seed.imported {
            // Imported function shape is encoded in the import section; type_index is enough.
            if let Some(slot) = self.funcs.get_mut(index) {
                *slot = None;
            }
        } else if let Some(slot) = self.funcs.get_mut(index) {
            *slot = Some(FuncDecl {
                type_index,
                locals,
                local_names,
                body: rest[at..].to_vec(),
            });
        }
        if seed.imported {
            self.imports.push(ImportEntry {
                module: seed.import_module.clone(),
                field: seed.import_name.clone(),
                desc: ImportDesc::Func(type_index),
            });
        }
        Ok(())
    }

    fn parse_memory(&mut self, seed: Seed) -> Result<(), WatError> {
        let rest = self.strip_prefix(&seed, &seed.items)?;
        let mut at = 0;
        let addr = if atom(rest, at) == Some("i64") {
            at += 1;
            AddrType::I64
        } else {
            if atom(rest, at) == Some("i32") {
                at += 1;
            }
            AddrType::I32
        };
        let mut inline_pagesize = None;
        let mut data_at = at;
        if let Some(Sexp::List(part)) = rest.get(data_at) {
            if head(part) == Some("pagesize") {
                inline_pagesize = Some(parse_pagesize(part)?);
                data_at += 1;
            }
        }
        if let Some(Sexp::List(part)) = rest.get(data_at) {
            if head(part) == Some("data") {
                let mut bytes = Vec::new();
                for node in &part[1..] {
                    bytes.extend(string_bytes(node)?);
                }
                let len =
                    u64::try_from(bytes.len()).map_err(|_| WatError::invalid("memory size"))?;
                let min = len.div_ceil(u64::from(inline_pagesize.unwrap_or(65_536)));
                let index = usize::try_from(seed.index)
                    .map_err(|_| WatError::invalid("too many memories"))?;
                if let Some(slot) = self.memories.get_mut(index) {
                    *slot = Some(MemoryDecl {
                        addr,
                        min,
                        max: Some(min),
                        shared: false,
                        pagesize: inline_pagesize,
                    });
                }
                self.inline_datas.push((seed.index, bytes));
                if seed.imported {
                    self.imports.push(ImportEntry {
                        module: seed.import_module.clone(),
                        field: seed.import_name.clone(),
                        desc: ImportDesc::Memory(MemoryDecl {
                            addr,
                            min,
                            max: Some(min),
                            shared: false,
                            pagesize: inline_pagesize,
                        }),
                    });
                }
                return Ok(());
            }
        }
        let Some(Sexp::Atom(min_text)) = rest.get(at) else {
            return Err(WatError::malformed("unexpected token"));
        };
        let min = parse_memory_limit_text(min_text)?;
        at += 1;
        let mut max = None;
        if let Some(Sexp::Atom(max_text)) = rest.get(at) {
            if max_text != "shared" {
                max = Some(parse_memory_limit_text(max_text)?);
                at += 1;
            }
        }
        let mut shared = false;
        if atom(rest, at) == Some("shared") {
            shared = true;
            at += 1;
        }
        let mut pagesize = None;
        if let Some(Sexp::List(part)) = rest.get(at) {
            if head(part) == Some("pagesize") {
                pagesize = Some(parse_pagesize(part)?);
                at += 1;
            }
        }
        if at != rest.len() {
            return Err(WatError::malformed("unexpected token"));
        }
        if shared && max.is_none() {
            return Err(WatError::invalid("shared memory must have maximum"));
        }
        // Page bounds and ordering follow upstream diagnostics: ordering is
        // checked before bounds, memory64 memories bind at 2^48 pages.
        if max.is_some_and(|limit| min > limit) {
            return Err(WatError::invalid(
                "size minimum must not be greater than maximum",
            ));
        }
        let size = pagesize.unwrap_or(65_536);
        let shift: u32 = if addr == AddrType::I64 { 64 } else { 32 };
        let space = 1u128 << shift;
        let bound128 = (space / u128::from(size)).min(space - 1);
        let bound = u64::try_from(bound128).unwrap_or(u64::MAX);
        if min > bound || max.is_some_and(|limit| limit > bound) {
            return Err(WatError::invalid("memory size"));
        }
        let index =
            usize::try_from(seed.index).map_err(|_| WatError::invalid("too many memories"))?;
        if let Some(slot) = self.memories.get_mut(index) {
            *slot = Some(MemoryDecl {
                addr,
                min,
                max,
                shared,
                pagesize,
            });
        }
        if seed.imported {
            self.imports.push(ImportEntry {
                module: seed.import_module.clone(),
                field: seed.import_name.clone(),
                desc: ImportDesc::Memory(MemoryDecl {
                    addr,
                    min,
                    max,
                    shared,
                    pagesize,
                }),
            });
        }
        Ok(())
    }

    fn parse_table(&mut self, seed: Seed) -> Result<(), WatError> {
        let rest = self.strip_prefix(&seed, &seed.items)?;
        let mut at = 0;
        let addr = if atom(rest, at) == Some("i64") {
            at += 1;
            AddrType::I64
        } else {
            if atom(rest, at) == Some("i32") {
                at += 1;
            }
            AddrType::I32
        };
        let Some(first) = rest.get(at) else {
            return Err(WatError::malformed("unexpected token"));
        };
        let mut min = 0;
        let mut max = None;
        let mut inline_limits = false;
        if let Sexp::Atom(text) = first {
            if parse_u64_text(text).is_ok() {
                min = parse_u64_text(text)?;
                at += 1;
                if let Some(Sexp::Atom(max_text)) = rest.get(at) {
                    if parse_u64_text(max_text).is_ok() {
                        max = Some(parse_u64_text(max_text)?);
                        at += 1;
                    }
                }
            } else {
                inline_limits = true;
            }
        } else {
            inline_limits = true;
        }
        let elem = parse_valtype_list(rest, &mut at, &self.type_names)?;
        let mut init = None;
        let mut inline_elem = None;
        if at < rest.len() {
            if let Some(Sexp::List(part)) = rest.get(at) {
                if head(part) == Some("elem") {
                    inline_elem = Some(part.clone());
                    at += 1;
                }
            }
            if at < rest.len() {
                if inline_limits {
                    return Err(WatError::malformed("unexpected token"));
                }
                init = Some(rest[at..].to_vec());
            }
        }
        if inline_limits {
            let Some(part) = &inline_elem else {
                return Err(WatError::malformed("unexpected token"));
            };
            let count = u64::try_from(part.len().saturating_sub(1))
                .map_err(|_| WatError::invalid("table size"))?;
            min = count;
            max = Some(count);
        }
        if addr == AddrType::I32 {
            let limit = u64::from(u32::MAX);
            if min > limit || max.is_some_and(|max| max > limit) {
                return Err(WatError::invalid("table size"));
            }
        }
        if max.is_some_and(|max| min > max) {
            return Err(WatError::invalid(
                "size minimum must not be greater than maximum",
            ));
        }
        let index32 = seed.index;
        let index = usize::try_from(index32).map_err(|_| WatError::invalid("too many tables"))?;
        if let Some(part) = &inline_elem {
            let offset_op = if addr == AddrType::I64 {
                "i64.const"
            } else {
                "i32.const"
            };
            let mut synthetic = vec![
                Sexp::Atom("elem".to_string()),
                Sexp::List(vec![
                    Sexp::Atom("table".to_string()),
                    Sexp::Atom(index32.to_string()),
                ]),
                Sexp::List(vec![
                    Sexp::Atom("offset".to_string()),
                    Sexp::List(vec![
                        Sexp::Atom(offset_op.to_string()),
                        Sexp::Atom("0".to_string()),
                    ]),
                ]),
            ];
            let legacy_nullable = matches!(
                elem,
                Vt::Ref {
                    nullable: true,
                    ht: Ht::Abs(-0x10 | -0x11),
                }
            );
            if !legacy_nullable {
                synthetic.push(valtype_node(elem));
            }
            synthetic.extend(part.iter().skip(1).cloned());
            self.inline_elems.push((index32, synthetic));
        }
        let decl = TableDecl {
            addr,
            min,
            max,
            elem,
            init,
        };
        if let Some(slot) = self.tables.get_mut(index) {
            *slot = Some(decl.clone());
        }
        if seed.imported {
            self.imports.push(ImportEntry {
                module: seed.import_module.clone(),
                field: seed.import_name.clone(),
                desc: ImportDesc::Table(decl),
            });
        }
        Ok(())
    }

    fn parse_global(&mut self, seed: Seed) -> Result<(), WatError> {
        let rest = self.strip_prefix(&seed, &seed.items)?;
        let mut at = 0;
        let (mutable, vt) = match rest.get(at) {
            Some(Sexp::List(part)) if head(part) == Some("mut") => {
                if part.len() != 2 {
                    return Err(WatError::malformed("unexpected token"));
                }
                at += 1;
                (true, parse_valtype_node(&part[1], &self.type_names)?)
            }
            Some(node) => {
                let vt = parse_valtype_node(node, &self.type_names)?;
                at += 1;
                (false, vt)
            }
            None => return Err(WatError::malformed("unexpected token")),
        };
        let init = if seed.imported {
            Vec::new()
        } else {
            rest[at..].to_vec()
        };
        if seed.imported && at != rest.len() {
            return Err(WatError::malformed("unexpected token"));
        }
        let index =
            usize::try_from(seed.index).map_err(|_| WatError::invalid("too many globals"))?;
        let decl = GlobalDecl { mutable, vt, init };
        if let Some(slot) = self.globals.get_mut(index) {
            *slot = Some(decl.clone());
        }
        if seed.imported {
            self.imports.push(ImportEntry {
                module: seed.import_module.clone(),
                field: seed.import_name.clone(),
                desc: ImportDesc::Global(decl),
            });
        }
        Ok(())
    }

    fn parse_tag(&mut self, seed: Seed) -> Result<(), WatError> {
        let rest = self.strip_prefix(&seed, &seed.items)?;
        let mut at = 0;
        let mut type_use = None;
        if let Some(Sexp::List(part)) = rest.get(at) {
            if head(part) == Some("type") {
                if part.len() != 2 {
                    return Err(WatError::malformed("unexpected token"));
                }
                let mut type_at = 1;
                type_use = Some(parse_type_use_index(part, &mut type_at, &self.type_names)?);
                at += 1;
            }
        }
        let mut params = Vec::new();
        let mut results = Vec::new();
        for node in &rest[at..] {
            let Some(part) = node.as_list() else {
                return Err(WatError::malformed("unexpected token"));
            };
            match head(part) {
                Some("param") => append_params(part, &self.type_names, &mut params, None)?,
                Some("result") => {
                    for value in &part[1..] {
                        results.push(parse_valtype_node(value, &self.type_names)?);
                    }
                }
                _ => return Err(WatError::malformed("unexpected token")),
            }
        }
        let type_index = self.func_type_index(type_use, &params, &results)?;
        let index = usize::try_from(seed.index).map_err(|_| WatError::invalid("too many tags"))?;
        if let Some(slot) = self.tags.get_mut(index) {
            *slot = Some(TagDecl { type_index });
        }
        if seed.imported {
            self.imports.push(ImportEntry {
                module: seed.import_module.clone(),
                field: seed.import_name.clone(),
                desc: ImportDesc::Tag(type_index),
            });
        }
        Ok(())
    }

    fn finish_function_types(&mut self) -> Result<(), WatError> {
        let total = self.total_types();
        for composite_index in 0..total {
            if self.composite(composite_index).is_none() {
                return Err(WatError::invalid("unknown type"));
            }
        }
        Ok(())
    }

    fn total_types(&self) -> u32 {
        self.explicit_type_count
            + u32::try_from(self.implicit_func_types.borrow().len()).unwrap_or(u32::MAX)
    }

    fn composite(&self, index: u32) -> Option<Composite> {
        if let Some(comp) = self.explicit_composite(index) {
            return Some(comp.clone());
        }
        let implicit = index.checked_sub(self.explicit_type_count)? as usize;
        self.implicit_func_types
            .borrow()
            .get(implicit)
            .map(|(params, results)| Composite::Func {
                params: params.clone(),
                results: results.clone(),
            })
    }

    fn encode(&mut self) -> Result<Vec<u8>, WatError> {
        // Instruction bodies create implicit function types lazily for bare indirect-call
        // type uses and multi-value block types. Encode the code section first so those
        // types exist when the type section is emitted, then append sections in binary order.
        let mut code = Vec::new();
        self.encode_code(&mut code)?;
        let mut out = Vec::new();
        out.extend_from_slice(&[0, 0x61, 0x73, 0x6D, 1, 0, 0, 0]);
        self.encode_types(&mut out)?;
        self.encode_imports(&mut out)?;
        self.encode_funcs(&mut out)?;
        self.encode_tables(&mut out)?;
        self.encode_memories(&mut out)?;
        self.encode_tags(&mut out)?;
        self.encode_globals(&mut out)?;
        self.encode_exports(&mut out)?;
        self.encode_start(&mut out)?;
        self.encode_elems(&mut out)?;
        self.encode_datacount(&mut out)?;
        out.extend_from_slice(&code);
        self.encode_datas(&mut out)?;
        Ok(out)
    }

    fn encode_types(&self, out: &mut Vec<u8>) -> Result<(), WatError> {
        let mut entries = Vec::new();
        for entry in &self.type_entries {
            entries.push(entry.clone());
        }
        for (params, results) in self.implicit_func_types.borrow().iter() {
            entries.push(TypeEntry::One(SubType {
                final_: true,
                supers: Vec::new(),
                composite: Composite::Func {
                    params: params.clone(),
                    results: results.clone(),
                },
            }));
        }
        if entries.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::new();
        uleb(
            &mut payload,
            u32::try_from(entries.len()).map_err(|_| WatError::invalid("too many types"))?,
        );
        for entry in entries {
            match entry {
                TypeEntry::One(subtype) => encode_subtype(&mut payload, &subtype, false),
                TypeEntry::Rec(group) => {
                    payload.push(0x4E);
                    uleb(
                        &mut payload,
                        u32::try_from(group.len())
                            .map_err(|_| WatError::invalid("too many types"))?,
                    );
                    for subtype in &group {
                        encode_subtype(&mut payload, subtype, true);
                    }
                }
            }
        }
        section(out, 1, &payload);
        Ok(())
    }

    fn encode_imports(&self, out: &mut Vec<u8>) -> Result<(), WatError> {
        // The current seed objects were consumed after parsing. Imports are represented directly
        // in the entity vectors; recover their import order and descriptors from a side table.
        // This side table is filled by `scan_imports` during analysis.
        if self.imports.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::new();
        uleb(
            &mut payload,
            u32::try_from(self.imports.len()).map_err(|_| WatError::invalid("too many imports"))?,
        );
        for import in &self.imports {
            name(&mut payload, &import.module);
            name(&mut payload, &import.field);
            match &import.desc {
                ImportDesc::Func(type_index) => {
                    payload.push(0);
                    uleb(&mut payload, *type_index);
                }
                ImportDesc::Table(table) => {
                    payload.push(1);
                    encode_table_type(&mut payload, table);
                }
                ImportDesc::Memory(memory) => {
                    payload.push(2);
                    encode_memory_type(&mut payload, memory);
                }
                ImportDesc::Global(global) => {
                    payload.push(3);
                    encode_global_type(&mut payload, global);
                }
                ImportDesc::Tag(type_index) => {
                    payload.push(4);
                    payload.push(0);
                    uleb(&mut payload, *type_index);
                }
            }
        }
        section(out, 2, &payload);
        Ok(())
    }

    fn encode_funcs(&self, out: &mut Vec<u8>) -> Result<(), WatError> {
        let defined: Vec<u32> = self
            .funcs
            .iter()
            .flatten()
            .map(|func| func.type_index)
            .collect();
        if defined.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::new();
        uleb(
            &mut payload,
            u32::try_from(defined.len()).map_err(|_| WatError::invalid("too many functions"))?,
        );
        for type_index in defined {
            uleb(&mut payload, type_index);
        }
        section(out, 3, &payload);
        Ok(())
    }

    fn encode_tables(&self, out: &mut Vec<u8>) -> Result<(), WatError> {
        let defined: Vec<&TableDecl> = self
            .tables
            .iter()
            .zip(&self.table_imports)
            .filter_map(|(table, imported)| if *imported { None } else { table.as_ref() })
            .collect();
        if defined.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::new();
        uleb(
            &mut payload,
            u32::try_from(defined.len()).map_err(|_| WatError::invalid("too many tables"))?,
        );
        for table in defined {
            if let Some(init) = &table.init {
                payload.push(0x40);
                payload.push(0);
                encode_table_type(&mut payload, table);
                self.encode_const_expr(&mut payload, init)?;
            } else {
                encode_table_type(&mut payload, table);
            }
        }
        section(out, 4, &payload);
        Ok(())
    }

    fn encode_memories(&self, out: &mut Vec<u8>) -> Result<(), WatError> {
        let defined: Vec<&MemoryDecl> = self
            .memories
            .iter()
            .zip(&self.memory_imports)
            .filter_map(|(memory, imported)| if *imported { None } else { memory.as_ref() })
            .collect();
        if defined.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::new();
        uleb(
            &mut payload,
            u32::try_from(defined.len()).map_err(|_| WatError::invalid("too many memories"))?,
        );
        for memory in defined {
            encode_memory_type(&mut payload, memory);
        }
        section(out, 5, &payload);
        Ok(())
    }

    fn encode_tags(&self, out: &mut Vec<u8>) -> Result<(), WatError> {
        let defined: Vec<&TagDecl> = self
            .tags
            .iter()
            .zip(&self.tag_imports)
            .filter_map(|(tag, imported)| if *imported { None } else { tag.as_ref() })
            .collect();
        if defined.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::new();
        uleb(
            &mut payload,
            u32::try_from(defined.len()).map_err(|_| WatError::invalid("too many tags"))?,
        );
        for tag in defined {
            payload.push(0);
            uleb(&mut payload, tag.type_index);
        }
        section(out, 13, &payload);
        Ok(())
    }

    fn encode_globals(&self, out: &mut Vec<u8>) -> Result<(), WatError> {
        let defined: Vec<&GlobalDecl> = self
            .globals
            .iter()
            .zip(&self.global_imports)
            .filter_map(|(global, imported)| if *imported { None } else { global.as_ref() })
            .collect();
        if defined.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::new();
        uleb(
            &mut payload,
            u32::try_from(defined.len()).map_err(|_| WatError::invalid("too many globals"))?,
        );
        for global in defined {
            encode_global_type(&mut payload, global);
            self.encode_const_expr(&mut payload, &global.init)?;
        }
        section(out, 6, &payload);
        Ok(())
    }

    fn encode_exports(&self, out: &mut Vec<u8>) -> Result<(), WatError> {
        if self.exports.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::new();
        uleb(
            &mut payload,
            u32::try_from(self.exports.len()).map_err(|_| WatError::invalid("too many exports"))?,
        );
        let mut seen = BTreeSet::new();
        for (export_name, kind, idx) in &self.exports {
            if !seen.insert(export_name.clone()) {
                return Err(WatError::invalid("duplicate export name"));
            }
            name(&mut payload, export_name);
            payload.push(kind.export_code());
            let names = match kind {
                EntKind::Func => &self.func_names,
                EntKind::Table => &self.table_names,
                EntKind::Memory => &self.memory_names,
                EntKind::Global => &self.global_names,
                EntKind::Tag => &self.tag_names,
            };
            uleb(&mut payload, idx.resolve(names, "export")?);
        }
        section(out, 7, &payload);
        Ok(())
    }

    fn encode_start(&self, out: &mut Vec<u8>) -> Result<(), WatError> {
        if let Some(idx) = &self.start {
            let mut payload = Vec::new();
            uleb(&mut payload, idx.resolve(&self.func_names, "function")?);
            section(out, 8, &payload);
        }
        Ok(())
    }

    fn encode_elems(&self, out: &mut Vec<u8>) -> Result<(), WatError> {
        // Inline table elements are lowered into extra segments appended after explicit ones.
        if self.elems.is_empty() && self.inline_elems.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::new();
        let count = self.elems.len() + self.inline_elems.len();
        uleb(
            &mut payload,
            u32::try_from(count).map_err(|_| WatError::invalid("too many element segments"))?,
        );
        for elem in &self.elems {
            self.encode_elem(&mut payload, elem)?;
        }
        for (_, elem) in &self.inline_elems {
            self.encode_elem(&mut payload, elem)?;
        }
        section(out, 9, &payload);
        Ok(())
    }

    fn encode_datacount(&self, out: &mut Vec<u8>) -> Result<(), WatError> {
        // Spec: WebAssembly 3.0 §5.5.15. The section is optional unless code
        // references data segments; the text format emits it whenever
        // `memory.init` or `data.drop` is present, like the reference encoder.
        let count = self.datacount.or(if self.uses_data_ops.get() {
            u32::try_from(self.datas.len() + self.inline_datas.len()).ok()
        } else {
            None
        });
        if let Some(count) = count {
            let mut payload = Vec::new();
            uleb(&mut payload, count);
            section(out, 12, &payload);
        }
        Ok(())
    }

    fn encode_code(&self, out: &mut Vec<u8>) -> Result<(), WatError> {
        let defined: Vec<&FuncDecl> = self.funcs.iter().flatten().collect();
        if defined.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::new();
        uleb(
            &mut payload,
            u32::try_from(defined.len()).map_err(|_| WatError::invalid("too many functions"))?,
        );
        for func in defined {
            let mut body = Vec::new();
            let locals: Vec<(u32, Vt)> = func
                .locals
                .iter()
                .filter(|(count, _)| *count != 0)
                .cloned()
                .collect();
            uleb(
                &mut body,
                u32::try_from(locals.len()).map_err(|_| WatError::invalid("too many locals"))?,
            );
            for (count, vt) in locals {
                uleb(&mut body, count);
                vt.encode(&mut body);
            }
            self.encode_func_body(&mut body, func)?;
            body.push(0x0B);
            uleb(
                &mut payload,
                u32::try_from(body.len())
                    .map_err(|_| WatError::invalid("function body too large"))?,
            );
            payload.extend(body);
        }
        section(out, 10, &payload);
        Ok(())
    }

    fn encode_datas(&self, out: &mut Vec<u8>) -> Result<(), WatError> {
        // Inline memory data segments are appended in analysis by a rewrite pass; for now explicit
        // segments are encoded here. Inline data is handled by `inline_datas` entries synthesized
        // during memory parsing.
        if self.datas.is_empty() && self.inline_datas.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::new();
        let count = self.datas.len() + self.inline_datas.len();
        uleb(
            &mut payload,
            u32::try_from(count).map_err(|_| WatError::invalid("too many data segments"))?,
        );
        for data in &self.datas {
            self.encode_data(&mut payload, data)?;
        }
        for (memory, bytes) in &self.inline_datas {
            // The active-segment offset constant uses the memory's index
            // type: memory64 memories require `i64.const` offsets.
            let is64 = usize::try_from(*memory)
                .ok()
                .and_then(|index| self.memories.get(index))
                .and_then(|slot| slot.as_ref())
                .is_some_and(|decl| decl.addr == AddrType::I64);
            if *memory == 0 {
                payload.push(0);
            } else {
                // Kind 2 carries an explicit memory index for multi-memory.
                payload.push(2);
                uleb(&mut payload, *memory);
            }
            payload.push(if is64 { 0x42 } else { 0x41 });
            payload.push(0);
            payload.push(0x0B);
            uleb(
                &mut payload,
                u32::try_from(bytes.len())
                    .map_err(|_| WatError::invalid("data segment too large"))?,
            );
            payload.extend(bytes);
        }
        section(out, 11, &payload);
        Ok(())
    }

    fn encode_elem(&self, out: &mut Vec<u8>, items: &[Sexp]) -> Result<(), WatError> {
        // Supports the common upstream forms: passive, active with optional table index, declarative,
        // function-index vectors, and expression vectors. Rare mixed forms remain explicit errors.
        let mut at = 1;
        let _ = read_id(items, &mut at)?;
        let mut mode = 1u8; // passive legacy func indices
        let mut table = None;
        let mut offset = None;
        if atom(items, at) == Some("declare") {
            mode = 7;
            at += 1;
        } else if let Some(Sexp::List(off)) = items.get(at) {
            if !matches!(head(off), Some("table") | Some("offset") | Some("ref")) {
                offset = Some(vec![Sexp::List(off.clone())]);
                at += 1;
                mode = 0;
            } else if head(off) == Some("table") {
                if off.len() != 2 {
                    return Err(WatError::malformed("unexpected token"));
                }
                table = Some(Idx::parse(&off[1])?);
                at += 1;
                if let Some(Sexp::List(expr)) = items.get(at) {
                    if head(expr) == Some("offset") {
                        offset = Some(expr[1..].to_vec());
                    } else {
                        offset = Some(vec![Sexp::List(expr.clone())]);
                    }
                    at += 1;
                }
                mode = 2;
            } else if head(off) == Some("offset") {
                offset = Some(off[1..].to_vec());
                at += 1;
                mode = 0;
            }
        } else if matches!(items.get(at), Some(Sexp::Atom(text)) if text.parse::<u32>().is_ok() || text.starts_with('$'))
        {
            table = Some(Idx::parse(&items[at])?);
            at += 1;
            if let Some(Sexp::List(expr)) = items.get(at) {
                if head(expr) == Some("offset") {
                    offset = Some(expr[1..].to_vec());
                } else {
                    offset = Some(vec![Sexp::List(expr.clone())]);
                }
                at += 1;
            }
            mode = 2;
        }

        if at == items.len() && matches!(mode, 1 | 2 | 7) {
            return Err(WatError::malformed("unexpected token"));
        }
        let mut use_exprs = false;
        let mut elem_type = Vt::Ref {
            nullable: true,
            ht: Ht::Abs(-0x10),
        };
        if let Some(Sexp::Atom(word)) = items.get(at) {
            match word.as_str() {
                "func" => {
                    at += 1;
                }
                "funcref" => {
                    at += 1;
                    use_exprs = true;
                }
                "externref" => {
                    at += 1;
                    use_exprs = true;
                    elem_type = Vt::Ref {
                        nullable: true,
                        ht: Ht::Abs(-0x11),
                    };
                }
                _ if word.starts_with('$') => {}
                _ => {
                    // Any other reference-type atom — `anyref`, `arrayref`,
                    // `structref`, `eqref`, `i31ref`, `exnref`, and the bottom
                    // names — is the element type in expression-item form.
                    if let Ok(Vt::Ref { nullable, ht }) =
                        parse_valtype_node(&Sexp::Atom(word.clone()), &self.type_names)
                    {
                        at += 1;
                        use_exprs = true;
                        elem_type = Vt::Ref { nullable, ht };
                    }
                }
            }
        } else if let Some(Sexp::List(rt)) = items.get(at) {
            if head(rt) == Some("ref") {
                elem_type = parse_valtype_node(&Sexp::List(rt.clone()), &self.type_names)?;
                use_exprs = true;
                at += 1;
            }
        }

        let mut func_indices = Vec::new();
        let mut exprs = Vec::new();
        while at < items.len() {
            match &items[at] {
                Sexp::Atom(_) => {
                    func_indices
                        .push(Idx::parse(&items[at])?.resolve(&self.func_names, "function")?);
                }
                Sexp::List(expr) => {
                    use_exprs = true;
                    if head(expr) == Some("item") {
                        exprs.push(expr[1..].to_vec());
                    } else {
                        exprs.push(vec![Sexp::List(expr.clone())]);
                    }
                }
                Sexp::String(_) => return Err(WatError::malformed("unexpected token")),
            }
            at += 1;
        }

        if !use_exprs {
            match mode {
                0 => {
                    out.push(0);
                    self.encode_const_expr(
                        out,
                        offset
                            .as_deref()
                            .ok_or_else(|| WatError::malformed("unexpected token"))?,
                    )?;
                }
                1 => {
                    out.push(1);
                    out.push(0);
                }
                2 => {
                    out.push(2);
                    uleb(
                        out,
                        table
                            .ok_or_else(|| WatError::malformed("unexpected token"))?
                            .resolve(&self.table_names, "table")?,
                    );
                    self.encode_const_expr(
                        out,
                        offset
                            .as_deref()
                            .ok_or_else(|| WatError::malformed("unexpected token"))?,
                    )?;
                    out.push(0);
                }
                7 => {
                    out.push(3);
                    out.push(0);
                }
                _ => {
                    return Err(WatError::unsupported(
                        "element segment form",
                        "unsupported element segment form",
                    ));
                }
            }
            uleb(
                out,
                u32::try_from(func_indices.len())
                    .map_err(|_| WatError::invalid("too many elements"))?,
            );
            for index in func_indices {
                uleb(out, index);
            }
            return Ok(());
        }

        if exprs.is_empty() && !func_indices.is_empty() {
            exprs = func_indices
                .iter()
                .map(|index| {
                    vec![
                        Sexp::Atom("ref.func".to_string()),
                        Sexp::Atom(index.to_string()),
                    ]
                })
                .collect();
        }
        let active = offset.is_some();
        let explicit_table = table.is_some();
        let kind = match (active, explicit_table, mode == 7, elem_type) {
            (
                false,
                false,
                false,
                Vt::Ref {
                    nullable: true,
                    ht: Ht::Abs(-0x10),
                },
            ) => 5,
            (false, false, false, _) => 5,
            (false, false, true, _) => 7,
            (true, false, false, _) => 6,
            (true, true, false, _) => 6,
            _ => 5,
        };
        out.push(kind);
        match kind {
            4 => self.encode_const_expr(
                out,
                offset
                    .as_deref()
                    .ok_or_else(|| WatError::malformed("unexpected token"))?,
            )?,
            5 | 7 => elem_type.encode(out),
            6 => {
                let table = table.clone().unwrap_or(Idx::Num(0));
                uleb(out, table.resolve(&self.table_names, "table")?);
                self.encode_const_expr(
                    out,
                    offset
                        .as_deref()
                        .ok_or_else(|| WatError::malformed("unexpected token"))?,
                )?;
                elem_type.encode(out);
            }
            _ => {}
        }
        uleb(
            out,
            u32::try_from(exprs.len()).map_err(|_| WatError::invalid("too many elements"))?,
        );
        for expr in exprs {
            self.encode_const_expr(out, &expr)?;
        }
        Ok(())
    }

    fn encode_data(&self, out: &mut Vec<u8>, items: &[Sexp]) -> Result<(), WatError> {
        let mut at = 1;
        let _ = read_id(items, &mut at)?;
        if atom(items, at) == Some("declare") {
            return Err(WatError::malformed("unexpected token"));
        }
        let mut mode = 1u8;
        let mut memory = 0u32;
        let mut offset = None;
        if let Some(Sexp::List(expr)) = items.get(at) {
            if head(expr) == Some("memory") {
                if expr.len() != 2 {
                    return Err(WatError::malformed("unexpected token"));
                }
                memory = Idx::parse(&expr[1])?.resolve(&self.memory_names, "memory")?;
                at += 1;
                if let Some(Sexp::List(off)) = items.get(at) {
                    if head(off) == Some("offset") {
                        offset = Some(off[1..].to_vec());
                    } else {
                        offset = Some(vec![Sexp::List(off.clone())]);
                    }
                    at += 1;
                }
                mode = 2;
            } else if head(expr) == Some("offset") {
                offset = Some(expr[1..].to_vec());
                at += 1;
                mode = 0;
            } else {
                offset = Some(vec![Sexp::List(expr.clone())]);
                at += 1;
                mode = 0;
            }
        } else if matches!(items.get(at), Some(Sexp::Atom(_))) {
            memory = Idx::parse(&items[at])?.resolve(&self.memory_names, "memory")?;
            at += 1;
            if let Some(Sexp::List(off)) = items.get(at) {
                if head(off) == Some("offset") {
                    offset = Some(off[1..].to_vec());
                } else {
                    offset = Some(vec![Sexp::List(off.clone())]);
                }
                at += 1;
            }
            mode = 2;
        }
        let bytes_at = at;
        let mut bytes = Vec::new();
        for node in &items[bytes_at..] {
            bytes.extend(string_bytes(node)?);
        }
        if mode == 0 && self.memories.is_empty() {
            return Err(WatError::invalid("unknown memory"));
        }
        out.push(mode);
        match mode {
            0 => self.encode_const_expr(
                out,
                offset
                    .as_deref()
                    .ok_or_else(|| WatError::malformed("unexpected token"))?,
            )?,
            2 => {
                uleb(out, memory);
                self.encode_const_expr(
                    out,
                    offset
                        .as_deref()
                        .ok_or_else(|| WatError::malformed("unexpected token"))?,
                )?;
            }
            _ => {}
        }
        uleb(
            out,
            u32::try_from(bytes.len()).map_err(|_| WatError::invalid("data segment too large"))?,
        );
        out.extend(bytes);
        Ok(())
    }

    fn encode_const_expr(&self, out: &mut Vec<u8>, expr: &[Sexp]) -> Result<(), WatError> {
        let mut compiler = InstrCompiler {
            module: self,
            func: None,
            out,
            labels: Vec::new(),
        };
        compiler.encode_expr(expr)?;
        compiler.out.push(0x0B);
        Ok(())
    }

    fn encode_func_body(&self, out: &mut Vec<u8>, func: &FuncDecl) -> Result<(), WatError> {
        let mut compiler = InstrCompiler {
            module: self,
            func: Some(func),
            out,
            labels: Vec::new(),
        };
        compiler.encode_seq(&func.body, true)
    }
}

// Import metadata is represented in this small side table because entity vectors deliberately
// hold only type/initialisation information.
#[derive(Debug, Clone)]
struct ImportEntry {
    module: Vec<u8>,
    field: Vec<u8>,
    desc: ImportDesc,
}

#[derive(Debug, Clone)]
enum ImportDesc {
    Func(u32),
    Table(TableDecl),
    Memory(MemoryDecl),
    Global(GlobalDecl),
    Tag(u32),
}

// Additional synthesized state not declared in the struct literal above is attached through a
// second implementation block below. Rust requires fields to be part of the struct, so these are
// declared by extending the struct in the source during editing; this comment is intentionally
// explanatory rather than executable.

fn encode_subtype(out: &mut Vec<u8>, subtype: &SubType, in_rec: bool) {
    let simple_func = subtype.final_
        && subtype.supers.is_empty()
        && matches!(subtype.composite, Composite::Func { .. })
        && !in_rec;
    if !simple_func {
        out.push(if subtype.final_ { 0x4F } else { 0x50 });
        uleb(out, u32::try_from(subtype.supers.len()).unwrap_or(u32::MAX));
        for supertype in &subtype.supers {
            uleb(out, *supertype);
        }
    }
    match &subtype.composite {
        Composite::Func { params, results } => {
            out.push(0x60);
            uleb(out, u32::try_from(params.len()).unwrap_or(u32::MAX));
            for vt in params {
                vt.encode(out);
            }
            uleb(out, u32::try_from(results.len()).unwrap_or(u32::MAX));
            for vt in results {
                vt.encode(out);
            }
        }
        Composite::Struct { fields, .. } => {
            out.push(0x5F);
            uleb(out, u32::try_from(fields.len()).unwrap_or(u32::MAX));
            for (mutable, vt) in fields {
                vt.encode(out);
                out.push(u8::from(*mutable));
            }
        }
        Composite::Array { mutable, elem } => {
            out.push(0x5E);
            elem.encode(out);
            out.push(u8::from(*mutable));
        }
        Composite::Cont { func_type } => {
            out.push(0x5D);
            sleb(out, i64::from(*func_type));
        }
    }
}

/// Parse a `(pagesize N)` memory attribute. The size must be a nonzero
/// power of two in the text format; validity against the implemented set
/// is the engine's validation concern.
fn parse_pagesize(part: &[Sexp]) -> Result<u32, WatError> {
    if part.len() != 2 {
        return Err(WatError::malformed("unexpected token"));
    }
    let text = part
        .get(1)
        .and_then(Sexp::as_atom)
        .ok_or_else(|| WatError::malformed("unexpected token"))?;
    let value = parse_u64_text(text)?;
    let value =
        u32::try_from(value).map_err(|_| WatError::malformed("invalid custom page size"))?;
    if value == 0 || !value.is_power_of_two() {
        return Err(WatError::malformed("invalid custom page size"));
    }
    Ok(value)
}

fn encode_memory_type(out: &mut Vec<u8>, memory: &MemoryDecl) {
    let mut flags = if memory.max.is_some() { 1u8 } else { 0u8 };
    if memory.addr == AddrType::I64 {
        flags |= 4;
    }
    if memory.shared {
        flags |= 2;
    }
    if memory.pagesize.is_some() {
        flags |= 8;
    }
    out.push(flags);
    uleb64(out, memory.min);
    if let Some(max) = memory.max {
        uleb64(out, max);
    }
    if let Some(pagesize) = memory.pagesize {
        uleb(out, pagesize.trailing_zeros());
    }
}

fn encode_table_type(out: &mut Vec<u8>, table: &TableDecl) {
    table.elem.encode(out);
    let mut flags = if table.max.is_some() { 1u8 } else { 0u8 };
    if table.addr == AddrType::I64 {
        flags |= 4;
    }
    out.push(flags);
    uleb64(out, table.min);
    if let Some(max) = table.max {
        uleb64(out, max);
    }
}

fn encode_global_type(out: &mut Vec<u8>, global: &GlobalDecl) {
    global.vt.encode(out);
    out.push(u8::from(global.mutable));
}

fn section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    uleb(out, u32::try_from(payload.len()).unwrap_or(u32::MAX));
    out.extend_from_slice(payload);
}

/// Binary heap types are signed LEB `s33` values: indexed types positive,
/// abstract types negative.
fn sleb_heap(out: &mut Vec<u8>, ht: Ht) {
    match ht {
        Ht::Type(index) => sleb(out, i64::from(index)),
        Ht::Abs(code) => sleb(out, i64::from(code)),
    }
}

fn uleb(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn uleb64(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn sleb(out: &mut Vec<u8>, mut value: i64) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        let done = (value == 0 && byte & 0x40 == 0) || (value == -1 && byte & 0x40 != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}

fn name(out: &mut Vec<u8>, bytes: &[u8]) {
    uleb(out, u32::try_from(bytes.len()).unwrap_or(u32::MAX));
    out.extend_from_slice(bytes);
}

struct InstrCompiler<'a, 'b> {
    module: &'a Compiler,
    func: Option<&'a FuncDecl>,
    out: &'b mut Vec<u8>,
    labels: Vec<Option<String>>,
}

impl InstrCompiler<'_, '_> {
    fn encode_expr(&mut self, expr: &[Sexp]) -> Result<(), WatError> {
        self.encode_seq(expr, false)
    }

    fn encode_seq(&mut self, seq: &[Sexp], top: bool) -> Result<(), WatError> {
        let mut at = 0;
        while at < seq.len() {
            self.encode_one(seq, &mut at)?;
        }
        let _ = top;
        Ok(())
    }

    fn encode_one(&mut self, seq: &[Sexp], at: &mut usize) -> Result<(), WatError> {
        match seq.get(*at) {
            Some(Sexp::Atom(name)) if name == "try_table" => {
                *at += 1;
                let label = read_id(seq, at)?;
                let (block_type, consumed) = self.parse_block_type(&seq[*at..])?;
                *at += consumed;
                self.out.push(0x1F);
                self.encode_block_type(block_type);
                self.labels.push(label.clone());
                let mut catches = Vec::new();
                let mut count = 0u32;
                while let Some(Sexp::List(part)) = seq.get(*at) {
                    let mut clause = Vec::new();
                    if !self.encode_catch_clause(part, &mut clause)? {
                        break;
                    }
                    count += 1;
                    catches.extend_from_slice(&clause);
                    *at += 1;
                }
                uleb(self.out, count);
                self.out.extend_from_slice(&catches);
                if self.encode_structured_body(seq, at, false, label.as_deref())? {
                    return Err(WatError::malformed("unexpected token"));
                }
                self.out.push(0x0B);
                let _ = self.labels.pop();
                Ok(())
            }
            Some(Sexp::Atom(name)) if name == "block" || name == "loop" || name == "if" => {
                let is_if = name == "if";
                let opcode = match name.as_str() {
                    "block" => 0x02,
                    "loop" => 0x03,
                    _ => 0x04,
                };
                *at += 1;
                let label = read_id(seq, at)?;
                let (block_type, consumed) = self.parse_block_type(&seq[*at..])?;
                *at += consumed;
                self.out.push(opcode);
                self.encode_block_type(block_type);
                self.labels.push(label.clone());
                let saw_else = self.encode_structured_body(seq, at, is_if, label.as_deref())?;
                if saw_else {
                    self.out.push(0x05);
                    let trailing_else =
                        self.encode_structured_body(seq, at, false, label.as_deref())?;
                    if trailing_else {
                        return Err(WatError::malformed("unexpected token"));
                    }
                }
                self.out.push(0x0B);
                let _ = self.labels.pop();
                Ok(())
            }
            Some(Sexp::Atom(name)) if name == "else" || name == "end" => {
                Err(WatError::malformed("unexpected token"))
            }
            Some(Sexp::Atom(name)) if name.as_str() == "select" => {
                let opname = name.clone();
                let mut end = *at + 1;
                while let Some(Sexp::List(part)) = seq.get(end) {
                    if head(part) != Some("result") {
                        break;
                    }
                    end += 1;
                }
                self.encode_plain(&opname, &seq[*at + 1..end], false)?;
                *at = end;
                Ok(())
            }
            Some(Sexp::Atom(name))
                if matches!(name.as_str(), "call_indirect" | "return_call_indirect") =>
            {
                let opname = name.clone();
                let mut end = *at + 1;
                if matches!(seq.get(end), Some(Sexp::Atom(atom)) if is_index_atom(atom)) {
                    end += 1;
                }
                while let Some(Sexp::List(part)) = seq.get(end) {
                    if !matches!(head(part), Some("type") | Some("param") | Some("result")) {
                        break;
                    }
                    end += 1;
                }
                self.encode_plain(&opname, &seq[*at + 1..end], false)?;
                *at = end;
                Ok(())
            }
            Some(Sexp::Atom(name)) => {
                let immediate_count = flat_immediate_count(name, seq, *at + 1);
                let end = (*at + 1 + immediate_count).min(seq.len());
                self.encode_plain(name, &seq[*at + 1..end], false)?;
                *at = end;
                Ok(())
            }
            Some(Sexp::List(items)) => {
                *at += 1;
                self.encode_folded(items)
            }
            Some(Sexp::String(_)) | None => Err(WatError::malformed("unexpected token")),
        }
    }

    /// Encode a linear structured-instruction body through its delimiter. The delimiter atom is
    /// consumed here; the binary `end` opcode is emitted by the caller after optional else handling.
    fn encode_structured_body(
        &mut self,
        seq: &[Sexp],
        at: &mut usize,
        allow_else: bool,
        block_label: Option<&str>,
    ) -> Result<bool, WatError> {
        loop {
            match seq.get(*at) {
                Some(Sexp::Atom(atom)) if atom == "end" => {
                    *at += 1;
                    if let Some(end_label) = read_id(seq, at)? {
                        if Some(end_label.as_str()) != block_label {
                            return Err(WatError::malformed("mismatching label"));
                        }
                    }
                    return Ok(false);
                }
                Some(Sexp::Atom(atom)) if atom == "else" && allow_else => {
                    *at += 1;
                    if let Some(else_label) = read_id(seq, at)? {
                        if Some(else_label.as_str()) != block_label {
                            return Err(WatError::malformed("mismatching label"));
                        }
                    }
                    return Ok(true);
                }
                Some(Sexp::Atom(atom)) if atom == "else" => {
                    return Err(WatError::malformed("unexpected token"));
                }
                Some(_) => self.encode_one(seq, at)?,
                None => return Err(WatError::malformed("unexpected end")),
            }
        }
    }

    fn encode_folded(&mut self, items: &[Sexp]) -> Result<(), WatError> {
        let Some(name) = head(items) else {
            return Err(WatError::malformed("unexpected token"));
        };
        match name {
            "try_table" => {
                let mut at = 1;
                let label = read_id(items, &mut at)?;
                let (bt, consumed) = self.parse_block_type(&items[at..])?;
                at += consumed;
                self.out.push(0x1F);
                self.encode_block_type(bt);
                let mut catches = Vec::new();
                let mut count = 0u32;
                while let Some(Sexp::List(part)) = items.get(at) {
                    let mut clause = Vec::new();
                    if !self.encode_catch_clause(part, &mut clause)? {
                        break;
                    }
                    count += 1;
                    catches.extend_from_slice(&clause);
                    at += 1;
                }
                uleb(self.out, count);
                self.out.extend_from_slice(&catches);
                self.labels.push(label);
                self.encode_seq(&items[at..], false)?;
                self.out.push(0x0B);
                let _ = self.labels.pop();
            }
            "block" | "loop" => {
                let mut at = 1;
                let label = read_id(items, &mut at)?;
                let (bt, consumed) = self.parse_block_type(&items[at..])?;
                at += consumed;
                self.out.push(if name == "block" { 0x02 } else { 0x03 });
                self.encode_block_type(bt);
                self.labels.push(label);
                self.encode_seq(&items[at..], false)?;
                self.out.push(0x0B);
                let _ = self.labels.pop();
            }
            "if" => {
                let mut at = 1;
                let label = read_id(items, &mut at)?;
                let (bt, consumed) = self.parse_block_type(&items[at..])?;
                at += consumed;
                let mut condition = Vec::new();
                let mut then_part = Vec::new();
                let mut else_part = Vec::new();
                let mut saw_then = false;
                let mut saw_else = false;
                for node in &items[at..] {
                    if let Sexp::List(part) = node {
                        if head(part) == Some("then") {
                            if saw_then || saw_else {
                                return Err(WatError::malformed("unexpected token"));
                            }
                            saw_then = true;
                            then_part.extend_from_slice(&part[1..]);
                            continue;
                        }
                        if head(part) == Some("else") {
                            if saw_else {
                                return Err(WatError::malformed("unexpected token"));
                            }
                            saw_else = true;
                            else_part.extend_from_slice(&part[1..]);
                            continue;
                        }
                    }
                    if !saw_then && else_part.is_empty() {
                        if !matches!(node, Sexp::List(_)) {
                            return Err(WatError::malformed("unexpected token"));
                        }
                        condition.push(node.clone());
                    } else if !else_part.is_empty() {
                        else_part.push(node.clone());
                    } else {
                        then_part.push(node.clone());
                    }
                }
                // Folded if places its condition operands before the opcode.
                self.encode_seq(&condition, false)?;
                self.out.push(0x04);
                self.encode_block_type(bt);
                self.labels.push(label);
                if then_part.is_empty() && saw_then {
                    self.encode_seq(&[], false)?;
                } else {
                    self.encode_seq(&then_part, false)?;
                }
                if !else_part.is_empty() {
                    self.out.push(0x05);
                    self.encode_seq(&else_part, false)?;
                }
                self.out.push(0x0B);
                let _ = self.labels.pop();
            }
            "then" | "else" | "end" | "type" | "param" | "result" | "local" => {
                return Err(WatError::malformed("unexpected token"));
            }
            _ => {
                // Folded plain instruction: operands are nested suffixes and precede the opcode.
                let mut immediates = Vec::new();
                let mut operands = Vec::new();
                for node in &items[1..] {
                    match node {
                        Sexp::Atom(_) | Sexp::String(_) => immediates.push(node.clone()),
                        Sexp::List(part)
                            if (matches!(name, "call_indirect" | "return_call_indirect")
                                && matches!(
                                    head(part),
                                    Some("type") | Some("param") | Some("result")
                                ))
                                || (name == "select" && head(part) == Some("result"))
                                || (matches!(name, "ref.test" | "ref.cast")
                                    && head(part) == Some("ref"))
                                || (matches!(
                                    name,
                                    "resume" | "resume_throw" | "resume_throw_ref"
                                ) && head(part) == Some("on"))
                                || (name.starts_with("br_on_cast")
                                    && head(part) == Some("ref")) =>
                        {
                            immediates.push(node.clone());
                        }
                        Sexp::List(part) => operands.push(Sexp::List(part.clone())),
                    }
                }
                // For instructions with numeric immediates, atoms are immediates. Otherwise atoms
                // such as alignment annotations are parsed by the opcode-specific encoder.
                self.encode_seq(&operands, false)?;
                self.encode_plain(name, &immediates, true)?;
            }
        }
        Ok(())
    }

    /// Encode one parenthesized `try_table` catch clause. Returns `false` when the list is
    /// not a catch clause at all; malformed catch clauses are hard errors.
    /// Spec: WebAssembly 3.0 §6.4.10 (Text Format — Exception Handling).
    fn encode_catch_clause(&mut self, part: &[Sexp], out: &mut Vec<u8>) -> Result<bool, WatError> {
        let Some(kind) = head(part) else {
            return Ok(false);
        };
        let opcode = match kind {
            "catch" => 0x00u8,
            "catch_ref" => 0x01,
            "catch_all" => 0x02,
            "catch_all_ref" => 0x03,
            _ => return Ok(false),
        };
        out.push(opcode);
        let mut at = 1;
        if matches!(kind, "catch" | "catch_ref") {
            let tag = self.resolve_index(part.get(at), &self.module.tag_names, "tag")?;
            uleb(out, tag);
            at += 1;
        }
        let label = self.resolve_label(part.get(at))?;
        uleb(out, label);
        at += 1;
        if at != part.len() {
            return Err(WatError::malformed("unexpected token"));
        }
        Ok(true)
    }

    fn parse_block_type(&self, items: &[Sexp]) -> Result<(BlockType, usize), WatError> {
        let mut params = Vec::new();
        let mut results = Vec::new();
        let mut consumed = 0;
        let mut explicit_type = None;
        if let Some(Sexp::List(type_part)) = items.first() {
            if head(type_part) == Some("type") {
                if type_part.len() != 2 {
                    return Err(WatError::malformed("unexpected token"));
                }
                let mut at = 1;
                explicit_type = Some(parse_type_use_index(
                    type_part,
                    &mut at,
                    &self.module.type_names,
                )?);
                consumed = 1;
            }
        }
        let mut seen_result = false;
        for node in &items[consumed..] {
            let Sexp::List(part) = node else { break };
            match head(part) {
                Some("type") => return Err(WatError::malformed("unexpected token")),
                Some("param") => {
                    if seen_result
                        || part[1..]
                            .iter()
                            .any(|node| matches!(node, Sexp::Atom(atom) if atom.starts_with('$')))
                    {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    append_params(part, &self.module.type_names, &mut params, None)?;
                }
                Some("result") => {
                    seen_result = true;
                    for value in &part[1..] {
                        results.push(parse_valtype_node(value, &self.module.type_names)?);
                    }
                }
                _ => break,
            }
            consumed += 1;
        }
        if let Some(index) = explicit_type {
            if !params.is_empty() || !results.is_empty() {
                if let Some(Composite::Func {
                    params: want_params,
                    results: want_results,
                }) = self.module.composite(index)
                {
                    if want_params != params || want_results != results {
                        return Err(WatError::malformed("inline function type"));
                    }
                }
            }
            return Ok((BlockType::Type(index), consumed));
        }
        if params.is_empty() && results.is_empty() {
            return Ok((BlockType::Empty, consumed));
        }
        if params.is_empty() && results.len() == 1 {
            return Ok((BlockType::Value(results[0]), consumed));
        }
        let sig = (params, results);
        let index = self.module.func_type_index(None, &sig.0, &sig.1)?;
        Ok((BlockType::Type(index), consumed))
    }

    fn encode_block_type(&mut self, bt: BlockType) {
        match bt {
            BlockType::Empty => self.out.push(0x40),
            BlockType::Value(vt) => vt.encode(self.out),
            BlockType::Type(index) => sleb(self.out, i64::from(index)),
        }
    }

    fn resolve_local(&self, node: &Sexp) -> Result<u32, WatError> {
        let idx = Idx::parse(node)?;
        match (&idx, self.func) {
            (Idx::Name(name), Some(func)) => func
                .local_names
                .get(name)
                .copied()
                .ok_or_else(|| WatError::invalid("unknown local")),
            (Idx::Name(_), None) => Err(WatError::invalid("unknown local")),
            (Idx::Num(index), Some(func)) => {
                let params = match self.module.composite(func.type_index) {
                    Some(Composite::Func { params, .. }) => params.len(),
                    _ => 0,
                };
                let locals = func.locals.iter().fold(0usize, |count, (repeat, _)| {
                    count.saturating_add(usize::try_from(*repeat).unwrap_or(usize::MAX))
                });
                if usize::try_from(*index).unwrap_or(usize::MAX) < params.saturating_add(locals) {
                    Ok(*index)
                } else {
                    Err(WatError::invalid(format!("unknown local {index}")))
                }
            }
            (Idx::Num(index), None) => Ok(*index),
        }
    }

    fn encode_plain(&mut self, name: &str, args: &[Sexp], folded: bool) -> Result<(), WatError> {
        let _ = folded;
        macro_rules! op {
            ($byte:expr) => {{
                self.out.push($byte);
                return Ok(());
            }};
        }
        match name {
            "unreachable" => op!(0x00),
            "nop" => op!(0x01),
            "else" => op!(0x05),
            "end" => op!(0x0B),
            "return" => op!(0x0F),
            "drop" => op!(0x1A),
            "select" => {
                if args.is_empty() {
                    self.out.push(0x1B);
                    return Ok(());
                }
                let mut types = Vec::new();
                for arg in args {
                    if let Sexp::List(part) = arg {
                        if head(part) == Some("result") {
                            for value in &part[1..] {
                                types.push(parse_valtype_node(value, &self.module.type_names)?);
                            }
                        }
                    }
                }
                self.out.push(0x1C);
                uleb(
                    self.out,
                    u32::try_from(types.len()).map_err(|_| WatError::invalid("too many types"))?,
                );
                for vt in types {
                    vt.encode(self.out);
                }
                return Ok(());
            }
            "memory.size" => {
                self.out.push(0x3F);
                self.memarg_index(args)?;
                return Ok(());
            }
            "memory.grow" => {
                self.out.push(0x40);
                self.memarg_index(args)?;
                return Ok(());
            }
            "ref.is_null" => op!(0xD1),
            "ref.eq" => op!(0xD3),
            "ref.as_non_null" => op!(0xD4),
            "throw_ref" => op!(0x0A),
            _ => {}
        }

        if let Some(subopcode) = fixed_simd_opcode(name) {
            return self.encode_simd(name, args, subopcode);
        }
        if let Some(subopcode) = relaxed_simd_opcode(name) {
            return self.encode_simd(name, args, subopcode);
        }
        if let Some(opcode) = plain_opcode(name) {
            self.out.push(opcode);
            return Ok(());
        }
        if let Some(sub) = match name {
            "i64.add128" => Some(0x13),
            "i64.sub128" => Some(0x14),
            "i64.mul_wide_s" => Some(0x15),
            "i64.mul_wide_u" => Some(0x16),
            _ => None,
        } {
            self.out.push(0xFC);
            uleb(self.out, sub);
            return Ok(());
        }
        if name == "atomic.fence" {
            self.out.push(0xFE);
            uleb(self.out, 0x03);
            self.out.push(0x00);
            return Ok(());
        }
        if let Some((sub, memkind)) = atomic_opcode(name) {
            self.out.push(0xFE);
            uleb(self.out, sub);
            self.encode_memory_immediate(args, memkind)?;
            return Ok(());
        }
        if let Some((opcode, memkind)) = memory_opcode(name) {
            self.out.push(opcode);
            self.encode_memory_immediate(args, memkind)?;
            return Ok(());
        }
        match name {
            "br" | "br_if" => {
                self.out.push(if name == "br" { 0x0C } else { 0x0D });
                uleb(self.out, self.resolve_label(args.first())?);
                Ok(())
            }
            "br_table" => {
                self.out.push(0x0E);
                let mut labels = Vec::new();
                for arg in args {
                    labels.push(self.resolve_label(Some(arg))?);
                }
                let default = labels
                    .pop()
                    .ok_or_else(|| WatError::malformed("unexpected token"))?;
                uleb(
                    self.out,
                    u32::try_from(labels.len())
                        .map_err(|_| WatError::invalid("too many labels"))?,
                );
                for label in labels {
                    uleb(self.out, label);
                }
                uleb(self.out, default);
                Ok(())
            }
            "call" => {
                self.out.push(0x10);
                uleb(
                    self.out,
                    self.resolve_index(args.first(), &self.module.func_names, "function")?,
                );
                Ok(())
            }
            "call_indirect" => {
                self.out.push(0x11);
                let (type_index, table_index) = self.parse_indirect_typeuse(args)?;
                uleb(self.out, type_index);
                uleb(self.out, table_index);
                Ok(())
            }

            "return_call" => {
                self.out.push(0x12);
                uleb(
                    self.out,
                    self.resolve_index(args.first(), &self.module.func_names, "function")?,
                );
                Ok(())
            }
            "return_call_indirect" => {
                self.out.push(0x13);
                let (type_index, table_index) = self.parse_indirect_typeuse(args)?;
                uleb(self.out, type_index);
                uleb(self.out, table_index);
                Ok(())
            }

            "call_ref" | "return_call_ref" => {
                self.out.push(if name == "call_ref" { 0x14 } else { 0x15 });
                let type_index = args.first().map_or(Ok(0), |node| {
                    Idx::parse(node)?.resolve(&self.module.type_names, "type")
                })?;
                uleb(self.out, type_index);
                Ok(())
            }
            "throw" => {
                self.out.push(0x08);
                uleb(
                    self.out,
                    self.resolve_index(args.first(), &self.module.tag_names, "tag")?,
                );
                Ok(())
            }
            "cont.new" => {
                self.out.push(0xE0);
                uleb(
                    self.out,
                    self.resolve_index(args.first(), &self.module.type_names, "type")?,
                );
                Ok(())
            }
            "cont.bind" => {
                self.out.push(0xE1);
                uleb(
                    self.out,
                    self.resolve_index(args.first(), &self.module.type_names, "type")?,
                );
                uleb(
                    self.out,
                    self.resolve_index(args.get(1), &self.module.type_names, "type")?,
                );
                Ok(())
            }
            "suspend" => {
                self.out.push(0xE2);
                uleb(
                    self.out,
                    self.resolve_index(args.first(), &self.module.tag_names, "tag")?,
                );
                Ok(())
            }
            "resume" | "resume_throw" | "resume_throw_ref" => {
                self.out.push(match name {
                    "resume" => 0xE3,
                    "resume_throw" => 0xE4,
                    _ => 0xE5,
                });
                uleb(
                    self.out,
                    self.resolve_index(args.first(), &self.module.type_names, "type")?,
                );
                let mut at = 1;
                if name == "resume_throw" {
                    uleb(
                        self.out,
                        self.resolve_index(args.get(1), &self.module.tag_names, "tag")?,
                    );
                    at = 2;
                }
                let handlers: Vec<&Sexp> = args[at.min(args.len())..]
                    .iter()
                    .filter(|node| {
                        node.as_list()
                            .is_some_and(|inner| head(inner) == Some("on"))
                    })
                    .collect();
                uleb(self.out, u32::try_from(handlers.len()).unwrap_or(u32::MAX));
                for handler in handlers {
                    let inner = handler.as_list().unwrap_or(&[]);
                    let tag = self.resolve_index(inner.get(1), &self.module.tag_names, "tag")?;
                    if inner.get(2).and_then(Sexp::as_atom) == Some("switch") {
                        self.out.push(0x01);
                        uleb(self.out, tag);
                    } else {
                        self.out.push(0x00);
                        uleb(self.out, tag);
                        uleb(self.out, self.resolve_label(inner.get(2))?);
                    }
                }
                Ok(())
            }
            "switch" => {
                self.out.push(0xE6);
                uleb(
                    self.out,
                    self.resolve_index(args.first(), &self.module.type_names, "type")?,
                );
                uleb(
                    self.out,
                    self.resolve_index(args.get(1), &self.module.tag_names, "tag")?,
                );
                Ok(())
            }
            "local.get" | "local.set" | "local.tee" => {
                self.out.push(match name {
                    "local.get" => 0x20,
                    "local.set" => 0x21,
                    _ => 0x22,
                });
                uleb(
                    self.out,
                    self.resolve_local(
                        args.first()
                            .ok_or_else(|| WatError::malformed("unexpected token"))?,
                    )?,
                );
                Ok(())
            }
            "global.get" | "global.set" => {
                self.out
                    .push(if name == "global.get" { 0x23 } else { 0x24 });
                uleb(
                    self.out,
                    self.resolve_index(args.first(), &self.module.global_names, "global")?,
                );
                Ok(())
            }
            "table.get" | "table.set" => {
                self.out.push(if name == "table.get" { 0x25 } else { 0x26 });
                uleb(
                    self.out,
                    match args.first() {
                        Some(node) => {
                            Idx::parse(node)?.resolve(&self.module.table_names, "table")?
                        }
                        None => 0,
                    },
                );
                Ok(())
            }
            "i32.const" => {
                self.out.push(0x41);
                sleb(self.out, i64::from(parse_i32_arg(args)?));
                Ok(())
            }
            "i64.const" => {
                self.out.push(0x42);
                sleb(self.out, parse_i64_arg(args)?);
                Ok(())
            }
            "f32.const" => {
                self.out.push(0x43);
                self.out.extend(parse_f32_arg(args)?.to_le_bytes());
                Ok(())
            }
            "f64.const" => {
                self.out.push(0x44);
                self.out.extend(parse_f64_arg(args)?.to_le_bytes());
                Ok(())
            }
            "ref.null" => {
                self.out.push(0xD0);
                let ht = if let Some(arg) = args.first() {
                    let mut at = 0;
                    parse_heap_type(std::slice::from_ref(arg), &mut at, &self.module.type_names)?
                } else {
                    Ht::Abs(-0x10)
                };
                match ht {
                    Ht::Abs(code) => sleb(self.out, i64::from(code)),
                    Ht::Type(index) => sleb(self.out, i64::from(index)),
                }
                Ok(())
            }
            "ref.func" => {
                self.out.push(0xD2);
                uleb(
                    self.out,
                    self.resolve_index(args.first(), &self.module.func_names, "function")?,
                );
                Ok(())
            }
            "br_on_null" | "br_on_non_null" => {
                self.out
                    .push(if name == "br_on_null" { 0xD5 } else { 0xD6 });
                uleb(self.out, self.resolve_label(args.first())?);
                Ok(())
            }
            "i32.trunc_sat_f32_s"
            | "i32.trunc_sat_f32_u"
            | "i32.trunc_sat_f64_s"
            | "i32.trunc_sat_f64_u"
            | "i64.trunc_sat_f32_s"
            | "i64.trunc_sat_f32_u"
            | "i64.trunc_sat_f64_s"
            | "i64.trunc_sat_f64_u" => {
                self.out.push(0xFC);
                self.out.push(match name {
                    "i32.trunc_sat_f32_s" => 0,
                    "i32.trunc_sat_f32_u" => 1,
                    "i32.trunc_sat_f64_s" => 2,
                    "i32.trunc_sat_f64_u" => 3,
                    "i64.trunc_sat_f32_s" => 4,
                    "i64.trunc_sat_f32_u" => 5,
                    "i64.trunc_sat_f64_s" => 6,
                    _ => 7,
                });
                Ok(())
            }
            "memory.init" => {
                self.module.uses_data_ops.set(true);
                self.out.push(0xFC);
                uleb(self.out, 8);
                // Text form is `(memory.init memidx? dataidx ...)`; the binary
                // encodes the data index before the memory index.
                let (data_arg, mem_args) = if args.len() >= 2 {
                    (args.get(1), &args[..1])
                } else {
                    (args.first(), &args[1..])
                };
                uleb(
                    self.out,
                    self.resolve_index(data_arg, &self.module.data_names, "data segment")?,
                );
                self.memarg_index(mem_args)?;
                Ok(())
            }
            "data.drop" => {
                self.module.uses_data_ops.set(true);
                self.out.push(0xFC);
                uleb(self.out, 9);
                uleb(
                    self.out,
                    self.resolve_index(args.first(), &self.module.data_names, "data segment")?,
                );
                Ok(())
            }
            "memory.copy" => {
                self.out.push(0xFC);
                uleb(self.out, 10);
                self.memarg_index(args)?;
                let rest = if args.is_empty() { args } else { &args[1..] };
                self.memarg_index(rest)?;
                Ok(())
            }
            "memory.fill" => {
                self.out.push(0xFC);
                uleb(self.out, 11);
                self.memarg_index(args)?;
                Ok(())
            }
            "table.init" => {
                self.out.push(0xFC);
                uleb(self.out, 12);
                // Text syntax is `table.init table? elem`; with one index the
                // table defaults to zero. Binary immediates are elem then table.
                let (table_node, elem_node) = if args.len() >= 2 {
                    (args.first(), args.get(1))
                } else {
                    (None, args.first())
                };
                uleb(
                    self.out,
                    self.resolve_index(elem_node, &self.module.elem_names, "element segment")?,
                );
                let table = match table_node {
                    Some(node) => {
                        self.resolve_index(Some(node), &self.module.table_names, "table")?
                    }
                    None => 0,
                };
                uleb(self.out, table);
                Ok(())
            }
            "elem.drop" => {
                self.out.push(0xFC);
                uleb(self.out, 13);
                uleb(
                    self.out,
                    self.resolve_index(args.first(), &self.module.elem_names, "element segment")?,
                );
                Ok(())
            }
            "table.copy" => {
                self.out.push(0xFC);
                uleb(self.out, 14);
                // Both table indices default to zero when omitted.
                let dst = match args.first() {
                    Some(node) => {
                        self.resolve_index(Some(node), &self.module.table_names, "table")?
                    }
                    None => 0,
                };
                uleb(self.out, dst);
                let src = match args.get(1) {
                    Some(node) => {
                        self.resolve_index(Some(node), &self.module.table_names, "table")?
                    }
                    None => 0,
                };
                uleb(self.out, src);
                Ok(())
            }
            "table.grow" => {
                self.out.push(0xFC);
                uleb(self.out, 15);
                uleb(
                    self.out,
                    match args.first() {
                        Some(node) => {
                            Idx::parse(node)?.resolve(&self.module.table_names, "table")?
                        }
                        None => 0,
                    },
                );
                Ok(())
            }
            "table.size" => {
                self.out.push(0xFC);
                uleb(self.out, 16);
                uleb(
                    self.out,
                    match args.first() {
                        Some(node) => {
                            Idx::parse(node)?.resolve(&self.module.table_names, "table")?
                        }
                        None => 0,
                    },
                );
                Ok(())
            }
            "table.fill" => {
                self.out.push(0xFC);
                uleb(self.out, 17);
                uleb(
                    self.out,
                    match args.first() {
                        Some(node) => {
                            Idx::parse(node)?.resolve(&self.module.table_names, "table")?
                        }
                        None => 0,
                    },
                );
                Ok(())
            }
            "br_on_cast" | "br_on_cast_fail" => {
                if args.len() != 3 {
                    return Err(WatError::malformed("unexpected token"));
                }
                let mut flags = 0u8;
                let mut heap_types = Vec::new();
                for node in &args[1..] {
                    let pair = if let Sexp::Atom(_) = node {
                        match parse_valtype_node(node, &self.module.type_names) {
                            Ok(Vt::Ref { nullable, ht }) => (nullable, ht),
                            _ => return Err(WatError::malformed("unexpected token")),
                        }
                    } else if let Sexp::List(part) = node {
                        if head(part) != Some("ref") {
                            return Err(WatError::malformed("unexpected token"));
                        }
                        let mut at = 1;
                        let nullable = if atom(part, at) == Some("null") {
                            at += 1;
                            true
                        } else {
                            false
                        };
                        let ht = parse_heap_type(part, &mut at, &self.module.type_names)?;
                        (nullable, ht)
                    } else {
                        return Err(WatError::malformed("unexpected token"));
                    };
                    heap_types.push(pair);
                }
                let label_node = args.first();
                if heap_types.len() != 2 {
                    return Err(WatError::malformed("unexpected token"));
                }
                if heap_types[0].0 {
                    flags |= 1;
                }
                if heap_types[1].0 {
                    flags |= 2;
                }
                let label = self.resolve_label(label_node)?;
                self.out.push(0xFB);
                uleb(self.out, if name == "br_on_cast" { 0x18 } else { 0x19 });
                self.out.push(flags);
                uleb(self.out, label);
                sleb_heap(self.out, heap_types[0].1);
                sleb_heap(self.out, heap_types[1].1);
                Ok(())
            }
            "ref.test" | "ref.cast" => {
                let Some(node) = args.first() else {
                    return Err(WatError::malformed("type test expects a reference type"));
                };
                let (nullable, ht) = if let Some(items) = node.as_list() {
                    if head(items) != Some("ref") {
                        return Err(WatError::malformed("type test expects a reference type"));
                    }
                    let mut at = 1;
                    let nullable = if atom(items, at) == Some("null") {
                        at += 1;
                        true
                    } else {
                        false
                    };
                    let ht = parse_heap_type(items, &mut at, &self.module.type_names)?;
                    (nullable, ht)
                } else if node.as_atom().is_some() {
                    let Vt::Ref { nullable, ht } =
                        parse_valtype_node(node, &self.module.type_names)?
                    else {
                        return Err(WatError::malformed("type test expects a reference type"));
                    };
                    (nullable, ht)
                } else {
                    return Err(WatError::malformed("type test expects a reference type"));
                };
                let base = if name == "ref.test" { 0x14 } else { 0x16 };
                self.out.push(0xFB);
                uleb(self.out, if nullable { base + 1 } else { base });
                sleb_heap(self.out, ht);
                Ok(())
            }
            "ref.i31" => {
                self.out.push(0xFB);
                uleb(self.out, 0x1C);
                Ok(())
            }
            name @ ("array.new" | "array.new_default" | "array.new_fixed" | "array.get"
            | "array.get_s" | "array.get_u" | "array.set" | "array.len" | "array.fill"
            | "array.copy" | "array.new_data" | "array.new_elem" | "array.init_data"
            | "array.init_elem") => {
                let sub = match name {
                    "array.new" => 0x06,
                    "array.new_default" => 0x07,
                    "array.new_fixed" => 0x08,
                    "array.new_data" => 0x09,
                    "array.new_elem" => 0x0A,
                    "array.get" => 0x0B,
                    "array.get_s" => 0x0C,
                    "array.get_u" => 0x0D,
                    "array.set" => 0x0E,
                    "array.len" => 0x0F,
                    "array.fill" => 0x10,
                    "array.copy" => 0x11,
                    "array.init_data" => 0x12,
                    _ => 0x13,
                };
                self.out.push(0xFB);
                uleb(self.out, sub);
                if name == "array.len" {
                    return Ok(());
                }
                let Some(type_node) = args.first() else {
                    return Err(WatError::malformed(
                        "array instruction expects a type index",
                    ));
                };
                let type_index = Idx::parse(type_node)?.resolve(&self.module.type_names, "type")?;
                uleb(self.out, type_index);
                if name == "array.new_fixed" {
                    let Some(count_node) = args.get(1) else {
                        return Err(WatError::malformed(
                            "array.new_fixed expects an element count",
                        ));
                    };
                    let count = Idx::parse(count_node)?.resolve(&BTreeMap::new(), "count")?;
                    uleb(self.out, count);
                }
                if matches!(
                    name,
                    "array.copy"
                        | "array.new_data"
                        | "array.new_elem"
                        | "array.init_data"
                        | "array.init_elem"
                ) {
                    let Some(segment_node) = args.get(1) else {
                        return Err(WatError::malformed(
                            "array segment instruction expects a second index",
                        ));
                    };
                    let namespace = if name == "array.copy" {
                        &self.module.type_names
                    } else if matches!(name, "array.new_data" | "array.init_data") {
                        &self.module.data_names
                    } else {
                        &self.module.elem_names
                    };
                    let segment = Idx::parse(segment_node)?.resolve(namespace, "segment")?;
                    uleb(self.out, segment);
                }
                Ok(())
            }

            name @ ("struct.new" | "struct.new_default" | "struct.get" | "struct.get_s"
            | "struct.get_u" | "struct.set") => {
                let sub = match name {
                    "struct.new" => 0x00,
                    "struct.new_default" => 0x01,
                    "struct.get" => 0x02,
                    "struct.get_s" => 0x03,
                    "struct.get_u" => 0x04,
                    _ => 0x05,
                };
                let Some(type_node) = args.first() else {
                    return Err(WatError::malformed(
                        "struct instruction expects a type index",
                    ));
                };
                let type_index = Idx::parse(type_node)?.resolve(&self.module.type_names, "type")?;
                self.out.push(0xFB);
                uleb(self.out, sub);
                uleb(self.out, type_index);
                if !matches!(name, "struct.new" | "struct.new_default") {
                    let Some(field_node) = args.get(1) else {
                        return Err(WatError::malformed(
                            "struct field instruction expects a field index",
                        ));
                    };
                    let field_names = self
                        .module
                        .struct_field_names
                        .get(usize::try_from(type_index).unwrap_or(usize::MAX))
                        .cloned()
                        .unwrap_or_default();
                    let field_index = Idx::parse(field_node)?.resolve(&field_names, "field")?;
                    uleb(self.out, field_index);
                }
                Ok(())
            }
            "any.convert_extern" | "extern.convert_any" => {
                self.out.push(0xFB);
                uleb(
                    self.out,
                    if name == "any.convert_extern" {
                        0x1A
                    } else {
                        0x1B
                    },
                );
                Ok(())
            }
            "i31.get_s" | "i31.get_u" => {
                self.out.push(0xFB);
                uleb(self.out, if name == "i31.get_s" { 0x1D } else { 0x1E });
                Ok(())
            }
            _ if name.starts_with("array.") => Err(WatError::unsupported(
                "gc",
                "GC struct/array reference-value execution is not implemented by ae-wasm",
            )),
            "current_memory"
            | "grow_memory"
            | "get_local"
            | "set_local"
            | "tee_local"
            | "get_global"
            | "set_global"
            | "i32.wrap/i64"
            | "i32.trunc_s:sat/f32"
            | "f32x4.convert_s/i32x4" => {
                Err(WatError::malformed(format!("unknown operator {name}")))
            }
            // The catch keywords are reserved lexer tokens that only appear
            // inside try_table; as instructions they are unexpected tokens.
            "catch" | "catch_ref" | "catch_all" | "catch_all_ref" => {
                Err(WatError::malformed("unexpected token"))
            }
            _ => Err(WatError::malformed("unknown operator")),
        }
    }

    /// Encode one fixed-width SIMD instruction.
    ///
    /// Spec: WebAssembly 3.0 §6.4.6 (Text Vector Instructions) and §5.4.6
    /// (Binary Vector Instructions).
    fn encode_simd(&mut self, name: &str, args: &[Sexp], subopcode: u32) -> Result<(), WatError> {
        self.out.push(0xFD);
        uleb(self.out, subopcode);
        if subopcode == 12 {
            let bytes = parse_v128_const_bytes(args)?;
            self.out.extend_from_slice(&bytes);
            return Ok(());
        }
        if subopcode == 13 {
            if args.len() != 16 {
                return Err(WatError::malformed("wrong number of lane indices"));
            }
            for arg in args {
                let lane = parse_shuffle_lane(arg)?;
                self.out.push(lane);
            }
            return Ok(());
        }
        if (21..=34).contains(&subopcode) {
            let lanes = simd_lane_instruction_count(name)
                .ok_or_else(|| WatError::malformed("unexpected token"))?;
            let lane = parse_lane_immediate(args, lanes)?;
            self.out.push(lane);
            return Ok(());
        }
        if let Some(access_size) = simd_memory_access_size(subopcode) {
            let lane_width = simd_memory_lane_width(subopcode);
            self.encode_simd_memory_immediate(args, access_size, lane_width)?;
            return Ok(());
        }
        if !args.is_empty() {
            return Err(WatError::malformed("unexpected token"));
        }
        Ok(())
    }

    fn encode_simd_memory_immediate(
        &mut self,
        args: &[Sexp],
        access_size: u64,
        lane_width: Option<u8>,
    ) -> Result<(), WatError> {
        let parsed = self.parse_memory_immediate_args(args, access_size, true)?;
        let positional_positions = &parsed.positional_positions;
        let keywords_before = |position: usize| {
            parsed
                .keyword_positions
                .iter()
                .all(|keyword| *keyword < position)
        };
        let positional_before_keywords = |position: usize| {
            parsed
                .keyword_positions
                .iter()
                .all(|keyword| position < *keyword)
        };
        let (memidx, lane_node) = if lane_width.is_some() {
            let valid_order = match positional_positions.as_slice() {
                [lane] => keywords_before(*lane),
                [memidx, lane] => positional_before_keywords(*memidx) && keywords_before(*lane),
                _ => false,
            };
            if !valid_order {
                return Err(WatError::malformed("unexpected token"));
            }

            match parsed.positional.len() {
                1 => (0, Some(&parsed.positional[0])),
                2 => (
                    Idx::parse(&parsed.positional[0])?
                        .resolve(&self.module.memory_names, "memory")?,
                    Some(&parsed.positional[1]),
                ),
                _ => return Err(WatError::malformed("unexpected token")),
            }
        } else {
            let memidx = match parsed.positional.len() {
                0 => 0,
                1 if parsed
                    .keyword_positions
                    .iter()
                    .all(|keyword| parsed.positional_positions[0] < *keyword) =>
                {
                    Idx::parse(&parsed.positional[0])?
                        .resolve(&self.module.memory_names, "memory")?
                }
                _ => return Err(WatError::malformed("unexpected token")),
            };
            (memidx, None)
        };
        self.write_memory_immediate(parsed.align, parsed.offset, memidx)?;
        if let (Some(width), Some(node)) = (lane_width, lane_node) {
            let lanes = u32::from(16 / width);
            let lane = parse_lane_immediate(std::slice::from_ref(node), lanes)?;
            self.out.push(lane);
        }
        Ok(())
    }

    fn parse_memory_immediate_args(
        &self,
        args: &[Sexp],
        natural_size: u64,
        simd: bool,
    ) -> Result<ParsedMemoryImmediate, WatError> {
        let mut align = natural_size;
        let mut offset = 0u64;
        let mut positional = Vec::new();
        let mut keyword_positions = Vec::new();
        let mut positional_positions = Vec::new();
        let mut align_position = None;
        let mut offset_position = None;
        for (position, arg) in args.iter().enumerate() {
            match arg {
                Sexp::Atom(text) if text.starts_with("align=") => {
                    if align_position.is_some() {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    align_position = Some(position);
                    keyword_positions.push(position);
                    let value = text
                        .strip_prefix("align=")
                        .ok_or_else(|| WatError::malformed("unexpected token"))?;
                    align = parse_memarg_natural(value)?;
                    if align == 0 || !align.is_power_of_two() {
                        // The upstream core and SIMD suites spell this
                        // diagnostic differently for scalar and vector
                        // memory instructions.
                        return Err(WatError::malformed(if simd {
                            "alignment must be a power of two"
                        } else {
                            "alignment"
                        }));
                    }
                }
                Sexp::Atom(text) if text.starts_with("offset=") => {
                    if offset_position.is_some() {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    offset_position = Some(position);
                    keyword_positions.push(position);
                    let value = text
                        .strip_prefix("offset=")
                        .ok_or_else(|| WatError::malformed("unexpected token"))?;
                    offset = parse_memarg_natural(value)?;
                }
                Sexp::Atom(_) | Sexp::List(_) | Sexp::String(_) => {
                    positional.push(arg.clone());
                    positional_positions.push(position);
                }
            }
        }
        if let (Some(align), Some(offset)) = (align_position, offset_position) {
            if align < offset {
                return Err(WatError::malformed("unexpected token"));
            }
        }
        Ok(ParsedMemoryImmediate {
            align,
            offset,
            positional,
            keyword_positions,
            positional_positions,
        })
    }

    fn write_memory_immediate(
        &mut self,
        align: u64,
        offset: u64,
        memidx: u32,
    ) -> Result<(), WatError> {
        let align_log2 = u32::try_from(align.trailing_zeros()).map_err(|_| malformed_integer())?;
        if align_log2 >= 64 {
            return Err(WatError::malformed("malformed memop flags"));
        }
        if memidx == 0 {
            uleb(self.out, align_log2);
        } else {
            uleb(self.out, align_log2 + 0x40);
            uleb(self.out, memidx);
        }
        uleb64(self.out, offset);
        Ok(())
    }

    fn parse_indirect_typeuse(&self, args: &[Sexp]) -> Result<(u32, u32), WatError> {
        let mut explicit_type = None;
        let mut table_index = 0u32;
        let mut params = Vec::new();
        let mut results = Vec::new();
        let mut seen_table = false;
        let mut seen_type = false;
        let mut seen_param = false;
        let mut seen_result = false;
        for arg in args {
            match arg {
                Sexp::List(part) if head(part) == Some("type") => {
                    if part.len() != 2 || seen_type || seen_param || seen_result {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    seen_type = true;
                    let mut at = 1;
                    explicit_type = Some(parse_type_use_index(
                        part,
                        &mut at,
                        &self.module.type_names,
                    )?);
                }
                Sexp::List(part) if head(part) == Some("param") => {
                    if seen_result
                        || part[1..]
                            .iter()
                            .any(|node| matches!(node, Sexp::Atom(atom) if atom.starts_with('$')))
                    {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    seen_param = true;
                    append_params(part, &self.module.type_names, &mut params, None)?;
                }
                Sexp::List(part) if head(part) == Some("result") => {
                    seen_result = true;
                    for value in &part[1..] {
                        results.push(parse_valtype_node(value, &self.module.type_names)?);
                    }
                }
                Sexp::Atom(_) => {
                    if seen_table || seen_type || seen_param || seen_result {
                        return Err(WatError::malformed("unexpected token"));
                    }
                    seen_table = true;
                    table_index = Idx::parse(arg)?.resolve(&self.module.table_names, "table")?;
                }
                _ => return Err(WatError::malformed("unexpected token")),
            }
        }
        let type_index = if let Some(index) = explicit_type {
            if !params.is_empty() || !results.is_empty() {
                if let Some(Composite::Func {
                    params: want_params,
                    results: want_results,
                }) = self.module.composite(index)
                {
                    if want_params != params || want_results != results {
                        return Err(WatError::malformed("inline function type"));
                    }
                }
            }
            index
        } else {
            self.module.func_type_index(None, &params, &results)?
        };
        Ok((type_index, table_index))
    }

    fn resolve_label(&self, node: Option<&Sexp>) -> Result<u32, WatError> {
        let node = node.ok_or_else(|| WatError::malformed("unexpected token"))?;
        if let Sexp::Atom(text) = node
            && !text.starts_with('$')
        {
            if !is_numeral(text) {
                return Err(WatError::malformed("unknown operator"));
            }
            let value = parse_u64_text(text)?;
            return u32::try_from(value)
                .map_err(|_| WatError::malformed("i32 constant out of range"));
        }
        match Idx::parse(node)? {
            Idx::Num(index) => Ok(index),
            Idx::Name(name) => self
                .labels
                .iter()
                .rev()
                .position(|label| label.as_ref() == Some(&name))
                .and_then(|depth| u32::try_from(depth).ok())
                .ok_or_else(|| WatError::malformed("unknown label")),
        }
    }

    fn resolve_index(
        &self,
        node: Option<&Sexp>,
        names: &BTreeMap<String, u32>,
        what: &str,
    ) -> Result<u32, WatError> {
        let node = node.ok_or_else(|| WatError::malformed("unexpected token"))?;
        Idx::parse(node)?.resolve(names, what)
    }

    fn memarg_index(&mut self, args: &[Sexp]) -> Result<(), WatError> {
        if let Some(first) = args.first() {
            uleb(
                self.out,
                Idx::parse(first)?.resolve(&self.module.memory_names, "memory")?,
            );
        } else {
            self.out.push(0);
        }
        Ok(())
    }

    fn encode_memory_immediate(&mut self, args: &[Sexp], kind: u64) -> Result<(), WatError> {
        let parsed = self.parse_memory_immediate_args(args, kind, false)?;
        let memidx = match parsed.positional.len() {
            0 => 0,
            1 if parsed
                .keyword_positions
                .iter()
                .all(|keyword| parsed.positional_positions[0] < *keyword) =>
            {
                Idx::parse(&parsed.positional[0])?.resolve(&self.module.memory_names, "memory")?
            }
            _ => return Err(WatError::malformed("unexpected token")),
        };
        self.write_memory_immediate(parsed.align, parsed.offset, memidx)
    }
}

struct ParsedMemoryImmediate {
    align: u64,
    offset: u64,
    positional: Vec<Sexp>,
    keyword_positions: Vec<usize>,
    positional_positions: Vec<usize>,
}

const FIXED_SIMD_OPCODES: &[(u32, &str)] = &[
    (0, "v128.load"),
    (1, "v128.load8x8_s"),
    (2, "v128.load8x8_u"),
    (3, "v128.load16x4_s"),
    (4, "v128.load16x4_u"),
    (5, "v128.load32x2_s"),
    (6, "v128.load32x2_u"),
    (7, "v128.load8_splat"),
    (8, "v128.load16_splat"),
    (9, "v128.load32_splat"),
    (10, "v128.load64_splat"),
    (11, "v128.store"),
    (12, "v128.const"),
    (13, "i8x16.shuffle"),
    (14, "i8x16.swizzle"),
    (15, "i8x16.splat"),
    (16, "i16x8.splat"),
    (17, "i32x4.splat"),
    (18, "i64x2.splat"),
    (19, "f32x4.splat"),
    (20, "f64x2.splat"),
    (21, "i8x16.extract_lane_s"),
    (22, "i8x16.extract_lane_u"),
    (23, "i8x16.replace_lane"),
    (24, "i16x8.extract_lane_s"),
    (25, "i16x8.extract_lane_u"),
    (26, "i16x8.replace_lane"),
    (27, "i32x4.extract_lane"),
    (28, "i32x4.replace_lane"),
    (29, "i64x2.extract_lane"),
    (30, "i64x2.replace_lane"),
    (31, "f32x4.extract_lane"),
    (32, "f32x4.replace_lane"),
    (33, "f64x2.extract_lane"),
    (34, "f64x2.replace_lane"),
    (35, "i8x16.eq"),
    (36, "i8x16.ne"),
    (37, "i8x16.lt_s"),
    (38, "i8x16.lt_u"),
    (39, "i8x16.gt_s"),
    (40, "i8x16.gt_u"),
    (41, "i8x16.le_s"),
    (42, "i8x16.le_u"),
    (43, "i8x16.ge_s"),
    (44, "i8x16.ge_u"),
    (45, "i16x8.eq"),
    (46, "i16x8.ne"),
    (47, "i16x8.lt_s"),
    (48, "i16x8.lt_u"),
    (49, "i16x8.gt_s"),
    (50, "i16x8.gt_u"),
    (51, "i16x8.le_s"),
    (52, "i16x8.le_u"),
    (53, "i16x8.ge_s"),
    (54, "i16x8.ge_u"),
    (55, "i32x4.eq"),
    (56, "i32x4.ne"),
    (57, "i32x4.lt_s"),
    (58, "i32x4.lt_u"),
    (59, "i32x4.gt_s"),
    (60, "i32x4.gt_u"),
    (61, "i32x4.le_s"),
    (62, "i32x4.le_u"),
    (63, "i32x4.ge_s"),
    (64, "i32x4.ge_u"),
    (65, "f32x4.eq"),
    (66, "f32x4.ne"),
    (67, "f32x4.lt"),
    (68, "f32x4.gt"),
    (69, "f32x4.le"),
    (70, "f32x4.ge"),
    (71, "f64x2.eq"),
    (72, "f64x2.ne"),
    (73, "f64x2.lt"),
    (74, "f64x2.gt"),
    (75, "f64x2.le"),
    (76, "f64x2.ge"),
    (77, "v128.not"),
    (78, "v128.and"),
    (79, "v128.andnot"),
    (80, "v128.or"),
    (81, "v128.xor"),
    (82, "v128.bitselect"),
    (83, "v128.any_true"),
    (84, "v128.load8_lane"),
    (85, "v128.load16_lane"),
    (86, "v128.load32_lane"),
    (87, "v128.load64_lane"),
    (88, "v128.store8_lane"),
    (89, "v128.store16_lane"),
    (90, "v128.store32_lane"),
    (91, "v128.store64_lane"),
    (92, "v128.load32_zero"),
    (93, "v128.load64_zero"),
    (94, "f32x4.demote_f64x2_zero"),
    (95, "f64x2.promote_low_f32x4"),
    (96, "i8x16.abs"),
    (97, "i8x16.neg"),
    (98, "i8x16.popcnt"),
    (99, "i8x16.all_true"),
    (100, "i8x16.bitmask"),
    (101, "i8x16.narrow_i16x8_s"),
    (102, "i8x16.narrow_i16x8_u"),
    (103, "f32x4.ceil"),
    (104, "f32x4.floor"),
    (105, "f32x4.trunc"),
    (106, "f32x4.nearest"),
    (107, "i8x16.shl"),
    (108, "i8x16.shr_s"),
    (109, "i8x16.shr_u"),
    (110, "i8x16.add"),
    (111, "i8x16.add_sat_s"),
    (112, "i8x16.add_sat_u"),
    (113, "i8x16.sub"),
    (114, "i8x16.sub_sat_s"),
    (115, "i8x16.sub_sat_u"),
    (116, "f64x2.ceil"),
    (117, "f64x2.floor"),
    (118, "i8x16.min_s"),
    (119, "i8x16.min_u"),
    (120, "i8x16.max_s"),
    (121, "i8x16.max_u"),
    (122, "f64x2.trunc"),
    (123, "i8x16.avgr_u"),
    (124, "i16x8.extadd_pairwise_i8x16_s"),
    (125, "i16x8.extadd_pairwise_i8x16_u"),
    (126, "i32x4.extadd_pairwise_i16x8_s"),
    (127, "i32x4.extadd_pairwise_i16x8_u"),
    (128, "i16x8.abs"),
    (129, "i16x8.neg"),
    (130, "i16x8.q15mulr_sat_s"),
    (131, "i16x8.all_true"),
    (132, "i16x8.bitmask"),
    (133, "i16x8.narrow_i32x4_s"),
    (134, "i16x8.narrow_i32x4_u"),
    (135, "i16x8.extend_low_i8x16_s"),
    (136, "i16x8.extend_high_i8x16_s"),
    (137, "i16x8.extend_low_i8x16_u"),
    (138, "i16x8.extend_high_i8x16_u"),
    (139, "i16x8.shl"),
    (140, "i16x8.shr_s"),
    (141, "i16x8.shr_u"),
    (142, "i16x8.add"),
    (143, "i16x8.add_sat_s"),
    (144, "i16x8.add_sat_u"),
    (145, "i16x8.sub"),
    (146, "i16x8.sub_sat_s"),
    (147, "i16x8.sub_sat_u"),
    (148, "f64x2.nearest"),
    (149, "i16x8.mul"),
    (150, "i16x8.min_s"),
    (151, "i16x8.min_u"),
    (152, "i16x8.max_s"),
    (153, "i16x8.max_u"),
    (155, "i16x8.avgr_u"),
    (156, "i16x8.extmul_low_i8x16_s"),
    (157, "i16x8.extmul_high_i8x16_s"),
    (158, "i16x8.extmul_low_i8x16_u"),
    (159, "i16x8.extmul_high_i8x16_u"),
    (160, "i32x4.abs"),
    (161, "i32x4.neg"),
    (163, "i32x4.all_true"),
    (164, "i32x4.bitmask"),
    (167, "i32x4.extend_low_i16x8_s"),
    (168, "i32x4.extend_high_i16x8_s"),
    (169, "i32x4.extend_low_i16x8_u"),
    (170, "i32x4.extend_high_i16x8_u"),
    (171, "i32x4.shl"),
    (172, "i32x4.shr_s"),
    (173, "i32x4.shr_u"),
    (174, "i32x4.add"),
    (177, "i32x4.sub"),
    (181, "i32x4.mul"),
    (182, "i32x4.min_s"),
    (183, "i32x4.min_u"),
    (184, "i32x4.max_s"),
    (185, "i32x4.max_u"),
    (186, "i32x4.dot_i16x8_s"),
    (188, "i32x4.extmul_low_i16x8_s"),
    (189, "i32x4.extmul_high_i16x8_s"),
    (190, "i32x4.extmul_low_i16x8_u"),
    (191, "i32x4.extmul_high_i16x8_u"),
    (192, "i64x2.abs"),
    (193, "i64x2.neg"),
    (195, "i64x2.all_true"),
    (196, "i64x2.bitmask"),
    (199, "i64x2.extend_low_i32x4_s"),
    (200, "i64x2.extend_high_i32x4_s"),
    (201, "i64x2.extend_low_i32x4_u"),
    (202, "i64x2.extend_high_i32x4_u"),
    (203, "i64x2.shl"),
    (204, "i64x2.shr_s"),
    (205, "i64x2.shr_u"),
    (206, "i64x2.add"),
    (209, "i64x2.sub"),
    (213, "i64x2.mul"),
    (214, "i64x2.eq"),
    (215, "i64x2.ne"),
    (216, "i64x2.lt_s"),
    (217, "i64x2.gt_s"),
    (218, "i64x2.le_s"),
    (219, "i64x2.ge_s"),
    (220, "i64x2.extmul_low_i32x4_s"),
    (221, "i64x2.extmul_high_i32x4_s"),
    (222, "i64x2.extmul_low_i32x4_u"),
    (223, "i64x2.extmul_high_i32x4_u"),
    (224, "f32x4.abs"),
    (225, "f32x4.neg"),
    (227, "f32x4.sqrt"),
    (228, "f32x4.add"),
    (229, "f32x4.sub"),
    (230, "f32x4.mul"),
    (231, "f32x4.div"),
    (232, "f32x4.min"),
    (233, "f32x4.max"),
    (234, "f32x4.pmin"),
    (235, "f32x4.pmax"),
    (236, "f64x2.abs"),
    (237, "f64x2.neg"),
    (239, "f64x2.sqrt"),
    (240, "f64x2.add"),
    (241, "f64x2.sub"),
    (242, "f64x2.mul"),
    (243, "f64x2.div"),
    (244, "f64x2.min"),
    (245, "f64x2.max"),
    (246, "f64x2.pmin"),
    (247, "f64x2.pmax"),
    (248, "i32x4.trunc_sat_f32x4_s"),
    (249, "i32x4.trunc_sat_f32x4_u"),
    (250, "f32x4.convert_i32x4_s"),
    (251, "f32x4.convert_i32x4_u"),
    (252, "i32x4.trunc_sat_f64x2_s_zero"),
    (253, "i32x4.trunc_sat_f64x2_u_zero"),
    (254, "f64x2.convert_low_i32x4_s"),
    (255, "f64x2.convert_low_i32x4_u"),
];

fn fixed_simd_opcode(name: &str) -> Option<u32> {
    FIXED_SIMD_OPCODES
        .iter()
        .find_map(|(subopcode, candidate)| (*candidate == name).then_some(*subopcode))
}

fn relaxed_simd_opcode(name: &str) -> Option<u32> {
    RELAXED_SIMD_OPCODES
        .iter()
        .find_map(|(subopcode, candidate)| (*candidate == name).then_some(*subopcode))
}

/// Relaxed SIMD mnemonics in sub-opcode order, `0xFD 0x100` through
/// `0xFD 0x113`. None of these instructions has an immediate.
const RELAXED_SIMD_OPCODES: &[(u32, &str)] = &[
    (256, "i8x16.relaxed_swizzle"),
    (257, "i32x4.relaxed_trunc_f32x4_s"),
    (258, "i32x4.relaxed_trunc_f32x4_u"),
    (259, "i32x4.relaxed_trunc_f64x2_s_zero"),
    (260, "i32x4.relaxed_trunc_f64x2_u_zero"),
    (261, "f32x4.relaxed_madd"),
    (262, "f32x4.relaxed_nmadd"),
    (263, "f64x2.relaxed_madd"),
    (264, "f64x2.relaxed_nmadd"),
    (265, "i8x16.relaxed_laneselect"),
    (266, "i16x8.relaxed_laneselect"),
    (267, "i32x4.relaxed_laneselect"),
    (268, "i64x2.relaxed_laneselect"),
    (269, "f32x4.relaxed_min"),
    (270, "f32x4.relaxed_max"),
    (271, "f64x2.relaxed_min"),
    (272, "f64x2.relaxed_max"),
    (273, "i16x8.relaxed_q15mulr_s"),
    (274, "i16x8.relaxed_dot_i8x16_i7x16_s"),
    (275, "i32x4.relaxed_dot_i8x16_i7x16_add_s"),
];

fn simd_memory_access_size(subopcode: u32) -> Option<u64> {
    Some(match subopcode {
        0 | 11 => 16,
        1..=6 | 10 | 93 => 8,
        7 => 1,
        8 => 2,
        9 | 92 => 4,
        84 | 88 => 1,
        85 | 89 => 2,
        86 | 90 => 4,
        87 | 91 => 8,
        _ => return None,
    })
}

fn simd_memory_lane_width(subopcode: u32) -> Option<u8> {
    Some(match subopcode {
        84 | 88 => 1,
        85 | 89 => 2,
        86 | 90 => 4,
        87 | 91 => 8,
        _ => return None,
    })
}

fn simd_lane_instruction_count(name: &str) -> Option<u32> {
    if name.starts_with("i8x16.") {
        Some(16)
    } else if name.starts_with("i16x8.") {
        Some(8)
    } else if name.starts_with("i32x4.") || name.starts_with("f32x4.") {
        Some(4)
    } else if name.starts_with("i64x2.") || name.starts_with("f64x2.") {
        Some(2)
    } else {
        None
    }
}

fn valid_digits(text: &str, radix: u32) -> bool {
    if text.is_empty() {
        return false;
    }
    let mut previous_digit = false;
    let mut digits = 0usize;
    for ch in text.chars() {
        if ch == '_' {
            if !previous_digit {
                return false;
            }
            previous_digit = false;
            continue;
        }
        if ch.to_digit(radix).is_none() {
            return false;
        }
        previous_digit = true;
        digits += 1;
    }
    previous_digit && digits != 0
}

fn valid_nat_text(text: &str) -> bool {
    if let Some(hex) = text.strip_prefix("0x") {
        valid_digits(hex, 16)
    } else {
        valid_digits(text, 10)
    }
}

fn parse_natural_u128(text: &str) -> u128 {
    let (digits, radix) = if let Some(hex) = text.strip_prefix("0x") {
        (hex, 16)
    } else {
        (text, 10)
    };
    digits
        .chars()
        .filter_map(|ch| ch.to_digit(radix))
        .fold(0u128, |value, digit| {
            value
                .saturating_mul(u128::from(radix))
                .saturating_add(u128::from(digit))
        })
}

fn parse_memarg_natural(text: &str) -> Result<u64, WatError> {
    if !valid_nat_text(text) {
        return Err(WatError::malformed("unknown operator"));
    }
    let value = parse_natural_u128(text);
    u64::try_from(value).map_err(|_| WatError::malformed("integer constant out of range"))
}

fn parse_lane_u8_text(text: &str) -> Result<u8, WatError> {
    if !valid_nat_text(text) {
        return Err(WatError::malformed("unexpected token"));
    }
    let value = parse_natural_u128(text);
    u8::try_from(value).map_err(|_| WatError::malformed("i8 constant out of range"))
}

fn parse_lane_immediate(args: &[Sexp], lanes: u32) -> Result<u8, WatError> {
    if args.len() != 1 {
        return Err(WatError::malformed("unexpected token"));
    }
    let Some(Sexp::Atom(text)) = args.first() else {
        return Err(WatError::malformed("unexpected token"));
    };
    let lane = parse_lane_u8_text(text)?;
    if u32::from(lane) >= lanes {
        return Err(WatError::invalid("invalid lane index"));
    }
    Ok(lane)
}

fn parse_shuffle_lane(arg: &Sexp) -> Result<u8, WatError> {
    let Sexp::Atom(text) = arg else {
        return Err(WatError::malformed("unexpected token"));
    };
    let lane = parse_lane_u8_text(text)?;
    if lane >= 32 {
        return Err(WatError::invalid("invalid lane index"));
    }
    Ok(lane)
}

fn valid_signed_integer_text(text: &str) -> bool {
    let magnitude = text.strip_prefix(['+', '-']).unwrap_or(text);
    !magnitude.is_empty() && valid_nat_text(magnitude)
}

fn parse_simd_integer_lane(text: &str, bits: u32) -> Result<u64, WatError> {
    if !valid_signed_integer_text(text) {
        return Err(WatError::malformed("unknown operator"));
    }
    let (negative, magnitude) = if let Some(rest) = text.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = text.strip_prefix('+') {
        (false, rest)
    } else {
        (false, text)
    };
    let magnitude = parse_natural_u128(magnitude);
    let negative_limit = 1u128 << (bits - 1);
    let positive_limit = if bits == 64 {
        u128::from(u64::MAX)
    } else {
        (1u128 << bits) - 1
    };
    if (negative && magnitude > negative_limit) || (!negative && magnitude > positive_limit) {
        return Err(WatError::malformed("constant out of range"));
    }
    let bits_value = if negative {
        let magnitude64 = u64::try_from(magnitude).unwrap_or(u64::MAX);
        magnitude64.wrapping_neg()
    } else {
        u64::try_from(magnitude).unwrap_or(u64::MAX)
    };
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    Ok(bits_value & mask)
}

fn valid_decimal_exponent(text: &str) -> bool {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    valid_digits(digits, 10)
}

fn valid_decimal_float_text(text: &str) -> bool {
    let exponent_split: Vec<&str> = text.split(['e', 'E']).collect();
    if exponent_split.len() > 2 {
        return false;
    }
    if exponent_split.len() == 2 && !valid_decimal_exponent(exponent_split[1]) {
        return false;
    }
    let mantissa_split: Vec<&str> = exponent_split[0].split('.').collect();
    if mantissa_split.len() > 2 || !valid_digits(mantissa_split[0], 10) {
        return false;
    }
    mantissa_split.len() == 1 || mantissa_split[1].is_empty() || valid_digits(mantissa_split[1], 10)
}

fn valid_hex_float_text(text: &str) -> bool {
    let exponent_split: Vec<&str> = text.split(['p', 'P']).collect();
    if exponent_split.len() > 2 {
        return false;
    }
    if exponent_split.len() == 2 && !valid_decimal_exponent(exponent_split[1]) {
        return false;
    }
    let mantissa_split: Vec<&str> = exponent_split[0].split('.').collect();
    if mantissa_split.len() > 2 || !valid_digits(mantissa_split[0], 16) {
        return false;
    }
    mantissa_split.len() == 1 || mantissa_split[1].is_empty() || valid_digits(mantissa_split[1], 16)
}

fn valid_float_text(text: &str) -> bool {
    let magnitude = text.strip_prefix(['+', '-']).unwrap_or(text);
    if magnitude.is_empty()
        || magnitude != text && text.starts_with(['+', '-']) && magnitude.starts_with(['+', '-'])
    {
        return false;
    }
    if matches!(magnitude, "inf" | "nan") {
        return true;
    }
    if let Some(payload) = magnitude.strip_prefix("nan:0x") {
        return valid_digits(payload, 16);
    }
    if let Some(hex) = magnitude.strip_prefix("0x") {
        return valid_hex_float_text(hex);
    }
    valid_decimal_float_text(magnitude)
}

fn parse_simd_float_lane(text: &str, is_f32: bool) -> Result<u64, WatError> {
    if !valid_float_text(text) {
        return Err(WatError::malformed("unknown operator"));
    }
    parse_float_bits(text, is_f32).map_err(|_| WatError::malformed("constant out of range"))
}

fn parse_v128_const_bytes(args: &[Sexp]) -> Result<[u8; 16], WatError> {
    let Some(Sexp::Atom(shape)) = args.first() else {
        return Err(WatError::malformed("unexpected token"));
    };
    let lanes = match shape.as_str() {
        "i8x16" => 16,
        "i16x8" => 8,
        "i32x4" | "f32x4" => 4,
        "i64x2" | "f64x2" => 2,
        _ => return Err(WatError::malformed("unexpected token")),
    };
    if args.len() != lanes + 1 {
        return Err(WatError::malformed("wrong number of lane literals"));
    }
    let mut out = [0u8; 16];
    for (index, arg) in args.iter().skip(1).enumerate() {
        let Some(Sexp::Atom(text)) = Some(arg) else {
            return Err(WatError::malformed("unexpected token"));
        };
        match shape.as_str() {
            "i8x16" => out[index] = parse_simd_integer_lane(text, 8)?.to_le_bytes()[0],
            "i16x8" => {
                let bytes = parse_simd_integer_lane(text, 16)?.to_le_bytes();
                out[index * 2..index * 2 + 2].copy_from_slice(&bytes[..2]);
            }
            "i32x4" => {
                let bytes = parse_simd_integer_lane(text, 32)?.to_le_bytes();
                out[index * 4..index * 4 + 4].copy_from_slice(&bytes[..4]);
            }
            "i64x2" => {
                let value = parse_simd_integer_lane(text, 64)?;
                out[index * 8..index * 8 + 8].copy_from_slice(&value.to_le_bytes());
            }
            "f32x4" => {
                let value = u32::try_from(parse_simd_float_lane(text, true)?)
                    .map_err(|_| WatError::malformed("constant out of range"))?;
                out[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
            }
            "f64x2" => {
                let value = parse_simd_float_lane(text, false)?;
                out[index * 8..index * 8 + 8].copy_from_slice(&value.to_le_bytes());
            }
            _ => return Err(WatError::malformed("unexpected token")),
        }
    }
    Ok(out)
}

fn is_numeric_atom(text: &str) -> bool {
    valid_nat_text(text) || text.starts_with('$')
}

fn flat_immediate_count(name: &str, seq: &[Sexp], start: usize) -> usize {
    if name == "v128.const" {
        let lanes = seq
            .get(start)
            .and_then(Sexp::as_atom)
            .and_then(|shape| match shape {
                "i8x16" => Some(16),
                "i16x8" => Some(8),
                "i32x4" | "f32x4" => Some(4),
                "i64x2" | "f64x2" => Some(2),
                _ => None,
            })
            .unwrap_or(0);
        return 1 + lanes;
    }
    if name == "i8x16.shuffle" {
        return 16;
    }
    if let Some(subopcode) = fixed_simd_opcode(name) {
        if (21..=34).contains(&subopcode) {
            return 1;
        }
        if simd_memory_access_size(subopcode).is_some() {
            let mut count = 0;
            while matches!(seq.get(start + count), Some(Sexp::Atom(atom)) if atom.starts_with("align=") || atom.starts_with("offset=") || is_numeric_atom(atom))
            {
                count += 1;
            }
            return count;
        }
        return 0;
    }
    let one = matches!(
        name,
        "i32.const"
            | "i64.const"
            | "f32.const"
            | "f64.const"
            | "br"
            | "br_if"
            | "call"
            | "return_call"
            | "call_ref"
            | "return_call_ref"
            | "throw"
            | "cont.new"
            | "suspend"
            | "local.get"
            | "local.set"
            | "local.tee"
            | "global.get"
            | "global.set"
            | "table.get"
            | "table.set"
            | "ref.null"
            | "ref.func"
            | "br_on_null"
            | "br_on_non_null"
            | "data.drop"
            | "elem.drop"
            | "table.grow"
            | "table.size"
            | "table.fill"
    );
    if one {
        return usize::from(matches!(
            seq.get(start),
            Some(Sexp::Atom(_) | Sexp::String(_) | Sexp::List(_))
        ));
    }
    if matches!(name, "cont.bind" | "switch" | "resume_throw") {
        let mut count = 0;
        while count < 2
            && matches!(seq.get(start + count), Some(Sexp::Atom(atom)) if atom.starts_with('$') || atom.bytes().all(|byte| byte.is_ascii_digit()))
        {
            count += 1;
        }
        // resume_throw additionally consumes trailing (on ...) clauses.
        if name == "resume_throw" {
            let mut extra = count;
            while matches!(seq.get(start + extra), Some(Sexp::List(inner)) if head(inner) == Some("on"))
            {
                extra += 1;
            }
            return extra;
        }
        return count;
    }
    if matches!(name, "resume" | "resume_throw_ref") {
        let mut count = usize::from(matches!(
            seq.get(start),
            Some(Sexp::Atom(atom)) if atom.starts_with('$') || atom.bytes().all(|byte| byte.is_ascii_digit())
        ));
        while matches!(seq.get(start + count), Some(Sexp::List(inner)) if head(inner) == Some("on"))
        {
            count += 1;
        }
        return count;
    }
    if name == "br_table" {
        let mut count = 0;
        while matches!(seq.get(start + count), Some(Sexp::Atom(atom)) if atom.starts_with('$') || atom.bytes().all(|byte| byte.is_ascii_digit()))
        {
            count += 1;
        }
        return count;
    }
    if memory_opcode(name).is_some() {
        let mut count = 0;
        while matches!(seq.get(start + count), Some(Sexp::Atom(atom)) if atom.starts_with("align=") || atom.starts_with("offset=") || atom.starts_with('$') || atom.bytes().all(|byte| byte.is_ascii_digit()))
        {
            count += 1;
        }
        return count;
    }
    if matches!(
        name,
        "memory.init" | "memory.copy" | "table.init" | "table.copy"
    ) {
        let mut count = 0;
        while count < 2
            && matches!(seq.get(start + count), Some(Sexp::Atom(atom)) if atom.starts_with('$') || atom.bytes().all(|byte| byte.is_ascii_digit()))
        {
            count += 1;
        }
        return count;
    }
    0
}

#[derive(Clone, Copy)]
enum BlockType {
    Empty,
    Value(Vt),
    Type(u32),
}

fn integer_literal_bits(text: &str, bits: u32) -> Result<u64, WatError> {
    if text.contains("nan:canonical") || text.contains("nan:arithmetic") {
        return Err(WatError::malformed("unexpected token"));
    }
    if !valid_signed_integer_text(text) {
        return Err(WatError::malformed("unknown operator"));
    }
    let (negative, magnitude) = if let Some(rest) = text.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = text.strip_prefix('+') {
        (false, rest)
    } else {
        (false, text)
    };
    let magnitude = parse_natural_u128(magnitude);
    let value_bits = if negative {
        let limit = 1u128 << (bits - 1);
        if magnitude > limit {
            return Err(WatError::malformed("constant out of range"));
        }
        u64::try_from(magnitude)
            .map_err(|_| WatError::malformed("constant out of range"))?
            .wrapping_neg()
    } else {
        let limit = if bits == 64 {
            u128::from(u64::MAX)
        } else {
            (1u128 << bits) - 1
        };
        if magnitude > limit {
            return Err(WatError::malformed("constant out of range"));
        }
        u64::try_from(magnitude).map_err(|_| WatError::malformed("constant out of range"))?
    };
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    Ok(value_bits & mask)
}

fn parse_i32_arg(args: &[Sexp]) -> Result<i32, WatError> {
    let Some(Sexp::Atom(text)) = args.first() else {
        return Err(WatError::malformed("unexpected token"));
    };
    let bits = integer_literal_bits(text, 32)?;
    Ok(i32::from_ne_bytes(
        u32::try_from(bits).unwrap_or(u32::MAX).to_ne_bytes(),
    ))
}

fn parse_i64_arg(args: &[Sexp]) -> Result<i64, WatError> {
    let Some(Sexp::Atom(text)) = args.first() else {
        return Err(WatError::malformed("unexpected token"));
    };
    Ok(i64::from_ne_bytes(
        integer_literal_bits(text, 64)?.to_ne_bytes(),
    ))
}

fn parse_f32_arg(args: &[Sexp]) -> Result<u32, WatError> {
    let Some(Sexp::Atom(text)) = args.first() else {
        return Err(WatError::malformed("unexpected token"));
    };
    if text.contains("nan:canonical") || text.contains("nan:arithmetic") {
        return Err(WatError::malformed("unexpected token"));
    }
    if !valid_float_text(text) {
        return Err(WatError::malformed("unknown operator"));
    }
    parse_float_bits(text, true)
        .map(|bits| u32::try_from(bits).unwrap_or(u32::MAX))
        .map_err(|_| WatError::malformed("constant out of range"))
}

fn parse_f64_arg(args: &[Sexp]) -> Result<u64, WatError> {
    let Some(Sexp::Atom(text)) = args.first() else {
        return Err(WatError::malformed("unexpected token"));
    };
    if text.contains("nan:canonical") || text.contains("nan:arithmetic") {
        return Err(WatError::malformed("unexpected token"));
    }
    if !valid_float_text(text) {
        return Err(WatError::malformed("unknown operator"));
    }
    parse_float_bits(text, false).map_err(|_| WatError::malformed("constant out of range"))
}

/// Threads proposal atomic instructions: sub-opcode of the `0xFE` prefix
/// and the natural access size for memarg encoding.
fn atomic_opcode(name: &str) -> Option<(u32, u64)> {
    Some(match name {
        "memory.atomic.notify" => (0x00, 4),
        "memory.atomic.wait32" => (0x01, 4),
        "memory.atomic.wait64" => (0x02, 8),
        "i32.atomic.load" => (0x10, 4),
        "i64.atomic.load" => (0x11, 8),
        "i32.atomic.load8_u" => (0x12, 1),
        "i32.atomic.load16_u" => (0x13, 2),
        "i64.atomic.load8_u" => (0x14, 1),
        "i64.atomic.load16_u" => (0x15, 2),
        "i64.atomic.load32_u" => (0x16, 4),
        "i32.atomic.store" => (0x17, 4),
        "i64.atomic.store" => (0x18, 8),
        "i32.atomic.store8" => (0x19, 1),
        "i32.atomic.store16" => (0x1A, 2),
        "i64.atomic.store8" => (0x1B, 1),
        "i64.atomic.store16" => (0x1C, 2),
        "i64.atomic.store32" => (0x1D, 4),
        "i32.atomic.rmw.add" => (0x1E, 4),
        "i64.atomic.rmw.add" => (0x1F, 8),
        "i32.atomic.rmw8.add_u" => (0x20, 1),
        "i32.atomic.rmw16.add_u" => (0x21, 2),
        "i64.atomic.rmw8.add_u" => (0x22, 1),
        "i64.atomic.rmw16.add_u" => (0x23, 2),
        "i64.atomic.rmw32.add_u" => (0x24, 4),
        "i32.atomic.rmw.sub" => (0x25, 4),
        "i64.atomic.rmw.sub" => (0x26, 8),
        "i32.atomic.rmw8.sub_u" => (0x27, 1),
        "i32.atomic.rmw16.sub_u" => (0x28, 2),
        "i64.atomic.rmw8.sub_u" => (0x29, 1),
        "i64.atomic.rmw16.sub_u" => (0x2A, 2),
        "i64.atomic.rmw32.sub_u" => (0x2B, 4),
        "i32.atomic.rmw.and" => (0x2C, 4),
        "i64.atomic.rmw.and" => (0x2D, 8),
        "i32.atomic.rmw8.and_u" => (0x2E, 1),
        "i32.atomic.rmw16.and_u" => (0x2F, 2),
        "i64.atomic.rmw8.and_u" => (0x30, 1),
        "i64.atomic.rmw16.and_u" => (0x31, 2),
        "i64.atomic.rmw32.and_u" => (0x32, 4),
        "i32.atomic.rmw.or" => (0x33, 4),
        "i64.atomic.rmw.or" => (0x34, 8),
        "i32.atomic.rmw8.or_u" => (0x35, 1),
        "i32.atomic.rmw16.or_u" => (0x36, 2),
        "i64.atomic.rmw8.or_u" => (0x37, 1),
        "i64.atomic.rmw16.or_u" => (0x38, 2),
        "i64.atomic.rmw32.or_u" => (0x39, 4),
        "i32.atomic.rmw.xor" => (0x3A, 4),
        "i64.atomic.rmw.xor" => (0x3B, 8),
        "i32.atomic.rmw8.xor_u" => (0x3C, 1),
        "i32.atomic.rmw16.xor_u" => (0x3D, 2),
        "i64.atomic.rmw8.xor_u" => (0x3E, 1),
        "i64.atomic.rmw16.xor_u" => (0x3F, 2),
        "i64.atomic.rmw32.xor_u" => (0x40, 4),
        "i32.atomic.rmw.xchg" => (0x41, 4),
        "i64.atomic.rmw.xchg" => (0x42, 8),
        "i32.atomic.rmw8.xchg_u" => (0x43, 1),
        "i32.atomic.rmw16.xchg_u" => (0x44, 2),
        "i64.atomic.rmw8.xchg_u" => (0x45, 1),
        "i64.atomic.rmw16.xchg_u" => (0x46, 2),
        "i64.atomic.rmw32.xchg_u" => (0x47, 4),
        "i32.atomic.rmw.cmpxchg" => (0x48, 4),
        "i64.atomic.rmw.cmpxchg" => (0x49, 8),
        "i32.atomic.rmw8.cmpxchg_u" => (0x4A, 1),
        "i32.atomic.rmw16.cmpxchg_u" => (0x4B, 2),
        "i64.atomic.rmw8.cmpxchg_u" => (0x4C, 1),
        "i64.atomic.rmw16.cmpxchg_u" => (0x4D, 2),
        "i64.atomic.rmw32.cmpxchg_u" => (0x4E, 4),
        _ => return None,
    })
}

fn memory_opcode(name: &str) -> Option<(u8, u64)> {
    Some(match name {
        "i32.load" => (0x28, 4),
        "i64.load" => (0x29, 8),
        "f32.load" => (0x2A, 4),
        "f64.load" => (0x2B, 8),
        "i32.load8_s" => (0x2C, 1),
        "i32.load8_u" => (0x2D, 1),
        "i32.load16_s" => (0x2E, 2),
        "i32.load16_u" => (0x2F, 2),
        "i64.load8_s" => (0x30, 1),
        "i64.load8_u" => (0x31, 1),
        "i64.load16_s" => (0x32, 2),
        "i64.load16_u" => (0x33, 2),
        "i64.load32_s" => (0x34, 4),
        "i64.load32_u" => (0x35, 4),
        "i32.store" => (0x36, 4),
        "i64.store" => (0x37, 8),
        "f32.store" => (0x38, 4),
        "f64.store" => (0x39, 8),
        "i32.store8" => (0x3A, 1),
        "i32.store16" => (0x3B, 2),
        "i64.store8" => (0x3C, 1),
        "i64.store16" => (0x3D, 2),
        "i64.store32" => (0x3E, 4),
        _ => return None,
    })
}

fn plain_opcode(name: &str) -> Option<u8> {
    Some(match name {
        "i32.eqz" => 0x45,
        "i32.eq" => 0x46,
        "i32.ne" => 0x47,
        "i32.lt_s" => 0x48,
        "i32.lt_u" => 0x49,
        "i32.gt_s" => 0x4A,
        "i32.gt_u" => 0x4B,
        "i32.le_s" => 0x4C,
        "i32.le_u" => 0x4D,
        "i32.ge_s" => 0x4E,
        "i32.ge_u" => 0x4F,
        "i64.eqz" => 0x50,
        "i64.eq" => 0x51,
        "i64.ne" => 0x52,
        "i64.lt_s" => 0x53,
        "i64.lt_u" => 0x54,
        "i64.gt_s" => 0x55,
        "i64.gt_u" => 0x56,
        "i64.le_s" => 0x57,
        "i64.le_u" => 0x58,
        "i64.ge_s" => 0x59,
        "i64.ge_u" => 0x5A,
        "f32.eq" => 0x5B,
        "f32.ne" => 0x5C,
        "f32.lt" => 0x5D,
        "f32.gt" => 0x5E,
        "f32.le" => 0x5F,
        "f32.ge" => 0x60,
        "f64.eq" => 0x61,
        "f64.ne" => 0x62,
        "f64.lt" => 0x63,
        "f64.gt" => 0x64,
        "f64.le" => 0x65,
        "f64.ge" => 0x66,
        "i32.clz" => 0x67,
        "i32.ctz" => 0x68,
        "i32.popcnt" => 0x69,
        "i32.add" => 0x6A,
        "i32.sub" => 0x6B,
        "i32.mul" => 0x6C,
        "i32.div_s" => 0x6D,
        "i32.div_u" => 0x6E,
        "i32.rem_s" => 0x6F,
        "i32.rem_u" => 0x70,
        "i32.and" => 0x71,
        "i32.or" => 0x72,
        "i32.xor" => 0x73,
        "i32.shl" => 0x74,
        "i32.shr_s" => 0x75,
        "i32.shr_u" => 0x76,
        "i32.rotl" => 0x77,
        "i32.rotr" => 0x78,
        "i64.clz" => 0x79,
        "i64.ctz" => 0x7A,
        "i64.popcnt" => 0x7B,
        "i64.add" => 0x7C,
        "i64.sub" => 0x7D,
        "i64.mul" => 0x7E,
        "i64.div_s" => 0x7F,
        "i64.div_u" => 0x80,
        "i64.rem_s" => 0x81,
        "i64.rem_u" => 0x82,
        "i64.and" => 0x83,
        "i64.or" => 0x84,
        "i64.xor" => 0x85,
        "i64.shl" => 0x86,
        "i64.shr_s" => 0x87,
        "i64.shr_u" => 0x88,
        "i64.rotl" => 0x89,
        "i64.rotr" => 0x8A,
        "f32.abs" => 0x8B,
        "f32.neg" => 0x8C,
        "f32.ceil" => 0x8D,
        "f32.floor" => 0x8E,
        "f32.trunc" => 0x8F,
        "f32.nearest" => 0x90,
        "f32.sqrt" => 0x91,
        "f32.add" => 0x92,
        "f32.sub" => 0x93,
        "f32.mul" => 0x94,
        "f32.div" => 0x95,
        "f32.min" => 0x96,
        "f32.max" => 0x97,
        "f32.copysign" => 0x98,
        "f64.abs" => 0x99,
        "f64.neg" => 0x9A,
        "f64.ceil" => 0x9B,
        "f64.floor" => 0x9C,
        "f64.trunc" => 0x9D,
        "f64.nearest" => 0x9E,
        "f64.sqrt" => 0x9F,
        "f64.add" => 0xA0,
        "f64.sub" => 0xA1,
        "f64.mul" => 0xA2,
        "f64.div" => 0xA3,
        "f64.min" => 0xA4,
        "f64.max" => 0xA5,
        "f64.copysign" => 0xA6,
        "i32.wrap_i64" => 0xA7,
        "i32.trunc_f32_s" => 0xA8,
        "i32.trunc_f32_u" => 0xA9,
        "i32.trunc_f64_s" => 0xAA,
        "i32.trunc_f64_u" => 0xAB,
        "i64.extend_i32_s" => 0xAC,
        "i64.extend_i32_u" => 0xAD,
        "i64.trunc_f32_s" => 0xAE,
        "i64.trunc_f32_u" => 0xAF,
        "i64.trunc_f64_s" => 0xB0,
        "i64.trunc_f64_u" => 0xB1,
        "f32.convert_i32_s" => 0xB2,
        "f32.convert_i32_u" => 0xB3,
        "f32.convert_i64_s" => 0xB4,
        "f32.convert_i64_u" => 0xB5,
        "f32.demote_f64" => 0xB6,
        "f64.convert_i32_s" => 0xB7,
        "f64.convert_i32_u" => 0xB8,
        "f64.convert_i64_s" => 0xB9,
        "f64.convert_i64_u" => 0xBA,
        "f64.promote_f32" => 0xBB,
        "i32.reinterpret_f32" => 0xBC,
        "i64.reinterpret_f64" => 0xBD,
        "f32.reinterpret_i32" => 0xBE,
        "f64.reinterpret_i64" => 0xBF,
        "i32.extend8_s" => 0xC0,
        "i32.extend16_s" => 0xC1,
        "i64.extend8_s" => 0xC2,
        "i64.extend16_s" => 0xC3,
        "i64.extend32_s" => 0xC4,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile(source: &str) -> Result<Vec<u8>, WatError> {
        let tokens = lex_wast(source).map_err(|err| WatError::malformed(err.message))?;
        let sexps =
            parse_sexpressions(&tokens.tokens).map_err(|err| WatError::malformed(err.message))?;
        let Some(module) = sexps.first() else {
            return Err(WatError::malformed("unexpected token"));
        };
        compile_module_sexp(module)
    }

    fn lex_error(source: &str) -> Option<String> {
        lex_wast(source).err().map(|err| err.message)
    }

    #[test]
    fn field_diagnostics_precede_the_forward_type_scan() {
        // The forward-reference pass must not report a later type-section
        // problem before the in-order module-field diagnostic.
        assert_eq!(
            compile("(module (bogus) (type $t (func)) (type $t (func)))"),
            Err(WatError::malformed("unknown operator"))
        );
        assert_eq!(
            compile("(module (bogus) (rec nope))"),
            Err(WatError::malformed("unknown operator"))
        );
        assert_eq!(
            compile("(module (bogus) (type $t (func (param nope))))"),
            Err(WatError::malformed("unknown operator"))
        );
    }

    #[test]
    fn duplicate_type_identifiers_are_reported_in_source_order() {
        assert_eq!(
            compile("(module (type $t (func)) (type $t (func)))"),
            Err(WatError::malformed("duplicate identifier"))
        );
        assert_eq!(
            compile("(module (rec (type $t (func)) (type $t (func))))"),
            Err(WatError::malformed("duplicate identifier"))
        );
        assert!(compile("(module (type $t (func)) (type $u (func)))").is_ok());
    }

    #[test]
    fn singleton_sections_reject_duplicates() {
        assert_eq!(
            compile("(module (func) (start 0) (start 0))"),
            Err(WatError::malformed("multiple start sections"))
        );
        // A second data count section is trailing content in the binary
        // section order, mirroring the decoder's section-boundary message.
        assert_eq!(
            compile("(module (datacount 0) (datacount 0))"),
            Err(WatError::malformed("unexpected content after last section"))
        );
        assert!(compile("(module (data \"x\") (datacount 1))").is_ok());
    }

    #[test]
    fn malformed_digit_separators_are_lexical_errors() {
        assert_eq!(
            compile("(module (memory 1_))"),
            Err(WatError::malformed("unknown operator"))
        );
        assert_eq!(
            compile("(module (memory 0x_1))"),
            Err(WatError::malformed("unknown operator"))
        );
        assert_eq!(
            compile("(module (func (local.get 1__0)))"),
            Err(WatError::malformed("unknown operator"))
        );
        assert_eq!(
            compile("(module (func (local.get 1_)))"),
            Err(WatError::malformed("unknown operator"))
        );
    }

    #[test]
    fn index_and_limit_overflow_reports_the_conversion_range() {
        assert_eq!(
            compile("(module (func (local.get 4294967296)))"),
            Err(WatError::malformed("i32 constant out of range"))
        );
        assert_eq!(
            compile("(module (func (local.get 0x1_0000_0000)))"),
            Err(WatError::malformed("i32 constant out of range"))
        );
        assert_eq!(
            compile("(module (memory 0x1_0000_0000_0000_0000))"),
            Err(WatError::malformed("i64 constant out of range"))
        );
        assert_eq!(
            compile("(module (datacount 4294967296))"),
            Err(WatError::malformed("i32 constant out of range"))
        );
    }

    #[test]
    fn quoted_identifiers_keep_ascii_punctuation() {
        assert!(compile("(module (func $\"a,b\") (func (call $\"a,b\")))").is_ok());
        assert!(compile("(module (func $\"a b\") (func (call $\"a b\")))").is_ok());
        assert!(
            compile(
                "(module (func $!?@#a$%^&*-+_.:9'`|/\\<=>~) \
             (func (call $!?@#a$%^&*-+_.:9'`|/\\<=>~)))"
            )
            .is_ok()
        );
        // Punctuation outside the bare identifier grammar is not a bare name.
        assert_eq!(
            compile("(module (func $a,b))"),
            Err(WatError::malformed("unknown operator"))
        );
    }

    #[test]
    fn canonical_leb128_encodes_index_and_section_boundaries() {
        // Unsigned values use the shortest form at each 7-bit boundary; a
        // would-be sixth byte is never produced for u32.
        let mut out = Vec::new();
        uleb(&mut out, 0);
        uleb(&mut out, 0x7F);
        uleb(&mut out, 0x80);
        uleb(&mut out, u32::MAX);
        assert_eq!(out, [0x00, 0x7F, 0x80, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F]);

        // Signed values stop only when the remaining bits are a sign
        // extension, so -65 needs two bytes while 63 needs one.
        let mut signed = Vec::new();
        sleb(&mut signed, -1);
        sleb(&mut signed, -65);
        sleb(&mut signed, 63);
        assert_eq!(signed, [0x7F, 0xBF, 0x7F, 0x3F]);

        let mut wide = Vec::new();
        uleb64(&mut wide, u64::MAX);
        assert_eq!(
            wide,
            [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01]
        );
    }

    #[test]
    fn malformed_names_are_rejected_while_lexing() {
        assert_eq!(
            lex_error("(module (func $))").as_deref(),
            Some("empty identifier")
        );
        assert_eq!(
            lex_error("(module (func $\"\"))").as_deref(),
            Some("empty identifier")
        );
        assert_eq!(
            lex_error("(module (func $a,b))").as_deref(),
            Some("unknown operator")
        );
        assert_eq!(
            lex_error("(module (func $\"\\ef\"))").as_deref(),
            Some("malformed UTF-8 encoding")
        );
        // Whitespace separates distinct bare atoms, so this is not a lexical
        // identifier failure.
        assert!(lex_error("(module (func $a b))").is_none());
    }
}
