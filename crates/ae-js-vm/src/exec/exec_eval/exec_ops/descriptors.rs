use super::*;

impl<'gc> Interp<'gc> {
    /// Enumerable string-keyed values or key/value pairs used by
    /// `Object.values` and `Object.entries` (ECMA-262 §20.1.2.21–22).
    pub(crate) fn object_values_or_entries(
        &mut self,
        source: Val<'gc>,
        entries: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let source = self.to_object(source)?;
        let keys = self.own_property_keys(source)?;
        let out = self.new_array()?;
        let mut out_index = 0u32;
        for key in keys {
            let key_text = match &key {
                PKey::Index(index) => index.to_string(),
                PKey::Str(text) => text.clone().into(),
                PKey::Sym(_) => continue,
            };
            let enumerable = self
                .own_property(source, &key)?
                .is_some_and(|desc| desc.enumerable);
            if !enumerable {
                continue;
            }
            let value = self.get(source, key, source)?;
            let item = if entries {
                let key_value = self.new_string(&key_text)?;
                let pair = self.new_array()?;
                self.create_data_index(pair, 0, key_value)?;
                self.create_data_index(pair, 1, value)?;
                pair
            } else {
                value
            };
            self.create_data_index(out, out_index, item)?;
            out_index = out_index.saturating_add(1);
        }
        Ok(out)
    }

    /// `FromPropertyDescriptor` (ECMA-262 §6.2.6.4) for ordinary descriptor objects.
    pub(crate) fn property_descriptor_object(
        &mut self,
        desc: &OwnProperty<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let out = self.new_object()?;
        if desc.accessor {
            let getter = desc.getter.unwrap_or_else(Val::undef);
            let setter = desc.setter.unwrap_or_else(Val::undef);
            self.create_data_str(out, "get", getter)?;
            self.create_data_str(out, "set", setter)?;
        } else {
            self.create_data_str(out, "value", desc.value)?;
            self.create_data_str(out, "writable", Val::bool(desc.writable))?;
        }
        self.create_data_str(out, "enumerable", Val::bool(desc.enumerable))?;
        self.create_data_str(out, "configurable", Val::bool(desc.configurable))?;
        Ok(out)
    }

    /// `Object.getOwnPropertyDescriptors` (ECMA-262 §20.1.2.9): every own key,
    /// including symbols, receives its own descriptor object.
    pub(crate) fn object_get_own_property_descriptors(
        &mut self,
        source: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let source = self.to_object(source)?;
        let out = self.new_object()?;
        for key in self.own_property_keys(source)? {
            let Some(desc) = self.own_property(source, &key)? else {
                continue;
            };
            let desc_obj = self.property_descriptor_object(&desc)?;
            self.create_data_property_or_throw(out, &key, desc_obj)?;
        }
        Ok(out)
    }

    /// `ObjectDefineProperties` (ECMA-262 §20.1.2.3.1). Enumerable own string
    /// and symbol keys of the properties object are read in own-key order;
    /// every descriptor object is observed and converted before any target
    /// definition is applied.
    pub(crate) fn object_define_properties(
        &mut self,
        obj: Val<'gc>,
        props: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(obj)? {
            return Err(self.type_error("Object.defineProperties target is not an object"));
        }
        let props = self.to_object(props)?;
        let keys = self.own_property_keys(props)?;
        let mut descriptors = Vec::new();
        for key in keys {
            let enumerable = self
                .own_property(props, &key)?
                .is_some_and(|desc| desc.enumerable);
            if !enumerable {
                continue;
            }
            let desc_obj = self.get(props, key.clone(), props)?;
            let desc = self.property_descriptor(desc_obj)?;
            descriptors.push((key, desc));
        }
        // ObjectDefineProperties reads and converts every descriptor before
        // defining any of them, so definitions cannot affect subsequent
        // descriptor observation or conversion.
        for (key, desc) in descriptors {
            if !self.define_own_property(obj, &key, desc)? {
                return Err(self.type_error("Cannot define property"));
            }
        }
        Ok(obj)
    }

