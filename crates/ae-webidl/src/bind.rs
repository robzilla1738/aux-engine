//! Binding descriptors lowered from a parsed `WebIDL` document.
//!
//! Spec: WHATWG Web IDL §3 (interfaces, dictionaries, enumerations) and §3.10
//! (extended attributes). `DOMJIT` flags follow Aux Engine SPEC §9 and §14.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use ae_specgen::webidl::IdlOperationSpecial;
use ae_specgen::{
    ExtendedAttribute, IdlDocument, IdlInterfaceMember, domjit_descriptor, exposed_targets,
    has_ce_reactions, has_legacy_unforgeable, has_same_object, parse_webidl,
};

use crate::ty::{IdlType, SoaField, TypeError, parse_type};

/// Where an interface is exposed.
///
/// Spec: WHATWG Web IDL §3.10 `[Exposed]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Exposure {
    /// Every global.
    All,
    /// `Window`
    Window,
    /// `Worker`
    Worker,
    /// `SharedWorker`
    SharedWorker,
    /// `ServiceWorker`
    ServiceWorker,
    /// `Worklet`
    Worklet,
}

/// Literal constant or default value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstValue {
    /// `true` or `false`
    Boolean(bool),
    /// Integer literal.
    Integer(i64),
    /// String literal without quotes.
    String(String),
    /// `null`
    Null,
    /// `{}`
    EmptyDictionary,
    /// `[]`
    EmptySequence,
    /// Bare identifier such as `undefined`.
    Identifier(String),
}

/// Operation kind, including special operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationKind {
    /// Ordinary named operation.
    Regular,
    /// Indexed or named getter.
    Getter,
    /// Indexed or named setter.
    Setter,
    /// Deleter.
    Deleter,
    /// `stringifier`.
    Stringifier,
}

/// Side effects a `DOMJIT` intrinsic must account for.
///
/// A pure intrinsic has an empty mask. Reads are effects for aliasing; they are
/// omitted when the member is marked `Pure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SideEffectSet {
    bits: u8,
}

impl SideEffectSet {
    /// No read, mutation, or script effect.
    pub const NONE: Self = Self { bits: 0 };
    /// Reads a tree-link column.
    pub const READ_TREE: Self = Self { bits: 1 << 0 };
    /// Reads an attribute column.
    pub const READ_ATTRIBUTE: Self = Self { bits: 1 << 1 };

    /// Raw bitmask.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.bits
    }

    /// Whether every bit of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.bits & other.bits == other.bits
    }
}

/// `DOMJIT` intrinsic for one member.
///
/// Spec: Aux Engine SPEC §9 and §14.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomJit {
    /// `Pure` was present. Otherwise the purity is not claimed.
    pub pure: bool,
    /// Getter intrinsic, as opposed to an operation intrinsic.
    pub is_getter: bool,
    /// Side-effect bitmask. Empty when `pure` is set.
    pub side_effects: SideEffectSet,
    /// Return type of the getter or operation.
    pub return_type: IdlType,
    /// `SoA` column, when the value lives in one.
    pub field: Option<SoaField>,
    /// [`SoaField::offset`] when `field` is present.
    pub field_offset: Option<u16>,
}

/// One argument of an operation, constructor, or callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Argument {
    /// Argument name.
    pub name: String,
    /// Argument type.
    pub idl_type: IdlType,
    /// `optional`
    pub optional: bool,
    /// Variadic (`...`).
    pub variadic: bool,
    /// Default value, when present.
    pub default_value: Option<ConstValue>,
}

/// Interface or mixin member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemberKind {
    /// Attribute.
    Attribute {
        /// `readonly`
        readonly: bool,
        /// Attribute type.
        idl_type: IdlType,
    },
    /// Operation, including specials.
    Operation {
        /// Special kind.
        special: OperationKind,
        /// Return type.
        return_type: IdlType,
        /// Arguments.
        arguments: Vec<Argument>,
    },
    /// Constructor.
    Constructor {
        /// Arguments.
        arguments: Vec<Argument>,
    },
    /// Constant.
    Const {
        /// Constant type.
        idl_type: IdlType,
        /// Constant value.
        value: ConstValue,
    },
    /// `iterable` declaration.
    Iterable {
        /// Pair-iterable key type.
        key: Option<IdlType>,
        /// Value type.
        value: IdlType,
    },
}

