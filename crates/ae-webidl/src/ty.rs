//! Typed `WebIDL` type expressions and stable `SoA` column ids.
//!
//! Spec: WHATWG Web IDL §2.2 (type grammar).

use std::fmt;

/// Stable `SoA` column addressed by a `DOMJIT` intrinsic.
///
/// The numeric offset is the column index a later `DOMJIT` lowering loads. It is not a
/// byte offset into a `JS` object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoaField {
    /// `parentNode`
    Parent,
    /// `firstChild`
    FirstChild,
    /// `lastChild`
    LastChild,
    /// `previousSibling`
    PreviousSibling,
    /// `nextSibling`
    NextSibling,
    /// `ownerDocument`
    OwnerDocument,
    /// `parentElement`
    ParentElement,
    /// `firstElementChild`
    FirstElementChild,
    /// `lastElementChild`
    LastElementChild,
    /// `childElementCount`
    ChildElementCount,
    /// `nodeType`
    NodeType,
    /// `nodeName`
    NodeName,
    /// `isConnected`
    IsConnected,
    /// `namespaceURI`
    NamespaceUri,
    /// `prefix`
    Prefix,
    /// `localName`
    LocalName,
    /// `tagName`
    TagName,
    /// `id`
    Id,
    /// `className`
    ClassName,
    /// `documentElement`
    DocumentElement,
    /// Attribute storage addressed by name (`getAttribute` / `hasAttribute`).
    Attribute,
    /// `getElementById` id index.
    IdIndex,
}

impl SoaField {
    /// Column index used as the `DOMJIT` field offset.
    #[must_use]
    pub const fn offset(self) -> u16 {
        match self {
            Self::Parent => 0,
            Self::FirstChild => 1,
            Self::LastChild => 2,
            Self::PreviousSibling => 3,
            Self::NextSibling => 4,
            Self::OwnerDocument => 5,
            Self::ParentElement => 6,
            Self::FirstElementChild => 7,
            Self::LastElementChild => 8,
            Self::ChildElementCount => 9,
            Self::NodeType => 10,
            Self::NodeName => 11,
            Self::IsConnected => 12,
            Self::NamespaceUri => 13,
            Self::Prefix => 14,
            Self::LocalName => 15,
            Self::TagName => 16,
            Self::Id => 17,
            Self::ClassName => 18,
            Self::DocumentElement => 19,
            Self::Attribute => 20,
            Self::IdIndex => 21,
        }
    }

    /// Maps a `DOMJIT` member name and access flag onto a column.
    ///
    /// `access` is `slot`, `attr`, `id`, or empty when the member is a pure getter
    /// whose value still lives in a column.
    #[must_use]
    pub fn from_member(name: &str, access: &str) -> Option<Self> {
        match (access, name) {
            ("attr", "id") => Some(Self::Id),
            ("attr", "className") => Some(Self::ClassName),
            ("attr", "getAttribute" | "hasAttribute") => Some(Self::Attribute),
            ("id", "getElementById") => Some(Self::IdIndex),
            ("slot" | "", "parentNode") => Some(Self::Parent),
            ("slot" | "", "firstChild") => Some(Self::FirstChild),
            ("slot" | "", "lastChild") => Some(Self::LastChild),
            ("slot" | "", "previousSibling") => Some(Self::PreviousSibling),
            ("slot" | "", "nextSibling") => Some(Self::NextSibling),
            ("slot" | "", "ownerDocument") => Some(Self::OwnerDocument),
            ("slot" | "", "parentElement") => Some(Self::ParentElement),
            ("slot" | "", "firstElementChild") => Some(Self::FirstElementChild),
            ("slot" | "", "lastElementChild") => Some(Self::LastElementChild),
            ("slot" | "", "childElementCount") => Some(Self::ChildElementCount),
            ("slot" | "", "nodeType") => Some(Self::NodeType),
            ("slot" | "", "nodeName") => Some(Self::NodeName),
            ("slot" | "", "isConnected") => Some(Self::IsConnected),
            ("slot" | "", "namespaceURI") => Some(Self::NamespaceUri),
            ("slot" | "", "prefix") => Some(Self::Prefix),
            ("slot" | "", "localName") => Some(Self::LocalName),
            ("slot" | "", "tagName") => Some(Self::TagName),
            ("slot" | "", "documentElement") => Some(Self::DocumentElement),
            _ => None,
        }
    }
}

