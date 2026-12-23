//! Pure-Rust WHATWG `WebIDL` parser supporting interfaces, dictionaries, enums, mixins,
//! `includes` statements, attributes, operations, constants, constructors, and extended attributes.
//!
//! Spec: WHATWG Web IDL Standard §2–§3, Appendix A (Grammar).

use std::collections::BTreeMap;
use std::fmt;

/// Parsed `WebIDL` document preserving definitions and deterministic lookup indices.
///
/// Spec: WHATWG Web IDL Appendix A (`Definitions`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdlDocument {
    /// Interfaces indexed by name (merged with any `partial interface` definitions).
    pub interfaces: BTreeMap<String, IdlInterface>,
    /// Namespaces indexed by name (merged with any `partial namespace` definitions).
    pub namespaces: BTreeMap<String, IdlInterface>,
    /// Interface mixins indexed by name.
    pub mixins: BTreeMap<String, IdlInterfaceMixin>,
    /// Dictionaries indexed by name.
    pub dictionaries: BTreeMap<String, IdlDictionary>,
    /// Enumerations indexed by name.
    pub enums: BTreeMap<String, IdlEnum>,
    /// Mixin inclusion statements (`target includes mixin;`), sorted deterministically.
    pub includes: Vec<IdlIncludes>,
    /// Callback function types indexed by name.
    pub callbacks: BTreeMap<String, IdlCallback>,
    /// Typedefs indexed by name.
    pub typedefs: BTreeMap<String, IdlTypedef>,
}

/// `WebIDL` `interface` definition.
///
/// Spec: WHATWG Web IDL §3.2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdlInterface {
    /// Interface identifier (for example `"Node"`).
    pub name: String,
    /// Optional inherited superclass name (for example `"EventTarget"`).
    pub inherits: Option<String>,
    /// Whether this declaration was introduced with `partial`.
    pub is_partial: bool,
    /// Whether this declaration is a `callback interface`.
    pub is_callback_interface: bool,
    /// Extended attributes attached to the interface declaration.
    pub ext_attrs: Vec<ExtendedAttribute>,
    /// Members declared on the interface.
    pub members: Vec<IdlInterfaceMember>,
}

/// `WebIDL` `interface mixin` definition.
///
/// Spec: WHATWG Web IDL §3.3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdlInterfaceMixin {
    /// Mixin identifier (for example `"ParentNode"`).
    pub name: String,
    /// Whether this declaration was introduced with `partial`.
    pub is_partial: bool,
    /// Extended attributes attached to the mixin.
    pub ext_attrs: Vec<ExtendedAttribute>,
    /// Members declared on the mixin.
    pub members: Vec<IdlInterfaceMember>,
}

/// `WebIDL` `includes` statement (`target includes mixin;`).
///
/// Spec: WHATWG Web IDL §3.4.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct IdlIncludes {
    /// Target interface name.
    pub target: String,
    /// Included mixin name.
    pub mixin: String,
}

/// `WebIDL` `dictionary` definition.
///
/// Spec: WHATWG Web IDL §3.5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdlDictionary {
    /// Dictionary identifier.
    pub name: String,
    /// Optional inherited parent dictionary.
    pub inherits: Option<String>,
    /// Whether this declaration was introduced with `partial`.
    pub is_partial: bool,
    /// Extended attributes attached to the dictionary.
    pub ext_attrs: Vec<ExtendedAttribute>,
    /// Fields declared in the dictionary.
    pub members: Vec<IdlDictionaryMember>,
}

/// Single member field of an [`IdlDictionary`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdlDictionaryMember {
    /// Field identifier.
    pub name: String,
    /// Field `WebIDL` type expression.
    pub idl_type: String,
    /// Whether marked `required`.
    pub required: bool,
    /// Optional default value text.
    pub default_value: Option<String>,
    /// Extended attributes on the field.
    pub ext_attrs: Vec<ExtendedAttribute>,
}

/// `WebIDL` `enum` definition.
///
/// Spec: WHATWG Web IDL §3.6.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdlEnum {
    /// Enum identifier.
    pub name: String,
    /// Extended attributes attached to the enum.
    pub ext_attrs: Vec<ExtendedAttribute>,
    /// Allowed string values in declaration order.
    pub values: Vec<String>,
}

/// `WebIDL` callback function type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdlCallback {
    /// Callback name.
    pub name: String,
    /// Return type.
    pub return_type: String,
    /// Arguments.
    pub arguments: Vec<IdlArgument>,
    /// Extended attributes.
    pub ext_attrs: Vec<ExtendedAttribute>,
}

/// `WebIDL` typedef.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdlTypedef {
    /// Typedef name.
    pub name: String,
    /// Aliased type expression.
    pub idl_type: String,
    /// Extended attributes.
    pub ext_attrs: Vec<ExtendedAttribute>,
}

/// Special operation keyword.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum IdlOperationSpecial {
    /// Regular operation.
    None,
    /// Indexed property getter.
    Getter,
    /// Indexed/named property setter.
    Setter,
    /// Property deleter.
    Deleter,
    /// String conversion behavior.
    Stringifier,
}