/// One member on an interface or mixin.
///
/// The boolean fields are independent `WebIDL` extended attributes, not a mode switch.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Member {
    /// Interface or mixin that declares the member.
    pub interface_name: String,
    /// Mixin this member was copied from, when flattened onto an interface.
    pub from_mixin: Option<String>,
    /// Member name. Constructors use `constructor`.
    pub name: String,
    /// Member shape.
    pub kind: MemberKind,
    /// `[CEReactions]`
    pub ce_reactions: bool,
    /// `[SameObject]`
    pub same_object: bool,
    /// `[LegacyUnforgeable]`
    pub legacy_unforgeable: bool,
    /// `[LegacyNullToEmptyString]`
    pub legacy_null_to_empty_string: bool,
    /// `static`
    pub is_static: bool,
    /// Present only when the member carries `[DOMJIT]`.
    pub domjit: Option<DomJit>,
}

/// Interface or mixin descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceBinding {
    /// Interface name.
    pub name: String,
    /// Inherited interface.
    pub inherits: Option<String>,
    /// This descriptor is an interface mixin.
    pub is_mixin: bool,
    /// `[Exposed]` targets. Empty means the declaration did not say.
    pub exposed: Vec<Exposure>,
    /// `[Global]`, when present.
    pub global: Option<Exposure>,
    /// `[LegacyNoInterfaceObject]`, so no interface object is required.
    ///
    /// Spec: WHATWG Web IDL §3.7.1 and §3.10 `[LegacyNoInterfaceObject]`. A
    /// conforming realm still has the interface prototype object, but no global
    /// of that name, so conformance tools must not count the absent global
    /// against an implementation.
    pub is_no_interface_object: bool,
    /// Included mixins, sorted.
    pub mixins: Vec<String>,
    /// Members, including flattened mixin members.
    pub members: Vec<Member>,
}

impl InterfaceBinding {
    /// Whether this interface is exposed in `target`.
    ///
    /// An empty `[Exposed]` list means the declaration did not say, and Web IDL
    /// §3.10 then exposes the interface to every global; `[Exposed=*]` says so
    /// explicitly. Both answer `true` for every target.
    #[must_use]
    pub fn is_exposed(&self, target: Exposure) -> bool {
        self.exposed.is_empty()
            || self.exposed.contains(&Exposure::All)
            || self.exposed.contains(&target)
    }
}

/// Dictionary descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictionaryBinding {
    /// Dictionary name.
    pub name: String,
    /// Inherited dictionary.
    pub inherits: Option<String>,
    /// Fields.
    pub fields: Vec<DictionaryField>,
}

/// One dictionary field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictionaryField {
    /// Field name.
    pub name: String,
    /// Field type.
    pub idl_type: IdlType,
    /// `required`
    pub required: bool,
    /// Default value.
    pub default_value: Option<ConstValue>,
}

/// Enumeration descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumBinding {
    /// Enumeration name.
    pub name: String,
    /// Values in source order.
    pub values: Vec<String>,
}

/// Typed descriptors for one `WebIDL` snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bindings {
    /// Interfaces and mixins, keyed by name.
    pub interfaces: BTreeMap<String, InterfaceBinding>,
    /// Dictionaries, keyed by name.
    pub dictionaries: BTreeMap<String, DictionaryBinding>,
    /// Enumerations, keyed by name.
    pub enumerations: BTreeMap<String, EnumBinding>,
}

impl Bindings {
    /// Interface or mixin named `name`.
    #[must_use]
    pub fn interface(&self, name: &str) -> Option<&InterfaceBinding> {
        self.interfaces.get(name)
    }

    /// First member of `interface_name` named `member`.
    #[must_use]
    pub fn member(&self, interface_name: &str, member: &str) -> Option<&Member> {
        self.interfaces
            .get(interface_name)?
            .members
            .iter()
            .find(|candidate| candidate.name == member)
    }
}

