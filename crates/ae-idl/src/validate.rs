//! Semantic validation and resolved type metadata for `.aeidl` schemas.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::ast::{Bound, EnumDecl, File, Item, MessageGroup, StructDecl, TypeExpr};

/// Semantic validation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    /// Interface name where the error occurred.
    pub interface: String,
    /// Human-readable reason.
    pub message: String,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.interface, self.message)
    }
}

impl std::error::Error for ValidationError {}

/// Fully validated schema bundle across all `.aeidl` files.
#[derive(Debug)]
pub struct Schema {
    /// Validated interfaces keyed by lowercase module name.
    pub interfaces: BTreeMap<String, ResolvedInterface>,
}

/// Kind of a named declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeKind {
    /// Copyable `u64` identifier newtype.
    Id { nonzero: bool },
    /// Move-only capability handle.
    Handle,
    /// Enum or tagged union.
    Enum,
    /// Struct record.
    Struct,
}

/// Fully validated metadata for one interface.
#[derive(Debug)]
pub struct ResolvedInterface {
    /// Original parsed AST.
    pub file: File,
    /// Lowercase Rust module name.
    pub module_name: String,
    /// Map of local constants to their validated values.
    pub consts: BTreeMap<String, u64>,
    /// Map of local type names to their kind.
    pub local_types: BTreeMap<String, TypeKind>,
    /// Imported type names referenced by this interface, keyed by lowercase source module.
    pub imported_refs: BTreeMap<String, BTreeSet<String>>,
    /// Local type names that transitively contain an `owned` handle.
    pub owned_types: BTreeSet<String>,
    /// Local type names that transitively contain `f32` or `f64`.
    pub float_types: BTreeSet<String>,
    /// Message groups that transitively contain an `owned` handle.
    pub owned_groups: BTreeSet<String>,
    /// Message groups that transitively contain `f32` or `f64`.
    pub float_groups: BTreeSet<String>,
    /// Local `enum` declarations indexed by name.
    pub enums: BTreeMap<String, EnumDecl>,
    /// Local `struct` declarations indexed by name.
    pub structs: BTreeMap<String, StructDecl>,
    /// Message groups indexed by name.
    pub groups: BTreeMap<String, MessageGroup>,
}

impl Schema {
    /// Resolves a named type from `iface` to `(owner_module, type_name, kind)`.
    #[must_use]
    pub fn resolve_type<'a>(
        &'a self,
        iface: &'a ResolvedInterface,
        name: &'a str,
    ) -> Option<(&'a str, &'a str, TypeKind)> {
        if let Some(kind) = iface.local_types.get(name) {
            return Some((iface.module_name.as_str(), name, *kind));
        }
        for imp in &iface.file.imports {
            if let Some(target) = self.interfaces.get(imp)
                && let Some(kind) = target.local_types.get(name)
            {
                return Some((target.module_name.as_str(), name, *kind));
            }
        }
        None
    }

    /// Resolves a type's owning-handle property across imports.
    #[must_use]
    pub fn type_has_owned_handle(&self, iface: &ResolvedInterface, ty: &TypeExpr) -> bool {
        match ty {
            TypeExpr::Prim(_) | TypeExpr::String(..) | TypeExpr::Bytes(..) => false,
            TypeExpr::Owned(_) => true,
            TypeExpr::Vec(inner, ..) | TypeExpr::Option(inner) => {
                self.type_has_owned_handle(iface, inner)
            }
            TypeExpr::Named(name) => {
                let Some((owner, resolved, kind)) = self.resolve_type(iface, name) else {
                    return false;
                };
                if kind == TypeKind::Handle {
                    return true;
                }
                self.interfaces
                    .get(owner)
                    .is_some_and(|i| i.owned_types.contains(resolved))
            }
        }
    }

    /// Resolves whether a type transitively contains `f32` or `f64`.
    #[must_use]
    pub fn type_has_float(&self, iface: &ResolvedInterface, ty: &TypeExpr) -> bool {
        match ty {
            TypeExpr::Prim(p) => {
                matches!(p, crate::ast::Primitive::F32 | crate::ast::Primitive::F64)
            }
            TypeExpr::String(..) | TypeExpr::Bytes(..) | TypeExpr::Owned(_) => false,
            TypeExpr::Vec(inner, ..) | TypeExpr::Option(inner) => self.type_has_float(iface, inner),
            TypeExpr::Named(name) => {
                let Some((owner, resolved, _)) = self.resolve_type(iface, name) else {
                    return false;
                };
                self.interfaces
                    .get(owner)
                    .is_some_and(|i| i.float_types.contains(resolved))
            }
        }
    }

    /// Resolves a bound expression inside `iface` to a concrete `usize`.
    ///
    /// # Errors
    /// Returns [`ValidationError`] if a referenced constant is undefined or out of range.
    pub fn resolve_bound(
        &self,
        iface: &ResolvedInterface,
        bound: &Bound,
    ) -> Result<u64, ValidationError> {
        let val = match bound {
            Bound::Literal(n) => *n,
            Bound::Const(name) => {
                iface
                    .consts
                    .get(name)
                    .copied()
                    .ok_or_else(|| ValidationError {
                        interface: iface.file.name.clone(),
                        message: format!("unknown bound constant '{name}'"),
                    })?
            }
        };
        if val == 0 || val > u64::from(u32::MAX) {
            return Err(ValidationError {
                interface: iface.file.name.clone(),
                message: format!("collection bound {val} must be in 1..={}", u32::MAX),
            });
        }
        Ok(val)
    }
}