/// Member inside an interface or interface mixin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdlInterfaceMember {
    /// `const <type> <name> = <value>;`
    Const {
        /// Constant name.
        name: String,
        /// `WebIDL` constant type.
        idl_type: String,
        /// Constant literal value text.
        value: String,
        /// Extended attributes on the constant.
        ext_attrs: Vec<ExtendedAttribute>,
    },
    /// `[readonly] [inherit] attribute <type> <name>;`
    Attribute {
        /// Attribute identifier.
        name: String,
        /// `WebIDL` type string.
        idl_type: String,
        /// Whether marked `readonly`.
        readonly: bool,
        /// Whether marked `static`.
        is_static: bool,
        /// Extended attributes on the attribute.
        ext_attrs: Vec<ExtendedAttribute>,
    },
    /// `<return_type> <name>(<args>);`
    Operation {
        /// Operation name (empty for anonymous special operations).
        name: String,
        /// Return `WebIDL` type string.
        return_type: String,
        /// Parameter list.
        arguments: Vec<IdlArgument>,
        special: IdlOperationSpecial,
        /// Whether marked `static`.
        is_static: bool,
        /// Extended attributes on the operation.
        ext_attrs: Vec<ExtendedAttribute>,
    },
    /// `iterable<KeyType, ValueType>;` or `iterable<ValueType>;`
    Iterable {
        /// Optional key type for pair iterables.
        key_type: Option<String>,
        /// Value type.
        value_type: String,
        /// Extended attributes on the iterable declaration.
        ext_attrs: Vec<ExtendedAttribute>,
    },
    /// `async_iterable<...>;` or `async iterable<...>;`
    AsyncIterable {
        /// Optional key type for pair async iterables.
        key_type: Option<String>,
        /// Value type.
        value_type: String,
        /// Optional iterator factory arguments.
        arguments: Vec<IdlArgument>,
        /// Extended attributes on the declaration.
        ext_attrs: Vec<ExtendedAttribute>,
    },
    /// `[readonly] maplike<KeyType, ValueType>;`
    Maplike {
        /// Key type.
        key_type: String,
        /// Value type.
        value_type: String,
        /// Whether marked `readonly`.
        readonly: bool,
        /// Extended attributes on the declaration.
        ext_attrs: Vec<ExtendedAttribute>,
    },
    /// `[readonly] setlike<ValueType>;`
    Setlike {
        /// Value type.
        value_type: String,
        /// Whether marked `readonly`.
        readonly: bool,
        /// Extended attributes on the declaration.
        ext_attrs: Vec<ExtendedAttribute>,
    },
    /// `constructor(<args>);`
    Constructor {
        /// Constructor arguments.
        arguments: Vec<IdlArgument>,
        /// Extended attributes on the constructor.
        ext_attrs: Vec<ExtendedAttribute>,
    },
}

/// Operation or constructor argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdlArgument {
    /// Parameter name.
    pub name: String,
    /// Parameter `WebIDL` type string.
    pub idl_type: String,
    /// Whether marked `optional`.
    pub optional: bool,
    /// Whether variadic (`...`).
    pub variadic: bool,
    /// Optional default literal text.
    pub default_value: Option<String>,
    /// Extended attributes on the argument.
    pub ext_attrs: Vec<ExtendedAttribute>,
}

/// `WebIDL` extended attribute forms.
///
/// Spec: WHATWG Web IDL §3.10 & Appendix A (`ExtendedAttribute`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtendedAttribute {
    /// Bare marker such as `[CEReactions]`, `[SameObject]`, `[LegacyUnforgeable]`, `[DOMJIT]`.
    NoArgs(String),
    /// Single identifier value such as `[Exposed=Window]` or `[Global=Window]`.
    Ident {
        /// Extended attribute name.
        name: String,
        /// Assigned identifier or wildcard (`*`).
        value: String,
    },
    /// Identifier list such as `[Exposed=(Window, Worker)]` or `[DOMJIT=(Getter, Pure)]`.
    IdentList {
        /// Extended attribute name.
        name: String,
        /// Assigned list of identifiers.
        values: Vec<String>,
    },
    /// Argument list such as `[Constructor(optional DOMString type)]`.
    ArgList {
        /// Extended attribute name.
        name: String,
        /// Arguments inside parentheses.
        arguments: Vec<IdlArgument>,
    },
    /// Named argument list such as `[LegacyFactoryFunction=Option(optional DOMString text)]`.
    NamedArgList {
        /// Extended attribute name.
        name: String,
        /// Assigned identifier (for example `"Option"`).
        value: String,
        /// Arguments inside parentheses.
        arguments: Vec<IdlArgument>,
    },
}

/// Extracted `[DOMJIT]` metadata attached to an attribute or operation.
///
/// Spec: Aux Engine SPEC §9 & §14 (DOMJIT direct field/SoA inlining).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomJitDescriptor {
    /// Flags present inside `[DOMJIT]` or `[DOMJIT=(...)]` (for example `Getter`, `Pure`, `SoaSlot`).
    pub flags: Vec<String>,
}

/// Inspects an extended-attribute slice for `[CEReactions]`.
#[must_use]
pub fn has_ce_reactions(attrs: &[ExtendedAttribute]) -> bool {
    attrs
        .iter()
        .any(|a| matches!(a, ExtendedAttribute::NoArgs(name) if name == "CEReactions"))
}

/// Inspects an extended-attribute slice for `[SameObject]`.
#[must_use]
pub fn has_same_object(attrs: &[ExtendedAttribute]) -> bool {
    attrs
        .iter()
        .any(|a| matches!(a, ExtendedAttribute::NoArgs(name) if name == "SameObject"))
}