/// Failure while lowering `WebIDL` into descriptors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindError {
    /// The snapshot did not parse.
    Parse {
        /// 1-based line.
        line: usize,
        /// Parser message.
        message: String,
    },
    /// A type expression did not parse or did not match its generic arity.
    Type {
        /// Member or field the type belongs to.
        context: String,
        /// Type error.
        message: String,
    },
    /// `[Exposed]` or `[Global]` named an unknown global.
    Exposure(String),
    /// `[DOMJIT]` was present but its flags do not describe a known intrinsic.
    DomJit {
        /// Interface name.
        interface_name: String,
        /// Member name.
        member: String,
        /// Why the intrinsic was rejected.
        message: String,
    },
    /// A constant or default literal was not recognized.
    Value {
        /// Where the literal appeared.
        context: String,
        /// The literal text.
        literal: String,
    },
}

impl fmt::Display for BindError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse { line, message } => {
                write!(formatter, "WebIDL parse error at line {line}: {message}")
            }
            Self::Type { context, message } => {
                write!(formatter, "WebIDL type error in {context}: {message}")
            }
            Self::Exposure(name) => write!(formatter, "unknown WebIDL exposure '{name}'"),
            Self::DomJit {
                interface_name,
                member,
                message,
            } => write!(
                formatter,
                "DOMJIT error on {interface_name}.{member}: {message}"
            ),
            Self::Value { context, literal } => {
                write!(formatter, "bad WebIDL value in {context}: {literal}")
            }
        }
    }
}

impl std::error::Error for BindError {}

/// Lowers the pinned core `DOM` snapshot from `ae-specgen`.
///
/// # Errors
/// Returns [`BindError`] when the pinned snapshot cannot be lowered.
pub fn core_dom_bindings() -> Result<Bindings, BindError> {
    bindings_from_idl(ae_specgen::EMBEDDED_WEBIDL_SPEC)
}

/// Parses `source` and lowers it to typed binding descriptors.
///
/// # Errors
/// Returns [`BindError`] when parsing or lowering fails.
pub fn bindings_from_idl(source: &str) -> Result<Bindings, BindError> {
    let document = parse_webidl(source).map_err(|error| BindError::Parse {
        line: error.line,
        message: error.message,
    })?;
    lower(&document)
}

fn lower(document: &IdlDocument) -> Result<Bindings, BindError> {
    let names = Names::from_document(document);
    let mut mixins_for: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for include in &document.includes {
        mixins_for
            .entry(include.target.clone())
            .or_default()
            .push(include.mixin.clone());
    }
    for mixins in mixins_for.values_mut() {
        mixins.sort();
        mixins.dedup();
    }

    let mut interfaces = BTreeMap::new();
    for (name, mixin) in &document.mixins {
        let members = lower_members(name, None, &mixin.members, &names)?;
        interfaces.insert(
            name.clone(),
            InterfaceBinding {
                name: name.clone(),
                inherits: None,
                is_mixin: true,
                exposed: exposures(&mixin.ext_attrs)?,
                global: global_exposure(&mixin.ext_attrs)?,
                is_no_interface_object: has_marker(&mixin.ext_attrs, "LegacyNoInterfaceObject"),
                mixins: Vec::new(),
                members,
            },
        );
    }
    for (name, interface) in &document.interfaces {
        let mut members = lower_members(name, None, &interface.members, &names)?;
        let mixins = mixins_for.get(name).cloned().unwrap_or_default();
        for mixin_name in &mixins {
            let Some(mixin) = document.mixins.get(mixin_name) else {
                continue;
            };
            members.extend(lower_members(
                name,
                Some(mixin_name),
                &mixin.members,
                &names,
            )?);
        }
        interfaces.insert(
            name.clone(),
            InterfaceBinding {
                name: name.clone(),
                inherits: interface.inherits.clone(),
                is_mixin: false,
                exposed: exposures(&interface.ext_attrs)?,
                global: global_exposure(&interface.ext_attrs)?,
                is_no_interface_object: has_marker(&interface.ext_attrs, "LegacyNoInterfaceObject"),
                mixins,
                members,
            },
        );
    }

    let mut dictionaries = BTreeMap::new();
    for (name, dictionary) in &document.dictionaries {
        let mut fields = Vec::new();
        for field in &dictionary.members {
            let context = format!("{name}.{}", field.name);
            fields.push(DictionaryField {
                name: field.name.clone(),
                idl_type: typed(&context, &field.idl_type, &names)?,
                required: field.required,
                default_value: field
                    .default_value
                    .as_deref()
                    .map(|literal| const_value(&context, literal))
                    .transpose()?,
            });
        }
        dictionaries.insert(
            name.clone(),
            DictionaryBinding {
                name: name.clone(),
                inherits: dictionary.inherits.clone(),
                fields,
            },
        );
    }

    let mut enumerations = BTreeMap::new();
    for (name, enumeration) in &document.enums {
        enumerations.insert(
            name.clone(),
            EnumBinding {
                name: name.clone(),
                values: enumeration.values.clone(),
            },
        );
    }

    Ok(Bindings {
        interfaces,
        dictionaries,
        enumerations,
    })
}