    pub(crate) fn own_keys(
        &mut self,
        obj: Val<'gc>,
        enumerable_only: bool,
    ) -> Result<Vec<String>, Fail<'gc>> {
        let mut keys = Vec::new();
        for key in self.own_property_keys(obj)? {
            let text = match key {
                PKey::Index(index) => index.to_string(),
                PKey::Str(text) => text.into(),
                PKey::Sym(_) => continue,
            };
            if enumerable_only {
                let key = parse_key(&text);
                if !self
                    .own_property(obj, &key)?
                    .is_some_and(|desc| desc.enumerable)
                {
                    continue;
                }
            }
            keys.push(text);
        }
        Ok(keys)
    }

    /// Own property keys in the order required by ECMA-262 §10.1.11.1:
    /// integer indices ascending, then string keys in insertion order, then symbols.
    pub(crate) fn own_property_keys(&mut self, obj: Val<'gc>) -> Result<Vec<PKey>, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(Vec::new());
        };
        let kind = self.kind(cell)?;
        if kind == crate::cell::KIND_MODULE_NS {
            return self.namespace_keys(cell);
        }
        if kind == KIND_PROXY {
            return self.proxy_own_keys(cell);
        }
        // WHATWG Web IDL §3.9.7: a live `NodeList`/`HTMLCollection`/`CSSRuleList`
        // exposes its supported property indices as own properties, followed by
        // any own string properties and symbols.
        if (kind == crate::cell::KIND_DOM_COLLECTION && self.dom_collection_is_live(cell)?)
            || kind == crate::cell::KIND_CSS_RULE_LIST
        {
            let count = if kind == crate::cell::KIND_CSS_RULE_LIST {
                self.css_rule_list_len(cell)?
            } else {
                self.dom_collection_member_count(cell)?
            };
            let mut indexed: Vec<u32> = (0..count).collect();
            let mut named = Vec::new();
            for text in self.string_keys(cell, false)? {
                if let PKey::Index(index) = parse_key(&text) {
                    if index >= count {
                        indexed.push(index);
                    }
                } else {
                    named.push(text);
                }
            }
            indexed.sort_unstable();
            indexed.dedup();
            let mut keys: Vec<PKey> = indexed.into_iter().map(PKey::Index).collect();
            if let Some(shape) = self.dom_legacy_shape(cell)? {
                keys.extend(self.dom_legacy_named_keys(cell, shape)?);
            }
            keys.extend(named.into_iter().map(PKey::Str));
            let object = self.scope.get(cell).map_err(fail_gc)?;
            for prop in object.props() {
                if let Key::Sym(id) = prop.key {
                    keys.push(PKey::Sym(id));
                }
            }
            return Ok(keys);
        }
        let strings = self.string_keys(cell, false)?;
        let mut indexed = Vec::new();
        let mut named = Vec::new();
        for text in strings {
            if let PKey::Index(index) = parse_key(&text) {
                indexed.push((index, text));
            } else {
                named.push(text);
            }
        }
        indexed.sort_by_key(|(index, _)| *index);
        if kind == KIND_FUNCTION
            && !self.fn_name_deleted(cell)?
            && !named.iter().any(|text| text == "name")
        {
            let at = named
                .iter()
                .position(|text| text == "length")
                .map_or(0, |index| index.saturating_add(1));
            named.insert(at, "name".into());
        }
        let mut keys = Vec::new();
        for (index, _) in indexed {
            keys.push(PKey::Index(index));
        }
        // Web IDL §3.9.6: supported property names follow the indices and
        // precede the object's own string and symbol keys.
        if let Some(shape) = self.dom_legacy_shape(cell)? {
            keys.extend(self.dom_legacy_named_keys(cell, shape)?);
        }
        for text in named {
            keys.push(PKey::Str(text));
        }
        let object = self.scope.get(cell).map_err(fail_gc)?;
        for prop in object.props() {
            if let Key::Sym(id) = prop.key {
                keys.push(PKey::Sym(id));
            }
        }
        Ok(keys)
    }

    /// Convert a property key back into a JavaScript value for `CreateArrayFromList`.
    pub(crate) fn key_value(&mut self, key: &PKey) -> Result<Val<'gc>, Fail<'gc>> {
        match key {
            PKey::Sym(id) => Ok(Val::symbol(*id)),
            PKey::Index(index) => self.new_string(&index.to_string()),
            PKey::Str(text) => self.new_string(text),
        }
    }

    /// `[[GetOwnProperty]]` for the object shapes this tier implements.
    ///
    /// Spec: ECMA-262 §10.1.5.1, §10.4.2, §10.4.3.1, and §10.4.5.1.
    /// Typed-array integer indices are enumerable, writable, and
    /// non-configurable. String indices are enumerable while `length` is not;
    /// both are non-writable and non-configurable.
    /// ECMA-262 §10.4.4.1 — arguments exotic `[[GetOwnProperty]]`: while the
    /// index is linked the descriptor's value comes live from the binding.
    pub(crate) fn own_property(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
    ) -> Result<Option<OwnProperty<'gc>>, Fail<'gc>> {
        let mut found = self.own_property_inner(obj, key)?;
        if let (Some(prop), Some(index)) = (found.as_mut(), Self::key_index(key)) {
            if let Some((env, pos)) = self.mapped_link(obj, index)? {
                prop.value = self.read_binding(env, pos, false)?;
            }
        }
        Ok(found)
    }

    fn own_property_inner(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
    ) -> Result<Option<OwnProperty<'gc>>, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(None);
        };
        let kind = self.kind(cell)?;
        if kind == crate::cell::KIND_MODULE_NS
            && let Some(name) = module_runtime::namespace_name(key)
        {
            return self.namespace_own_str(cell, name.as_ref());
        }
        if kind == KIND_PROXY && !private_keyed(key) {
            return self.proxy_get_own_property(cell, key);
        }
        // WHATWG Web IDL §3.9.4: every supported property index of a live
        // `NodeList`/`HTMLCollection` is a non-writable, enumerable,
        // configurable own data property whose value is the live member. An own
        // property (script shadow) takes precedence. §3.9.1 adds the named
        // properties of `HTMLCollection`, `NamedNodeMap`, and `DOMStringMap`.
        if kind == crate::cell::KIND_DOM_COLLECTION
            && self.dom_collection_is_live(cell)?
            && self.prop_at(cell, key)?.is_none()
            && let Some(index) = Self::key_index(key)
            && let Some(value) = self.dom_collection_index(cell, index)?
        {
            return Ok(Some(OwnProperty {
                value,
                getter: None,
                setter: None,
                writable: false,
                enumerable: true,
                configurable: true,
                accessor: false,
            }));
        }
        if kind == crate::cell::KIND_CSS_RULE_LIST
            && self.prop_at(cell, key)?.is_none()
            && let Some(index) = Self::key_index(key)
            && let Some(value) = self.css_rule_list_index(cell, index)?
        {
            return Ok(Some(OwnProperty {
                value,
                getter: None,
                setter: None,
                writable: false,
                enumerable: true,
                configurable: true,
                accessor: false,
            }));
        }
        if let Some(own) = self.dom_legacy_named_own_property(cell, key)? {
            return Ok(Some(own));
        }
        if kind == KIND_TYPED_ARRAY
            && let Some(index) = self.typed_numeric_index(key)
        {
            if !self.typed_array_has_index(cell, index)? {
                return Ok(None);
            }
            // Immutable-arraybuffer proposal: an element of an immutable
            // buffer is a non-writable, non-configurable data property; every
            // mutable buffer keeps the fully writable/configurable shape.
            let mutable = !self.typed_array_immutable(cell)?;
            return Ok(Some(OwnProperty {
                value: self.typed_array_get(cell, index)?,
                getter: None,
                setter: None,
                writable: mutable,
                enumerable: true,
                configurable: mutable,
                accessor: false,
            }));
        }
        if kind == KIND_ARRAY && is_length(key) {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            return Ok(Some(OwnProperty {
                value: Val::number(object.length()),
                getter: None,
                setter: None,
                writable: object.length_writable(),
                enumerable: false,
                configurable: kind == KIND_ARGUMENTS,
                accessor: false,
            }));
        }
        if kind == KIND_REGEXP {
            if is_named(key, "lastIndex") {
                let (imm, raw, writable) = {
                    let object = self.scope.get(cell).map_err(fail_gc)?;
                    (
                        object.regexp_last_imm(),
                        object.regexp_last_field().raw().raw(),
                        object.regexp_li_writable(),
                    )
                };
                let value = self.read_edge(cell, imm, raw, JsCell::regexp_last_field)?;
                return Ok(Some(OwnProperty {
                    value,
                    getter: None,
                    setter: None,
                    writable,
                    enumerable: false,
                    configurable: false,
                    accessor: false,
                }));
            }
        }

        if kind == KIND_STRING {
            if is_length(key) {
                let length = self.with_string_units(Val::from_cell(cell), <[u16]>::len)?;
                return Ok(Some(OwnProperty {
                    value: Val::number(length as f64),
                    getter: None,
                    setter: None,
                    writable: false,
                    enumerable: false,
                    configurable: false,
                    accessor: false,
                }));
            }
            // A string index reads one UTF-16 code unit; a surrogate pair
            // therefore surfaces as two lone-surrogate strings.
            if let PKey::Index(index) = key
                && let Some(unit) = self.with_string_units(Val::from_cell(cell), |units| {
                    units.get(value::u32_as_usize(*index)).copied()
                })?
            {
                return Ok(Some(OwnProperty {
                    value: self.new_string_units(&[unit])?,
                    getter: None,
                    setter: None,
                    writable: false,
                    enumerable: true,
                    configurable: false,
                    accessor: false,
                }));
            }
        }
        if let Some(view) = self.prop_at(cell, key)? {
            if view.accessor {
                let getter = if view.getter == 0 {
                    None
                } else {
                    Some(
                        self.read_edge(cell, value::undef(), view.getter, move |object| {
                            object
                                .props()
                                .get(view.index)
                                .map(|prop| &prop.getter)
                                .unwrap_or(object.proto())
                        })?,
                    )
                };
                let setter = if view.setter == 0 {
                    None
                } else {
                    Some(
                        self.read_edge(cell, value::undef(), view.setter, move |object| {
                            object
                                .props()
                                .get(view.index)
                                .map(|prop| &prop.setter)
                                .unwrap_or(object.proto())
                        })?,
                    )
                };
                return Ok(Some(OwnProperty {
                    value: Val::undef(),
                    getter,
                    setter,
                    writable: false,
                    enumerable: view.enumerable,
                    configurable: view.configurable,
                    accessor: true,
                }));
            }
            let value = self.read_edge(cell, view.imm, view.edge, move |object| {
                object
                    .props()
                    .get(view.index)
                    .map(|prop| &prop.value.edge)
                    .unwrap_or(object.proto())
            })?;
            return Ok(Some(OwnProperty {
                value,
                getter: None,
                setter: None,
                writable: view.writable,
                enumerable: view.enumerable,
                configurable: view.configurable,
                accessor: false,
            }));
        }
        if kind == KIND_FUNCTION && is_named(key, "name") && !self.fn_name_deleted(cell)? {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            let name = object.name().to_owned();
            // ECMA-262 §10.2.4: %ThrowTypeError% alone carries a
            // non-configurable name among virtualized function names.
            let configurable = object.native_id() != crate::native::N_THROW_TYPE_ERROR;
            return Ok(Some(OwnProperty {
                value: self.new_string(&name)?,
                getter: None,
                setter: None,
                writable: false,
                enumerable: false,
                configurable,
                accessor: false,
            }));
        }
        if (kind == KIND_ARRAY || kind == KIND_ARGUMENTS)
            && let PKey::Index(index) = key
            && let Some(element) = self.element_at(cell, *index)?
        {
            let value = self.read_edge(cell, element.imm, element.edge, move |object| {
                object
                    .elements_map()
                    .and_then(|map| map.get(*index))
                    .map(|element| &element.slot.edge)
                    .unwrap_or(object.proto())
            })?;
            return Ok(Some(OwnProperty {
                value,
                getter: None,
                setter: None,
                writable: element.writable,
                enumerable: element.enumerable,
                configurable: element.configurable,
                accessor: false,
            }));
        }
        if kind == KIND_WEB_STORAGE
            && !is_named(key, "length")
            && self.storage_named_visible(cell, key)?
            && let Some(value) = self.storage_lookup(cell, key)?
        {
            // Web IDL §3.9.1/§3.7.4.1: visible named properties are
            // writable, enumerable, configurable data descriptors.
            return Ok(Some(OwnProperty {
                value,
                getter: None,
                setter: None,
                writable: true,
                enumerable: true,
                configurable: true,
                accessor: false,
            }));
        }
        Ok(None)
    }

    /// Spec: ECMA-262 §20.1.3.4 steps 3–5. Only the receiver's own
    /// property descriptor participates; the prototype chain is not consulted.
    pub(crate) fn own_property_is_enumerable(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
    ) -> Result<bool, Fail<'gc>> {
        Ok(self
            .own_property(obj, key)?
            .is_some_and(|desc| desc.enumerable))
    }

    /// Find an accessor by walking the prototype chain for the legacy
    /// `__lookupGetter__` and `__lookupSetter__` methods (ECMA-262 §20.1.3.9.3–4).
    pub(crate) fn lookup_accessor(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
        getter: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // The walk ascends through [[GetPrototypeOf]] at every step rather
        // than reading raw cell links, so a proxy in the chain answers with
        // its trap result — including an abrupt completion, which the legacy
        // lookup methods must propagate (ECMA-262 §B.2.2.4-5 step 4.c).
        let mut current = obj;
        let mut seen = ChainSeen::new();
        while let Some(cell) = current.cell {
            let raw = cell.compressed().raw();
            if seen.visit(raw) {
                break;
            }
            if let Some(desc) = self.own_property(current, key)? {
                if !desc.accessor {
                    return Ok(Val::undef());
                }
                return Ok(if getter {
                    desc.getter.unwrap_or_else(Val::undef)
                } else {
                    desc.setter.unwrap_or_else(Val::undef)
                });
            }
            current = self.get_prototype(current)?;
        }
        Ok(Val::undef())
    }

    pub(crate) fn get_prototype(&mut self, obj: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(Val::null());
        };
        if self.kind(cell)? == KIND_PROXY {
            return self.proxy_get_prototype(cell);
        }
        Ok(match self.proto_of(cell)? {
            Some(proto) => Val::from_cell(proto),
            None => Val::null(),
        })
    }

    pub(crate) fn set_prototype(
        &mut self,
        obj: Val<'gc>,
        proto: Val<'gc>,
        strict: bool,
    ) -> Result<(), Fail<'gc>> {
        if self.is_nullish(obj) {
            return Err(self.type_error("Object.setPrototypeOf called on null or undefined"));
        }
        if !self.is_null(proto) && !self.is_object(proto)? {
            return Err(self.type_error("Object prototype may only be an Object or null"));
        }
        if !self.is_object(obj)? {
            return self.strict_fail(strict, "Cannot set prototype of a primitive");
        }
        if self.set_prototype_status(obj, proto)? {
            Ok(())
        } else {
            self.strict_fail(strict, "Cannot set prototype")
        }
    }

    /// Ordinary `[[SetPrototypeOf]]` (ECMA-262 §10.1.2.1), including the
    /// same-value, extensibility, and cycle Boolean failure cases.
    pub(crate) fn set_prototype_status(
        &mut self,
        obj: Val<'gc>,
        proto: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(false);
        };
        if self.kind(cell)? == KIND_PROXY {
            return self.proxy_set_prototype(cell, proto);
        }
        let (_, extensible) = self.flags(cell)?;
        let next = proto.cell;
        let current = self.proto_of(cell)?;
        if same_opt(current, next) {
            return Ok(true);
        }
        // ECMA-262 §9.4.7: the Object prototype object is an immutable
        // prototype exotic object — its [[SetPrototypeOf]] answers true only
        // for the value it already holds, never for a chain mutation.
        if cell.compressed().raw() == self.object_proto.compressed().raw() {
            return Ok(false);
        }
        if !extensible {
            return Ok(false);
        }
        if let Some(next_cell) = next
            && self.proto_cycle(cell, next_cell)?
        {
            return Ok(false);
        }
        self.scope
            .write_field(cell, |object| object.proto(), next)
            .map_err(fail_gc)?;
        Ok(true)
    }

    /// `ToPropertyDescriptor` (ECMA-262 §6.2.6.5), including inherited
    /// descriptor fields and the exact evaluation order required by the spec.
    pub(crate) fn property_descriptor(
        &mut self,
        obj: Val<'gc>,
    ) -> Result<PropertyDesc<'gc>, Fail<'gc>> {
        if !self.is_object(obj)? {
            return Err(self.type_error("Property description must be an object"));
        }
        self.with_native_roots(|vm| {
            let obj = vm.root_native(obj);
            let mut desc = PropertyDesc::empty();
            let mut data = None;
            let mut get = None;
            if vm.has(obj.get(vm), &PKey::Str("enumerable".into()))? {
                let value = vm.get_str(obj.get(vm), "enumerable")?;
                desc.enumerable = Some(vm.to_boolean(value)?);
            }
            if vm.has(obj.get(vm), &PKey::Str("configurable".into()))? {
                let value = vm.get_str(obj.get(vm), "configurable")?;
                desc.configurable = Some(vm.to_boolean(value)?);
            }
            if vm.has(obj.get(vm), &PKey::Str("value".into()))? {
                let value = vm.get_str(obj.get(vm), "value")?;
                data = Some(vm.root_native(value));
            }
            if vm.has(obj.get(vm), &PKey::Str("writable".into()))? {
                let value = vm.get_str(obj.get(vm), "writable")?;
                desc.writable = Some(vm.to_boolean(value)?);
            }
            if vm.has(obj.get(vm), &PKey::Str("get".into()))? {
                let getter = vm.get_str(obj.get(vm), "get")?;
                if !vm.is_undefined(getter) && !vm.is_callable(getter)? {
                    return Err(vm.type_error("Getter must be a function"));
                }
                get = Some(vm.root_native(getter));
            }
            if vm.has(obj.get(vm), &PKey::Str("set".into()))? {
                let setter = vm.get_str(obj.get(vm), "set")?;
                if !vm.is_undefined(setter) && !vm.is_callable(setter)? {
                    return Err(vm.type_error("Setter must be a function"));
                }
                desc.setter = Some(setter);
            }
            desc.value = data.map(|value| value.get(vm));
            desc.getter = get.map(|getter| getter.get(vm));
            if desc.is_accessor() && desc.is_data() {
                return Err(vm.type_error("Invalid property descriptor"));
            }
            Ok(desc)
        })
    }

    /// Object-model `[[DefineOwnProperty]]` returning the spec Boolean rather
    /// than throwing for an incompatible descriptor.
    ///
    /// Spec: ECMA-262 §10.1.6, §10.4.2.1, and §10.4.5.4.
    /// ECMA-262 §10.4.4.2 — arguments exotic `[[DefineOwnProperty]]`: a bare
    /// writable:false redefinition snapshots the live binding value into the
    /// property first; a successful define then writes through to the binding
    /// or severs the link for accessor shapes and writability loss.
    pub(crate) fn define_own_property(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
        desc: PropertyDesc<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if let Some(cell) = obj.cell
            && self.kind(cell)? == crate::cell::KIND_MODULE_NS
            && let Some(name) = module_runtime::namespace_name(key)
        {
            // An export's descriptor is writable, enumerable, and
            // non-configurable. A request that does not change those
            // attributes succeeds; anything else is rejected. Absent
            // exports cannot be created.
            if !self.namespace_has(cell, name.as_ref())? {
                return Ok(false);
            }
            let changes_value =
                desc.value.is_some() || desc.getter.is_some() || desc.setter.is_some();
            let conflicts = desc.writable == Some(false)
                || desc.enumerable == Some(false)
                || desc.configurable == Some(true);
            return Ok(!changes_value && !conflicts);
        }
        let index = Self::key_index(key);
        let link = match index {
            Some(at) => self.mapped_link(obj, at)?,
            None => None,
        };
        let is_accessor = desc.getter.is_some() || desc.setter.is_some();
        let is_data = desc.value.is_some() || desc.writable.is_some();
        let desc_value = desc.value;
        let write_false = desc.writable == Some(false);
        let mut adjusted = desc;
        if link.is_some() && is_data && adjusted.value.is_none() && write_false {
            if let Some((env, pos)) = link {
                adjusted.value = Some(self.read_binding(env, pos, false)?);
            }
        }
        let allowed = self.define_own_property_inner(obj, key, adjusted)?;
        if !allowed {
            return Ok(false);
        }
        if let (Some((env, pos)), Some(at)) = (link, index) {
            if is_accessor {
                self.mapped_unlink(obj, at);
            } else {
                if let Some(value) = desc_value {
                    self.write_binding(env, pos, value, false)?;
                }
                if write_false {
                    self.mapped_unlink(obj, at);
                }
            }
        }
        Ok(true)
    }

    fn define_own_property_inner(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
        desc: PropertyDesc<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(false);
        };
        let kind = self.kind(cell)?;
        // Web IDL §3.9.3. DOMRectList has no indexed setter.
        if kind == crate::cell::KIND_DOM_RECT_LIST && Self::key_index(key).is_some() {
            return Ok(false);
        }
        if kind == KIND_PROXY && !private_keyed(key) {
            return self.proxy_define_property(cell, key, desc);
        }
        if kind == KIND_TYPED_ARRAY
            && let Some(index) = self.typed_numeric_index(key)
        {
            return self.define_typed_index(cell, key, index, desc);
        }
        if kind == KIND_WEB_STORAGE
            && let Some(key_units) = Self::storage_units_key(key)
        {
            // Web IDL §3.9.3 step 2: accessor descriptors cannot describe a
            // named storage property; data descriptors invoke the named setter.
            if desc.is_accessor() || !desc.is_data() {
                return Err(self.type_error("Cannot redefine a Web Storage named property"));
            }
            let value = desc.value.unwrap_or_else(Val::undef);
            let value = self.to_string(value)?;
            self.storage_set_units(cell, key_units, utf16_units(&value))?;
            return Ok(true);
        }
        if kind == KIND_ARRAY {
            return self.array_define_own_property(cell, key, desc);
        }
        // Web IDL §3.9.3: the legacy platform object internal method decides
        // whether a supported index or name is definable at all.
        if let Some(allowed) = self.dom_legacy_define(cell, key, desc)? {
            return Ok(allowed);
        }
        self.ordinary_define_property(cell, key, desc)
    }

    fn ordinary_define_property(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        desc: PropertyDesc<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let current = self.own_property(Val::from_cell(cell), key)?;
        let extensible = self.flags(cell)?.1;
        self.validate_apply_property_descriptor(cell, key, extensible, desc, current)
    }

    /// `ValidateAndApplyPropertyDescriptor` (ECMA-262 §10.1.6.3).
    pub(crate) fn validate_apply_property_descriptor(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        extensible: bool,
        desc: PropertyDesc<'gc>,
        current: Option<OwnProperty<'gc>>,
    ) -> Result<bool, Fail<'gc>> {
        let Some(current) = current else {
            if !extensible {
                return Ok(false);
            }
            let enumerable = desc.enumerable.unwrap_or(false);
            let configurable = desc.configurable.unwrap_or(false);
            if desc.is_accessor() {
                self.write_complete_property(
                    cell,
                    key,
                    true,
                    Val::undef(),
                    false,
                    enumerable,
                    configurable,
                    desc.getter.unwrap_or_else(Val::undef),
                    desc.setter.unwrap_or_else(Val::undef),
                )?;
            } else {
                self.write_complete_property(
                    cell,
                    key,
                    false,
                    desc.value.unwrap_or_else(Val::undef),
                    desc.writable.unwrap_or(false),
                    enumerable,
                    configurable,
                    Val::undef(),
                    Val::undef(),
                )?;
            }
            return Ok(true);
        };
        if !desc.has_any() {
            return Ok(true);
        }
        if !current.configurable {
            if desc.configurable == Some(true) {
                return Ok(false);
            }
            if desc
                .enumerable
                .is_some_and(|enumerable| enumerable != current.enumerable)
            {
                return Ok(false);
            }
            if !desc.is_generic() && desc.is_accessor() != current.accessor {
                return Ok(false);
            }
            if current.accessor {
                let current_getter = current.getter.unwrap_or_else(Val::undef);
                let current_setter = current.setter.unwrap_or_else(Val::undef);
                if let Some(getter) = desc.getter
                    && !self.same_value(getter, current_getter)?
                {
                    return Ok(false);
                }
                if let Some(setter) = desc.setter
                    && !self.same_value(setter, current_setter)?
                {
                    return Ok(false);
                }
            } else if !current.writable {
                if desc.writable == Some(true) {
                    return Ok(false);
                }
                if let Some(value) = desc.value
                    && !self.same_value(value, current.value)?
                {
                    return Ok(false);
                }
            }
        }

        let target_accessor = if desc.is_generic() {
            current.accessor
        } else {
            desc.is_accessor()
        };
        let enumerable = desc.enumerable.unwrap_or(current.enumerable);
        let configurable = desc.configurable.unwrap_or(current.configurable);
        let (value, writable, getter, setter) = if target_accessor != current.accessor {
            if target_accessor {
                (
                    Val::undef(),
                    false,
                    desc.getter.unwrap_or_else(Val::undef),
                    desc.setter.unwrap_or_else(Val::undef),
                )
            } else {
                (
                    desc.value.unwrap_or_else(Val::undef),
                    desc.writable.unwrap_or(false),
                    Val::undef(),
                    Val::undef(),
                )
            }
        } else if target_accessor {
            (
                Val::undef(),
                false,
                desc.getter.or(current.getter).unwrap_or_else(Val::undef),
                desc.setter.or(current.setter).unwrap_or_else(Val::undef),
            )
        } else {
            (
                desc.value.unwrap_or(current.value),
                desc.writable.unwrap_or(current.writable),
                Val::undef(),
                Val::undef(),
            )
        };
        self.write_complete_property(
            cell,
            key,
            target_accessor,
            value,
            writable,
            enumerable,
            configurable,
            getter,
            setter,
        )?;
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_complete_property(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        accessor: bool,
        value: Val<'gc>,
        writable: bool,
        enumerable: bool,
        configurable: bool,
        getter: Val<'gc>,
        setter: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let kind = self.kind(cell)?;
        if kind == KIND_ARRAY && is_length(key) {
            let Some(number) = self.as_number(value) else {
                return Err(host("array length is not numeric"));
            };
            self.scope
                .mutate_cell_payload(cell, |object| {
                    object.set_length(number);
                    object.set_length_writable(writable);
                })
                .map_err(fail_gc)?;
            return Ok(());
        }
        // String indices, string length, and RegExp source/flags are immutable
        // virtual properties. Validation has already rejected every observable
        // mutation, so a successful validating descriptor is a no-op.
        if kind == KIND_STRING && self.is_string_unit_key(Val::from_cell(cell), key)? {
            return Ok(());
        }
        if kind == KIND_REGEXP && is_named(key, "lastIndex") && !accessor {
            // Attribute mutations ride along: freeze and defineProperty can
            // strip writability — validation upstream has already merged the
            // descriptor against the current attributes, so the bit arriving
            // here is the correct end state. The value is stored uncoerced;
            // `ToLength` happens where a matcher reads it.
            self.scope
                .mutate_cell(cell, |object, token| {
                    object.set_regexp_li_writable(writable);
                    write_slot(token, object.extra_mut().regexp_last_mut(), value);
                })
                .map_err(fail_gc)?;
            return Ok(());
        }
        if (kind == KIND_ARRAY || kind == KIND_ARGUMENTS)
            && let PKey::Index(index) = key
        {
            if accessor {
                let stored = stored_key(key);
                self.scope
                    .mutate_cell(cell, |object, token| {
                        if let Some(elements) = object.elements_map_mut_opt() {
                            elements.remove(*index);
                        }
                        let mut prop = Prop::data(stored, value::undef());
                        prop.accessor = true;
                        prop.writable = false;
                        prop.enumerable = enumerable;
                        prop.configurable = configurable;
                        prop.getter = token.field_option(getter.cell);
                        prop.setter = token.field_option(setter.cell);
                        if let Some(pos) = prop_pos_pkey(object, key) {
                            object.props_mut()[pos] = prop;
                        } else {
                            object.push_prop(prop);
                        }
                    })
                    .map_err(fail_gc)?;
            } else {
                // A same-named string property has to disappear, which rewrites
                // a second edge; only that rare shape needs the whole-object
                // transaction.
                let shadowed = {
                    let object = self.scope.get(cell).map_err(fail_gc)?;
                    object
                        .props()
                        .iter()
                        .any(|prop| prop_matches(&prop.key, key))
                };
                if shadowed {
                    self.scope
                        .mutate_cell(cell, |object, token| {
                            object.retain_props(|prop| !prop_matches(&prop.key, key));
                            let elements = object.elements_map_mut();
                            if !(writable && enumerable && configurable) {
                                elements.mark_dense_special();
                            }
                            let element = elements.get_or_insert_default(*index);
                            write_slot(token, &mut element.slot, value);
                            element.writable = writable;
                            element.enumerable = enumerable;
                            element.configurable = configurable;
                        })
                        .map_err(fail_gc)?;
                } else {
                    // One-element store: barrier only the element's own edge.
                    self.scope
                        .mutate_cell_field(
                            cell,
                            |object| element_edge(object, *index),
                            |object, token| {
                                let elements = object.elements_map_mut();
                                if !(writable && enumerable && configurable) {
                                    elements.mark_dense_special();
                                }
                                let element = elements.get_or_insert_default(*index);
                                write_slot(token, &mut element.slot, value);
                                element.writable = writable;
                                element.enumerable = enumerable;
                                element.configurable = configurable;
                            },
                        )
                        .map_err(fail_gc)?;
                }
            }
            return Ok(());
        }
        if !accessor {
            let existing = {
                let object = self.scope.get(cell).map_err(fail_gc)?;
                prop_pos_pkey(object, key).map(|pos| (pos, object.props()[pos].accessor))
            };
            match existing {
                None => {
                    return self.push_data(cell, key, value, writable, enumerable, configurable);
                }
                Some((pos, false)) => {
                    self.scope
                        .mutate_cell_field(
                            cell,
                            |object| prop_value_edge(object, pos),
                            |object, token| {
                                if let Some(prop) = object.props_mut().get_mut(pos) {
                                    prop.writable = writable;
                                    prop.enumerable = enumerable;
                                    prop.configurable = configurable;
                                    write_slot(token, &mut prop.value, value);
                                }
                            },
                        )
                        .map_err(fail_gc)?;
                    return Ok(());
                }
                Some((_, true)) => {}
            }
        }
        let stored = stored_key(key);
        self.scope
            .mutate_cell(cell, |object, token| {
                let mut prop = Prop::data(stored, value::undef());
                prop.accessor = accessor;
                prop.writable = writable;
                prop.enumerable = enumerable;
                prop.configurable = configurable;
                if accessor {
                    prop.getter = token.field_option(getter.cell);
                    prop.setter = token.field_option(setter.cell);
                } else {
                    write_slot(token, &mut prop.value, value);
                }
                if let Some(pos) = prop_pos_pkey(object, key) {
                    object.props_mut()[pos] = prop;
                } else {
                    object.push_prop(prop);
                }
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    fn array_define_own_property(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        desc: PropertyDesc<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if is_length(key) {
            return self.array_set_length(cell, desc);
        }
        if let PKey::Index(index) = key {
            let (length, length_writable) = {
                let object = self.scope.get(cell).map_err(fail_gc)?;
                (object.length(), object.length_writable())
            };
            if f64::from(*index) >= length && !length_writable {
                return Ok(false);
            }
            if !self.ordinary_define_property(cell, key, desc)? {
                return Ok(false);
            }
            if f64::from(*index) >= length {
                self.set_array_length_min(cell, index.saturating_add(1))?;
            }
            return Ok(true);
        }
        self.ordinary_define_property(cell, key, desc)
    }

    /// `ArraySetLength` (ECMA-262 §10.4.2.4).
    fn array_set_length(
        &mut self,
        cell: Gc<'gc, JsCell>,
        desc: PropertyDesc<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let key = PKey::Str("length".into());
        let Some(value) = desc.value else {
            return self.ordinary_define_property(cell, &key, desc);
        };
        let first = self.to_number(value)?;
        let new_length = value::to_uint32(first);
        let number_length = self.to_number(value)?;
        let canonical = f64::from(new_length);
        if canonical != number_length {
            return Err(self.range_error("Invalid array length"));
        }
        let mut new_desc = desc;
        new_desc.value = Some(Val::number(canonical));
        let (old_length, old_writable) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (object.length(), object.length_writable())
        };
        if canonical >= old_length {
            return self.ordinary_define_property(cell, &key, new_desc);
        }
        if !old_writable {
            return Ok(false);
        }
        let new_writable = new_desc.writable.unwrap_or(true);
        if !new_writable {
            new_desc.writable = Some(true);
        }
        if !self.ordinary_define_property(cell, &key, new_desc)? {
            return Ok(false);
        }
        let indexes = self.array_index_keys(cell)?;
        // ECMA-262 §10.4.2.4 step 15 deletes the truncated indices from the
        // highest down and stops at the first one it cannot delete. The
        // receiver is a real array, so no proxy trap or user code runs
        // between those deletions: every removable tail index is dropped in
        // one barrier transaction instead of one full-object trace each.
        let mut removable = Vec::new();
        let mut pinned = None;
        {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            for index in indexes.into_iter().rev() {
                if index < new_length {
                    continue;
                }
                let blocked = object
                    .props()
                    .iter()
                    .find(|prop| prop_matches(&prop.key, &PKey::Index(index)))
                    .is_some_and(|prop| !prop.configurable)
                    || object
                        .elements_map()
                        .and_then(|map| map.get(index))
                        .is_some_and(|element| !element.configurable);
                if blocked {
                    pinned = Some(index);
                    break;
                }
                removable.push(index);
            }
        }
        if !removable.is_empty() {
            self.scope
                .mutate_cell(cell, |object, _| {
                    for index in &removable {
                        if let Some(elements) = object.elements_map_mut_opt() {
                            elements.remove(*index);
                        }
                        object.retain_props(|prop| !prop_matches(&prop.key, &PKey::Index(*index)));
                    }
                })
                .map_err(fail_gc)?;
        }
        if let Some(index) = pinned {
            self.scope
                .mutate_cell(cell, |object, _| {
                    object.set_length(f64::from(index) + 1.0);
                    if !new_writable {
                        object.set_length_writable(false);
                    }
                })
                .map_err(fail_gc)?;
            return Ok(false);
        }
        if !new_writable {
            let mut readonly = PropertyDesc::empty();
            readonly.writable = Some(false);
            let _applied = self.ordinary_define_property(cell, &key, readonly)?;
        }
        Ok(true)
    }

    fn array_index_keys(&mut self, cell: Gc<'gc, JsCell>) -> Result<Vec<u32>, Fail<'gc>> {
        let object = self.scope.get(cell).map_err(fail_gc)?;
        let mut keys = BTreeSet::new();
        if let Some(elements) = object.elements_map() {
            keys.extend(elements.keys_vec());
        }
        for prop in object.props() {
            if let Key::Str(text) = &prop.key
                && let PKey::Index(index) = parse_key(text)
            {
                keys.insert(index);
            }
        }
        Ok(keys.into_iter().collect())
    }

    /// `DefinePropertyOrThrow` used by `Object.defineProperty` and object literals.
    /// The object-model Boolean is produced by [`Self::define_own_property`].
    pub(crate) fn define_property(
        &mut self,
        obj: Val<'gc>,
        key: Val<'gc>,
        desc: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(obj)? {
            return Err(self.type_error("Object.defineProperty called on non-object"));
        }
        let key = self.val_key(key)?;
        let desc = self.property_descriptor(desc)?;
        if !self.define_own_property(obj, &key, desc)? {
            return Err(self.type_error("Cannot define property"));
        }
        Ok(obj)
    }

    /// `DefinePropertyOrThrow` for the legacy Object prototype accessor
    /// methods (ECMA-262 §20.1.3.9.1–2 and §7.3.8). The descriptor is always
    /// an enumerable, configurable accessor; typed-array integer indices reject accessors.
    pub(crate) fn define_legacy_accessor(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
        func: Val<'gc>,
        getter: bool,
    ) -> Result<(), Fail<'gc>> {
        if obj.cell.is_none() {
            return Err(self.type_error("Cannot define a property on a primitive"));
        }
        // ECMA-262 §B.2.2.1-2: the legacy accessors define through
        // DefinePropertyOrThrow, so proxy traps observe the defineProperty
        // call and [[DefineOwnProperty]] validation applies wholesale —
        // non-extensible receivers, non-configurable collisions, and typed
        // array indices all reject through the shared path. Legacy accessors
        // are enumerable and configurable by specification.
        let (getter_func, setter_func) = if getter {
            (Some(func), None)
        } else {
            (None, Some(func))
        };
        let defined = self.define_own_property(
            obj,
            key,
            crate::exec::PropertyDesc {
                value: None,
                writable: None,
                getter: getter_func,
                setter: setter_func,
                enumerable: Some(true),
                configurable: Some(true),
            },
        )?;
        if !defined {
            return Err(self.type_error("Cannot define accessor on the receiver"));
        }
        Ok(())
    }

    /// `SetIntegrityLevel` (ECMA-262 §10.1.4.4 fragment): prevent extensions,
    /// then make every own property non-configurable and — for `frozen` —
    /// every data property non-writable. Elements and named properties share
    /// the attribute model, so both keyspaces are rewritten.
    pub(crate) fn set_integrity_level(
        &mut self,
        obj: Val<'gc>,
        frozen: bool,
    ) -> Result<bool, Fail<'gc>> {
        // ECMA-262 §10.1.4.4: the keys arrive through [[OwnPropertyKeys]] and
        // each redefinition through [[DefineOwnProperty]] — both internal
        // methods dispatch through proxy traps, so sealing a proxy reconfigures
        // its target rather than mutating the proxy shell.
        if !self.prevent_extensions(obj)? {
            return Ok(false);
        }
        let keys = self.own_property_keys(obj)?;
        for key in keys {
            // Frozen objects strip writability only from data properties —
            // applying the field to an accessor would reclassify it as a
            // data descriptor and convert the property. Seal never carries
            // the writable bit at all (ECMA-262 §10.1.4.4 step 7.b).
            let current = self.own_property(obj, &key)?;
            if frozen && current.is_none() {
                continue;
            }
            let mut desc = crate::exec::PropertyDesc::empty();
            desc.configurable = Some(false);
            if frozen && current.is_some_and(|prop| !prop.accessor) {
                desc.writable = Some(false);
            }
            if !self.define_own_property(obj, &key, desc)? {
                return Err(self.type_error("Cannot define property during integrity-level update"));
            }
        }
        Ok(true)
    }

    /// `TestIntegrityLevel` (ECMA-262 §10.1.4.5): extensible objects are never
    /// frozen or sealed; otherwise every own property must be non-configurable
    /// and — for the frozen test — data properties non-writable.
    pub(crate) fn test_integrity_level(
        &mut self,
        obj: Val<'gc>,
        frozen: bool,
    ) -> Result<bool, Fail<'gc>> {
        // ECMA-262 §10.1.4.5: extensibility, the key list, and every
        // descriptor read all travel through the object's own internal
        // methods, so a proxy answers for its target rather than for the
        // empty shell it presents structurally.
        if !self.is_object(obj)? {
            return Ok(true);
        }
        if self.extensible(obj)? {
            return Ok(false);
        }
        let keys = self.own_property_keys(obj)?;
        for key in keys {
            let Some(desc) = self.own_property(obj, &key)? else {
                continue;
            };
            if desc.configurable {
                return Ok(false);
            }
            if frozen && !desc.accessor && desc.writable {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn prevent_extensions(&mut self, obj: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(false);
        };
        if self.kind(cell)? == KIND_PROXY {
            return self.proxy_prevent_extensions(cell);
        }
        // Web IDL §3.9.5: [[PreventExtensions]] on a legacy platform object
        // returns false, so the object remains extensible.
        if self.kind(cell)? == KIND_WEB_STORAGE {
            return Ok(false);
        }
        self.scope
            .mutate_cell_payload(cell, |object| object.set_extensible(false))
            .map_err(fail_gc)?;
        Ok(true)
    }

    pub(crate) fn extensible(&mut self, obj: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if !self.is_object(obj)? {
            return Ok(false);
        }
        let Some(cell) = obj.cell else {
            return Ok(false);
        };
        if self.kind(cell)? == KIND_PROXY {
            return self.proxy_is_extensible(cell);
        }
        Ok(self.flags(cell)?.1)
    }

    pub(crate) fn brand(&mut self, obj: Val<'gc>) -> Result<String, Fail<'gc>> {
        // ECMA-262 §20.1.3.6 ordering: the built-in tag resolves first, and
        // for a proxy that means unwrapping IsArray against its target — a
        // revoked proxy throws here, before the @@toStringTag read ever
        // reaches the handler.
        let Some(cell) = obj.cell else {
            return Ok("Object".to_owned());
        };
        if self.kind(cell)? == KIND_PROXY {
            let builtin = if self.is_array(obj)? {
                "Array"
            } else if self.is_callable(obj)? {
                "Function"
            } else {
                "Object"
            };
            let tag = self.get(obj, PKey::Sym(SYM_TO_STRING_TAG), obj)?;
            if let Some(text) = self.primitive_string(tag)? {
                return Ok(text);
            }
            return Ok(builtin.to_owned());
        }
        let tag = self.get(obj, PKey::Sym(SYM_TO_STRING_TAG), obj)?;
        if let Some(text) = self.primitive_string(tag)? {
            return Ok(text);
        }
        let kind = self.kind(cell)?;
        if kind == KIND_ERROR {
            // ECMA-262 §20.1.3.6 step 12: the Error tag applies only to
            // objects carrying the [[ErrorData]] slot — error *prototype*
            // objects lack it and fall through to plain "Object", and every
            // error instance tags uniformly as "Error" regardless of subtype.
            if self.scope.get(cell).map_err(fail_gc)?.iter_done() {
                return Ok("Error".to_owned());
            }
        }
        // ECMA-262 §20.1.3.6: the built-in tag list is closed — everything
        // beyond these exotic slots, including Map/Set/WeakMap/ArrayBuffer and
        // the wrapper-less primitives, takes its tag from the prototype's
        // @@toStringTag or falls back to plain "Object".
        Ok(match kind {
            KIND_ARRAY => "Array",
            KIND_ARGUMENTS => "Arguments",
            KIND_FUNCTION => "Function",
            KIND_STRING => "String",
            KIND_REGEXP => "RegExp",
            crate::cell::KIND_NUMBER => "Number",
            crate::cell::KIND_BOOL => "Boolean",
            crate::cell::KIND_DATE => "Date",
            _ => "Object",
        }
        .to_owned())
    }

    /// Spec: ECMA-262 §6.2.6.6, CompletePropertyDescriptor. Missing fields
    /// use the specification defaults independently of the target property.
    pub(super) fn complete_property_descriptor(sparse: &PropertyDesc<'gc>) -> OwnProperty<'gc> {
        let accessor = sparse.is_accessor();
        OwnProperty {
            value: sparse.value.unwrap_or_else(Val::undef),
            writable: sparse.writable.unwrap_or(false),
            getter: accessor.then(|| sparse.getter.unwrap_or_else(Val::undef)),
            setter: accessor.then(|| sparse.setter.unwrap_or_else(Val::undef)),
            enumerable: sparse.enumerable.unwrap_or(false),
            configurable: sparse.configurable.unwrap_or(false),
            accessor,
        }
    }

    /// `IsCompatiblePropertyDescriptor` (ECMA-262 §10.1.6.3) as a pure
    /// validation — the compatibility rules of ValidateAndApplyPropertyDescriptor
    /// without the write, for the proxy invariant check.
    pub(super) fn compatible_property_descriptor(
        &mut self,
        extensible: bool,
        desc: &PropertyDesc<'gc>,
        current: Option<&OwnProperty<'gc>>,
    ) -> Result<bool, Fail<'gc>> {
        // `IsCompatiblePropertyDescriptor` (ECMA-262 §10.1.6.3): with no
        // current descriptor the answer is exactly the extensibility of the
        // object; otherwise ValidateAndApply's rejection matrix applies.
        let Some(current) = current else {
            return Ok(extensible);
        };
        if !desc.has_any() {
            return Ok(true);
        }
        if !current.configurable {
            if desc.configurable == Some(true) {
                return Ok(false);
            }
            if desc
                .enumerable
                .is_some_and(|enumerable| enumerable != current.enumerable)
            {
                return Ok(false);
            }
            if !desc.is_generic() && desc.is_accessor() != current.accessor {
                return Ok(false);
            }
            if current.accessor {
                let current_getter = current.getter.unwrap_or_else(Val::undef);
                let current_setter = current.setter.unwrap_or_else(Val::undef);
                if let Some(getter) = desc.getter
                    && !self.same_value(getter, current_getter)?
                {
                    return Ok(false);
                }
                if let Some(setter) = desc.setter
                    && !self.same_value(setter, current_setter)?
                {
                    return Ok(false);
                }
            } else if !current.writable {
                if desc.writable == Some(true) {
                    return Ok(false);
                }
                if let Some(value) = desc.value
                    && !self.same_value(value, current.value)?
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// The descriptor object handed to a `defineProperty` trap — undefined
    /// when the descriptor is entirely absent (ECMA-262 §10.5.6 step 6).
    pub(super) fn sparse_descriptor_object(
        &mut self,
        desc: &PropertyDesc<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let is_empty = desc.value.is_none()
            && desc.writable.is_none()
            && desc.getter.is_none()
            && desc.setter.is_none()
            && desc.enumerable.is_none()
            && desc.configurable.is_none();
        if is_empty {
            return Ok(Val::undef());
        }
        let out = self.new_object()?;
        if let Some(value) = desc.value {
            self.create_data_str(out, "value", value)?;
        }
        if let Some(writable) = desc.writable {
            self.create_data_str(out, "writable", Val::bool(writable))?;
        }
        if let Some(getter) = desc.getter {
            self.create_data_str(out, "get", getter)?;
        }
        if let Some(setter) = desc.setter {
            self.create_data_str(out, "set", setter)?;
        }
        if let Some(enumerable) = desc.enumerable {
            self.create_data_str(out, "enumerable", Val::bool(enumerable))?;
        }
        if let Some(configurable) = desc.configurable {
            self.create_data_str(out, "configurable", Val::bool(configurable))?;
        }
        Ok(out)
    }

    /// Data-property portion of an own-property descriptor: the value and
    /// writable flag when the descriptor is a data descriptor.
    pub(super) fn own_data_value(
        &mut self,
        own: &OwnProperty<'gc>,
    ) -> Result<Option<(Val<'gc>, bool)>, Fail<'gc>> {
        if own.accessor {
            return Ok(None);
        }
        Ok(Some((own.value, own.writable)))
    }

    /// True when the accessor descriptor's getter is absent or undefined.
    pub(super) fn own_getter_undefined(
        &mut self,
        own: &OwnProperty<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        Ok(match own.getter {
            Some(getter) => self.is_undefined(getter),
            None => true,
        })
    }

    /// True when the accessor descriptor's setter is absent or undefined.
    pub(super) fn own_setter_undefined(
        &mut self,
        own: &OwnProperty<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        Ok(match own.setter {
            Some(setter) => self.is_undefined(setter),
            None => true,
        })
    }

    /// `Object.groupBy` / `Map.groupBy` (array-grouping proposal,
    /// ECMA-262 §7.3.35 `GroupBy`): iterate the items, key each element
    /// through the callback, and collect same-key elements into arrays.
    /// The Object variant coerces keys with `ToPropertyKey` (a symbol stays
    /// a symbol) and builds a null-prototype object; the Map variant keeps
    /// keys exact aside from `-0` canonicalization. A throw from the
    /// callback or from that coercion closes the iterator; a throw from
    /// `IteratorStepValue` does not, because that operation already marks
    /// the record done.
    pub(crate) fn group_by(
        &mut self,
        items: Val<'gc>,
        callback: Val<'gc>,
        use_map: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(items) {
            return Err(self.type_error("groupBy items must not be nullish"));
        }
        if !self.is_callable(callback)? {
            return Err(self.type_error("groupBy callback is not a function"));
        }
        let result = if use_map {
            self.new_map()?
        } else {
            let obj = self.new_object()?;
            self.set_prototype(obj, Val::null(), true)?;
            obj
        };
        let iter = self.get_iterator(items)?;
        let next = self.get_str(iter, "next")?;
        let mut index = 0u32;
        loop {
            let iteration = self.call_value(next, iter, &[], CallMode::Call)?;
            let (done, element) = self.iterator_result_pair(iteration)?;
            if done {
                break;
            }
            let index_val = self.num_val(f64::from(index));
            // IfAbruptCloseIterator: the callback throw is not an iterator
            // protocol failure, so `return` still runs (ECMA-262 §7.3.35).
            let key = match self.call_value(
                callback,
                Val::undef(),
                &[element, index_val],
                CallMode::Call,
            ) {
                Ok(key) => key,
                Err(fail) => return Err(self.close_on_fail(iter, fail)),
            };
            if use_map {
                let group = self.map_get(result, key)?;
                if self.is_undefined(group) {
                    let arr = self.new_array()?;
                    self.array_push_val(arr, element)?;
                    self.map_set(result, key, arr)?;
                } else {
                    self.array_push_val(group, element)?;
                }
            } else {
                // `ToPropertyKey` keeps a symbol; `ToString` would throw
                // (ECMA-262 §7.1.19, GroupBy keyCoercion `property`).
                let group_key = match self.to_property_key(key) {
                    Ok(group_key) => group_key,
                    Err(fail) => return Err(self.close_on_fail(iter, fail)),
                };
                let existing = self.get(result, group_key.clone(), result)?;
                if self.is_undefined(existing) {
                    let arr = self.new_array()?;
                    self.array_push_val(arr, element)?;
                    self.create_data_property_or_throw(result, &group_key, arr)?;
                } else {
                    self.array_push_val(existing, element)?;
                }
            }
            index = index.wrapping_add(1);
        }
        Ok(result)
    }

    /// `RegExp.escape` (proposal-regexp-escaping): the input must be a string
    /// primitive — no coercion. Syntax characters and the solidus take a
    /// simple backslash; control characters use their shorthands; other
    /// non-alphanumeric ASCII code units hex-escape, and a leading ASCII
    /// digit or letter hex-escapes so the result can never reparse as a
    /// different token.
    /// Object.fromEntries (ECMA-262 §24.1.1.4? — proposal): iterate the input
    /// with the iterator protocol; each entry must be an object whose "0"/"1"
    /// properties contribute key/value. Entries close the iterator on failure.
    pub(crate) fn object_from_entries(
        &mut self,
        iterable: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let obj = self.new_object()?;
        let iter = self.get_iterator(iterable)?;
        let next = self.get_str(iter, "next")?;
        loop {
            let result = self.call_value(next, iter, &[], CallMode::Call)?;
            if !self.is_object(result)? {
                // IteratorStep's own TypeError — the spec closes nothing here.
                return Err(self.type_error("Iterator result is not an object"));
            }
            let (done, entry) = self.iterator_result_pair(result)?;
            if done {
                break;
            }
            if !self.is_object(entry)? {
                let fail = self.type_error("Iterator entry is not an object");
                return Err(self.close_on_fail(iter, fail));
            }
            let key = match self.get_str(entry, "0") {
                Ok(key) => key,
                Err(fail) => return Err(self.close_on_fail(iter, fail)),
            };
            let value = match self.get_str(entry, "1") {
                Ok(value) => value,
                Err(fail) => return Err(self.close_on_fail(iter, fail)),
            };
            let key = match self.to_property_key(key) {
                Ok(key) => key,
                Err(fail) => return Err(self.close_on_fail(iter, fail)),
            };
            if let Err(fail) = self.create_data_property_or_throw(obj, &key, value) {
                return Err(self.close_on_fail(iter, fail));
            }
        }
        Ok(obj)
    }

    /// Error.isError (ES2025): the internal brand is the error object kind.
    pub(crate) fn error_is_error(&mut self, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        Ok(Val::bool(self.cell_kind_is(value, KIND_ERROR)?))
    }

    /// Live document `[id]` named-property lookup for any property key.
    ///
    /// Spec: WHATWG HTML §7.3.3 (named access on the `Window` object). Named
    /// properties are keyed by DOMString, so canonical numeric ids such as
    /// `"0"` or `"4294967294"` arrive as [`PKey::Index`] from property-key
    /// conversion and still resolve through the ID lookup.
    fn dom_window_named_property(&mut self, key: &PKey) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        match key {
            PKey::Str(name) => self.dom_window_named_element(name),
            PKey::Index(index) => {
                let name = index.to_string();
                self.dom_window_named_element(&name)
            }
            PKey::Sym(_) => Ok(None),
        }
    }

    pub(super) fn walk_get(
        &mut self,
        mut current: Option<Gc<'gc, JsCell>>,
        key: &PKey,
        receiver: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let global_raw = self.global.compressed().raw();
        let mut saw_global = false;
        let mut seen = ChainSeen::new();
        while let Some(cell) = current {
            let raw = cell.compressed().raw();
            if raw == global_raw {
                saw_global = true;
            }
            if seen.visit(raw) {
                return Ok(Val::undef());
            }
            if let Some(value) = self.own_get(cell, key, receiver)? {
                return Ok(value);
            }
            current = self.proto_of(cell)?;
        }
        // WHATWG HTML §7.3.3 (`WindowProperties` / `NamedPropertiesObject`):
        // live document `[id]` lookup sits below `Window` own properties and
        // prototype members on the global object.
        if saw_global
            && self.dom_host.is_some()
            && let Some(found) = self.dom_window_named_property(key)?
        {
            return Ok(found);
        }
        Ok(Val::undef())
    }

    pub(super) fn own_get(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        receiver: Val<'gc>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let kind = self.kind(cell)?;
        // A namespace used as a prototype still answers with its exotic
        // [[Get]]. Missing exports are `undefined` and do not walk further.
        if kind == crate::cell::KIND_MODULE_NS
            && let Some(name) = module_runtime::namespace_name(key)
        {
            return Ok(Some(self.namespace_get(cell, name.as_ref())?));
        }
        if kind == KIND_PROXY && !private_keyed(key) {
            // A proxy never falls through to its own prototype chain — the
            // trap result, or the forwarded target lookup, is final.
            return Ok(Some(self.proxy_get(cell, key, receiver)?));
        }
        if kind == KIND_WEB_STORAGE
            && let Some(value) = self.storage_lookup(cell, key)?
        {
            return Ok(Some(value));
        }
        if kind == KIND_TYPED_ARRAY
            && let Some(index) = self.typed_numeric_index(key)
        {
            return Ok(Some(self.typed_array_get(cell, index)?));
        }
        if kind == KIND_ARRAY && is_length(key) {
            return Ok(Some(Val::number(
                self.scope.get(cell).map_err(fail_gc)?.length(),
            )));
        }
        if kind == KIND_REGEXP {
            if is_named(key, "lastIndex") {
                let (imm, raw) = {
                    let object = self.scope.get(cell).map_err(fail_gc)?;
                    (
                        object.regexp_last_imm(),
                        object.regexp_last_field().raw().raw(),
                    )
                };
                let value = self.read_edge(cell, imm, raw, JsCell::regexp_last_field)?;
                return Ok(Some(value));
            }
        }
        if kind == KIND_STRING {
            if is_length(key) {
                let length = self.with_string_units(Val::from_cell(cell), <[u16]>::len)?;
                return Ok(Some(Val::number(length as f64)));
            }
            if let PKey::Index(index) = key
                && let Some(unit) = self.with_string_units(Val::from_cell(cell), |units| {
                    units.get(value::u32_as_usize(*index)).copied()
                })?
            {
                return Ok(Some(self.new_string_units(&[unit])?));
            }
        }
        // WHATWG Web IDL §3.9.1: a supported property index or name of a legacy
        // platform object answers through `[[GetOwnProperty]]` before the
        // prototype chain is consulted.
        if let Some(value) = self.dom_legacy_own_get(cell, key)? {
            return Ok(Some(value));
        }
        if let Some(view) = self.prop_at(cell, key)? {
            if view.accessor {
                let getter = self.read_edge(cell, value::undef(), view.getter, move |object| {
                    object
                        .props()
                        .get(view.index)
                        .map(|prop| &prop.getter)
                        .unwrap_or(object.proto())
                })?;
                if !self.is_callable(getter)? {
                    return Ok(Some(Val::undef()));
                }
                return Ok(Some(self.call_value(
                    getter,
                    receiver,
                    &[],
                    CallMode::Call,
                )?));
            }
        }
        if kind == KIND_ARRAY || kind == KIND_ARGUMENTS {
            if let PKey::Index(index) = key {
                if let Some(element) = self.element_at(cell, *index)? {
                    let value = self.read_edge(cell, element.imm, element.edge, move |object| {
                        object
                            .elements_map()
                            .and_then(|map| map.get(*index))
                            .map(|element| &element.slot.edge)
                            .unwrap_or(object.proto())
                    })?;
                    return Ok(Some(value));
                }
            }
        }
        if let Some(view) = self.prop_at(cell, key)? {
            let value = self.read_edge(cell, view.imm, view.edge, move |object| {
                object
                    .props()
                    .get(view.index)
                    .map(|prop| &prop.value.edge)
                    .unwrap_or(object.proto())
            })?;
            return Ok(Some(value));
        }
        if kind == KIND_FUNCTION && is_named(key, "name") && !self.fn_name_deleted(cell)? {
            let name = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
            return Ok(Some(self.new_string(&name)?));
        }
        Ok(None)
    }

    /// Object-model `[[Set]]` for the current ordinary/exotic cells.
    /// The Boolean is the spec result; language-level strict mode decides
    /// whether `false` becomes a `TypeError`.
    pub(super) fn walk_set(
        &mut self,
        start: Gc<'gc, JsCell>,
        key: &PKey,
        value: Val<'gc>,
        receiver: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if receiver.cell == Some(start) && self.plain_set(start, key, value)? {
            return Ok(true);
        }
        // ECMA-262 §10.4.4.4 — arguments exotic `[[Set]]`: while the index is
        // linked and the receiver is the arguments object itself the write
        // reaches the formal binding first; the ordinary write below keeps
        // the backing property in step.
        if let Some(index) = Self::key_index(key) {
            let receiver_cell = receiver.cell;
            if receiver_cell == Some(start) {
                let obj = Val::from_cell(start);
                if let Some((env, pos)) = self.mapped_link(obj, index)? {
                    self.write_binding(env, pos, value, false)?;
                }
            }
        }
        // Web IDL §3.9.2 step 1: a legacy platform object with a named property
        // setter writes the property itself when it is the receiver.
        if self.dom_legacy_named_set(start, key, value, receiver)? {
            return Ok(true);
        }
        let mut current = Some(start);
        let mut seen = ChainSeen::new();
        while let Some(cell) = current {
            let raw = cell.compressed().raw();
            if seen.visit(raw) {
                return Ok(false);
            }
            let kind = self.kind(cell)?;
            // Web IDL §3.9.2 step 2: the `[[Set]]` own-descriptor lookup ignores
            // named properties (`ignoreNamedProps` is true), so a supported name
            // never blocks the ordinary receiver write; the write's
            // `[[DefineOwnProperty]]` decides whether it succeeds.
            if self.dom_legacy_named_ignored_for_set(cell, key)? {
                current = self.proto_of(cell)?;
                continue;
            }
            if kind == KIND_PROXY && !private_keyed(key) {
                return self.proxy_set(cell, key, value, receiver);
            }
            if kind == KIND_WEB_STORAGE
                && receiver.cell.is_some_and(|receiver_cell| {
                    receiver_cell.compressed().raw() == cell.compressed().raw()
                })
                && let Some(key_units) = Self::storage_units_key(key)
            {
                // Web IDL §3.9.2: the named setter intercepts every String
                // property key before ordinary receiver-property creation.
                let value = self.to_string(value)?;
                self.storage_set_units(cell, key_units, utf16_units(&value))?;
                return Ok(true);
            }
            if kind == KIND_TYPED_ARRAY
                && let Some(index) = self.typed_numeric_index(key)
            {
                // Immutable-arraybuffer proposal, `[[Set]]` step 1.a.ii: every
                // attempt to write a canonical numeric index on a view of an
                // immutable buffer reports failure without converting the
                // value — before own/inherited element validity matters.
                if self.typed_array_immutable(cell)? {
                    return Ok(false);
                }
                let same_receiver = receiver.cell.is_some_and(|receiver_cell| {
                    receiver_cell.compressed().raw() == cell.compressed().raw()
                });
                if same_receiver {
                    // `IntegerIndexedElementSet` performs numeric conversion even
                    // when the index is invalid, and the write then drops
                    // silently — the set succeeds vacuously rather than
                    // reporting rejection, so strict-mode code observes no
                    // TypeError for out-of-bounds stores
                    // (align-detached-buffer-semantics-with-web-reality).
                    self.typed_array_set(cell, index, value)?;
                    return Ok(true);
                }
                if !self.typed_array_has_index(cell, index)? {
                    // A canonical numeric index outside the typed array is not a
                    // candidate for ordinary receiver-property creation.
                    return Ok(true);
                }
            }
            if let Some(own) = self.own_property(Val::from_cell(cell), key)? {
                return self.set_with_own_descriptor(own, key, value, receiver);
            }
            current = self.proto_of(cell)?;
        }
        self.write_receiver(receiver, key, value)
    }

    /// Data/accessor portion of `OrdinarySetWithOwnDescriptor` (ECMA-262 §10.1.9.2).
    fn set_with_own_descriptor(
        &mut self,
        own: OwnProperty<'gc>,
        key: &PKey,
        value: Val<'gc>,
        receiver: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if own.accessor {
            let Some(setter) = own.setter else {
                return Ok(false);
            };
            if !self.is_callable(setter)? {
                return Ok(false);
            }
            let _called = self.call_value(setter, receiver, &[value], CallMode::Call)?;
            return Ok(true);
        }
        if !own.writable {
            return Ok(false);
        }
        self.write_receiver(receiver, key, value)
    }

    /// Receiver portion of `OrdinarySetWithOwnDescriptor` (ECMA-262 §10.1.9.2).
    fn write_receiver(
        &mut self,
        receiver: Val<'gc>,
        key: &PKey,
        value: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if !self.is_object(receiver)? {
            return Ok(false);
        }
        let Some(cell) = receiver.cell else {
            return Ok(false);
        };
        if let Some(existing) = self.own_property(receiver, key)? {
            if existing.accessor || !existing.writable {
                return Ok(false);
            }
            return self.define_own_property(receiver, key, PropertyDesc::data_value(value));
        }
        let mut desc = PropertyDesc::data_value(value);
        desc.writable = Some(true);
        desc.enumerable = Some(true);
        desc.configurable = Some(true);
        self.define_own_property(Val::from_cell(cell), key, desc)
    }

    pub(crate) fn has(&mut self, obj: Val<'gc>, key: &PKey) -> Result<bool, Fail<'gc>> {
        if self.is_nullish(obj) {
            return Err(self.type_error("Cannot convert undefined or null to object"));
        }
        if self.is_primitive_string(obj)? {
            if self.is_string_unit_key(obj, key)? {
                return Ok(true);
            }
            return self.walk_has(Some(self.string_proto), key);
        }
        if !self.is_object(obj)? {
            let boxed = self.to_object(obj)?;
            return self.has(boxed, key);
        }
        let Some(cell) = obj.cell else {
            return Ok(false);
        };
        // PrivateIn reads [[PrivateElements]] of this object only. It does
        // not call [[HasProperty]], so a deferred namespace is not evaluated.
        if private_keyed(key) {
            return self.cell_has(cell, key);
        }
        if self.kind(cell)? == crate::cell::KIND_MODULE_NS
            && let Some(name) = module_runtime::namespace_name(key)
        {
            return self.namespace_has(cell, name.as_ref());
        }
        self.walk_has(Some(cell), key)
    }

    fn walk_has(
        &mut self,
        mut current: Option<Gc<'gc, JsCell>>,
        key: &PKey,
    ) -> Result<bool, Fail<'gc>> {
        let global_raw = self.global.compressed().raw();
        let mut saw_global = false;
        let mut seen = ChainSeen::new();
        while let Some(cell) = current {
            let raw = cell.compressed().raw();
            if raw == global_raw {
                saw_global = true;
            }
            if seen.visit(raw) {
                return Ok(false);
            }
            if self.kind(cell)? == crate::cell::KIND_MODULE_NS
                && let Some(name) = module_runtime::namespace_name(key)
            {
                return self.namespace_has(cell, name.as_ref());
            }
            if self.kind(cell)? == KIND_PROXY && !private_keyed(key) {
                return self.proxy_has(cell, key);
            }
            if self.kind(cell)? == KIND_TYPED_ARRAY && self.typed_numeric_index(key).is_some() {
                return self.cell_has(cell, key);
            }
            if self.cell_has(cell, key)? {
                return Ok(true);
            }
            current = self.proto_of(cell)?;
        }
        if saw_global && self.dom_host.is_some() && self.dom_window_named_property(key)?.is_some() {
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn own_has(&mut self, obj: Val<'gc>, key: &PKey) -> Result<bool, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(false);
        };
        if self.kind(cell)? == KIND_PROXY {
            // HasOwnProperty reads the object's full `[[GetOwnProperty]]`
            // (ECMA-262 §7.3.13) — for proxies the trap decides presence.
            return Ok(self.proxy_get_own_property(cell, key)?.is_some());
        }
        if self.kind(cell)? == crate::cell::KIND_MODULE_NS
            && let Some(name) = module_runtime::namespace_name(key)
        {
            // [[GetOwnProperty]] step 4 reads the export, so an uninitialized
            // binding throws before presence is answered.
            return Ok(self.namespace_own_str(cell, name.as_ref())?.is_some());
        }
        self.cell_has(cell, key)
    }

    pub(in crate::exec) fn cell_has(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<bool, Fail<'gc>> {
        let kind = self.kind(cell)?;
        if kind == KIND_TYPED_ARRAY
            && let Some(index) = self.typed_numeric_index(key)
        {
            return self.typed_array_has_index(cell, index);
        }
        if kind == KIND_ARRAY && is_length(key) {
            return Ok(true);
        }
        // WHATWG Web IDL §3.9.1: a supported property index or name of a legacy
        // platform object (`NodeList`/`HTMLCollection`, `NamedNodeMap`,
        // `DOMStringMap`) is an own property for `in` and `hasOwnProperty`.
        if let Some(has) = self.dom_legacy_own_has(cell, key)? {
            return Ok(has);
        }
        if kind == KIND_REGEXP && is_named(key, "lastIndex") {
            return Ok(true);
        }
        if kind == KIND_STRING && self.is_string_unit_key(Val::from_cell(cell), key)? {
            return Ok(true);
        }
        if self.prop_at(cell, key)?.is_some() {
            return Ok(true);
        }
        if kind == KIND_FUNCTION && is_named(key, "name") && !self.fn_name_deleted(cell)? {
            return Ok(true);
        }
        if let PKey::Index(index) = key {
            if (kind == KIND_ARRAY || kind == KIND_ARGUMENTS)
                && self.element_at(cell, *index)?.is_some()
            {
                return Ok(true);
            }
        }
        Ok(kind == KIND_WEB_STORAGE && self.storage_named_visible(cell, key)?)
    }

    pub(in crate::exec) fn prop_at(
        &self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<Option<PropView>, Fail<'gc>> {
        let object = self.scope.get(cell).map_err(fail_gc)?;
        let Some(index) = prop_pos_pkey(object, key) else {
            return Ok(None);
        };
        let Some(prop) = object.props().get(index) else {
            return Ok(None);
        };
        Ok(Some(PropView {
            index,
            accessor: prop.accessor,
            writable: prop.writable,
            enumerable: prop.enumerable,
            configurable: prop.configurable,
            imm: prop.value.imm,
            edge: prop.value.edge.raw().raw(),
            getter: prop.getter.raw().raw(),
            setter: prop.setter.raw().raw(),
        }))
    }

    /// Removes one own property regardless of its attributes or the object's
    /// exotic internal methods.
    ///
    /// Used for engine bookkeeping that the script-visible `[[Delete]]` must not
    /// be able to veto — the `NamedNodeMap` index refresh retires slots whose
    /// attribute no longer exists.
    pub(crate) fn remove_own_property(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<(), Fail<'gc>> {
        if let Some(view) = self.prop_at(cell, key)? {
            self.remove_prop(cell, view.index)?;
        }
        Ok(())
    }

    pub(super) fn element_at(
        &self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<Option<ElementView>, Fail<'gc>> {
        let object = self.scope.get(cell).map_err(fail_gc)?;
        Ok(object
            .elements_map()
            .and_then(|map| map.get(index))
            .map(|element| ElementView {
                writable: element.writable,
                enumerable: element.enumerable,
                configurable: element.configurable,
                imm: element.slot.imm,
                edge: element.slot.edge.raw().raw(),
            }))
    }

    pub(super) fn push_data(
        &mut self,
        obj: Gc<'gc, JsCell>,
        key: &PKey,
        value: Val<'gc>,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    ) -> Result<(), Fail<'gc>> {
        let stored = stored_key(key);
        let slot_index = self.scope.get(obj).map_err(fail_gc)?.props().len();
        self.scope
            .mutate_cell_field(
                obj,
                |cell| prop_value_edge(cell, slot_index),
                |cell, token| {
                    let mut prop = Prop::data(stored, value::undef());
                    write_slot(token, &mut prop.value, value);
                    prop.writable = writable;
                    prop.enumerable = enumerable;
                    prop.configurable = configurable;
                    cell.push_prop(prop);
                },
            )
            .map_err(fail_gc)?;
        Ok(())
    }

    pub(super) fn remove_prop(
        &mut self,
        obj: Gc<'gc, JsCell>,
        index: usize,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(obj, |cell, _| {
                if index < cell.props().len() {
                    let _ = cell.remove_prop(index);
                }
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    pub(super) fn set_array_length_min(
        &mut self,
        cell: Gc<'gc, JsCell>,
        min: u32,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell_payload(cell, |object| {
                if object.length() < f64::from(min) {
                    object.set_length(f64::from(min));
                }
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    fn string_keys(
        &mut self,
        cell: Gc<'gc, JsCell>,
        enumerable_only: bool,
    ) -> Result<Vec<Name>, Fail<'gc>> {
        let kind = self.kind(cell)?;
        let mut keys = UniqueNames::default();
        // RegExp `lastIndex` is an own data property created at construction,
        // so it heads the chronological string-key order even though the
        // value rides the cell's number slot (ECMA-262 §22.2.3.1).
        if kind == KIND_REGEXP {
            keys.insert("lastIndex".into());
        }
        if kind == KIND_TYPED_ARRAY {
            let count = self.typed_array_key_count(cell)?;
            for index in 0..count {
                keys.insert(index.to_string().into());
            }
        }
        if kind == KIND_STRING {
            let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
            let units = utf16_units(&text);
            for index in 0..units.len() {
                let Ok(index) = u32::try_from(index) else {
                    break;
                };
                keys.insert(index.to_string().into());
            }
            if !enumerable_only {
                keys.insert("length".into());
            }
        }
        if kind == KIND_ARRAY || kind == KIND_ARGUMENTS {
            let indexes: Vec<u32> = self
                .scope
                .get(cell)
                .map_err(fail_gc)?
                .elements_map()
                .map(crate::cell::ElementTable::keys_vec)
                .unwrap_or_default();
            for index in indexes {
                keys.insert(index.to_string().into());
            }
            if !enumerable_only {
                keys.insert("length".into());
            }
        }
        if kind == KIND_WEB_STORAGE {
            // Web IDL §3.9.6: visible supported names precede ordinary own
            // string properties in OwnPropertyKeys.
            for text in self.storage_keys(cell)? {
                keys.insert(text.into());
            }
        }
        let props: Vec<(Name, bool)> = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            let mut found = Vec::new();
            for prop in object.props() {
                if let Key::Str(text) = &prop.key {
                    found.push((text.clone(), prop.enumerable));
                }
            }
            found
        };
        for (text, enumerable) in props {
            if enumerable_only && !enumerable {
                continue;
            }
            keys.insert(text);
        }
        Ok(keys.into_names())
    }

    pub(super) fn fn_name_deleted(&mut self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.fn_name_deleted())
    }

    pub(super) fn reject_delete(&mut self, strict: bool) -> Result<bool, Fail<'gc>> {
        if strict {
            Err(self.type_error("Cannot delete property"))
        } else {
            Ok(false)
        }
    }

    fn proto_cycle(
        &self,
        cell: Gc<'gc, JsCell>,
        start: Gc<'gc, JsCell>,
    ) -> Result<bool, Fail<'gc>> {
        let target = cell.compressed().raw();
        let mut current = Some(start);
        let mut seen = ChainSeen::new();
        while let Some(item) = current {
            let raw = item.compressed().raw();
            if raw == target {
                return Ok(true);
            }
            if seen.visit(raw) {
                return Ok(false);
            }
            current = self.proto_of(item)?;
        }
        Ok(false)
    }
}