/// Inspects an extended-attribute slice for `[LegacyUnforgeable]`.
#[must_use]
pub fn has_legacy_unforgeable(attrs: &[ExtendedAttribute]) -> bool {
    attrs
        .iter()
        .any(|a| matches!(a, ExtendedAttribute::NoArgs(name) if name == "LegacyUnforgeable"))
}

/// Extracts all exposure targets declared via `[Exposed=...]`.
#[must_use]
pub fn exposed_targets(attrs: &[ExtendedAttribute]) -> Vec<String> {
    for attr in attrs {
        match attr {
            ExtendedAttribute::Ident { name, value } if name == "Exposed" => {
                return vec![value.clone()];
            }
            ExtendedAttribute::IdentList { name, values } if name == "Exposed" => {
                return values.clone();
            }
            _ => {}
        }
    }
    Vec::new()
}

/// Extracts Aux Engine `[DOMJIT]` intrinsic descriptor if present.
#[must_use]
pub fn domjit_descriptor(attrs: &[ExtendedAttribute]) -> Option<DomJitDescriptor> {
    for attr in attrs {
        match attr {
            ExtendedAttribute::NoArgs(name) if name == "DOMJIT" => {
                return Some(DomJitDescriptor { flags: Vec::new() });
            }
            ExtendedAttribute::Ident { name, value } if name == "DOMJIT" => {
                return Some(DomJitDescriptor {
                    flags: vec![value.clone()],
                });
            }
            ExtendedAttribute::IdentList { name, values } if name == "DOMJIT" => {
                return Some(DomJitDescriptor {
                    flags: values.clone(),
                });
            }
            _ => {}
        }
    }
    None
}

/// Error returned while lexing or parsing `WebIDL` source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebIdlError {
    /// 1-based line number where the error occurred.
    pub line: usize,
    /// Human-readable error explanation.
    pub message: String,
}

impl WebIdlError {
    fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for WebIdlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "WebIDL parse error at line {}: {}",
            self.line, self.message
        )
    }
}

impl std::error::Error for WebIdlError {}