struct Names {
    interfaces: BTreeSet<String>,
    dictionaries: BTreeSet<String>,
    enumerations: BTreeSet<String>,
    callbacks: BTreeSet<String>,
    typedefs: BTreeSet<String>,
}

impl Names {
    fn from_document(document: &IdlDocument) -> Self {
        Self {
            interfaces: document.interfaces.keys().cloned().collect(),
            dictionaries: document.dictionaries.keys().cloned().collect(),
            enumerations: document.enums.keys().cloned().collect(),
            callbacks: document.callbacks.keys().cloned().collect(),
            typedefs: document.typedefs.keys().cloned().collect(),
        }
    }

    fn classify(&self, name: &str) -> IdlType {
        if self.interfaces.contains(name) {
            return IdlType::Interface(name.to_owned());
        }
        if self.dictionaries.contains(name) {
            return IdlType::Dictionary(name.to_owned());
        }
        if self.enumerations.contains(name) {
            return IdlType::Enumeration(name.to_owned());
        }
        if self.callbacks.contains(name) {
            return IdlType::Callback(name.to_owned());
        }
        if self.typedefs.contains(name) {
            return IdlType::Typedef(name.to_owned());
        }
        IdlType::External(name.to_owned())
    }
}

fn lower_members(
    interface_name: &str,
    from_mixin: Option<&str>,
    members: &[IdlInterfaceMember],
    names: &Names,
) -> Result<Vec<Member>, BindError> {
    let mut lowered = Vec::new();
    for member in members {
        lowered.push(lower_member(interface_name, from_mixin, member, names)?);
    }
    Ok(lowered)
}

fn lower_member(
    interface_name: &str,
    from_mixin: Option<&str>,
    member: &IdlInterfaceMember,
    names: &Names,
) -> Result<Member, BindError> {
    let (name, ext_attrs, is_static, kind) = member_shape(interface_name, member, names)?;
    let return_type = return_type_of(&kind);
    let domjit = domjit_for(interface_name, &name, ext_attrs, return_type)?;
    Ok(Member {
        interface_name: interface_name.to_owned(),
        from_mixin: from_mixin.map(str::to_owned),
        name,
        kind,
        ce_reactions: has_ce_reactions(ext_attrs),
        same_object: has_same_object(ext_attrs),
        legacy_unforgeable: has_legacy_unforgeable(ext_attrs),
        legacy_null_to_empty_string: has_marker(ext_attrs, "LegacyNullToEmptyString"),
        is_static,
        domjit,
    })
}

/// The iterable/async-iterable/maplike/setlike arms of [`member_shape`].
fn iteration_member_shape<'a>(
    interface_name: &str,
    member: &'a IdlInterfaceMember,
    names: &Names,
) -> Result<(String, &'a Vec<ExtendedAttribute>, bool, MemberKind), BindError> {
    Ok(match member {
        IdlInterfaceMember::Iterable {
            key_type,
            value_type,
            ext_attrs,
        } => {
            let context = format!("{interface_name}.iterable");
            (
                "iterable".to_owned(),
                ext_attrs,
                false,
                MemberKind::Iterable {
                    key: key_type
                        .as_deref()
                        .map(|key| typed(&context, key, names))
                        .transpose()?,
                    value: typed(&context, value_type, names)?,
                },
            )
        }
        IdlInterfaceMember::AsyncIterable {
            key_type,
            value_type,
            ext_attrs,
            ..
        } => {
            let context = format!("{interface_name}.async_iterable");
            (
                "async_iterable".to_owned(),
                ext_attrs,
                false,
                MemberKind::Iterable {
                    key: key_type
                        .as_deref()
                        .map(|key| typed(&context, key, names))
                        .transpose()?,
                    value: typed(&context, value_type, names)?,
                },
            )
        }
        IdlInterfaceMember::Maplike {
            key_type,
            value_type,
            ext_attrs,
            ..
        } => {
            let context = format!("{interface_name}.maplike");
            (
                "maplike".to_owned(),
                ext_attrs,
                false,
                MemberKind::Iterable {
                    key: Some(typed(&context, key_type, names)?),
                    value: typed(&context, value_type, names)?,
                },
            )
        }
        IdlInterfaceMember::Setlike {
            value_type,
            ext_attrs,
            ..
        } => {
            let context = format!("{interface_name}.setlike");
            (
                "setlike".to_owned(),
                ext_attrs,
                false,
                MemberKind::Iterable {
                    key: None,
                    value: typed(&context, value_type, names)?,
                },
            )
        }
        other => {
            return Err(BindError::Type {
                context: interface_name.to_owned(),
                message: format!("not an iteration member: {other:?}"),
            });
        }
    })
}