/// A resolved `WebIDL` type.
///
/// Spec: WHATWG Web IDL §2.2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdlType {
    /// `undefined`
    Undefined,
    /// `boolean`
    Boolean,
    /// `byte`
    Byte,
    /// `octet`
    Octet,
    /// `short`
    Short,
    /// `unsigned short`
    UnsignedShort,
    /// `long`
    Long,
    /// `unsigned long`
    UnsignedLong,
    /// `long long`
    LongLong,
    /// `unsigned long long`
    UnsignedLongLong,
    /// `float`
    Float,
    /// `unrestricted float`
    UnrestrictedFloat,
    /// `double`
    Double,
    /// `unrestricted double`
    UnrestrictedDouble,
    /// `DOMString`
    DomString,
    /// `ByteString`
    ByteString,
    /// `USVString`
    UsvString,
    /// `object`
    Object,
    /// `symbol`
    Symbol,
    /// `any`
    Any,
    /// `sequence<T>`
    Sequence(Box<IdlType>),
    /// `record<K, V>`
    Record {
        /// Key type.
        key: Box<IdlType>,
        /// Value type.
        value: Box<IdlType>,
    },
    /// `Promise<T>`
    Promise(Box<IdlType>),
    /// `FrozenArray<T>`
    FrozenArray(Box<IdlType>),
    /// `T?`
    Nullable(Box<IdlType>),
    /// `(A or B or …)`
    Union(Vec<IdlType>),
    /// Interface defined in this snapshot.
    Interface(String),
    /// Dictionary defined in this snapshot.
    Dictionary(String),
    /// Enumeration defined in this snapshot.
    Enumeration(String),
    /// Callback defined in this snapshot.
    Callback(String),
    /// Typedef defined in this snapshot.
    Typedef(String),
    /// Name referenced here and defined by another specification.
    External(String),
}

/// Failure while parsing one type expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeError {
    /// The type expression that failed.
    pub expression: String,
    /// Why it failed.
    pub message: String,
}

impl fmt::Display for TypeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "WebIDL type '{}': {}",
            self.expression, self.message
        )
    }
}

impl std::error::Error for TypeError {}

/// Parses one type expression in the form produced by `ae-specgen`.
///
/// Names are left as [`IdlType::External`]. The binding pass reclassifies them.
///
/// # Errors
/// Returns [`TypeError`] when the expression is empty or does not match the type grammar.
pub(crate) fn parse_type(expression: &str) -> Result<IdlType, TypeError> {
    let mut cursor = Cursor {
        source: expression,
        index: 0,
    };
    let parsed = cursor.parse_type().map_err(|message| TypeError {
        expression: expression.to_owned(),
        message,
    })?;
    cursor.skip_ws();
    if cursor.index != cursor.source.len() {
        return Err(TypeError {
            expression: expression.to_owned(),
            message: format!("unexpected trailing '{}'", cursor.rest()),
        });
    }
    Ok(parsed)
}

struct Cursor<'a> {
    source: &'a str,
    index: usize,
}