/// Parses `WebIDL` source text into a deterministic [`IdlDocument`].
///
/// Spec: WHATWG Web IDL §2–§3, Appendix A.
///
/// # Errors
/// Returns [`WebIdlError`] if the input contains malformed syntax or unexpected tokens.
pub fn parse_webidl(source: &str) -> Result<IdlDocument, WebIdlError> {
    let tokens = tokenize(source)?;
    let mut parser = Parser { tokens, pos: 0 };
    parser.parse_document()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Token {
    kind: TokenKind,
    line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenKind {
    Ident(String),
    StringLit(String),
    Number(String),
    Symbol(String),
}

fn skip_block_comment(bytes: &[u8], start: usize, line: &mut usize) -> Result<usize, WebIdlError> {
    let start_line = *line;
    let mut idx = start + 2;
    while idx + 1 < bytes.len() {
        if bytes[idx] == b'\n' {
            *line += 1;
        }
        if bytes[idx] == b'*' && bytes[idx + 1] == b'/' {
            return Ok(idx + 2);
        }
        idx += 1;
    }
    Err(WebIdlError::new(start_line, "unterminated block comment"))
}

fn tokenize(source: &str) -> Result<Vec<Token>, WebIdlError> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut idx = 0;
    let mut line = 1usize;

    while idx < bytes.len() {
        let b = bytes[idx];
        if b == b'\n' {
            line += 1;
            idx += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            idx += 1;
            continue;
        }
        if b == b'/' && bytes.get(idx + 1) == Some(&b'/') {
            idx += 2;
            while idx < bytes.len() && bytes[idx] != b'\n' {
                idx += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(idx + 1) == Some(&b'*') {
            idx = skip_block_comment(bytes, idx, &mut line)?;
            continue;
        }
        if b == b'\'' {
            let start = idx + 1;
            idx += 1;
            while idx < bytes.len() && bytes[idx] != b'\'' {
                idx += 1;
            }
            idx += 1;
            tokens.push(Token {
                kind: TokenKind::StringLit(source[start..idx.saturating_sub(1)].to_owned()),
                line,
            });
            continue;
        }
        if b == b'"' {
            let (lit, next_idx) = lex_string(source, idx, line)?;
            tokens.push(Token {
                kind: TokenKind::StringLit(lit),
                line,
            });
            idx = next_idx;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = idx;
            while idx < bytes.len()
                && (bytes[idx].is_ascii_alphanumeric() || matches!(bytes[idx], b'_' | b'-'))
            {
                idx += 1;
            }
            tokens.push(Token {
                kind: TokenKind::Ident(source[start..idx].to_owned()),
                line,
            });
            continue;
        }
        if b.is_ascii_digit() || (b == b'-' && bytes.get(idx + 1).is_some_and(u8::is_ascii_digit)) {
            let start = idx;
            idx += 1;
            while idx < bytes.len()
                && (bytes[idx].is_ascii_alphanumeric() || matches!(bytes[idx], b'.' | b'+' | b'-'))
            {
                idx += 1;
            }
            tokens.push(Token {
                kind: TokenKind::Number(source[start..idx].to_owned()),
                line,
            });
            continue;
        }
        if bytes.get(idx..idx + 3) == Some(b"...") {
            tokens.push(Token {
                kind: TokenKind::Symbol("...".to_owned()),
                line,
            });
            idx += 3;
            continue;
        }
        if is_single_symbol(b) {
            tokens.push(Token {
                kind: TokenKind::Symbol(source[idx..=idx].to_owned()),
                line,
            });
            idx += 1;
            continue;
        }
        return Err(WebIdlError::new(
            line,
            format!("unexpected character 0x{b:02x} in WebIDL"),
        ));
    }

    Ok(tokens)
}

const fn is_single_symbol(b: u8) -> bool {
    matches!(
        b,
        b'{' | b'}'
            | b'('
            | b')'
            | b'['
            | b']'
            | b'<'
            | b'>'
            | b';'
            | b','
            | b':'
            | b'='
            | b'?'
            | b'*'
            | b'.'
            | b'-'
    )
}

fn lex_string(source: &str, start: usize, line: usize) -> Result<(String, usize), WebIdlError> {
    let bytes = source.as_bytes();
    let mut idx = start + 1;
    let mut out = String::new();
    while idx < bytes.len() {
        let ch = source[idx..]
            .chars()
            .next()
            .ok_or_else(|| WebIdlError::new(line, "unterminated string literal"))?;
        if ch == '"' {
            return Ok((out, idx + 1));
        }
        if ch == '\n' {
            return Err(WebIdlError::new(line, "unterminated string literal"));
        }
        if ch == '\\' {
            idx += 1;
            let escaped = source[idx..]
                .chars()
                .next()
                .ok_or_else(|| WebIdlError::new(line, "unterminated escape in string"))?;
            out.push(escaped);
            idx += escaped.len_utf8();
            continue;
        }
        out.push(ch);
        idx += ch.len_utf8();
    }
    Err(WebIdlError::new(line, "unterminated string literal"))
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn current_line(&self) -> usize {
        self.peek()
            .or_else(|| self.tokens.last())
            .map_or(1, |t| t.line)
    }

    fn eat_symbol(&mut self, expected: &str) -> bool {
        if matches!(self.peek(), Some(Token { kind: TokenKind::Symbol(s), .. }) if s == expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_symbol(&mut self, expected: &str) -> Result<(), WebIdlError> {
        if self.eat_symbol(expected) {
            Ok(())
        } else {
            Err(WebIdlError::new(
                self.current_line(),
                format!("expected '{expected}'"),
            ))
        }
    }

    fn eat_keyword(&mut self, kw: &str) -> bool {
        if matches!(self.peek(), Some(Token { kind: TokenKind::Ident(s), .. }) if s == kw) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_ident(&mut self) -> Result<String, WebIdlError> {
        if let Some(Token {
            kind: TokenKind::Ident(name),
            ..
        }) = self.peek().cloned()
        {
            self.pos += 1;
            Ok(name)
        } else {
            Err(WebIdlError::new(
                self.current_line(),
                "expected WebIDL identifier",
            ))
        }
    }

    fn expect_string(&mut self) -> Result<String, WebIdlError> {
        if let Some(Token {
            kind: TokenKind::StringLit(val),
            ..
        }) = self.peek().cloned()
        {
            self.pos += 1;
            Ok(val)
        } else {
            Err(WebIdlError::new(
                self.current_line(),
                "expected string literal",
            ))
        }
    }

    fn parse_document(&mut self) -> Result<IdlDocument, WebIdlError> {
        let mut doc = IdlDocument::default();
        while self.peek().is_some() {
            let ext_attrs = self.parse_extended_attributes()?;
            let is_partial = self.eat_keyword("partial");

            if self.eat_keyword("interface") {
                if self.eat_keyword("mixin") {
                    let mixin = self.parse_mixin(is_partial, ext_attrs)?;
                    if let Some(existing) = doc.mixins.get_mut(&mixin.name) {
                        if existing.is_partial && !mixin.is_partial {
                            existing.is_partial = false;
                            let mut merged_ext = mixin.ext_attrs;
                            merged_ext.append(&mut existing.ext_attrs);
                            existing.ext_attrs = merged_ext;
                        } else {
                            existing.ext_attrs.extend(mixin.ext_attrs);
                        }
                        existing.members.extend(mixin.members);
                    } else {
                        doc.mixins.insert(mixin.name.clone(), mixin);
                    }
                } else {
                    let iface = self.parse_interface(is_partial, false, ext_attrs)?;
                    merge_interface(&mut doc.interfaces, iface);
                }
            } else if self.eat_keyword("namespace") {
                let ns = self.parse_interface(is_partial, false, ext_attrs)?;
                merge_interface(&mut doc.namespaces, ns);
            } else if self.eat_keyword("dictionary") {
                let dict = self.parse_dictionary(is_partial, ext_attrs)?;
                if let Some(existing) = doc.dictionaries.get_mut(&dict.name) {
                    if existing.is_partial && !dict.is_partial {
                        existing.is_partial = false;
                        existing.inherits = dict.inherits;
                        let mut merged_ext = dict.ext_attrs;
                        merged_ext.append(&mut existing.ext_attrs);
                        existing.ext_attrs = merged_ext;
                    } else {
                        existing.ext_attrs.extend(dict.ext_attrs);
                    }
                    existing.members.extend(dict.members);
                } else {
                    doc.dictionaries.insert(dict.name.clone(), dict);
                }
            } else if self.eat_keyword("enum") {
                let en = self.parse_enum(ext_attrs)?;
                doc.enums.insert(en.name.clone(), en);
            } else if self.eat_keyword("callback") {
                if self.eat_keyword("interface") {
                    let iface = self.parse_interface(is_partial, true, ext_attrs)?;
                    merge_interface(&mut doc.interfaces, iface);
                } else {
                    let callback = self.parse_callback(ext_attrs)?;
                    doc.callbacks.insert(callback.name.clone(), callback);
                }
            } else if self.eat_keyword("typedef") {
                let typedef = self.parse_typedef(ext_attrs)?;
                doc.typedefs.insert(typedef.name.clone(), typedef);
            } else if !is_partial && ext_attrs.is_empty() {
                let target = self.expect_ident()?;
                if self.eat_keyword("includes") {
                    let mixin = self.expect_ident()?;
                    self.expect_symbol(";")?;
                    doc.includes.push(IdlIncludes { target, mixin });
                } else {
                    return Err(WebIdlError::new(
                        self.current_line(),
                        format!("unexpected top-level declaration starting with '{target}'"),
                    ));
                }
            } else {
                return Err(WebIdlError::new(
                    self.current_line(),
                    "unexpected top-level WebIDL definition",
                ));
            }
        }
        doc.includes.sort();
        Ok(doc)
    }

    fn parse_extended_attributes(&mut self) -> Result<Vec<ExtendedAttribute>, WebIdlError> {
        if !self.eat_symbol("[") {
            return Ok(Vec::new());
        }
        let mut attrs = Vec::new();
        loop {
            let name = self.expect_ident()?;
            if self.eat_symbol("=") {
                if self.eat_symbol("(") {
                    let mut values = Vec::new();
                    loop {
                        values.push(self.parse_ext_attr_value()?);
                        if !self.eat_symbol(",") {
                            break;
                        }
                    }
                    self.expect_symbol(")")?;
                    attrs.push(ExtendedAttribute::IdentList { name, values });
                } else {
                    let value = self.parse_ext_attr_value()?;
                    if self.peek_symbol("(") {
                        let arguments = self.parse_argument_list()?;
                        attrs.push(ExtendedAttribute::NamedArgList {
                            name,
                            value,
                            arguments,
                        });
                    } else {
                        attrs.push(ExtendedAttribute::Ident { name, value });
                    }
                }
            } else if self.peek_symbol("(") {
                let arguments = self.parse_argument_list()?;
                attrs.push(ExtendedAttribute::ArgList { name, arguments });
            } else {
                attrs.push(ExtendedAttribute::NoArgs(name));
            }
            if !self.eat_symbol(",") {
                break;
            }
        }
        self.expect_symbol("]")?;
        Ok(attrs)
    }

    fn peek_symbol(&self, expected: &str) -> bool {
        matches!(self.peek(), Some(Token { kind: TokenKind::Symbol(s), .. }) if s == expected)
    }

    fn parse_ext_attr_value(&mut self) -> Result<String, WebIdlError> {
        if self.eat_symbol("*") {
            return Ok("*".to_owned());
        }
        match self.peek().cloned() {
            Some(Token {
                kind: TokenKind::Ident(s) | TokenKind::Number(s) | TokenKind::StringLit(s),
                ..
            }) => {
                self.pos += 1;
                Ok(s)
            }
            _ => Err(WebIdlError::new(
                self.current_line(),
                "expected WebIDL extended attribute value",
            )),
        }
    }

    fn parse_callback(
        &mut self,
        ext_attrs: Vec<ExtendedAttribute>,
    ) -> Result<IdlCallback, WebIdlError> {
        let name = self.expect_ident()?;
        self.expect_symbol("=")?;
        let return_type = self.parse_type()?;
        let arguments = self.parse_argument_list()?;
        self.expect_symbol(";")?;
        Ok(IdlCallback {
            name,
            return_type,
            arguments,
            ext_attrs,
        })
    }

    fn parse_typedef(
        &mut self,
        ext_attrs: Vec<ExtendedAttribute>,
    ) -> Result<IdlTypedef, WebIdlError> {
        let idl_type = self.parse_type()?;
        let name = self.expect_ident()?;
        self.expect_symbol(";")?;
        Ok(IdlTypedef {
            name,
            idl_type,
            ext_attrs,
        })
    }

    fn parse_interface(
        &mut self,
        is_partial: bool,
        is_callback_interface: bool,
        ext_attrs: Vec<ExtendedAttribute>,
    ) -> Result<IdlInterface, WebIdlError> {
        let name = self.expect_ident()?;
        let inherits = if self.eat_symbol(":") {
            Some(self.expect_ident()?)
        } else {
            None
        };
        let members = self.parse_member_block()?;
        Ok(IdlInterface {
            name,
            inherits,
            is_partial,
            is_callback_interface,
            ext_attrs,
            members,
        })
    }

    fn parse_mixin(
        &mut self,
        is_partial: bool,
        ext_attrs: Vec<ExtendedAttribute>,
    ) -> Result<IdlInterfaceMixin, WebIdlError> {
        let name = self.expect_ident()?;
        let members = self.parse_member_block()?;
        Ok(IdlInterfaceMixin {
            name,
            is_partial,
            ext_attrs,
            members,
        })
    }

    fn parse_member_block(&mut self) -> Result<Vec<IdlInterfaceMember>, WebIdlError> {
        self.expect_symbol("{")?;
        let mut members = Vec::new();
        while !self.eat_symbol("}") {
            let ext_attrs = self.parse_extended_attributes()?;
            members.push(self.parse_interface_member(ext_attrs)?);
        }
        self.expect_symbol(";")?;
        Ok(members)
    }

    /// The iterable/async-iterable/constructor/const arms of
    /// [`Self::parse_interface_member`]; hands `ext_attrs` back when no such
    /// member starts here.
    fn parse_iterable_ctor_or_const(
        &mut self,
        ext_attrs: Vec<ExtendedAttribute>,
    ) -> Result<ParsedMemberOrAttrs, WebIdlError> {
        if self.eat_keyword("async_iterable")
            || (self.eat_keyword("async") && self.eat_keyword("iterable"))
        {
            self.expect_symbol("<")?;
            let first = self.parse_type()?;
            let (key_type, value_type) = if self.eat_symbol(",") {
                (Some(first), self.parse_type()?)
            } else {
                (None, first)
            };
            self.expect_symbol(">")?;
            let arguments = if self.peek_symbol("(") {
                self.parse_argument_list()?
            } else {
                Vec::new()
            };
            self.expect_symbol(";")?;
            return Ok(Ok(IdlInterfaceMember::AsyncIterable {
                key_type,
                value_type,
                arguments,
                ext_attrs,
            }));
        }
        if self.eat_keyword("iterable") {
            self.expect_symbol("<")?;
            let first = self.parse_type()?;
            let (key_type, value_type) = if self.eat_symbol(",") {
                (Some(first), self.parse_type()?)
            } else {
                (None, first)
            };
            self.expect_symbol(">")?;
            self.expect_symbol(";")?;
            return Ok(Ok(IdlInterfaceMember::Iterable {
                key_type,
                value_type,
                ext_attrs,
            }));
        }
        if self.eat_keyword("constructor") {
            let arguments = self.parse_argument_list()?;
            self.expect_symbol(";")?;
            return Ok(Ok(IdlInterfaceMember::Constructor {
                arguments,
                ext_attrs,
            }));
        }
        if self.eat_keyword("const") {
            let idl_type = self.parse_type()?;
            let name = self.expect_ident()?;
            self.expect_symbol("=")?;
            let value = self.parse_default_value()?;
            self.expect_symbol(";")?;
            return Ok(Ok(IdlInterfaceMember::Const {
                name,
                idl_type,
                value,
                ext_attrs,
            }));
        }

        Ok(Err(ext_attrs))
    }

    fn parse_interface_member(
        &mut self,
        ext_attrs: Vec<ExtendedAttribute>,
    ) -> Result<IdlInterfaceMember, WebIdlError> {
        let ext_attrs = match self.parse_iterable_ctor_or_const(ext_attrs)? {
            Ok(member) => return Ok(member),
            Err(ext_attrs) => ext_attrs,
        };

        let mut special = IdlOperationSpecial::None;
        loop {
            if self.eat_keyword("getter") {
                special = IdlOperationSpecial::Getter;
            } else if self.eat_keyword("setter") {
                special = IdlOperationSpecial::Setter;
            } else if self.eat_keyword("deleter") {
                special = IdlOperationSpecial::Deleter;
            } else if self.eat_keyword("stringifier") {
                special = IdlOperationSpecial::Stringifier;
            } else if self.eat_keyword("creator") || self.eat_keyword("legacycaller") {
                // Legacy specials are consumed and ignored.
            } else {
                break;
            }
        }
        if special == IdlOperationSpecial::Stringifier && self.eat_symbol(";") {
            return Ok(IdlInterfaceMember::Operation {
                name: String::new(),
                return_type: "DOMString".to_owned(),
                arguments: Vec::new(),
                special,
                is_static: false,
                ext_attrs,
            });
        }
        let is_static = self.eat_keyword("static");
        let readonly = self.eat_keyword("readonly");
        let _inherit = self.eat_keyword("inherit");

        if self.eat_keyword("maplike") {
            self.expect_symbol("<")?;
            let key_type = self.parse_type()?;
            self.expect_symbol(",")?;
            let value_type = self.parse_type()?;
            self.expect_symbol(">")?;
            self.expect_symbol(";")?;
            return Ok(IdlInterfaceMember::Maplike {
                key_type,
                value_type,
                readonly,
                ext_attrs,
            });
        }
        if self.eat_keyword("setlike") {
            self.expect_symbol("<")?;
            let value_type = self.parse_type()?;
            self.expect_symbol(">")?;
            self.expect_symbol(";")?;
            return Ok(IdlInterfaceMember::Setlike {
                value_type,
                readonly,
                ext_attrs,
            });
        }

        if self.eat_keyword("attribute") {
            let idl_type = self.parse_type()?;
            let name = self.expect_ident()?;
            self.expect_symbol(";")?;
            return Ok(IdlInterfaceMember::Attribute {
                name,
                idl_type,
                readonly,
                is_static,
                ext_attrs,
            });
        }

        let return_type = self.parse_type()?;
        let name = if matches!(
            self.peek(),
            Some(Token {
                kind: TokenKind::Ident(_),
                ..
            })
        ) {
            self.expect_ident()?
        } else {
            String::new()
        };
        let arguments = self.parse_argument_list()?;
        self.expect_symbol(";")?;
        Ok(IdlInterfaceMember::Operation {
            name,
            return_type,
            arguments,
            special,
            is_static,
            ext_attrs,
        })
    }

    fn parse_dictionary(
        &mut self,
        is_partial: bool,
        ext_attrs: Vec<ExtendedAttribute>,
    ) -> Result<IdlDictionary, WebIdlError> {
        let name = self.expect_ident()?;
        let inherits = if self.eat_symbol(":") {
            Some(self.expect_ident()?)
        } else {
            None
        };
        self.expect_symbol("{")?;
        let mut members = Vec::new();
        while !self.eat_symbol("}") {
            let member_ext = self.parse_extended_attributes()?;
            let required = self.eat_keyword("required");
            let idl_type = self.parse_type()?;
            let field_name = self.expect_ident()?;
            let default_value = if self.eat_symbol("=") {
                Some(self.parse_default_value()?)
            } else {
                None
            };
            self.expect_symbol(";")?;
            members.push(IdlDictionaryMember {
                name: field_name,
                idl_type,
                required,
                default_value,
                ext_attrs: member_ext,
            });
        }
        self.expect_symbol(";")?;
        Ok(IdlDictionary {
            name,
            inherits,
            is_partial,
            ext_attrs,
            members,
        })
    }

    fn parse_enum(&mut self, ext_attrs: Vec<ExtendedAttribute>) -> Result<IdlEnum, WebIdlError> {
        let name = self.expect_ident()?;
        self.expect_symbol("{")?;
        let mut values = Vec::new();
        while !self.eat_symbol("}") {
            values.push(self.expect_string()?);
            if !self.eat_symbol(",") {
                self.expect_symbol("}")?;
                break;
            }
        }
        self.expect_symbol(";")?;
        Ok(IdlEnum {
            name,
            ext_attrs,
            values,
        })
    }

    fn parse_argument_list(&mut self) -> Result<Vec<IdlArgument>, WebIdlError> {
        self.expect_symbol("(")?;
        let mut args = Vec::new();
        if self.eat_symbol(")") {
            return Ok(args);
        }
        loop {
            let ext_attrs = self.parse_extended_attributes()?;
            let optional = self.eat_keyword("optional");
            let idl_type = self.parse_type()?;
            let variadic = self.eat_symbol("...");
            let name = self.expect_ident()?;
            let default_value = if self.eat_symbol("=") {
                Some(self.parse_default_value()?)
            } else {
                None
            };
            args.push(IdlArgument {
                name,
                idl_type,
                optional,
                variadic,
                default_value,
                ext_attrs,
            });
            if !self.eat_symbol(",") {
                break;
            }
        }
        self.expect_symbol(")")?;
        Ok(args)
    }

    fn parse_type(&mut self) -> Result<String, WebIdlError> {
        let _type_ext_attrs = self.parse_extended_attributes()?;
        let mut out = if self.eat_symbol("(") {
            let mut members = Vec::new();
            loop {
                members.push(self.parse_type()?);
                if !self.eat_keyword("or") {
                    break;
                }
            }
            self.expect_symbol(")")?;
            format!("({})", members.join(" or "))
        } else {
            self.parse_single_type()?
        };
        if self.eat_symbol("?") {
            out.push('?');
        }
        Ok(out)
    }

    fn parse_single_type(&mut self) -> Result<String, WebIdlError> {
        let first = self.expect_ident()?;
        if first == "unsigned" {
            let second = self.expect_ident()?;
            if second == "long" && self.eat_keyword("long") {
                return Ok("unsigned long long".to_owned());
            }
            return Ok(format!("unsigned {second}"));
        }
        if first == "unrestricted" {
            let second = self.expect_ident()?;
            return Ok(format!("unrestricted {second}"));
        }
        if first == "long" && self.eat_keyword("long") {
            return Ok("long long".to_owned());
        }
        if self.eat_symbol("<") {
            let mut type_args = Vec::new();
            loop {
                type_args.push(self.parse_type()?);
                if !self.eat_symbol(",") {
                    break;
                }
            }
            self.expect_symbol(">")?;
            return Ok(format!("{first}<{}>", type_args.join(", ")));
        }
        Ok(first)
    }

    fn parse_default_value(&mut self) -> Result<String, WebIdlError> {
        if self.eat_symbol("{") {
            self.expect_symbol("}")?;
            return Ok("{}".to_owned());
        }
        if self.eat_symbol("[") {
            self.expect_symbol("]")?;
            return Ok("[]".to_owned());
        }
        if self.eat_symbol("-") {
            let ident = self.expect_ident()?;
            return Ok(format!("-{ident}"));
        }
        match self.peek().cloned() {
            Some(Token {
                kind: TokenKind::Ident(s) | TokenKind::Number(s),
                ..
            }) => {
                self.pos += 1;
                Ok(s)
            }
            Some(Token {
                kind: TokenKind::StringLit(s),
                ..
            }) => {
                self.pos += 1;
                Ok(format!("\"{s}\""))
            }
            _ => Err(WebIdlError::new(
                self.current_line(),
                "expected WebIDL default or constant value",
            )),
        }
    }
}

/// Merges a parsed interface or namespace into `target`, preserving base
/// inheritance and `ext_attrs` order even when a `partial` appears first.
fn merge_interface(target: &mut BTreeMap<String, IdlInterface>, iface: IdlInterface) {
    if let Some(existing) = target.get_mut(&iface.name) {
        if existing.is_partial && !iface.is_partial {
            existing.is_partial = false;
            existing.is_callback_interface = iface.is_callback_interface;
            existing.inherits = iface.inherits;
            let mut merged_ext = iface.ext_attrs;
            merged_ext.append(&mut existing.ext_attrs);
            existing.ext_attrs = merged_ext;
        } else {
            existing.ext_attrs.extend(iface.ext_attrs);
        }
        existing.members.extend(iface.members);
    } else {
        target.insert(iface.name.clone(), iface);
    }
}

/// A parsed interface member, or the extended attributes handed back when the
/// production did not start at the cursor.
type ParsedMemberOrAttrs = Result<IdlInterfaceMember, Vec<ExtendedAttribute>>;

/// Merges `source` into `dest` across multiple `WebIDL` files while preserving
/// base declarations regardless of file order.
pub fn merge_idl_documents(dest: &mut IdlDocument, source: IdlDocument) {
    for (_, iface) in source.interfaces {
        merge_interface(&mut dest.interfaces, iface);
    }
    for (_, ns) in source.namespaces {
        merge_interface(&mut dest.namespaces, ns);
    }
    for (name, mixin) in source.mixins {
        if let Some(existing) = dest.mixins.get_mut(&name) {
            if existing.is_partial && !mixin.is_partial {
                existing.is_partial = false;
                let mut merged_ext = mixin.ext_attrs;
                merged_ext.append(&mut existing.ext_attrs);
                existing.ext_attrs = merged_ext;
            } else {
                existing.ext_attrs.extend(mixin.ext_attrs);
            }
            existing.members.extend(mixin.members);
        } else {
            dest.mixins.insert(name, mixin);
        }
    }
    for (name, dict) in source.dictionaries {
        if let Some(existing) = dest.dictionaries.get_mut(&name) {
            if existing.is_partial && !dict.is_partial {
                existing.is_partial = false;
                existing.inherits = dict.inherits;
                let mut merged_ext = dict.ext_attrs;
                merged_ext.append(&mut existing.ext_attrs);
                existing.ext_attrs = merged_ext;
            } else {
                existing.ext_attrs.extend(dict.ext_attrs);
            }
            existing.members.extend(dict.members);
        } else {
            dest.dictionaries.insert(name, dict);
        }
    }
    dest.enums.extend(source.enums);
    dest.callbacks.extend(source.callbacks);
    dest.typedefs.extend(source.typedefs);
    dest.includes.extend(source.includes);
    dest.includes.sort();
    dest.includes.dedup();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_interfaces_mixins_dicts_enums_and_ext_attrs() -> Result<(), WebIdlError> {
        let src = r#"
            enum ShadowRootMode { "open", "closed" };
            dictionary ShadowRootInit {
                required ShadowRootMode mode;
                boolean delegatesFocus = false;
            };
            interface mixin ParentNode {
                [DOMJIT=(Getter, SoaSlot)] readonly attribute Element? firstElementChild;
            };
            [Exposed=(Window, Worker)]
            interface Element : Node {
                [CEReactions, DOMJIT=(Getter, SoaAttr)] attribute DOMString id;
                [SameObject] readonly attribute DOMTokenList classList;
                [LegacyUnforgeable] readonly attribute Location? location;
                ShadowRoot attachShadow(ShadowRootInit init);
            };
            Element includes ParentNode;
        "#;

        let doc = parse_webidl(src)?;
        assert_eq!(doc.enums.len(), 1);
        assert_eq!(doc.dictionaries.len(), 1);
        assert_eq!(doc.mixins.len(), 1);
        assert_eq!(doc.includes.len(), 1);

        let element = doc
            .interfaces
            .get("Element")
            .ok_or_else(|| WebIdlError::new(1, "missing Element"))?;
        assert_eq!(element.inherits.as_deref(), Some("Node"));
        assert_eq!(
            exposed_targets(&element.ext_attrs),
            vec!["Window".to_owned(), "Worker".to_owned()]
        );

        let Some(IdlInterfaceMember::Attribute { ext_attrs, .. }) = element.members.first() else {
            return Err(WebIdlError::new(1, "expected id attribute"));
        };
        assert!(has_ce_reactions(ext_attrs));
        assert_eq!(
            domjit_descriptor(ext_attrs),
            Some(DomJitDescriptor {
                flags: vec!["Getter".to_owned(), "SoaAttr".to_owned()],
            })
        );
        Ok(())
    }

    #[test]
    fn parses_getter_iterable_merges_partial_mixins_and_preserves_overloads()
    -> Result<(), WebIdlError> {
        let src = r"
            interface mixin Rows { getter DOMString? key(unsigned long index); };
            partial interface mixin Rows { iterable<Node>; undefined scan(); undefined scan(unsigned long limit); };
            interface Table { undefined plain(); };
            Table includes Rows;
        ";
        let doc = parse_webidl(src)?;
        let mixin = doc
            .mixins
            .get("Rows")
            .ok_or_else(|| WebIdlError::new(1, "missing Rows"))?;
        assert_eq!(mixin.members.len(), 4);
        assert!(mixin.members.iter().any(|m| matches!(m, IdlInterfaceMember::Operation { special: IdlOperationSpecial::Getter, return_type, .. } if return_type == "DOMString?")));
        assert!(mixin.members.iter().any(
            |m| matches!(m, IdlInterfaceMember::Iterable { value_type, .. } if value_type == "Node")
        ));
        let overloads = mixin
            .members
            .iter()
            .filter(|m| matches!(m, IdlInterfaceMember::Operation { name, .. } if name == "scan"))
            .count();
        assert_eq!(overloads, 2);
        Ok(())
    }
}