fn member_shape<'a>(
    interface_name: &str,
    member: &'a IdlInterfaceMember,
    names: &Names,
) -> Result<(String, &'a Vec<ExtendedAttribute>, bool, MemberKind), BindError> {
    Ok(match member {
        IdlInterfaceMember::Attribute {
            name,
            idl_type,
            readonly,
            is_static,
            ext_attrs,
        } => (
            name.clone(),
            ext_attrs,
            *is_static,
            MemberKind::Attribute {
                readonly: *readonly,
                idl_type: typed(&format!("{interface_name}.{name}"), idl_type, names)?,
            },
        ),
        IdlInterfaceMember::Operation {
            name,
            return_type,
            arguments,
            special,
            is_static,
            ext_attrs,
        } => {
            let operation_name = if name.is_empty() {
                special_name(*special).to_owned()
            } else {
                name.clone()
            };
            let context = format!("{interface_name}.{operation_name}");
            (
                operation_name,
                ext_attrs,
                *is_static,
                MemberKind::Operation {
                    special: operation_kind(*special),
                    return_type: typed(&context, return_type, names)?,
                    arguments: arguments_of(&context, arguments, names)?,
                },
            )
        }
        IdlInterfaceMember::Constructor {
            arguments,
            ext_attrs,
        } => (
            "constructor".to_owned(),
            ext_attrs,
            false,
            MemberKind::Constructor {
                arguments: arguments_of(
                    &format!("{interface_name}.constructor"),
                    arguments,
                    names,
                )?,
            },
        ),
        IdlInterfaceMember::Const {
            name,
            idl_type,
            value,
            ext_attrs,
        } => {
            let context = format!("{interface_name}.{name}");
            (
                name.clone(),
                ext_attrs,
                false,
                MemberKind::Const {
                    idl_type: typed(&context, idl_type, names)?,
                    value: const_value(&context, value)?,
                },
            )
        }
        IdlInterfaceMember::Iterable { .. }
        | IdlInterfaceMember::AsyncIterable { .. }
        | IdlInterfaceMember::Maplike { .. }
        | IdlInterfaceMember::Setlike { .. } => {
            iteration_member_shape(interface_name, member, names)?
        }
    })
}

fn return_type_of(kind: &MemberKind) -> IdlType {
    match kind {
        MemberKind::Attribute { idl_type, .. }
        | MemberKind::Operation {
            return_type: idl_type,
            ..
        }
        | MemberKind::Const { idl_type, .. }
        | MemberKind::Iterable {
            value: idl_type, ..
        } => idl_type.clone(),
        MemberKind::Constructor { .. } => IdlType::Undefined,
    }
}