impl<'a> Cursor<'a> {
    fn rest(&self) -> &'a str {
        &self.source[self.index..]
    }

    fn skip_ws(&mut self) {
        while self
            .rest()
            .starts_with(|character: char| character.is_ascii_whitespace())
        {
            self.index += 1;
        }
    }

    fn parse_type(&mut self) -> Result<IdlType, String> {
        self.skip_ws();
        let parsed = if self.eat("(") {
            self.parse_union_body()?
        } else {
            self.parse_single()?
        };
        self.skip_ws();
        if self.eat("?") {
            return Ok(IdlType::Nullable(Box::new(parsed)));
        }
        Ok(parsed)
    }

    fn parse_union_body(&mut self) -> Result<IdlType, String> {
        let mut members = Vec::new();
        loop {
            members.push(self.parse_type()?);
            self.skip_ws();
            if self.eat_word("or") {
                continue;
            }
            break;
        }
        self.skip_ws();
        if !self.eat(")") {
            return Err("union type is missing ')'".to_owned());
        }
        if members.len() < 2 {
            return Err("union type needs at least two members".to_owned());
        }
        Ok(IdlType::Union(members))
    }

    fn parse_single(&mut self) -> Result<IdlType, String> {
        self.skip_ws();
        if let Some(primitive) = self.eat_primitive() {
            return Ok(primitive);
        }
        let name = self.eat_ident()?;
        self.skip_ws();
        if !self.eat("<") {
            return Ok(IdlType::External(name));
        }
        let mut arguments = Vec::new();
        loop {
            arguments.push(self.parse_type()?);
            self.skip_ws();
            if self.eat(",") {
                continue;
            }
            break;
        }
        self.skip_ws();
        if !self.eat(">") {
            return Err(format!("generic type '{name}' is missing '>'"));
        }
        match name.as_str() {
            "sequence" => {
                one_argument(&name, arguments).map(|argument| IdlType::Sequence(Box::new(argument)))
            }
            "Promise" => {
                one_argument(&name, arguments).map(|argument| IdlType::Promise(Box::new(argument)))
            }
            "FrozenArray" => one_argument(&name, arguments)
                .map(|argument| IdlType::FrozenArray(Box::new(argument))),
            "record" => {
                if arguments.len() != 2 {
                    return Err(format!(
                        "record expects 2 type arguments, found {}",
                        arguments.len()
                    ));
                }
                let mut arguments = arguments;
                let value = Box::new(arguments.pop().ok_or("record is missing a value type")?);
                let key = Box::new(arguments.pop().ok_or("record is missing a key type")?);
                Ok(IdlType::Record { key, value })
            }
            _ => Err(format!(
                "unsupported generic type '{name}' with {} argument(s)",
                arguments.len()
            )),
        }
    }

    fn eat_primitive(&mut self) -> Option<IdlType> {
        const WORDS: &[(&str, IdlType)] = &[
            ("unsigned long long", IdlType::UnsignedLongLong),
            ("unsigned long", IdlType::UnsignedLong),
            ("unsigned short", IdlType::UnsignedShort),
            ("long long", IdlType::LongLong),
            ("unrestricted float", IdlType::UnrestrictedFloat),
            ("unrestricted double", IdlType::UnrestrictedDouble),
            ("undefined", IdlType::Undefined),
            ("boolean", IdlType::Boolean),
            ("byte", IdlType::Byte),
            ("octet", IdlType::Octet),
            ("short", IdlType::Short),
            ("long", IdlType::Long),
            ("float", IdlType::Float),
            ("double", IdlType::Double),
            ("DOMString", IdlType::DomString),
            ("ByteString", IdlType::ByteString),
            ("USVString", IdlType::UsvString),
            ("object", IdlType::Object),
            ("symbol", IdlType::Symbol),
            ("any", IdlType::Any),
        ];
        for (word, kind) in WORDS {
            if self.eat_word(word) {
                return Some(kind.clone());
            }
        }
        None
    }

    fn eat_word(&mut self, word: &str) -> bool {
        self.skip_ws();
        let rest = self.rest();
        if !rest.starts_with(word) {
            return false;
        }
        let next = rest[word.len()..].chars().next();
        if next.is_some_and(is_ident_continue) {
            return false;
        }
        self.index += word.len();
        true
    }

    fn eat(&mut self, token: &str) -> bool {
        self.skip_ws();
        if self.rest().starts_with(token) {
            self.index += token.len();
            return true;
        }
        false
    }

    fn eat_ident(&mut self) -> Result<String, String> {
        self.skip_ws();
        let rest = self.rest();
        let mut length = 0;
        for (offset, character) in rest.char_indices() {
            let starts = offset == 0 && is_ident_start(character);
            let continues = offset > 0 && is_ident_continue(character);
            if starts || continues {
                length = offset + character.len_utf8();
            } else {
                break;
            }
        }
        if length == 0 {
            return Err(format!(
                "expected a type name at '{}'",
                rest.chars().take(24).collect::<String>()
            ));
        }
        let name = rest[..length].to_owned();
        self.index += length;
        Ok(name)
    }
}

fn one_argument(name: &str, mut arguments: Vec<IdlType>) -> Result<IdlType, String> {
    if arguments.len() != 1 {
        return Err(format!(
            "{name} expects 1 type argument, found {}",
            arguments.len()
        ));
    }
    arguments
        .pop()
        .ok_or_else(|| format!("{name} is missing its type argument"))
}

fn is_ident_start(character: char) -> bool {
    character.is_ascii_alphabetic() || character == '_'
}

fn is_ident_continue(character: char) -> bool {
    is_ident_start(character) || character.is_ascii_digit() || character == '-'
}