/// Validates a set of parsed `.aeidl` files into a [`Schema`].
///
/// # Errors
/// Returns [`ValidationError`] on any duplicate identifier, unknown reference, invalid bound,
/// illegal handle usage, or infinite-size recursive type.
#[allow(clippy::too_many_lines)]
pub fn validate(files: Vec<File>) -> Result<Schema, ValidationError> {
    let mut interfaces = BTreeMap::new();
    let mut seen_ids = BTreeMap::<u16, String>::new();

    for file in files {
        let module_name = to_snake_case(&file.name);
        if file.version == 0 {
            return Err(ValidationError {
                interface: file.name,
                message: "@version must be >= 1".to_owned(),
            });
        }
        if let Some(prev) = seen_ids.insert(file.id, file.name.clone()) {
            return Err(ValidationError {
                interface: file.name,
                message: format!(
                    "duplicate @id({}) already used by interface '{prev}'",
                    file.id
                ),
            });
        }
        if interfaces.contains_key(&module_name) {
            return Err(ValidationError {
                interface: file.name,
                message: format!("duplicate interface module '{module_name}'"),
            });
        }

        let mut consts = BTreeMap::new();
        let mut local_types = BTreeMap::new();
        let mut enums = BTreeMap::new();
        let mut structs = BTreeMap::new();
        let mut groups = BTreeMap::new();

        for item in &file.items {
            match item {
                Item::Const(c) => {
                    if c.value == 0 || c.value > u64::from(u32::MAX) {
                        return Err(ValidationError {
                            interface: file.name,
                            message: format!(
                                "const '{}' value {} must be in 1..={}",
                                c.name,
                                c.value,
                                u32::MAX
                            ),
                        });
                    }
                    if consts.insert(c.name.clone(), c.value).is_some() {
                        return Err(ValidationError {
                            interface: file.name,
                            message: format!("duplicate const '{}'", c.name),
                        });
                    }
                }
                Item::Id(id) => {
                    insert_local_type(
                        &file.name,
                        &mut local_types,
                        &id.name,
                        TypeKind::Id {
                            nonzero: id.nonzero,
                        },
                    )?;
                }
                Item::Handle(h) => {
                    insert_local_type(&file.name, &mut local_types, &h.name, TypeKind::Handle)?;
                }
                Item::Enum(e) => {
                    validate_enum_shape(&file.name, e)?;
                    insert_local_type(&file.name, &mut local_types, &e.name, TypeKind::Enum)?;
                    enums.insert(e.name.clone(), e.clone());
                }
                Item::Struct(s) => {
                    validate_struct_shape(&file.name, s)?;
                    insert_local_type(&file.name, &mut local_types, &s.name, TypeKind::Struct)?;
                    structs.insert(s.name.clone(), s.clone());
                }
                Item::Messages(g) => {
                    validate_group_shape(&file.name, g)?;
                    if groups.insert(g.name.clone(), g.clone()).is_some() {
                        return Err(ValidationError {
                            interface: file.name,
                            message: format!("duplicate message group '{}'", g.name),
                        });
                    }
                }
            }
        }

        interfaces.insert(
            module_name.clone(),
            ResolvedInterface {
                file,
                module_name,
                consts,
                local_types,
                imported_refs: BTreeMap::new(),
                owned_types: BTreeSet::new(),
                float_types: BTreeSet::new(),
                owned_groups: BTreeSet::new(),
                float_groups: BTreeSet::new(),
                enums,
                structs,
                groups,
            },
        );
    }

    let mut schema = Schema { interfaces };
    let module_names: Vec<String> = schema.interfaces.keys().cloned().collect();

    // Check imports exist and no ambiguous type names exist across imports.
    for mod_name in &module_names {
        let iface_name = schema.interfaces[mod_name].file.name.clone();
        let imports = schema.interfaces[mod_name].file.imports.clone();
        let mut imported_types = BTreeMap::<String, String>::new();
        for imp in &imports {
            if !schema.interfaces.contains_key(imp) {
                return Err(ValidationError {
                    interface: iface_name,
                    message: format!("unknown imported module '{imp}'"),
                });
            }
            for type_name in schema.interfaces[imp].local_types.keys() {
                if let Some(prev) = imported_types.insert(type_name.clone(), imp.clone()) {
                    return Err(ValidationError {
                        interface: iface_name,
                        message: format!(
                            "ambiguous imported type '{type_name}' from '{prev}' and '{imp}'"
                        ),
                    });
                }
            }
        }
    }

    // Validate all type expressions, bounds, and record imported references.
    for mod_name in &module_names {
        let mut refs = BTreeMap::<String, BTreeSet<String>>::new();
        let iface = &schema.interfaces[mod_name];
        for e in iface.enums.values() {
            for v in &e.variants {
                if let Some(ty) = &v.payload {
                    validate_type_expr(&schema, iface, ty, &mut refs)?;
                }
            }
        }
        for s in iface.structs.values() {
            for f in &s.fields {
                validate_type_expr(&schema, iface, &f.ty, &mut refs)?;
            }
        }
        for g in iface.groups.values() {
            for m in &g.messages {
                for f in &m.fields {
                    validate_type_expr(&schema, iface, &f.ty, &mut refs)?;
                }
            }
        }
        if let Some(entry) = schema.interfaces.get_mut(mod_name) {
            entry.imported_refs = refs;
        }
    }

    // Reject recursive value cycles (all types must be finite-size trees).
    let mut visiting = BTreeSet::new();
    let mut visited = BTreeSet::new();
    for mod_name in &module_names {
        let local_names: Vec<String> = schema.interfaces[mod_name]
            .local_types
            .keys()
            .cloned()
            .collect();
        for name in local_names {
            check_acyclic(&schema, mod_name, &name, &mut visiting, &mut visited)?;
        }
    }

    // Compute transitive `owned_types` and `float_types` to a fixed point.
    loop {
        let mut changed = false;
        for mod_name in &module_names {
            let mut new_owned = BTreeSet::new();
            let mut new_float = BTreeSet::new();
            {
                let iface = &schema.interfaces[mod_name];
                for (name, e) in &iface.enums {
                    if e.variants.iter().any(|v| {
                        v.payload
                            .as_ref()
                            .is_some_and(|ty| schema.type_has_owned_handle(iface, ty))
                    }) {
                        new_owned.insert(name.clone());
                    }
                    if e.variants.iter().any(|v| {
                        v.payload
                            .as_ref()
                            .is_some_and(|ty| schema.type_has_float(iface, ty))
                    }) {
                        new_float.insert(name.clone());
                    }
                }
                for (name, s) in &iface.structs {
                    if s.fields
                        .iter()
                        .any(|f| schema.type_has_owned_handle(iface, &f.ty))
                    {
                        new_owned.insert(name.clone());
                    }
                    if s.fields.iter().any(|f| schema.type_has_float(iface, &f.ty)) {
                        new_float.insert(name.clone());
                    }
                }
            }
            if let Some(iface) = schema.interfaces.get_mut(mod_name) {
                for n in new_owned {
                    if iface.owned_types.insert(n) {
                        changed = true;
                    }
                }
                for n in new_float {
                    if iface.float_types.insert(n) {
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    // Compute message group ownership/float properties.
    for mod_name in &module_names {
        let mut owned_groups = BTreeSet::new();
        let mut float_groups = BTreeSet::new();
        {
            let iface = &schema.interfaces[mod_name];
            for (gname, g) in &iface.groups {
                if g.messages.iter().any(|m| {
                    m.fields
                        .iter()
                        .any(|f| schema.type_has_owned_handle(iface, &f.ty))
                }) {
                    owned_groups.insert(gname.clone());
                }
                if g.messages
                    .iter()
                    .any(|m| m.fields.iter().any(|f| schema.type_has_float(iface, &f.ty)))
                {
                    float_groups.insert(gname.clone());
                }
            }
        }
        if let Some(iface) = schema.interfaces.get_mut(mod_name) {
            iface.owned_groups = owned_groups;
            iface.float_groups = float_groups;
        }
    }

    Ok(schema)
}

fn insert_local_type(
    interface: &str,
    map: &mut BTreeMap<String, TypeKind>,
    name: &str,
    kind: TypeKind,
) -> Result<(), ValidationError> {
    if map.insert(name.to_owned(), kind).is_some() {
        return Err(ValidationError {
            interface: interface.to_owned(),
            message: format!("duplicate type '{name}'"),
        });
    }
    Ok(())
}

fn validate_enum_shape(interface: &str, decl: &EnumDecl) -> Result<(), ValidationError> {
    if decl.variants.is_empty() {
        return Err(ValidationError {
            interface: interface.to_owned(),
            message: format!("enum '{}' must declare at least one variant", decl.name),
        });
    }
    let mut names = BTreeSet::new();
    let mut tags = BTreeSet::new();
    for v in &decl.variants {
        if !names.insert(v.name.as_str()) {
            return Err(ValidationError {
                interface: interface.to_owned(),
                message: format!("duplicate variant '{}' in enum '{}'", v.name, decl.name),
            });
        }
        if !tags.insert(v.tag) {
            return Err(ValidationError {
                interface: interface.to_owned(),
                message: format!("duplicate tag {} in enum '{}'", v.tag, decl.name),
            });
        }
    }
    Ok(())
}

fn validate_struct_shape(interface: &str, decl: &StructDecl) -> Result<(), ValidationError> {
    if decl.fields.is_empty() {
        return Err(ValidationError {
            interface: interface.to_owned(),
            message: format!("struct '{}' must declare at least one field", decl.name),
        });
    }
    let mut names = BTreeSet::new();
    for f in &decl.fields {
        if !names.insert(f.name.as_str()) {
            return Err(ValidationError {
                interface: interface.to_owned(),
                message: format!("duplicate field '{}' in struct '{}'", f.name, decl.name),
            });
        }
    }
    Ok(())
}

fn validate_group_shape(interface: &str, decl: &MessageGroup) -> Result<(), ValidationError> {
    if decl.messages.is_empty() {
        return Err(ValidationError {
            interface: interface.to_owned(),
            message: format!(
                "message group '{}' must declare at least one message",
                decl.name
            ),
        });
    }
    let mut names = BTreeSet::new();
    let mut tags = BTreeSet::new();
    for m in &decl.messages {
        if !names.insert(m.name.as_str()) {
            return Err(ValidationError {
                interface: interface.to_owned(),
                message: format!("duplicate message '{}' in '{}'", m.name, decl.name),
            });
        }
        if !tags.insert(m.tag) {
            return Err(ValidationError {
                interface: interface.to_owned(),
                message: format!("duplicate tag {} in '{}'", m.tag, decl.name),
            });
        }
        let mut field_names = BTreeSet::new();
        for f in &m.fields {
            if !field_names.insert(f.name.as_str()) {
                return Err(ValidationError {
                    interface: interface.to_owned(),
                    message: format!(
                        "duplicate field '{}' in '{}::{}'",
                        f.name, decl.name, m.name
                    ),
                });
            }
        }
    }
    Ok(())
}

fn validate_type_expr(
    schema: &Schema,
    iface: &ResolvedInterface,
    ty: &TypeExpr,
    refs: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<(), ValidationError> {
    match ty {
        TypeExpr::Prim(_) => Ok(()),
        TypeExpr::String(bound, _) | TypeExpr::Bytes(bound, _) => {
            schema.resolve_bound(iface, bound)?;
            Ok(())
        }
        TypeExpr::Vec(inner, bound, _) => {
            schema.resolve_bound(iface, bound)?;
            validate_type_expr(schema, iface, inner, refs)
        }
        TypeExpr::Option(inner) => validate_type_expr(schema, iface, inner, refs),
        TypeExpr::Owned(name) => {
            let Some((owner, resolved, kind)) = schema.resolve_type(iface, name) else {
                return Err(ValidationError {
                    interface: iface.file.name.clone(),
                    message: format!("unknown handle type '{name}'"),
                });
            };
            if kind != TypeKind::Handle {
                return Err(ValidationError {
                    interface: iface.file.name.clone(),
                    message: format!("'owned' is only valid on handle types, not '{name}'"),
                });
            }
            if owner != iface.module_name {
                refs.entry(owner.to_owned())
                    .or_default()
                    .insert(resolved.to_owned());
            }
            Ok(())
        }
        TypeExpr::Named(name) => {
            let Some((owner, resolved, kind)) = schema.resolve_type(iface, name) else {
                return Err(ValidationError {
                    interface: iface.file.name.clone(),
                    message: format!("unknown type '{name}'"),
                });
            };
            if kind == TypeKind::Handle {
                return Err(ValidationError {
                    interface: iface.file.name.clone(),
                    message: format!("handle type '{name}' must be annotated 'owned {name}'"),
                });
            }
            if owner != iface.module_name {
                refs.entry(owner.to_owned())
                    .or_default()
                    .insert(resolved.to_owned());
            }
            Ok(())
        }
    }
}

fn check_acyclic(
    schema: &Schema,
    mod_name: &str,
    type_name: &str,
    visiting: &mut BTreeSet<(String, String)>,
    visited: &mut BTreeSet<(String, String)>,
) -> Result<(), ValidationError> {
    let key = (mod_name.to_owned(), type_name.to_owned());
    if visited.contains(&key) {
        return Ok(());
    }
    if !visiting.insert(key.clone()) {
        return Err(ValidationError {
            interface: schema.interfaces[mod_name].file.name.clone(),
            message: format!("recursive type cycle involving '{type_name}'"),
        });
    }
    let iface = &schema.interfaces[mod_name];
    let mut deps = Vec::new();
    if let Some(s) = iface.structs.get(type_name) {
        for f in &s.fields {
            collect_named_deps(schema, iface, &f.ty, &mut deps);
        }
    }
    if let Some(e) = iface.enums.get(type_name) {
        for v in &e.variants {
            if let Some(ty) = &v.payload {
                collect_named_deps(schema, iface, ty, &mut deps);
            }
        }
    }
    for (dep_mod, dep_name) in deps {
        check_acyclic(schema, &dep_mod, &dep_name, visiting, visited)?;
    }
    visiting.remove(&key);
    visited.insert(key);
    Ok(())
}

fn collect_named_deps(
    schema: &Schema,
    iface: &ResolvedInterface,
    ty: &TypeExpr,
    out: &mut Vec<(String, String)>,
) {
    match ty {
        TypeExpr::Prim(_) | TypeExpr::String(..) | TypeExpr::Bytes(..) | TypeExpr::Owned(_) => {}
        TypeExpr::Option(inner) | TypeExpr::Vec(inner, ..) => {
            collect_named_deps(schema, iface, inner, out);
        }
        TypeExpr::Named(name) => {
            if let Some((owner, resolved, kind)) = schema.resolve_type(iface, name)
                && matches!(kind, TypeKind::Struct | TypeKind::Enum)
            {
                out.push((owner.to_owned(), resolved.to_owned()));
            }
        }
    }
}

/// Converts `PascalCase` or `camelCase` identifiers to `snake_case`.
#[must_use]
pub fn to_snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let bytes = name.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b.is_ascii_uppercase() {
            if i > 0 {
                let prev = bytes[i - 1];
                let next_lower = bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase);
                if prev.is_ascii_lowercase()
                    || prev.is_ascii_digit()
                    || (prev.is_ascii_uppercase() && next_lower)
                {
                    out.push('_');
                }
            }
            out.push(b.to_ascii_lowercase() as char);
        } else {
            out.push(b as char);
        }
    }
    out
}