fn domjit_for(
    interface_name: &str,
    member: &str,
    ext_attrs: &[ExtendedAttribute],
    return_type: IdlType,
) -> Result<Option<DomJit>, BindError> {
    let Some(descriptor) = domjit_descriptor(ext_attrs) else {
        return Ok(None);
    };
    let mut is_getter = false;
    let mut pure = false;
    let mut access = String::new();
    for flag in &descriptor.flags {
        match flag.as_str() {
            "Getter" => is_getter = true,
            "Pure" => pure = true,
            "SoaSlot" => assign_access(interface_name, member, &mut access, "slot")?,
            "SoaAttr" => assign_access(interface_name, member, &mut access, "attr")?,
            "IdIndex" => assign_access(interface_name, member, &mut access, "id")?,
            other => {
                return Err(BindError::DomJit {
                    interface_name: interface_name.to_owned(),
                    member: member.to_owned(),
                    message: format!("unknown flag '{other}'"),
                });
            }
        }
    }
    let field = if access.is_empty() && !pure {
        None
    } else {
        SoaField::from_member(member, &access)
    };
    if !access.is_empty() && field.is_none() {
        return Err(BindError::DomJit {
            interface_name: interface_name.to_owned(),
            member: member.to_owned(),
            message: format!("no SoA column for '{member}' ({access})"),
        });
    }
    let side_effects = if pure {
        SideEffectSet::NONE
    } else if access == "attr" {
        SideEffectSet::READ_ATTRIBUTE
    } else if access == "slot" || access == "id" {
        SideEffectSet::READ_TREE
    } else {
        SideEffectSet::NONE
    };
    Ok(Some(DomJit {
        pure,
        is_getter,
        side_effects,
        return_type,
        field_offset: field.map(SoaField::offset),
        field,
    }))
}

fn assign_access(
    interface_name: &str,
    member: &str,
    access: &mut String,
    next: &str,
) -> Result<(), BindError> {
    if !access.is_empty() {
        return Err(BindError::DomJit {
            interface_name: interface_name.to_owned(),
            member: member.to_owned(),
            message: format!("both '{access}' and '{next}' are set"),
        });
    }
    access.push_str(next);
    Ok(())
}

fn arguments_of(
    context: &str,
    arguments: &[ae_specgen::IdlArgument],
    names: &Names,
) -> Result<Vec<Argument>, BindError> {
    let mut lowered = Vec::new();
    for argument in arguments {
        let argument_context = format!("{context}({})", argument.name);
        lowered.push(Argument {
            name: argument.name.clone(),
            idl_type: typed(&argument_context, &argument.idl_type, names)?,
            optional: argument.optional,
            variadic: argument.variadic,
            default_value: argument
                .default_value
                .as_deref()
                .map(|literal| const_value(&argument_context, literal))
                .transpose()?,
        });
    }
    Ok(lowered)
}

fn typed(context: &str, expression: &str, names: &Names) -> Result<IdlType, BindError> {
    let mut parsed = parse_type(expression).map_err(|error: TypeError| BindError::Type {
        context: context.to_owned(),
        message: error.message,
    })?;
    resolve(&mut parsed, names);
    Ok(parsed)
}

fn resolve(idl_type: &mut IdlType, names: &Names) {
    match idl_type {
        IdlType::External(name) => *idl_type = names.classify(name),
        IdlType::Sequence(inner)
        | IdlType::Promise(inner)
        | IdlType::FrozenArray(inner)
        | IdlType::Nullable(inner) => resolve(inner, names),
        IdlType::Record { key, value } => {
            resolve(key, names);
            resolve(value, names);
        }
        IdlType::Union(members) => {
            for member in members {
                resolve(member, names);
            }
        }
        _ => {}
    }
}

fn const_value(context: &str, literal: &str) -> Result<ConstValue, BindError> {
    let text = literal.trim();
    if text == "true" {
        return Ok(ConstValue::Boolean(true));
    }
    if text == "false" {
        return Ok(ConstValue::Boolean(false));
    }
    if text == "null" {
        return Ok(ConstValue::Null);
    }
    if text == "{}" {
        return Ok(ConstValue::EmptyDictionary);
    }
    if text == "[]" {
        return Ok(ConstValue::EmptySequence);
    }
    if let Some(inner) = text
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        return Ok(ConstValue::String(inner.to_owned()));
    }
    if let Some(digits) = text.strip_prefix('-')
        && let Ok(magnitude) = digits.parse::<i64>()
    {
        return magnitude
            .checked_neg()
            .map(ConstValue::Integer)
            .ok_or_else(|| BindError::Value {
                context: context.to_owned(),
                literal: text.to_owned(),
            });
    }
    if let Ok(value) = text.parse::<i64>() {
        return Ok(ConstValue::Integer(value));
    }
    if is_identifier(text) {
        return Ok(ConstValue::Identifier(text.to_owned()));
    }
    Err(BindError::Value {
        context: context.to_owned(),
        literal: text.to_owned(),
    })
}

fn is_identifier(text: &str) -> bool {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    characters
        .all(|character| character.is_ascii_alphanumeric() || character == '_' || character == '-')
}

fn exposures(attrs: &[ExtendedAttribute]) -> Result<Vec<Exposure>, BindError> {
    exposed_targets(attrs)
        .into_iter()
        .map(|name| exposure(&name))
        .collect()
}

fn global_exposure(attrs: &[ExtendedAttribute]) -> Result<Option<Exposure>, BindError> {
    for attribute in attrs {
        let values = match attribute {
            ExtendedAttribute::Ident { name, value } if name == "Global" => vec![value.clone()],
            ExtendedAttribute::IdentList { name, values } if name == "Global" => values.clone(),
            _ => continue,
        };
        let mut parsed = Vec::new();
        for value in values {
            parsed.push(exposure(&value)?);
        }
        return Ok(parsed.into_iter().next());
    }
    Ok(None)
}

fn exposure(name: &str) -> Result<Exposure, BindError> {
    match name {
        "*" => Ok(Exposure::All),
        "Window" => Ok(Exposure::Window),
        "Worker" => Ok(Exposure::Worker),
        "SharedWorker" => Ok(Exposure::SharedWorker),
        "ServiceWorker" => Ok(Exposure::ServiceWorker),
        "Worklet" => Ok(Exposure::Worklet),
        other => Err(BindError::Exposure(other.to_owned())),
    }
}

fn has_marker(attrs: &[ExtendedAttribute], marker: &str) -> bool {
    attrs
        .iter()
        .any(|attribute| matches!(attribute, ExtendedAttribute::NoArgs(name) if name == marker))
}

fn operation_kind(special: IdlOperationSpecial) -> OperationKind {
    match special {
        IdlOperationSpecial::None => OperationKind::Regular,
        IdlOperationSpecial::Getter => OperationKind::Getter,
        IdlOperationSpecial::Setter => OperationKind::Setter,
        IdlOperationSpecial::Deleter => OperationKind::Deleter,
        IdlOperationSpecial::Stringifier => OperationKind::Stringifier,
    }
}

fn special_name(special: IdlOperationSpecial) -> &'static str {
    match special {
        IdlOperationSpecial::None => "operation",
        IdlOperationSpecial::Getter => "getter",
        IdlOperationSpecial::Setter => "setter",
        IdlOperationSpecial::Deleter => "deleter",
        IdlOperationSpecial::Stringifier => "stringifier",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowers_pinned_core_dom_without_string_kinds() -> Result<(), BindError> {
        let bindings = core_dom_bindings()?;
        let append = require_member(&bindings, "Node", "appendChild")?;
        assert!(append.ce_reactions);
        let MemberKind::Operation {
            return_type,
            arguments,
            special,
        } = &append.kind
        else {
            return Err(type_error("Node.appendChild", "expected an operation"));
        };
        assert_eq!(*special, OperationKind::Regular);
        assert_eq!(*return_type, IdlType::Interface("Node".to_owned()));
        let Some(node_argument) = arguments.first() else {
            return Err(type_error("Node.appendChild", "missing argument"));
        };
        assert_eq!(
            node_argument.idl_type,
            IdlType::Interface("Node".to_owned())
        );

        let first = require_member(&bindings, "Node", "firstChild")?;
        let domjit = first.domjit.clone().ok_or_else(|| BindError::DomJit {
            interface_name: "Node".to_owned(),
            member: "firstChild".to_owned(),
            message: "missing intrinsic".to_owned(),
        })?;
        assert!(!domjit.pure);
        assert!(domjit.side_effects.contains(SideEffectSet::READ_TREE));
        assert_eq!(domjit.field, Some(SoaField::FirstChild));
        assert_eq!(domjit.field_offset, Some(SoaField::FirstChild.offset()));
        assert_eq!(
            domjit.return_type,
            IdlType::Nullable(Box::new(IdlType::Interface("Node".to_owned())))
        );

        let listener = require_member(&bindings, "EventTarget", "addEventListener")?;
        let MemberKind::Operation { arguments, .. } = &listener.kind else {
            return Err(type_error(
                "EventTarget.addEventListener",
                "expected an operation",
            ));
        };
        let Some(options) = arguments.get(2) else {
            return Err(type_error(
                "EventTarget.addEventListener",
                "missing options argument",
            ));
        };
        assert_eq!(
            options.idl_type,
            IdlType::Union(vec![
                IdlType::Dictionary("AddEventListenerOptions".to_owned()),
                IdlType::Boolean,
            ])
        );
        assert_eq!(options.default_value, Some(ConstValue::EmptyDictionary));

        let element = bindings
            .interface("Element")
            .ok_or_else(|| type_error("Element", "missing interface"))?;
        assert!(element.mixins.iter().any(|name| name == "ParentNode"));
        let count = require_member(&bindings, "Element", "childElementCount")?;
        assert_eq!(count.from_mixin.as_deref(), Some("ParentNode"));
        assert!(
            count
                .domjit
                .as_ref()
                .is_some_and(|intrinsic| intrinsic.pure)
        );
        assert_eq!(
            count.domjit.as_ref().and_then(|intrinsic| intrinsic.field),
            Some(SoaField::ChildElementCount)
        );

        let mode = bindings
            .enumerations
            .get("ShadowRootMode")
            .ok_or_else(|| type_error("ShadowRootMode", "missing enumeration"))?;
        assert_eq!(mode.values, ["open".to_owned(), "closed".to_owned()]);
        let window = bindings
            .interface("Window")
            .ok_or_else(|| type_error("Window", "missing interface"))?;
        assert_eq!(window.exposed, vec![Exposure::Window]);
        assert_eq!(window.global, Some(Exposure::Window));
        let ratio = bindings
            .member("Window", "devicePixelRatio")
            .and_then(|member| member.domjit.as_ref())
            .ok_or_else(|| BindError::DomJit {
                interface_name: "Window".to_owned(),
                member: "devicePixelRatio".to_owned(),
                message: "missing intrinsic".to_owned(),
            })?;
        assert!(ratio.pure);
        assert_eq!(ratio.field, None);
        assert_eq!(ratio.side_effects, SideEffectSet::NONE);
        Ok(())
    }

    #[test]
    fn rejects_a_domjit_flag_with_no_column() -> Result<(), BindError> {
        let source = "\
            interface Probe {\n\
              [DOMJIT=(Getter, SoaSlot)] readonly attribute Node? notARealColumn;\n\
            };\n";
        match bindings_from_idl(source) {
            Err(BindError::DomJit { .. }) => Ok(()),
            Err(other) => Err(other),
            Ok(_) => Err(type_error(
                "Probe.notARealColumn",
                "unknown column was accepted",
            )),
        }
    }

    #[test]
    fn records_no_interface_object_and_exposure() -> Result<(), BindError> {
        let source = "\
            [Exposed=*] interface Everywhere { };\n\
            [Exposed=Window] interface OnlyWindow { };\n\
            [Exposed=Worker] interface OnlyWorker { };\n\
            [LegacyNoInterfaceObject] interface NoObject { };\n\
            interface Unstated { };\n";
        let bindings = bindings_from_idl(source)?;
        let no_object = bindings
            .interface("NoObject")
            .ok_or_else(|| type_error("NoObject", "missing interface"))?;
        assert!(no_object.is_no_interface_object);
        // `[Exposed]` absent: Web IDL §3.10 exposes the interface everywhere.
        let unstated = bindings
            .interface("Unstated")
            .ok_or_else(|| type_error("Unstated", "missing interface"))?;
        assert!(unstated.is_exposed(Exposure::Window));
        assert!(unstated.is_exposed(Exposure::Worker));
        let everywhere = bindings
            .interface("Everywhere")
            .ok_or_else(|| type_error("Everywhere", "missing interface"))?;
        assert!(everywhere.is_exposed(Exposure::Window));
        let window = bindings
            .interface("OnlyWindow")
            .ok_or_else(|| type_error("OnlyWindow", "missing interface"))?;
        assert!(window.is_exposed(Exposure::Window));
        assert!(!window.is_exposed(Exposure::Worker));
        let worker = bindings
            .interface("OnlyWorker")
            .ok_or_else(|| type_error("OnlyWorker", "missing interface"))?;
        assert!(!worker.is_exposed(Exposure::Window));
        Ok(())
    }

    fn require_member<'a>(
        bindings: &'a Bindings,
        interface_name: &str,
        member: &str,
    ) -> Result<&'a Member, BindError> {
        bindings
            .member(interface_name, member)
            .ok_or_else(|| type_error(interface_name, member))
    }

    fn type_error(context: &str, message: &str) -> BindError {
        BindError::Type {
            context: context.to_owned(),
            message: message.to_owned(),
        }
    }
}
