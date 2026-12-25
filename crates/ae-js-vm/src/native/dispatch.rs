use super::*;

pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    callee: Val<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
    direct_eval_syntax: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if let Some(required) = crate::bindings::webidl_required_args(id)
        && args.len() < required
    {
        let plural = if required == 1 { "" } else { "s" };
        return Err(vm.type_error(&format!(
            "{required} argument{plural} required, but only {} present",
            args.len()
        )));
    }
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        id if crate::exec::xpath::owns(id) => {
            crate::exec::xpath::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::xslt::owns(id) => {
            crate::exec::xslt::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::validation::owns(id) => {
            crate::exec::validation::call(vm, id, this, args)
        }
        id if crate::exec::tables::owns(id) => crate::exec::tables::call(vm, id, this, args),
        id if crate::exec::forms_extra::owns(id) => {
            crate::exec::forms_extra::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::media_extra::owns(id) => {
            crate::exec::media_extra::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::collections_extra::owns(id) => {
            crate::exec::collections_extra::call(vm, id, this, args)
        }
        id if crate::exec::navigator_extra::owns(id) => {
            crate::exec::navigator_extra::call(vm, id, this, args)
        }
        id if crate::exec::document_extra::owns(id) => {
            crate::exec::document_extra::call(vm, id, this, args)
        }
        id if crate::exec::element_extra::owns(id) => {
            crate::exec::element_extra::call(vm, id, this, args)
        }
        id if crate::exec::window_extra::owns(id) => {
            crate::exec::window_extra::call(vm, id, this, args)
        }
        id if crate::exec::indexeddb::owns(id) => {
            crate::exec::indexeddb::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::html_stream::owns(id) => {
            crate::exec::html_stream::call(vm, id, this, args)
        }
        id if crate::exec::misc_extra::owns(id) => {
            crate::exec::misc_extra::call(vm, id, this, args)
        }
        id if crate::exec::marquee::owns(id) => crate::exec::marquee::call(vm, id, this, args),
        id if crate::exec::data_transfer::owns(id) => {
            crate::exec::data_transfer::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::dialog::owns(id) => crate::exec::dialog::call(vm, id, this, args),
        id if crate::exec::origin::owns(id) => {
            crate::exec::origin::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::events::owns(id) => {
            crate::exec::events::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::perf_api::owns(id) => {
            crate::exec::perf_api::call(vm, id, this, args, construct)
        }
        id if crate::intl::owns(id) => crate::intl::call(
            vm,
            id,
            &crate::intl::Call {
                callee,
                this,
                args,
                new_target,
                construct,
            },
        ),
        id if crate::exec::text_codec::owns(id) => {
            crate::exec::text_codec::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::subtle_crypto::owns(id) => {
            crate::exec::subtle_crypto::call(vm, id, this, args, construct)
        }
        id if crate::exec::css_style::owns(id) => crate::exec::css_style::call(vm, id, this, args),
        id if crate::exec::cssom::owns(id) => {
            crate::exec::cssom::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::web_animation::owns(id) => {
            crate::exec::web_animation::call(vm, id, this, args)
        }
        id if crate::exec::canvas2d::owns(id) => {
            crate::exec::canvas2d::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::hit_test::owns(id) => crate::exec::hit_test::call(vm, id, this, args),
        id if crate::exec::event_handlers::owns(id) => {
            crate::exec::event_handlers::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::observers::owns(id) => {
            crate::exec::observers::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::navigation::owns(id) => {
            crate::exec::navigation::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::messaging::owns(id) => {
            crate::exec::messaging::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::fetch_api::owns(id) => {
            crate::exec::fetch_api::call(vm, id, callee, this, args, new_target, construct)
        }
        id if crate::exec::xhr::owns(id) => {
            crate::exec::xhr::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::html_globals::owns(id) => {
            crate::exec::html_globals::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::web_platform::owns(id) => {
            crate::exec::web_platform::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::streams_blob::owns(id) => {
            crate::exec::streams_blob::call(vm, id, callee, this, args, new_target, construct)
        }
        id if crate::exec::wasm_api::owns(id) => crate::exec::wasm_api::call(
            vm,
            id,
            &crate::exec::wasm_api::Call {
                callee,
                this,
                args,
                new_target,
                construct,
            },
        ),
        id if (N_RE_STATIC_GET..N_RE_STATIC_GET + 14).contains(&id) => {
            vm.regexp_static_getter(this, (id - N_RE_STATIC_GET) as usize)
        }
        id if (N_RE_STATIC_SET..N_RE_STATIC_SET + 14).contains(&id) => {
            vm.regexp_static_setter(this, (id - N_RE_STATIC_SET) as usize, arg(0))
        }
        N_NOP => Ok(Val::undef()),
        id if crate::temporal::owns(id) => crate::temporal::call(
            vm,
            id,
            &crate::temporal::Call {
                callee,
                this,
                args,
                new_target,
                construct,
            },
        ),
        N_OBJECT => object_ctor(vm, arg(0), construct, new_target),
        N_FUNCTION => vm.create_dynamic_function(args, false, false, callee, new_target, construct),
        N_ARRAY => array_ctor(vm, args, construct, new_target),
        N_STRING => string_ctor(vm, arg(0), args.is_empty(), construct, new_target),
        N_NUMBER => number_ctor(vm, arg(0), args.is_empty(), construct, new_target),
        N_BOOLEAN => bool_ctor(vm, arg(0), construct, new_target),
        N_ERROR => error_ctor(vm, vm.error_proto, "Error", arg(0), arg(1), new_target),
        N_TYPE_ERROR => error_ctor(
            vm,
            vm.type_error_proto,
            "TypeError",
            arg(0),
            arg(1),
            new_target,
        ),
        N_REF_ERROR => error_ctor(
            vm,
            vm.reference_error_proto,
            "ReferenceError",
            arg(0),
            arg(1),
            new_target,
        ),
        N_SYNTAX_ERROR => error_ctor(
            vm,
            vm.syntax_error_proto,
            "SyntaxError",
            arg(0),
            arg(1),
            new_target,
        ),
        N_RANGE_ERROR => error_ctor(
            vm,
            vm.range_error_proto,
            "RangeError",
            arg(0),
            arg(1),
            new_target,
        ),
        N_EVAL_ERROR => error_ctor(
            vm,
            vm.eval_error_proto,
            "EvalError",
            arg(0),
            arg(1),
            new_target,
        ),
        N_URI_ERROR => error_ctor(
            vm,
            vm.uri_error_proto,
            "URIError",
            arg(0),
            arg(1),
            new_target,
        ),
        N_REGEXP => regexp_ctor(vm, callee, arg(0), arg(1), new_target, construct),
        N_RE_G_FLAGS => vm.regexp_flags_getter(this),
        N_RE_G_SOURCE => vm.regexp_source_getter(this),
        N_RE_G_GLOBAL => vm.regexp_flag_getter(this, 'g'),
        N_RE_G_IGNORECASE => vm.regexp_flag_getter(this, 'i'),
        N_RE_G_MULTILINE => vm.regexp_flag_getter(this, 'm'),
        N_RE_G_STICKY => vm.regexp_flag_getter(this, 'y'),
        N_RE_G_UNICODE => vm.regexp_flag_getter(this, 'u'),
        N_RE_G_UNICODESETS => vm.regexp_flag_getter(this, 'v'),
        N_RE_G_DOTALL => vm.regexp_flag_getter(this, 's'),
        N_RE_G_HASINDICES => vm.regexp_flag_getter(this, 'd'),
        N_RE_SYM_MATCH => vm.regexp_sym_match(this, arg(0)),
        N_RE_SYM_SEARCH => vm.regexp_sym_search(this, arg(0)),
        N_RE_SYM_REPLACE => vm.regexp_sym_replace(this, arg(0), arg(1)),
        N_RE_SYM_SPLIT => vm.regexp_sym_split(this, arg(0), arg(1)),
        N_RE_SYM_MATCHALL => vm.regexp_sym_match_all(this, arg(0)),
        N_STR_MATCHALL => vm.string_proto_match_all(this, arg(0)),
        N_STR_MATCH => vm.string_proto_match(this, arg(0)),
        N_STR_SEARCH => vm.string_proto_search(this, arg(0)),
        N_SYMBOL => symbol_ctor(vm, arg(0), construct),
        N_BIGINT => bigint_ctor_fn(vm, arg(0), construct),
        N_BIGINT_VALUE_OF => vm.bigint_of(this),
        N_BIGINT_TO_STRING => bigint_to_string(vm, this, arg(0)),
        // ECMA-262 §21.2.3.2 permits decimal formatting when ECMA-402 is absent.
        // Spec: ECMA-402 §19.1.1 BigInt.prototype.toLocaleString.
        N_BIGINT_TO_LOCALE_STRING => {
            let primitive = vm.bigint_of(this)?;
            crate::intl::number_to_locale_string(vm, primitive, arg(0), arg(1))
        }
        N_BIGINT_AS_INT_N => bigint_as_n(vm, arg(0), arg(1), true),
        N_BIGINT_AS_UINT_N => bigint_as_n(vm, arg(0), arg(1), false),
        N_PROXY => proxy_ctor(vm, arg(0), arg(1), construct),
        N_PROXY_REVOCABLE => proxy_revocable(vm, arg(0), arg(1)),
        N_PROXY_REVOKE => vm.proxy_revoke(callee),
        N_MAP => map_ctor(vm, arg(0), construct, new_target),
        N_MAP_SET => vm.map_set(this, arg(0), arg(1)),
        N_MAP_GET_OR_INSERT => vm.map_get_or_insert(this, arg(0), arg(1), false),
        N_MAP_GET_OR_INSERT_COMPUTED => vm.map_get_or_insert(this, arg(0), arg(1), true),
        N_MAP_GET => vm.map_get(this, arg(0)),
        N_MAP_HAS => vm.map_has(this, arg(0)),
        N_MAP_DELETE => vm.map_delete(this, arg(0)),
        N_MAP_CLEAR => vm.map_clear(this),
        N_MAP_FOREACH => vm.map_for_each(this, arg(0), arg(1)),
        N_MAP_KEYS => vm.make_map_iterator(this, ITER_MAP_KEY),
        N_MAP_VALUES => vm.make_map_iterator(this, ITER_MAP_VALUE),
        N_MAP_ENTRIES => vm.make_map_iterator(this, ITER_MAP_ENTRY),
        N_MAP_SIZE => vm.map_size_value(this),
        N_SET => set_ctor(vm, arg(0), construct, new_target),
        N_SET_ADD => vm.set_add(this, arg(0)),
        N_SET_HAS => vm.set_has(this, arg(0)),
        N_SET_DELETE => vm.set_delete(this, arg(0)),
        N_SET_CLEAR => vm.set_clear(this),
        N_SET_FOREACH => vm.set_for_each(this, arg(0), arg(1)),
        N_SET_VALUES => vm.make_map_iterator(this, ITER_SET_VALUE),
        N_SET_ENTRIES => vm.make_map_iterator(this, ITER_SET_ENTRY),
        N_SET_SIZE => vm.set_size_value(this),
        N_SET_UNION => vm.set_combine(this, arg(0), SET_OP_UNION),
        N_SET_INTERSECTION => vm.set_combine(this, arg(0), SET_OP_INTERSECTION),
        N_SET_DIFFERENCE => vm.set_combine(this, arg(0), SET_OP_DIFFERENCE),
        N_SET_SYM_DIFF => vm.set_combine(this, arg(0), SET_OP_SYM_DIFF),
        N_SET_IS_SUBSET => vm.set_compare(this, arg(0), SET_OP_IS_SUBSET),
        N_SET_IS_SUPERSET => vm.set_compare(this, arg(0), SET_OP_IS_SUPERSET),
        N_SET_IS_DISJOINT => vm.set_compare(this, arg(0), SET_OP_IS_DISJOINT),
        N_ITER_SELF => Ok(this),
        N_PARSE_INT | N_NUM_PARSE_INT => {
            Ok(Val::number(parse_int(&vm.to_string(arg(0))?, arg(1), vm)?))
        }
        N_PARSE_FLOAT | N_NUM_PARSE_FLOAT => {
            Ok(Val::number(parse_float_js(&vm.to_string(arg(0))?)))
        }
        N_RAF_REQUEST => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.animation_frame_request(arg(0), args.len())
        }
        N_RAF_CANCEL => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.animation_frame_cancel(arg(0), args.len())
        }
        N_IS_NAN => Ok(Val::bool(vm.to_number(arg(0))?.is_nan())),
        N_NUM_IS_FINITE => Ok(Val::bool(
            vm.as_number(arg(0))
                .is_some_and(|number| number.is_finite()),
        )),
        N_NUM_IS_NAN => Ok(Val::bool(
            vm.as_number(arg(0)).is_some_and(|number| number.is_nan()),
        )),
        N_NUM_IS_INTEGER => {
            Ok(Val::bool(vm.as_number(arg(0)).is_some_and(|number| {
                number.is_finite() && number.trunc() == number
            })))
        }
        N_NUM_IS_SAFE_INTEGER => Ok(Val::bool(vm.as_number(arg(0)).is_some_and(|number| {
            number.is_finite()
                && number.trunc() == number
                && number.abs() <= 9_007_199_254_740_991.0
        }))),
        N_IS_FINITE => {
            let n = vm.to_number(arg(0))?;
            Ok(Val::bool(n.is_finite()))
        }
        // The Annex B and URI codecs are exact over UTF-16 code units: an
        // unpaired surrogate is data, not a replacement character
        // (ECMA-262 §6.1.4).
        N_ESCAPE => {
            let units = vm.string_units(arg(0))?;
            vm.new_string_units(&escape_units(&units))
        }
        N_UNESCAPE => {
            let units = vm.string_units(arg(0))?;
            vm.new_string_units(&unescape_units(&units))
        }
        N_ENCODE_URI => {
            let units = vm.string_units(arg(0))?;
            encode(vm, &units, false)
        }
        N_DECODE_URI => {
            let units = vm.string_units(arg(0))?;
            decode(vm, &units, false)
        }
        N_ENCODE_URI_COMPONENT => {
            let units = vm.string_units(arg(0))?;
            encode(vm, &units, true)
        }
        N_DECODE_URI_COMPONENT => {
            let units = vm.string_units(arg(0))?;
            decode(vm, &units, true)
        }
        // Direct eval is only this realm's `%eval%` reached through the
        // identifier `eval`. Another realm's eval shares the native id but
        // runs in its own realm (ECMA-262 §19.2.1.1).
        N_EVAL => vm.call_eval(callee, arg(0), direct_eval_syntax),
        N_REFLECT_APPLY => reflect_apply(vm, arg(0), arg(1), arg(2)),
        N_REFLECT_CONSTRUCT => reflect_construct(vm, arg(0), arg(1), arg(2), args.len() >= 3),
        N_REFLECT_DEFINE_PROPERTY => reflect_define_property(vm, arg(0), arg(1), arg(2)),
        N_REFLECT_DELETE_PROPERTY => reflect_delete_property(vm, arg(0), arg(1)),
        N_REFLECT_GET => reflect_get(vm, arg(0), arg(1), arg(2), args.len() >= 3),
        N_REFLECT_GET_OWN_DESC => reflect_get_own_descriptor(vm, arg(0), arg(1)),
        N_REFLECT_GET_PROTO => reflect_get_prototype(vm, arg(0)),
        N_REFLECT_HAS => reflect_has(vm, arg(0), arg(1)),
        N_REFLECT_IS_EXTENSIBLE => reflect_is_extensible(vm, arg(0)),
        N_REFLECT_OWN_KEYS => reflect_own_keys(vm, arg(0)),
        N_REFLECT_PREVENT_EXTENSIONS => reflect_prevent_extensions(vm, arg(0)),
        N_REFLECT_SET => reflect_set(vm, arg(0), arg(1), arg(2), arg(3), args.len() >= 4),
        N_REFLECT_SET_PROTO => reflect_set_prototype(vm, arg(0), arg(1)),
        N_262_CREATE_REALM => vm.realm_create(),
        N_262_REALM_EVAL => vm.realm_eval(this, arg(0)),
        N_262_EVAL_SCRIPT => vm.eval_script(arg(0)),
        N_SHADOW_REALM => vm.shadow_realm_construct(new_target, construct),
        N_SHADOW_REALM_EVALUATE => vm.shadow_realm_evaluate(this, arg(0), construct),
        N_SHADOW_REALM_IMPORT_VALUE => {
            vm.shadow_realm_import_value(this, arg(0), arg(1), construct)
        }
        N_WRAPPED_FUNCTION => vm.wrapped_function_call(callee, this, args, construct),
        N_SHADOW_EXPORT_GETTER => vm.shadow_export_getter(callee, arg(0)),
        N_SHADOW_IMPORT_ERROR => vm.shadow_import_error(callee, arg(0)),
        N_ERR_STACK_GET => vm.error_stack_get(this),
        N_ERR_STACK_SET => vm.error_stack_set(callee, this, arg(0)),
        N_OBJ_KEYS => object_keys(vm, arg(0)),
        N_OBJ_GROUP_BY => vm.group_by(arg(0), arg(1), false),
        N_MAP_GROUP_BY => vm.group_by(arg(0), arg(1), true),
        N_REGEXP_ESCAPE => vm.regexp_escape(arg(0)),
        N_U8_FROM_BASE64 => vm.u8_from_encoded(arg(0), arg(1), true),
        N_U8_FROM_HEX => vm.u8_from_encoded(arg(0), arg(1), false),
        N_U8_TO_BASE64 => vm.u8_to_encoded(this, arg(0), true),
        N_U8_TO_HEX => vm.u8_to_encoded(this, arg(0), false),
        N_U8_SET_FROM_BASE64 => vm.u8_set_from_encoded(this, arg(0), arg(1), true),
        N_U8_SET_FROM_HEX => vm.u8_set_from_encoded(this, arg(0), arg(1), false),
        N_ARRAY_FROM_ASYNC => vm.array_from_async(this, arg(0), arg(1), arg(2), args.len() >= 2),
        N_FA_STEP => vm.fa_step(callee),
        N_FA_RESULT => vm.fa_result(callee, arg(0)),
        N_FA_VALUE => vm.fa_value(callee, arg(0)),
        N_FA_MAPPED => vm.fa_mapped(callee, arg(0)),
        N_FA_REJECT => vm.fa_reject(callee, arg(0)),
        N_OBJ_ASSIGN => object_assign(vm, arg(0), &args[1.min(args.len())..]),
        N_OBJ_GET_PROTO => get_proto_builtin(vm, arg(0)),
        N_OBJ_SET_PROTO => set_proto_builtin(vm, arg(0), arg(1)),
        N_OBJ_DEFINE => define_property(vm, arg(0), arg(1), arg(2)),
        N_OBJ_DEFINE_PROPERTIES => vm.object_define_properties(arg(0), arg(1)),
        N_OBJ_ENTRIES => vm.object_values_or_entries(arg(0), true),
        N_OBJ_VALUES => vm.object_values_or_entries(arg(0), false),
        N_OBJ_GET_OWN_DESCS => vm.object_get_own_property_descriptors(arg(0)),
        N_OBJ_IS => Ok(Val::bool(vm.same_value(arg(0), arg(1))?)),
        N_OBJ_CREATE => object_create(vm, arg(0), arg(1)),
        N_OBJ_PREVENT => prevent(vm, arg(0)),
        N_OBJ_FREEZE => object_freeze_impl(vm, arg(0)),
        N_OBJ_IS_FROZEN => object_is_frozen_impl(vm, arg(0)),
        N_OBJ_SEAL => object_seal_impl(vm, arg(0)),
        N_OBJ_IS_SEALED => object_is_sealed_impl(vm, arg(0)),
        N_OBJ_IS_EXT => is_extensible(vm, arg(0)),
        N_OBJ_HAS_OWN => object_has_own(vm, arg(0), arg(1)),
        N_HAS_OWN_PROP => object_proto_has_own(vm, this, arg(0)),
        N_OBJ_IS_PROTO_OF => object_is_prototype_of(vm, this, arg(0)),
        N_OBJ_PROP_IS_ENUM => object_property_is_enumerable(vm, this, arg(0)),
        N_OBJ_TO_LOCALE_STRING => object_to_locale_string(vm, this),
        N_OBJ_PROTO_GET => object_proto_get(vm, this),
        N_OBJ_PROTO_SET => object_proto_set(vm, this, arg(0)),
        N_OBJ_DEFINE_GETTER => object_define_accessor(vm, this, arg(0), arg(1), true),
        N_OBJ_DEFINE_SETTER => object_define_accessor(vm, this, arg(0), arg(1), false),
        N_OBJ_LOOKUP_GETTER => object_lookup_accessor(vm, this, arg(0), true),
        N_OBJ_LOOKUP_SETTER => object_lookup_accessor(vm, this, arg(0), false),
        N_OBJ_GET_OWN_DESC => object_get_own_property_descriptor(vm, arg(0), arg(1)),
        N_OBJ_GET_OWN_NAMES => object_get_own_property_keys(vm, arg(0), false),
        N_OBJ_GET_OWN_SYMBOLS => object_get_own_property_keys(vm, arg(0), true),
        N_OBJ_FROM_ENTRIES => vm.object_from_entries(arg(0)),
        N_ERROR_IS_ERROR => vm.error_is_error(arg(0)),
        N_STR_IS_WELL_FORMED => vm.str_well_formed(this, false),
        N_STR_TO_WELL_FORMED => vm.str_well_formed(this, true),
        N_STR_NORMALIZE => vm.str_normalize(this, arg(0)),
        N_STR_REPLACE_ALL => str_replace_all(vm, this, arg(0), arg(1)),
        N_OBJ_TO_STRING => {
            let text = object_tag(vm, this)?;
            vm.new_string(&text)
        }
        N_OBJ_VALUE_OF => vm.to_object(this),
        N_FN_CALL => fn_call(vm, this, args),
        N_FN_APPLY => fn_apply(vm, this, arg(0), arg(1)),
        N_FN_BIND => fn_bind(vm, this, arg(0), &args[1.min(args.len())..]),
        N_FN_HAS_INSTANCE => {
            let result = vm.ordinary_has_instance(this, arg(0))?;
            Ok(Val::bool(result))
        }
        N_FN_TO_STRING => {
            let text = fn_to_string(vm, this)?;
            vm.new_string(&text)
        }
        N_ARR_PUSH => array_push(vm, this, args),
        N_ARR_POP => array_pop(vm, this),
        N_ARR_SHIFT => array_shift(vm, this),
        N_ARR_UNSHIFT => array_unshift(vm, this, args),
        N_ARR_JOIN => array_join(vm, this, arg(0)),
        N_ARR_TO_LOCALE_STRING => array_to_locale_string(vm, this, arg(0), arg(1)),
        // Spec: ECMA-402 §18.2.1 Number.prototype.toLocaleString.
        N_NUM_TO_LOCALE_STRING => {
            let number = vm.number_of(this)?;
            crate::intl::number_to_locale_string(vm, Val::number(number), arg(0), arg(1))
        }
        N_ARR_TO_STRING => array_to_string(vm, this),
        N_ARR_MAP => vm.array_map(this, arg(0), arg(1)),
        N_ARR_FILTER => array_filter(vm, this, arg(0), arg(1)),
        N_ARR_REDUCE => array_reduce(vm, this, arg(0), args.get(1).copied()),
        N_ARR_FOREACH => array_each(vm, this, arg(0), arg(1)),
        N_ARR_SLICE => array_slice(vm, this, arg(0), arg(1), args.len() >= 2),
        N_ARR_INDEX_OF => array_index_of(vm, this, arg(0), arg(1)),
        N_ARR_INCLUDES => array_includes(vm, this, arg(0), arg(1)),
        N_ARR_CONCAT => array_concat(vm, this, args),
        N_ARR_FIND => array_scan(vm, this, arg(0), arg(1), ArrayScan::Find),
        N_ARR_FIND_INDEX => array_scan(vm, this, arg(0), arg(1), ArrayScan::FindIndex),
        N_ARR_SOME => array_scan(vm, this, arg(0), arg(1), ArrayScan::Some),
        N_ARR_EVERY => array_scan(vm, this, arg(0), arg(1), ArrayScan::Every),
        N_ARR_REDUCE_RIGHT => array_reduce_right(vm, this, arg(0), args.get(1).copied()),
        N_ARR_REVERSE => array_reverse(vm, this),
        N_ARR_FILL => array_fill(vm, this, arg(0), arg(1), arg(2)),
        N_ARR_COPY_WITHIN => array_copy_within(vm, this, arg(0), arg(1), arg(2)),
        N_ARR_SPLICE => array_splice(vm, this, args),
        N_ARR_SORT => array_sort(vm, this, arg(0)),
        N_ARR_WITH => array_with(vm, this, arg(0), arg(1)),
        N_DATE_CTOR => date_ctor(vm, args, construct, new_target),
        N_DATE_NOW => Ok(Val::number(date_now_ms())),
        N_DATE_UTC => date_utc_static(vm, args),
        N_DATE_PARSE => date_parse_static(vm, arg(0)),
        N_DATE_GET_TIME | N_DATE_VALUE_OF => date_time_of(vm, this),
        N_DATE_GET_FULL_YEAR => date_get_part(vm, this, DatePart::Year, false),
        N_DATE_GET_MONTH => date_get_part(vm, this, DatePart::Month, false),
        N_DATE_GET_DATE => date_get_part(vm, this, DatePart::Date, false),
        N_DATE_GET_DAY => date_get_part(vm, this, DatePart::Day, false),
        N_DATE_GET_HOURS => date_get_part(vm, this, DatePart::Hours, false),
        N_DATE_GET_MINUTES => date_get_part(vm, this, DatePart::Minutes, false),
        N_DATE_GET_SECONDS => date_get_part(vm, this, DatePart::Seconds, false),
        N_DATE_GET_MS => date_get_part(vm, this, DatePart::Ms, false),
        N_DATE_GET_UTC_FULL_YEAR => date_get_part(vm, this, DatePart::Year, true),
        N_DATE_GET_UTC_MONTH => date_get_part(vm, this, DatePart::Month, true),
        N_DATE_GET_UTC_DATE => date_get_part(vm, this, DatePart::Date, true),
        N_DATE_GET_UTC_DAY => date_get_part(vm, this, DatePart::Day, true),
        N_DATE_GET_UTC_HOURS => date_get_part(vm, this, DatePart::Hours, true),
        N_DATE_GET_UTC_MINUTES => date_get_part(vm, this, DatePart::Minutes, true),
        N_DATE_GET_UTC_SECONDS => date_get_part(vm, this, DatePart::Seconds, true),
        N_DATE_GET_UTC_MS => date_get_part(vm, this, DatePart::Ms, true),
        N_DATE_GET_TZ_OFFSET => date_tz_offset(vm, this),
        N_DATE_GET_YEAR => date_get_year_bc(vm, this),
        N_DATE_SET_TIME => date_set_part(vm, this, DatePart::Time, true, args),
        N_DATE_SET_MS => date_set_part(vm, this, DatePart::Ms, false, args),
        N_DATE_SET_SECONDS => date_set_part(vm, this, DatePart::Seconds, false, args),
        N_DATE_SET_MINUTES => date_set_part(vm, this, DatePart::Minutes, false, args),
        N_DATE_SET_HOURS => date_set_part(vm, this, DatePart::Hours, false, args),
        N_DATE_SET_DATE => date_set_part(vm, this, DatePart::Date, false, args),
        N_DATE_SET_MONTH => date_set_part(vm, this, DatePart::Month, false, args),
        N_DATE_SET_FULL_YEAR => date_set_part(vm, this, DatePart::Year, false, args),
        N_DATE_SET_UTC_MS => date_set_part(vm, this, DatePart::Ms, true, args),
        N_DATE_SET_UTC_SECONDS => date_set_part(vm, this, DatePart::Seconds, true, args),
        N_DATE_SET_UTC_MINUTES => date_set_part(vm, this, DatePart::Minutes, true, args),
        N_DATE_SET_UTC_HOURS => date_set_part(vm, this, DatePart::Hours, true, args),
        N_DATE_SET_UTC_DATE => date_set_part(vm, this, DatePart::Date, true, args),
        N_DATE_SET_UTC_MONTH => date_set_part(vm, this, DatePart::Month, true, args),
        N_DATE_SET_UTC_FULL_YEAR => date_set_part(vm, this, DatePart::Year, true, args),
        N_DATE_SET_YEAR => date_set_year_bc(vm, this, arg(0)),
        N_DATE_TO_STRING => date_to_string(vm, this),
        N_DATE_TO_DATE_STRING => date_to_date_string(vm, this),
        N_DATE_TO_TIME_STRING => date_to_time_string(vm, this),
        N_DATE_TO_ISO => date_to_iso(vm, this),
        N_DATE_TO_UTC_STRING => date_to_utc_string(vm, this),
        N_DATE_TO_JSON => date_to_json(vm, this),
        // Spec: ECMA-402 §20.4.1–§20.4.3 — the locale-sensitive Date
        // conversions format through Intl.DateTimeFormat.
        N_DATE_TO_LOCALE_STRING | N_DATE_TO_LOCALE_DATE | N_DATE_TO_LOCALE_TIME => {
            use crate::intl::datetime::{Defaults, Required, date_to_locale_string};
            let time = date_value(vm, this)?;
            let (required, defaults) = match id {
                N_DATE_TO_LOCALE_STRING => (Required::Any, Defaults::All),
                N_DATE_TO_LOCALE_DATE => (Required::Date, Defaults::Date),
                _ => (Required::Time, Defaults::Time),
            };
            date_to_locale_string(vm, time, arg(0), arg(1), required, defaults)
        }
        N_DATE_TO_PRIMITIVE => date_to_primitive(vm, this, arg(0)),
        N_ARR_TO_REVERSED => array_to_reversed(vm, this),
        N_ARR_TO_SORTED => array_to_sorted(vm, this, arg(0)),
        N_ARR_TO_SPLICED => array_to_spliced(vm, this, args),
        N_ARR_LAST_INDEX_OF => array_last_index_of(vm, this, args),
        N_ARR_FIND_LAST => array_scan_rev(vm, this, arg(0), arg(1), ArrayScan::Find),
        N_ARR_FIND_LAST_INDEX => array_scan_rev(vm, this, arg(0), arg(1), ArrayScan::FindIndex),
        N_ARR_AT => array_at(vm, this, arg(0)),
        N_ARR_FLAT => array_flat(vm, this, arg(0)),
        N_ARR_FLAT_MAP => array_flat_map(vm, this, arg(0), arg(1)),
        N_WEAKMAP => weak_map_ctor(vm, arg(0), construct, new_target),
        N_WEAKREF => vm.weak_ref_ctor(arg(0), construct, new_target),
        N_WEAKREF_DEREF => vm.weak_ref_deref(this),
        N_ADISP_STACK => vm.adisp_stack_ctor(construct, new_target),
        N_ADISP_USE => vm.adisp_stack_use(this, arg(0)),
        N_ADISP_ADOPT => vm.adisp_stack_adopt(this, arg(0), arg(1)),
        N_ADISP_DEFER => vm.adisp_stack_defer(this, arg(0)),
        N_ADISP_MOVE => vm.adisp_stack_move(this),
        N_ADISP_DISPOSE => vm.adisp_stack_dispose(this),
        N_ADISP_DISPOSED => vm.adisp_stack_disposed(this),
        N_ADISP_STEP_FULFILL => vm.adisp_step_continue(callee, arg(0), false),
        N_ADISP_STEP_REJECT => vm.adisp_step_continue(callee, arg(0), true),
        N_DISP_STACK => vm.disp_stack_ctor(construct, new_target),
        N_DISP_USE => vm.disp_stack_use(this, arg(0)),
        N_DISP_ADOPT => vm.disp_stack_adopt(this, arg(0), arg(1)),
        N_DISP_DEFER => vm.disp_stack_defer(this, arg(0)),
        N_DISP_MOVE => vm.disp_stack_move(this),
        N_DISP_DISPOSE => vm.disp_stack_dispose(this),
        N_DISP_DISPOSED => vm.disp_stack_disposed(this),
        N_FINALREG => vm.final_reg_ctor(arg(0), construct, new_target),
        N_FINALREG_REGISTER => vm.final_reg_register(this, arg(0), arg(1), arg(2), args.len() >= 3),
        N_FINALREG_UNREGISTER => vm.final_reg_unregister(this, arg(0)),
        N_WEAKMAP_DELETE => vm.weak_map_delete(this, arg(0)),
        N_WEAKMAP_GET => vm.weak_map_get(this, arg(0)),
        N_WEAKMAP_GET_OR_INSERT => vm.weak_map_get_or_insert(this, arg(0), arg(1)),
        N_WEAKMAP_GET_OR_INSERT_COMPUTED => {
            vm.weak_map_get_or_insert_computed(this, arg(0), arg(1))
        }
        N_WEAKMAP_HAS => vm.weak_map_has(this, arg(0)),
        N_WEAKMAP_SET => vm.weak_map_set(this, arg(0), arg(1)),
        N_WEAKSET => weak_set_ctor(vm, arg(0), construct, new_target),
        N_WEAKSET_ADD => vm.weak_set_add(this, arg(0)),
        N_WEAKSET_DELETE => vm.weak_set_delete(this, arg(0)),
        N_WEAKSET_HAS => vm.weak_set_has(this, arg(0)),
        N_ARR_IS_ARRAY => Ok(Val::bool(vm.is_array(arg(0))?)),
        N_ARR_FROM => vm.array_from(this, arg(0), arg(1), arg(2)),
        N_ARR_OF => vm.array_of(this, args),
        N_ARR_ITER => make_iterator(vm, this),
        N_ARR_KEYS => make_iterator_keys(vm, this),
        N_ARR_ENTRIES => make_iterator_entries(vm, this),
        N_ITER_NEXT => iter_next(vm, this),
        N_STR_CHAR_AT => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let units = vm.string_units(this)?;
            let n = vm.to_integer(arg(0))?;
            if n < 0.0 || n >= f64::from(u32::try_from(units.len()).unwrap_or(u32::MAX)) {
                return vm.new_string("");
            }
            let i = value::u32_as_usize(value::to_uint32(n));
            let Some(unit) = units.get(i).copied() else {
                return vm.new_string("");
            };
            vm.new_string_units(&[unit])
        }
        N_STR_CHAR_CODE_AT => char_code_at(vm, this, arg(0)),
        N_STR_ANCHOR => create_html(vm, this, arg(0), "a", Some("name")),
        N_STR_BIG => create_html(vm, this, arg(0), "big", None),
        N_STR_BLINK => create_html(vm, this, arg(0), "blink", None),
        N_STR_BOLD => create_html(vm, this, arg(0), "b", None),
        N_STR_FIXED => create_html(vm, this, arg(0), "tt", None),
        N_STR_FONTCOLOR => create_html(vm, this, arg(0), "font", Some("color")),
        N_STR_FONTSIZE => create_html(vm, this, arg(0), "font", Some("size")),
        N_STR_ITALICS => create_html(vm, this, arg(0), "i", None),
        N_STR_LINK => create_html(vm, this, arg(0), "a", Some("href")),
        N_STR_SMALL => create_html(vm, this, arg(0), "small", None),
        N_STR_STRIKE => create_html(vm, this, arg(0), "strike", None),
        N_STR_SUB => create_html(vm, this, arg(0), "sub", None),
        N_STR_SUP => create_html(vm, this, arg(0), "sup", None),
        N_STR_SLICE => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let units = vm.string_units(this)?;
            let piece = str_slice(&units, arg(0), arg(1), true, vm)?;
            vm.new_string_units(&piece)
        }
        N_STR_SUBSTRING => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let units = vm.string_units(this)?;
            let piece = str_substring(&units, arg(0), arg(1), vm)?;
            vm.new_string_units(&piece)
        }
        N_STR_SUBSTR => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let units = vm.string_units(this)?;
            let piece = str_substr(&units, arg(0), arg(1), args.len() >= 2, vm)?;
            vm.new_string_units(&piece)
        }
        N_STR_INDEX_OF => str_index(vm, this, arg(0), arg(1), false),
        N_STR_CONCAT => str_concat(vm, this, args),
        N_STR_LAST_INDEX_OF => str_last_index(vm, this, arg(0), arg(1)),
        N_STR_INCLUDES => str_includes(vm, this, arg(0), arg(1)),
        N_STR_SPLIT => str_split(vm, this, arg(0), arg(1), args.len() >= 2),
        N_STR_LOWER => {
            if vm.is_nullish(this) {
                return Err(
                    vm.type_error("String.prototype.toLowerCase called on null or undefined")
                );
            }
            let text = vm.string_of(this)?.to_lowercase();
            vm.new_string(&text)
        }
        // Spec: ECMA-402 §17.1.2/§17.1.3 String.prototype.toLocaleLowerCase
        // and toLocaleUpperCase.
        N_STR_LOCALE_LOWER | N_STR_LOCALE_UPPER => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let text = vm.to_string(this)?;
            crate::intl::transform_case(vm, &text, arg(0), id == N_STR_LOCALE_UPPER)
        }
        N_STR_UPPER => {
            if vm.is_nullish(this) {
                return Err(
                    vm.type_error("String.prototype.toUpperCase called on null or undefined")
                );
            }
            let text = vm.string_of(this)?.to_uppercase();
            vm.new_string(&text)
        }
        N_STR_TRIM => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let text = vm.string_of(this)?;
            vm.new_string(trim_es(&text))
        }
        N_STR_TRIM_START => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let text = vm.string_of(this)?;
            vm.new_string(text.trim_start_matches(is_es_space))
        }
        N_STR_TRIM_END => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let text = vm.string_of(this)?;
            vm.new_string(text.trim_end_matches(is_es_space))
        }
        N_STR_AT => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            // Spec: ECMA-262 §22.1.3.1. Negative indices count back from the
            // UTF-16 length; out-of-range positions yield undefined.
            let units = vm.string_units(this)?;
            let n = vm.to_integer(arg(0))?;
            let len = units.len() as f64;
            let pos = if n < 0.0 { n + len } else { n };
            if pos < 0.0 || pos >= len {
                return Ok(Val::undef());
            }
            let Some(unit) = units.get(pos as usize).copied() else {
                return Ok(Val::undef());
            };
            vm.new_string_units(&[unit])
        }
        N_STR_FROM_CODE_POINT => str_from_code_point(vm, args),
        N_STR_FROM_CHAR_CODE => str_from_char_code(vm, args),
        N_GEN_NEXT => vm.generator_resume(this, arg(0), 0, !args.is_empty()),
        N_GEN_RETURN => vm.generator_resume(this, arg(0), 2, !args.is_empty()),
        N_GEN_THROW => vm.generator_resume(this, arg(0), 1, !args.is_empty()),
        N_ITER_IDENTITY => Ok(this),
        N_STR_REPEAT => str_repeat(vm, this, arg(0)),
        N_STR_CODE_POINT_AT => str_code_point_at(vm, this, arg(0)),
        N_STR_LOCALE_COMPARE => str_locale_compare(vm, this, arg(0), arg(1), arg(2)),
        N_STR_RAW => str_raw(vm, args),
        N_STR_PAD_START => str_pad(vm, this, arg(0), arg(1), true),
        N_STR_PAD_END => str_pad(vm, this, arg(0), arg(1), false),
        N_STR_ITER => str_iterator(vm, this),
        N_STR_REPLACE => str_replace(vm, this, arg(0), arg(1)),
        N_STR_STARTS => str_edge(vm, this, arg(0), arg(1), true),
        N_STR_ENDS => str_edge(vm, this, arg(0), arg(1), false),
        N_STR_TO_STRING | N_STR_VALUE_OF => {
            // ECMA-262 §22.1.3.29 thisStringValue: primitive strings pass
            // through and String objects donate their internal slot, but
            // every other receiver — numbers, booleans, nullish — rejects
            // rather than converting.
            if !vm.cell_kind_is(this, KIND_STRING)? {
                return Err(
                    vm.type_error("String.prototype method called on an incompatible receiver")
                );
            }
            let units = vm.string_units(this)?;
            vm.new_string_units(&units)
        }
        N_NUM_TO_STRING => number_to_string_impl(vm, this, arg(0), args.is_empty()),
        N_NUM_VALUE_OF => Ok(Val::number(vm.number_of(this)?)),
        N_NUM_TO_FIXED => number_to_fixed(vm, this, arg(0)),
        N_NUM_TO_EXPONENTIAL => number_to_exponential(vm, this, arg(0)),
        N_NUM_TO_PRECISION => number_to_precision(vm, this, arg(0)),
        N_BOOL_TO_STRING => {
            // ECMA-262 §20.3.3.2: toString returns the string form, unlike
            // valueOf which returns the boolean primitive itself.
            let bit = vm.bool_of(this)?;
            vm.new_string(if bit { "true" } else { "false" })
        }
        N_BOOL_VALUE_OF => Ok(Val::bool(vm.bool_of(this)?)),
        N_RE_TEST => regexp_test(vm, this, arg(0)),
        N_RE_COMPILE => vm.regexp_compile_method(this, arg(0), arg(1)),
        N_THROW_TYPE_ERROR => {
            Err(vm.type_error_for_callee(callee, "'caller' and 'arguments' are restricted"))
        }
        N_RE_EXEC => regexp_exec_builtin(vm, this, arg(0)),
        N_RE_TO_STRING => regexp_to_string(vm, this),
        N_MATH_ABS => Ok(Val::number(vm.to_number(arg(0))?.abs())),
        N_MATH_FLOOR => Ok(Val::number(vm.to_number(arg(0))?.floor())),
        N_MATH_CEIL => Ok(Val::number(vm.to_number(arg(0))?.ceil())),
        N_MATH_ROUND => Ok(Val::number(round_half_up(vm.to_number(arg(0))?))),
        N_MATH_MIN => math_fold(vm, args, f64::INFINITY, math_min),
        N_MATH_MAX => math_fold(vm, args, f64::NEG_INFINITY, math_max),
        N_MATH_SUM_PRECISE => vm.math_sum_precise(arg(0)),
        N_MATH_POW => {
            // ECMA-262 §22.8.3.4 `Number::exponentiate`: a NaN exponent is
            // NaN even when the base is exactly ±1 — IEEE `powf` folds that
            // case to 1.
            let base = vm.to_number(arg(0))?;
            let exponent = vm.to_number(arg(1))?;
            if exponent.is_nan() {
                return Ok(Val::number(f64::NAN));
            }
            // |base| exactly 1 with an infinite exponent is NaN per the
            // specification where IEEE `powf` folds the case to 1.
            if exponent.is_infinite() && base.abs() == 1.0 {
                return Ok(Val::number(f64::NAN));
            }
            Ok(Val::number(base.powf(exponent)))
        }
        N_MATH_SQRT => Ok(Val::number(vm.to_number(arg(0))?.sqrt())),
        N_MATH_RANDOM => Ok(Val::number(vm.random())),
        N_MATH_SIN => Ok(Val::number(vm.to_number(arg(0))?.sin())),
        N_MATH_COS => Ok(Val::number(vm.to_number(arg(0))?.cos())),
        N_MATH_TAN => Ok(Val::number(vm.to_number(arg(0))?.tan())),
        N_MATH_ASIN => Ok(Val::number(vm.to_number(arg(0))?.asin())),
        N_MATH_ACOS => Ok(Val::number(vm.to_number(arg(0))?.acos())),
        N_MATH_ATAN => Ok(Val::number(vm.to_number(arg(0))?.atan())),
        N_MATH_ATAN2 => Ok(Val::number(
            vm.to_number(arg(0))?.atan2(vm.to_number(arg(1))?),
        )),
        N_MATH_EXP => Ok(Val::number(vm.to_number(arg(0))?.exp())),
        N_MATH_LOG => Ok(Val::number(vm.to_number(arg(0))?.ln())),
        N_MATH_LOG2 => Ok(Val::number(vm.to_number(arg(0))?.log2())),
        N_MATH_LOG10 => Ok(Val::number(vm.to_number(arg(0))?.log10())),
        N_MATH_LOG1P => Ok(Val::number(vm.to_number(arg(0))?.ln_1p())),
        N_MATH_EXPM1 => Ok(Val::number(vm.to_number(arg(0))?.exp_m1())),
        N_MATH_CBRT => Ok(Val::number(vm.to_number(arg(0))?.cbrt())),
        N_MATH_SIGN => Ok(Val::number(math_sign(vm.to_number(arg(0))?))),
        N_MATH_TRUNC => Ok(Val::number(vm.to_number(arg(0))?.trunc())),
        // ECMA-262 §21.3.2.10/§21.3.2.19: both go through the modulo-2^32
        // conversions — Rust's `as` saturates instead, mangling negatives,
        // infinities, and out-of-range inputs.
        N_MATH_CLZ32 => Ok(Val::number(f64::from(
            crate::value::to_uint32(vm.to_number(arg(0))?).leading_zeros(),
        ))),
        N_MATH_IMUL => Ok(Val::number(f64::from(
            crate::value::to_int32(vm.to_number(arg(0))?)
                .wrapping_mul(crate::value::to_int32(vm.to_number(arg(1))?)),
        ))),
        N_MATH_FROUND => Ok(Val::number(f64::from(vm.to_number(arg(0))? as f32))),
        N_MATH_F16ROUND => Ok(Val::number(crate::buffer::f16_value(
            crate::buffer::f16_bits(vm.to_number(arg(0))?),
        ))),
        N_MATH_SINH => Ok(Val::number(vm.to_number(arg(0))?.sinh())),
        N_MATH_COSH => Ok(Val::number(vm.to_number(arg(0))?.cosh())),
        N_MATH_TANH => Ok(Val::number(vm.to_number(arg(0))?.tanh())),
        N_MATH_ASINH => Ok(Val::number(vm.to_number(arg(0))?.asinh())),
        N_MATH_ACOSH => Ok(Val::number(vm.to_number(arg(0))?.acosh())),
        N_MATH_ATANH => Ok(Val::number(vm.to_number(arg(0))?.atanh())),
        N_MATH_HYPOT => math_hypot(vm, args),
        N_JSON_PARSE => json_parse(vm, arg(0), arg(1)),
        N_JSON_STRINGIFY => json_stringify(vm, arg(0), arg(1), arg(2)),
        N_JSON_RAW_JSON => json_raw_json(vm, arg(0)),
        N_JSON_IS_RAW_JSON => json_is_raw_json(vm, arg(0)),
        N_ERR_TO_STRING => error_to_string(vm, this),
        N_SYM_FOR => symbol_for(vm, arg(0)),
        N_SYM_KEY_FOR => symbol_key_for(vm, arg(0)),
        N_SYM_TO_STRING => symbol_to_string(vm, this),
        N_SYM_VALUE_OF | N_SYM_TO_PRIMITIVE => vm.symbol_of(this),
        N_SYM_DESCRIPTION => symbol_description(vm, this),
        N_PROMISE => vm.promise_constructor(arg(0), construct, new_target),
        N_PROMISE_RESOLVE => vm.promise_static_resolve(this, arg(0), construct),
        N_PROMISE_REJECT => vm.promise_static_reject(this, arg(0), construct),
        N_PROMISE_THEN => vm.promise_then(this, arg(0), arg(1), construct),
        N_PROMISE_CATCH => vm.promise_catch(this, arg(0), construct),
        N_PROMISE_RESOLVE_FUNCTION => vm.promise_resolve_function(callee, arg(0), construct),
        N_PROMISE_REJECT_FUNCTION => vm.promise_reject_function(callee, arg(0), construct),
        N_PROMISE_CAPABILITY_EXECUTOR => {
            vm.promise_capability_executor(callee, arg(0), arg(1), construct)
        }
        N_PROMISE_SPECIES => Ok(this),
        N_AGGREGATE_ERROR => {
            vm.aggregate_error_constructor(callee, arg(0), arg(1), arg(2), new_target, construct)
        }
        N_SUPPRESSED_ERROR => vm.suppressed_error_ctor(arg(0), arg(1), arg(2), new_target),
        N_PROMISE_ALL_KEYED => {
            vm.promise_combinator_keyed(this, arg(0), CombinatorKind::All, construct)
        }
        N_PROMISE_ALL_SETTLED_KEYED => {
            vm.promise_combinator_keyed(this, arg(0), CombinatorKind::AllSettled, construct)
        }
        N_PROMISE_ALL => vm.promise_combinator(this, arg(0), CombinatorKind::All, construct),
        N_PROMISE_ALLSETTLED => {
            vm.promise_combinator(this, arg(0), CombinatorKind::AllSettled, construct)
        }
        N_PROMISE_ANY => vm.promise_combinator(this, arg(0), CombinatorKind::Any, construct),
        N_PROMISE_RACE => vm.promise_combinator(this, arg(0), CombinatorKind::Race, construct),
        N_PROMISE_TRY => vm.promise_try(this, args, construct),
        N_PROMISE_WITHRESOLVERS => vm.promise_with_resolvers(this, construct),
        N_PROMISE_FINALLY => vm.promise_finally(this, arg(0), construct),
        N_PROMISE_ALL_ELEMENT => vm.promise_all_element(callee, arg(0), construct),
        N_PROMISE_SETTLED_FULFILL_ELEMENT => {
            vm.promise_settled_element(callee, arg(0), true, construct)
        }
        N_PROMISE_SETTLED_REJECT_ELEMENT => {
            vm.promise_settled_element(callee, arg(0), false, construct)
        }
        N_PROMISE_ANY_ELEMENT => vm.promise_any_element(callee, arg(0), construct),
        N_PROMISE_FINALLY_THEN => vm.promise_finally_closure(callee, arg(0), true, construct),
        N_PROMISE_FINALLY_CATCH => vm.promise_finally_closure(callee, arg(0), false, construct),
        N_PROMISE_VALUE_THUNK => vm.promise_value_thunk(callee, construct),
        N_PROMISE_REASON_THROWER => vm.promise_reason_thrower(callee, construct),
        N_ASYNC_RESUME_FULFILL => vm.async_resume(callee, arg(0), false, construct),
        N_ASYNC_RESUME_REJECT => vm.async_resume(callee, arg(0), true, construct),
        N_MODULE_EVAL_FULFILLED => vm.module_eval_reaction(callee, arg(0), false, construct),
        N_MODULE_EVAL_REJECTED => vm.module_eval_reaction(callee, arg(0), true, construct),
        N_ABSTRACT_MODULE_SOURCE => Err(vm.type_error("%AbstractModuleSource% cannot be invoked")),
        N_MODULE_SOURCE_TAG => vm.module_source_to_string_tag(this),
        N_DISPOSE_AWAIT_REJECT => vm.dispose_await_reject(callee, arg(0), construct),
        N_ASYNC_FUNCTION => {
            vm.create_dynamic_function(args, true, false, callee, new_target, construct)
        }
        N_GEN_FUNCTION => {
            vm.create_dynamic_function(args, false, true, callee, new_target, construct)
        }
        N_ASYNC_GEN_FUNCTION => {
            vm.create_dynamic_function(args, true, true, callee, new_target, construct)
        }
        N_ITERATOR_CTOR => vm.iterator_ctor(new_target, callee),
        N_ITERATOR_FROM => vm.iterator_from(arg(0)),
        N_ITERATOR_CONCAT => vm.iterator_concat(args),
        N_ITERATOR_ZIP => vm.iterator_zip(arg(0), arg(1)),
        N_ITERATOR_ZIP_KEYED => vm.iterator_zip_keyed(arg(0), arg(1)),
        N_ITER_MAP => vm.iter_mapper_entry(this, arg(0), 1),
        N_ITER_FILTER => vm.iter_mapper_entry(this, arg(0), 2),
        N_ITER_TAKE => vm.iter_limit_entry(this, arg(0), 3),
        N_ITER_DROP => vm.iter_limit_entry(this, arg(0), 4),
        N_ITER_FLATMAP => vm.iter_mapper_entry(this, arg(0), 5),
        N_ITER_HELPER_RETURN => vm.iter_helper_return(this),
        N_ITER_REDUCE => vm.iter_reduce(this, arg(0), args),
        N_ITER_FOREACH => vm.iter_consume(this, arg(0), 1),
        N_ITER_SOME => vm.iter_consume(this, arg(0), 2),
        N_ITER_INCLUDES => vm.iter_includes(this, arg(0), arg(1)),
        N_ITER_JOIN => vm.iter_join(this, arg(0)),
        N_ITER_CHUNKS => vm.iter_chunk_entry(this, arg(0), 6, arg(1)),
        N_ITER_WINDOWS => vm.iter_chunk_entry(this, arg(0), 7, arg(1)),
        N_ITER_EVERY => vm.iter_consume(this, arg(0), 3),
        N_ITER_FIND => vm.iter_consume(this, arg(0), 4),
        N_ITER_TOARRAY => vm.iter_to_array(this),
        N_ITER_DISPOSE => vm.iter_dispose(this),
        N_ASYNC_ITER_DISPOSE => vm.async_iter_dispose(this),
        N_ITER_CTOR_GET => vm.iter_ctor_get(),
        N_ITER_CTOR_SET => vm.iter_ctor_set(this, arg(0)),
        N_ITER_TAG_GET => vm.iter_tag_get(),
        N_ITER_TAG_SET => vm.iter_tag_set(this, arg(0)),
        N_ITER_HELPER_NEXT => vm.iter_helper_next(this),
        N_ITER_WRAP_NEXT => vm.iter_wrap_next(this),
        N_ITER_WRAP_RETURN => vm.iter_wrap_return(this),
        N_AFS_NEXT => vm.afs_invoke(this, "next", args),
        N_AFS_RETURN => vm.afs_invoke(this, "return", args),
        N_AFS_THROW => vm.afs_invoke(this, "throw", args),
        N_AFS_FULFILL => vm.afs_fulfill(callee, arg(0)),
        N_AFS_VALUE_REJECT => vm.afs_value_reject(callee, arg(0)),
        N_AGEN_NEXT => vm.agen_enqueue(this, arg(0), 0, !args.is_empty()),
        N_AGEN_RETURN => vm.agen_enqueue(this, arg(0), 2, !args.is_empty()),
        N_AGEN_THROW => vm.agen_enqueue(this, arg(0), 1, !args.is_empty()),
        N_AGEN_YIELD_FULFILL => vm.agen_yield_continue(callee, arg(0), false),
        N_AGEN_RETURN_FULFILL => vm.agen_yield_continue_done(callee, arg(0), false, true),
        N_AGEN_RETURN_DRIVE_FULFILL => vm.agen_await_return_continue(callee, arg(0), false),
        N_AGEN_RETURN_DRIVE_REJECT => vm.agen_await_return_continue(callee, arg(0), true),
        N_AGEN_DELEGATE_FULFILL => vm.agen_delegate_continue(callee, arg(0), false),
        N_AGEN_DELEGATE_REJECT => vm.agen_delegate_continue(callee, arg(0), true),
        N_AGEN_DELEGATE_RETURN_FULFILL => vm.agen_delegate_return_continue(callee, arg(0), false),
        N_AGEN_DELEGATE_RETURN_REJECT => vm.agen_delegate_return_continue(callee, arg(0), true),
        N_AGEN_THROW_CLOSE_FULFILL => vm.agen_throw_close_continue(callee, arg(0), false),
        N_AGEN_THROW_CLOSE_REJECT => vm.agen_throw_close_continue(callee, arg(0), true),
        N_AGEN_DELEGATE_YIELD_REJECT => vm.agen_delegate_yield_reject(callee, arg(0)),
        N_AGEN_YIELD_REJECT => vm.agen_yield_continue(callee, arg(0), true),
        N_URL => vm.url_constructor(arg(0), arg(1), args.len(), construct, new_target),
        N_URL_CAN_PARSE => vm.url_can_parse(arg(0), arg(1), args.len()),
        N_URL_PARSE => vm.url_parse_static(arg(0), arg(1), args.len()),
        N_URL_TO_STRING | N_URL_TO_JSON => vm.url_to_string(this),
        N_URL_HREF => vm.url_getter(this, UrlPart::Href),
        N_URL_HREF_SET => vm.url_setter(this, UrlPart::Href, arg(0)),
        N_URL_ORIGIN => vm.url_getter(this, UrlPart::Origin),
        N_URL_PROTOCOL => vm.url_getter(this, UrlPart::Protocol),
        N_URL_PROTOCOL_SET => vm.url_setter(this, UrlPart::Protocol, arg(0)),
        N_URL_USERNAME => vm.url_getter(this, UrlPart::Username),
        N_URL_USERNAME_SET => vm.url_setter(this, UrlPart::Username, arg(0)),
        N_URL_PASSWORD => vm.url_getter(this, UrlPart::Password),
        N_URL_PASSWORD_SET => vm.url_setter(this, UrlPart::Password, arg(0)),
        N_URL_HOST => vm.url_getter(this, UrlPart::Host),
        N_URL_HOST_SET => vm.url_setter(this, UrlPart::Host, arg(0)),
        N_URL_HOSTNAME => vm.url_getter(this, UrlPart::Hostname),
        N_URL_HOSTNAME_SET => vm.url_setter(this, UrlPart::Hostname, arg(0)),
        N_URL_PORT => vm.url_getter(this, UrlPart::Port),
        N_URL_PORT_SET => vm.url_setter(this, UrlPart::Port, arg(0)),
        N_URL_PATHNAME => vm.url_getter(this, UrlPart::Pathname),
        N_URL_PATHNAME_SET => vm.url_setter(this, UrlPart::Pathname, arg(0)),
        N_URL_SEARCH => vm.url_getter(this, UrlPart::Search),
        N_URL_SEARCH_SET => vm.url_setter(this, UrlPart::Search, arg(0)),
        N_URL_SEARCH_PARAMS => vm.url_getter(this, UrlPart::SearchParams),
        N_URL_HASH => vm.url_getter(this, UrlPart::Hash),
        N_URL_HASH_SET => vm.url_setter(this, UrlPart::Hash, arg(0)),
        N_URL_SEARCH_PARAMS_CTOR => {
            vm.url_search_params_constructor(arg(0), args.len(), construct, new_target)
        }
        N_URL_PARAMS_APPEND => vm.params_append(this, arg(0), arg(1)),
        N_URL_PARAMS_DELETE => vm.params_delete(this, arg(0), arg(1), args.len()),
        N_URL_PARAMS_GET => vm.params_get(this, arg(0)),
        N_URL_PARAMS_GET_ALL => vm.params_get_all(this, arg(0)),
        N_URL_PARAMS_HAS => vm.params_has(this, arg(0), arg(1), args.len()),
        N_URL_PARAMS_SET => vm.params_set(this, arg(0), arg(1)),
        N_URL_PARAMS_SORT => vm.params_sort(this),
        N_URL_PARAMS_TO_STRING => vm.params_to_string(this),
        N_URL_PARAMS_FOR_EACH => vm.params_for_each(this, arg(0), arg(1)),
        N_URL_PARAMS_KEYS => vm.params_iterator(this, 1),
        N_URL_PARAMS_VALUES => vm.params_iterator(this, 0),
        N_URL_PARAMS_ENTRIES => vm.params_iterator(this, 2),
        N_URL_PARAMS_SIZE => vm.params_size(this),
        N_STORAGE => vm.storage_constructor(),
        N_STRUCTURED_CLONE => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.structured_clone(arg(0), arg(1))
        }
        N_STORAGE_LENGTH => vm.storage_length_method(this),
        N_CONSOLE_LOG => vm.console_logger(ConsoleLevel::Log, args),
        N_CONSOLE_INFO => vm.console_logger(ConsoleLevel::Info, args),
        N_CONSOLE_WARN => vm.console_logger(ConsoleLevel::Warn, args),
        N_CONSOLE_ERROR => vm.console_logger(ConsoleLevel::Error, args),
        N_CONSOLE_DEBUG => vm.console_logger(ConsoleLevel::Debug, args),
        N_CONSOLE_TRACE => vm.console_logger(ConsoleLevel::Trace, args),
        N_CONSOLE_ASSERT => vm.console_assert(arg(0), args.get(1..).unwrap_or_default()),
        N_CONSOLE_COUNT => vm.console_count(arg(0)),
        N_CONSOLE_COUNT_RESET => vm.console_count_reset(arg(0)),
        N_CONSOLE_TIME => vm.console_time(arg(0)),
        N_CONSOLE_TIME_LOG => vm.console_time_log(arg(0), args.get(1..).unwrap_or_default()),
        N_CONSOLE_TIME_END => vm.console_time_end(arg(0)),
        N_STORAGE_KEY => vm.storage_key_method(this, arg(0)),
        N_STORAGE_GET => vm.storage_get_method(this, arg(0)),
        N_STORAGE_SET => vm.storage_set_method(this, arg(0), arg(1)),
        N_STORAGE_REMOVE => vm.storage_remove_method(this, arg(0)),
        N_STORAGE_CLEAR => vm.storage_clear_method(this),
        N_WINDOW_STORAGE => vm.storage_window_getter(callee),
        N_DOM_CREATE_ELEMENT => vm.dom_create_element_observed(this, arg(0)),
        N_DOM_CREATE_ELEMENT_NS => vm.dom_create_element_ns(this, arg(0), arg(1)),
        N_DOM_CREATE_TEXT => vm.dom_create_text(this, arg(0)),
        N_DOM_CREATE_FRAGMENT => vm.dom_create_document_fragment(this),
        N_DOM_CREATE_COMMENT => vm.dom_create_comment(this, arg(0)),
        N_DOM_CREATE_DOCUMENT_TYPE => vm.dom_create_document_type(this, arg(0), arg(1), arg(2)),
        N_DOM_IMPORT_NODE => vm.dom_import_node(this, arg(0), arg(1)),
        N_DOM_ADOPT_NODE => vm.dom_adopt_node(this, arg(0)),
        N_DOM_CREATE_TREE_WALKER => {
            vm.dom_create_tree_walker(this, arg(0), arg(1), arg(2), args.len())
        }
        N_DOM_TREE_WALKER_ROOT => vm.dom_tree_walker_root(this),
        N_DOM_TREE_WALKER_WHAT_TO_SHOW => vm.dom_tree_walker_what_to_show(this),
        N_DOM_TREE_WALKER_FILTER => vm.dom_tree_walker_filter(this),
        N_DOM_TREE_WALKER_CURRENT_NODE => vm.dom_tree_walker_current_node(this),
        N_DOM_TREE_WALKER_CURRENT_NODE_SET => vm.dom_tree_walker_set_current_node(this, arg(0)),
        N_DOM_TREE_WALKER_PARENT_NODE => vm.dom_tree_walker_parent_node(this),
        N_DOM_TREE_WALKER_FIRST_CHILD => vm.dom_tree_walker_first_child(this),
        N_DOM_TREE_WALKER_LAST_CHILD => vm.dom_tree_walker_last_child(this),
        N_DOM_TREE_WALKER_PREVIOUS_SIBLING => vm.dom_tree_walker_previous_sibling(this),
        N_DOM_TREE_WALKER_NEXT_SIBLING => vm.dom_tree_walker_next_sibling(this),
        N_DOM_TREE_WALKER_PREVIOUS_NODE => vm.dom_tree_walker_previous_node(this),
        N_DOM_TREE_WALKER_NEXT_NODE => vm.dom_tree_walker_next_node(this),
        N_DOM_CREATE_NODE_ITERATOR => vm.dom_create_node_iterator(this, arg(0), arg(1), arg(2)),
        N_DOM_NODE_ITERATOR_ROOT => vm.dom_node_iterator_root(this),
        N_DOM_NODE_ITERATOR_REFERENCE => vm.dom_node_iterator_reference(this),
        N_DOM_NODE_ITERATOR_POINTER_BEFORE => vm.dom_node_iterator_pointer_before(this),
        N_DOM_NODE_ITERATOR_WHAT_TO_SHOW => vm.dom_node_iterator_mask(this),
        N_DOM_NODE_ITERATOR_FILTER => vm.dom_node_iterator_filter(this),
        N_DOM_NODE_ITERATOR_NEXT => vm.dom_node_iterator_next(this),
        N_DOM_NODE_ITERATOR_PREVIOUS => vm.dom_node_iterator_previous(this),
        N_DOM_NODE_ITERATOR_DETACH => vm.dom_node_iterator_detach(this),
        N_DOM_DOCTYPE => vm.dom_doctype(this),
        N_DOM_GET_BY_ID => vm.dom_get_element_by_id(this, arg(0)),
        N_DOM_GET_BY_ID_IN => vm.dom_get_element_by_id_in(this, arg(0)),
        N_DOM_QUERY_SELECTOR => vm.dom_query_selector(this, arg(0)),
        N_DOM_QUERY_SELECTOR_ALL => vm.dom_query_selector_all(this, arg(0)),
        N_DOM_MATCHES => vm.dom_matches(this, arg(0)),
        N_DOM_CLOSEST => vm.dom_closest(this, arg(0)),
        N_DOM_GET_BY_TAG_NAME => vm.dom_get_elements_by_tag_name(this, arg(0)),
        N_DOM_GET_BY_TAG_NAME_NS => vm.dom_get_elements_by_tag_name_ns(this, arg(0), arg(1)),
        N_DOM_GET_BY_CLASS_NAME => vm.dom_get_elements_by_class_name(this, arg(0)),
        N_DOM_GET_BY_NAME => vm.dom_get_elements_by_name(this, arg(0)),
        N_DOM_APPEND_CHILD => vm.dom_append_child(this, arg(0)),
        N_DOM_INSERT_BEFORE => vm.dom_insert_before(this, arg(0), arg(1), args.len()),
        N_DOM_REPLACE_CHILD => vm.dom_replace_child(this, arg(0), arg(1), args.len()),
        N_DOM_REMOVE_CHILD => vm.dom_remove_child(this, arg(0)),
        N_DOM_CLONE_NODE => vm.dom_clone_node(this, arg(0)),
        N_DOM_TEMPLATE_CONTENT => vm.dom_template_content(this),
        N_DOM_CONTAINS => vm.dom_contains(this, arg(0)),
        N_DOM_COMPARE_DOCUMENT_POSITION => vm.dom_compare_document_position(this, arg(0)),
        N_DOM_REMOVE => vm.dom_remove(this),
        N_DOM_HAS_CHILD_NODES => vm.dom_has_child_nodes(this),
        N_DOM_APPEND => vm.dom_append(this, args),
        N_DOM_PREPEND => vm.dom_prepend(this, args),
        N_DOM_REPLACE_CHILDREN => vm.dom_replace_children(this, args),
        N_DOM_SET_ATTRIBUTE => vm.dom_set_attribute_observed(this, arg(0), arg(1)),
        N_DOM_SET_ATTRIBUTE_NS => vm.dom_set_attribute_ns_observed(this, arg(0), arg(1), arg(2)),
        N_DOM_GET_ATTRIBUTE_NS => vm.dom_get_attribute_ns(this, arg(0), arg(1)),
        N_DOM_REMOVE_ATTRIBUTE_NS => vm.dom_remove_attribute_ns_observed(this, arg(0), arg(1)),
        N_DOM_HAS_ATTRIBUTE_NS => vm.dom_has_attribute_ns(this, arg(0), arg(1)),
        N_DOM_FORMS => vm.dom_document_forms(this),
        N_DOM_FORM_ELEMENTS => vm.dom_form_elements(this),
        N_DOM_FORM_LENGTH => vm.dom_form_length(this),
        N_DOM_FORM_SUBMIT => vm.dom_form_submit(this),
        N_DOM_FORM_REQUEST_SUBMIT => vm.dom_form_request_submit(this, arg(0)),
        N_DOM_FORM_RESET => vm.dom_form_reset(this),
        N_DOM_FORM_CHECK_VALIDITY => vm.dom_form_check_validity(this),
        N_DOM_FORM_REPORT_VALIDITY => vm.dom_form_report_validity(this),
        N_DOM_FORM_CONTROLS_NAMED_ITEM => vm.dom_form_controls_named_item(this, arg(0)),
        N_DOM_CONTROL_NAME => vm.dom_control_name(this),
        N_DOM_CONTROL_NAME_SET => vm.dom_set_control_name(this, arg(0)),
        N_DOM_CONTROL_DISABLED => vm.dom_control_disabled(this),
        N_DOM_CONTROL_DISABLED_SET => vm.dom_set_control_disabled(this, arg(0)),
        N_DOM_CONTROL_FORM => vm.dom_control_form(this),
        N_DOM_CONTROL_VALUE => vm.dom_control_value(this),
        N_DOM_CONTROL_VALUE_SET => vm.dom_set_control_value(this, arg(0)),
        N_DOM_INPUT_CHECKED => vm.dom_input_checked(this),
        N_DOM_INPUT_CHECKED_SET => vm.dom_set_input_checked(this, arg(0)),
        N_DOM_CONTROL_TYPE => vm.dom_control_type(this),
        N_DOM_CONTROL_TYPE_SET => vm.dom_set_control_type(this, arg(0)),
        N_DOM_SELECT_SELECTED_INDEX => vm.dom_select_selected_index(this),
        N_DOM_SELECT_SELECTED_INDEX_SET => vm.dom_set_select_selected_index(this, arg(0)),
        N_DOM_SELECT_OPTIONS => vm.dom_select_options(this),
        N_DOM_SELECT_LENGTH => vm.dom_select_length(this),
        N_DOM_SELECT_ADD => vm.dom_select_add(this, arg(0), arg(1), args.len()),
        N_DOM_SELECT_REMOVE => vm.dom_select_remove(this, arg(0), args.len()),
        N_DOM_SELECT_ITEM => vm.dom_select_item(this, arg(0)),
        N_DOM_SELECT_NAMED_ITEM => vm.dom_select_named_item(this, arg(0)),
        N_DOM_OPTION_VALUE => vm.dom_option_value(this),
        N_DOM_OPTION_VALUE_SET => vm.dom_set_option_value(this, arg(0)),
        N_DOM_OPTION_TEXT => vm.dom_option_text(this),
        N_DOM_OPTION_TEXT_SET => vm.dom_set_option_text(this, arg(0)),
        N_DOM_OPTION_SELECTED => vm.dom_option_selected(this),
        N_DOM_OPTION_SELECTED_SET => vm.dom_set_option_selected(this, arg(0)),
        N_DOM_OPTION_INDEX => vm.dom_option_index(this),
        N_FORM_DATA => vm.dom_form_data_constructor(arg(0), new_target, construct, args.len()),
        N_FORM_DATA_APPEND => vm.dom_form_data_append(this, arg(0), arg(1), arg(2), args.len()),
        N_FORM_DATA_DELETE => vm.dom_form_data_delete(this, arg(0)),
        N_FORM_DATA_GET => vm.dom_form_data_get(this, arg(0)),
        N_FORM_DATA_GET_ALL => vm.dom_form_data_get_all(this, arg(0)),
        N_FORM_DATA_HAS => vm.dom_form_data_has(this, arg(0)),
        N_FORM_DATA_SET => vm.dom_form_data_set(this, arg(0), arg(1), arg(2), args.len()),
        N_FORM_DATA_FOR_EACH => vm.dom_form_data_for_each(this, arg(0), arg(1)),
        N_FORM_DATA_ITERATOR | N_FORM_DATA_ENTRIES => vm.dom_form_data_iterator(this, "entries"),
        N_FORM_DATA_KEYS => vm.dom_form_data_iterator(this, "keys"),
        N_FORM_DATA_VALUES => vm.dom_form_data_iterator(this, "values"),
        N_DOM_CREATE_ATTRIBUTE => vm.dom_create_attribute(this, arg(0)),
        N_DOM_CREATE_ATTRIBUTE_NS => vm.dom_create_attribute_ns(this, arg(0), arg(1)),
        N_DOM_GET_ATTRIBUTE_NODE => vm.dom_get_attribute_node(this, arg(0)),
        N_DOM_GET_ATTRIBUTE_NODE_NS => vm.dom_get_attribute_node_ns(this, arg(0), arg(1)),
        N_DOM_SET_ATTRIBUTE_NODE => vm.dom_set_attribute_node(this, arg(0)),
        N_DOM_SET_ATTRIBUTE_NODE_NS => vm.dom_set_attribute_node_ns(this, arg(0)),
        N_DOM_REMOVE_ATTRIBUTE_NODE => vm.dom_remove_attribute_node(this, arg(0)),
        N_DOM_ATTR_NAME => vm.dom_attr_name(this),
        N_DOM_ATTR_LOCAL_NAME => vm.dom_attr_local_name(this),
        N_DOM_ATTR_PREFIX => vm.dom_attr_prefix(this),
        N_DOM_ATTR_NAMESPACE_URI => vm.dom_attr_namespace_uri(this),
        N_DOM_ATTR_VALUE => vm.dom_attr_value(this),
        N_DOM_ATTR_VALUE_SET => vm.dom_attr_set_value(this, arg(0)),
        N_DOM_ATTR_OWNER_ELEMENT => vm.dom_attr_owner_element(this),
        N_DOM_ATTR_SPECIFIED => vm.dom_attr_specified(this),
        N_DOM_ATTR_NODE_TYPE => vm.dom_attr_node_type(this),
        N_DOM_ATTR_NODE_NAME => vm.dom_attr_node_name(this),
        N_DOM_ATTR_NODE_VALUE => vm.dom_attr_node_value(this),
        N_DOM_ATTR_NODE_VALUE_SET => vm.dom_attr_set_node_value(this, arg(0)),
        N_DOM_ATTR_TEXT_CONTENT => vm.dom_attr_text_content(this),
        N_DOM_ATTR_TEXT_CONTENT_SET => vm.dom_attr_set_text_content(this, arg(0)),
        N_DOM_ATTR_OWNER_DOCUMENT => vm.dom_attr_owner_document(this),
        N_DOM_ATTR_NULL_PARENT => vm.dom_attr_null_parent(this),
        N_DOM_ATTR_NULL_SIBLING => vm.dom_attr_null_sibling(this),
        N_DOM_ATTR_CHILD_NODES => vm.dom_attr_child_nodes(this),
        N_DOM_ATTR_IS_CONNECTED => vm.dom_attr_not_connected(this),
        N_DOM_ATTR_CLONE_NODE => vm.dom_attr_clone_node(this, arg(0)),
        N_DOM_IS_SAME_NODE => vm.dom_is_same_node(this, arg(0)),
        N_DOM_IS_EQUAL_NODE => vm.dom_is_equal_node(this, arg(0)),
        N_DOM_LOOKUP_NAMESPACE_URI => vm.dom_lookup_namespace_uri(this, arg(0)),
        N_DOM_LOOKUP_PREFIX => vm.dom_lookup_prefix(this, arg(0)),
        N_DOM_IS_DEFAULT_NAMESPACE => vm.dom_is_default_namespace(this, arg(0)),
        N_DOM_MOVE_BEFORE => vm.dom_move_before(this, arg(0), arg(1), args.len()),
        N_DOM_CUSTOM_ELEMENT_REGISTRY => vm.dom_custom_element_registry(this),
        N_DOM_RECORD_TYPE => vm.dom_mutation_record_get(this, "type"),
        N_DOM_RECORD_TARGET => vm.dom_mutation_record_get(this, "target"),
        N_DOM_RECORD_ADDED => vm.dom_mutation_record_get(this, "addedNodes"),
        N_DOM_RECORD_REMOVED => vm.dom_mutation_record_get(this, "removedNodes"),
        N_DOM_RECORD_PREV => vm.dom_mutation_record_get(this, "previousSibling"),
        N_DOM_RECORD_NEXT => vm.dom_mutation_record_get(this, "nextSibling"),
        N_DOM_RECORD_ATTR_NAME => vm.dom_mutation_record_get(this, "attributeName"),
        N_DOM_RECORD_ATTR_NS => vm.dom_mutation_record_get(this, "attributeNamespace"),
        N_DOM_RECORD_OLD_VALUE => vm.dom_mutation_record_get(this, "oldValue"),
        N_DOM_ATTR_MAP_LENGTH => vm.dom_attribute_map_length(this),
        N_DOM_ATTR_MAP_ITEM => vm.dom_attribute_map_item(this, arg(0)),
        N_DOM_ATTR_MAP_GET_NAMED_ITEM => vm.dom_attribute_map_get_named_item(this, arg(0)),
        N_DOM_ATTR_MAP_GET_NAMED_ITEM_NS => {
            vm.dom_attribute_map_get_named_item_ns(this, arg(0), arg(1))
        }
        N_DOM_ATTR_MAP_SET_NAMED_ITEM => vm.dom_attribute_map_set_named_item(this, arg(0)),
        N_DOM_ATTR_MAP_SET_NAMED_ITEM_NS => vm.dom_attribute_map_set_named_item(this, arg(0)),
        N_DOM_ATTR_MAP_REMOVE_NAMED_ITEM => vm.dom_attribute_map_remove_named_item(this, arg(0)),
        N_DOM_ATTR_MAP_REMOVE_NAMED_ITEM_NS => {
            vm.dom_attribute_map_remove_named_item_ns(this, arg(0), arg(1))
        }
        N_DOM_GET_ATTRIBUTE => vm.dom_get_attribute(this, arg(0)),
        N_DOM_ID => vm.dom_id(this),
        N_DOM_ID_SET => vm.dom_set_id_observed(this, arg(0)),
        N_DOM_DATA => vm.dom_data(this),
        N_DOM_TEXT_CONTENT => vm.dom_text_content(this),
        N_DOM_TEXT_CONTENT_SET => vm.dom_set_text_content(this, arg(0)),
        N_DOM_NODE_TYPE => vm.dom_node_type(this),
        N_DOM_NODE_NAME => vm.dom_node_name(this),
        N_DOM_PARENT => vm.dom_parent(this),
        N_DOM_PARENT_ELEMENT => vm.dom_parent_element(this),
        N_DOM_CHILD_NODES => vm.dom_child_nodes(this),
        N_DOM_CHILDREN => vm.dom_children(this),
        N_DOM_CHILD_ELEMENT_COUNT => vm.dom_child_element_count(this),
        N_DOM_FIRST_CHILD => vm.dom_first_child(this),
        N_DOM_LAST_CHILD => vm.dom_last_child(this),
        N_DOM_NEXT_SIBLING => vm.dom_next_sibling(this),
        N_DOM_PREVIOUS_SIBLING => vm.dom_previous_sibling(this),
        N_DOM_FIRST_ELEMENT_CHILD => vm.dom_first_element_child(this),
        N_DOM_LAST_ELEMENT_CHILD => vm.dom_last_element_child(this),
        N_DOM_NEXT_ELEMENT_SIBLING => vm.dom_next_element_sibling(this),
        N_DOM_PREVIOUS_ELEMENT_SIBLING => vm.dom_previous_element_sibling(this),
        N_DOM_IS_CONNECTED => vm.dom_is_connected(this),
        N_DOM_BASE_URI => vm.dom_base_uri(this),
        N_DOM_ATTR_BASE_URI => vm.dom_attr_base_uri(this),
        N_DOM_DOCTYPE_PUBLIC_ID => vm.dom_doctype_public_id(this),
        N_DOM_DOCTYPE_SYSTEM_ID => vm.dom_doctype_system_id(this),
        N_DOM_DOCUMENT_ELEMENT => vm.dom_document_element(this),
        N_DOCUMENT_FONTS => vm.document_fonts(this),
        N_FONT_SET_READY => vm.font_set_ready(this),
        N_FONT_SET_SIZE => vm.font_set_size(this),
        N_FONT_SET_STATUS => vm.font_set_status(this),
        N_FONT_SET_HAS => vm.font_set_has(this, arg(0)),
        N_FONT_SET_FOR_EACH => vm.font_set_for_each(this, arg(0), arg(1)),
        N_FONT_SET_VALUES => vm.font_set_iter(this, "values"),
        N_FONT_SET_KEYS => vm.font_set_iter(this, "keys"),
        N_FONT_SET_ENTRIES => vm.font_set_iter(this, "entries"),
        N_FONT_SET_CHECK => vm.font_set_check(this),
        N_FONT_SET_LOAD => vm.font_set_load(this),
        N_DOM_BODY => vm.dom_body(this),
        N_DOM_SCROLLING_ELEMENT => vm.dom_scrolling_element(this),
        N_DOM_DOC_HAS_FOCUS => vm.dom_document_has_focus(this),
        N_DOM_HTML_TITLE => vm.dom_html_reflected_attr_get(this, "title"),
        N_DOM_HTML_TITLE_SET => vm.dom_html_reflected_attr_set(this, "title", arg(0)),
        N_DOM_HTML_LANG => vm.dom_html_reflected_attr_get(this, "lang"),
        N_DOM_HTML_LANG_SET => vm.dom_html_reflected_attr_set(this, "lang", arg(0)),
        N_DOM_HTML_DIR => vm.dom_html_reflected_attr_get(this, "dir"),
        N_DOM_HTML_DIR_SET => vm.dom_html_reflected_attr_set(this, "dir", arg(0)),
        N_DOM_HTML_HIDDEN => vm.dom_html_bool_attr_get(this, "hidden"),
        N_DOM_HTML_HIDDEN_SET => vm.dom_html_bool_attr_set(this, "hidden", arg(0)),
        N_DOM_HTML_ACCESS_KEY => vm.dom_html_reflected_attr_get(this, "accesskey"),
        N_DOM_HTML_ACCESS_KEY_SET => vm.dom_html_reflected_attr_set(this, "accesskey", arg(0)),
        N_DOM_HTML_NONCE => vm.dom_html_nonce_get(this),
        N_DOM_HTML_NONCE_SET => vm.dom_html_reflected_attr_set(this, "nonce", arg(0)),
        N_DOM_HREFLANG => vm.dom_html_reflected_attr_get(this, "hreflang"),
        N_DOM_HREFLANG_SET => vm.dom_html_reflected_attr_set(this, "hreflang", arg(0)),
        N_DOM_REL => vm.dom_html_reflected_attr_get(this, "rel"),
        N_DOM_REL_SET => vm.dom_html_reflected_attr_set(this, "rel", arg(0)),
        N_DOM_MEDIA => vm.dom_html_reflected_attr_get(this, "media"),
        N_DOM_MEDIA_SET => vm.dom_html_reflected_attr_set(this, "media", arg(0)),
        N_DOM_CROSS_ORIGIN => vm.dom_html_nullable_attr_get(this, "crossorigin"),
        N_DOM_CROSS_ORIGIN_SET => vm.dom_html_nullable_attr_set(this, "crossorigin", arg(0)),
        N_DOM_INTEGRITY => vm.dom_html_reflected_attr_get(this, "integrity"),
        N_DOM_INTEGRITY_SET => vm.dom_html_reflected_attr_set(this, "integrity", arg(0)),
        N_DOM_REFERRER_POLICY => vm.dom_html_reflected_attr_get(this, "referrerpolicy"),
        N_DOM_REFERRER_POLICY_SET => vm.dom_html_reflected_attr_set(this, "referrerpolicy", arg(0)),
        N_DOM_DOWNLOAD => vm.dom_html_reflected_attr_get(this, "download"),
        N_DOM_DOWNLOAD_SET => vm.dom_html_reflected_attr_set(this, "download", arg(0)),
        N_DOM_PING => vm.dom_html_reflected_attr_get(this, "ping"),
        N_DOM_PING_SET => vm.dom_html_reflected_attr_set(this, "ping", arg(0)),
        N_DOM_LINK_AS => vm.dom_html_reflected_attr_get(this, "as"),
        N_DOM_LINK_AS_SET => vm.dom_html_reflected_attr_set(this, "as", arg(0)),
        N_DOM_HEAD => vm.dom_document_head(this),
        N_DOM_DOCUMENT_CTOR => vm.dom_document_constructor(new_target, construct),
        N_DOM_URL => vm.dom_document_url(this),
        N_DOM_DOCUMENT_URI => vm.dom_document_uri(this),
        N_DOM_COMPAT_MODE => vm.dom_document_compat_mode(this),
        N_DOM_CHARACTER_SET => vm.dom_document_character_set(this),
        N_DOM_CONTENT_TYPE => vm.dom_document_content_type(this),
        N_DOM_REFERRER => vm.dom_document_referrer(this),
        N_DOM_DEFAULT_VIEW => vm.dom_document_default_view(this),
        N_DOM_DOMAIN => vm.dom_document_domain(this),
        N_DOM_DOMAIN_SET => vm.dom_document_set_domain(this, arg(0)),
        N_DOM_COOKIE => vm.dom_document_cookie(this),
        N_DOM_COOKIE_SET => vm.dom_document_set_cookie(this, arg(0)),
        N_DOM_READY_STATE => vm.dom_document_ready_state(this),
        N_DOM_INNER_HTML => vm.dom_inner_html(this),
        N_DOM_INNER_HTML_SET => vm.dom_set_inner_html(this, arg(0)),
        N_DOM_OUTER_HTML => vm.dom_outer_html(this),
        N_DOM_TAG_NAME => vm.dom_tag_name(this),
        N_DOM_LOCAL_NAME => vm.dom_local_name(this),
        N_DOM_NAMESPACE_URI => vm.dom_namespace_uri(this),
        N_DOM_PREFIX => vm.dom_prefix(this),
        N_DOM_OWNER_DOCUMENT => vm.dom_owner_document(this),
        N_DOM_CLASS_NAME => vm.dom_class_name(this),
        N_DOM_CLASS_NAME_SET => vm.dom_set_class_name_observed(this, arg(0)),
        N_DOM_ATTRIBUTES => vm.dom_attributes(this),
        N_DOM_DATASET => vm.dom_element_dataset(this),
        N_DOM_HAS_ATTRIBUTE => vm.dom_has_attribute(this, arg(0)),
        N_DOM_REMOVE_ATTRIBUTE => vm.dom_remove_attribute_observed(this, arg(0)),
        N_DOM_GET_ATTRIBUTE_NAMES => vm.dom_get_attribute_names(this),
        N_DOM_ATTACH_SHADOW => vm.dom_attach_shadow(this, arg(0), args.len()),
        N_DOM_SHADOW_ROOT => vm.dom_shadow_root(this),
        N_DOM_ASSIGNED_SLOT => vm.dom_assigned_slot(this),
        N_DOM_REFLECT_GET => vm.dom_reflect_get(callee, this),
        N_DOM_REFLECT_SET => vm.dom_reflect_set(callee, this, arg(0)),
        N_DOM_GET_ROOT_NODE => vm.dom_get_root_node(this, arg(0)),
        N_DOM_SHADOW_HOST => vm.dom_shadow_host(this),
        N_DOM_SHADOW_MODE => vm.dom_shadow_mode(this),
        N_DOM_SHADOW_SLOT_ASSIGNMENT => vm.dom_shadow_slot_assignment(this),
        N_DOM_SHADOW_DELEGATES_FOCUS => vm.dom_shadow_delegates_focus(this),
        N_DOM_SHADOW_SERIALIZABLE => vm.dom_shadow_serializable(this),
        N_DOM_SHADOW_CLONABLE => vm.dom_shadow_clonable(this),
        N_DOM_SHADOW_INNER_HTML => vm.dom_shadow_inner_html(this),
        N_DOM_SHADOW_INNER_HTML_SET => vm.dom_set_shadow_inner_html(this, arg(0)),
        N_DOM_SLOT => vm.dom_slot(this),
        N_DOM_SLOT_SET => vm.dom_set_slot(this, arg(0)),
        N_DOM_STYLE_SHEETS => vm.dom_style_sheets(this),
        N_DOM_SHEET_DISABLED => vm.dom_sheet_disabled(this),
        N_DOM_SHEET_DISABLED_SET => vm.dom_set_sheet_disabled(this, arg(0)),
        N_DOM_SHEET_OWNER => vm.dom_sheet_owner_node(this),
        N_DOM_ELEMENT_SHEET => vm.dom_element_sheet(this),
        N_DOM_SLOT_NAME => vm.dom_slot_name(this),
        N_DOM_SLOT_NAME_SET => vm.dom_set_slot_name(this, arg(0)),
        N_DOM_SLOT_ASSIGN => vm.dom_slot_assign(this, args),
        N_DOM_SLOT_ASSIGNED_NODES => vm.dom_slot_assigned(this, arg(0), false),
        N_DOM_SLOT_ASSIGNED_ELEMENTS => vm.dom_slot_assigned(this, arg(0), true),
        N_DOM_TOGGLE_ATTRIBUTE => vm.dom_toggle_attribute_observed(this, arg(0), arg(1)),
        N_DOM_NODE_VALUE => vm.dom_node_value(this),
        N_DOM_NODE_VALUE_SET => vm.dom_set_node_value(this, arg(0)),
        N_DOM_TITLE => vm.dom_title(this),
        N_DOM_TITLE_SET => vm.dom_set_title(this, arg(0)),
        N_DOM_ILLEGAL_CTOR => Err(vm.type_error("Illegal constructor")),
        N_DOM_HTML_ELEMENT_CTOR => vm.ce_html_element_constructor(new_target, construct),
        N_CE_DEFINE => vm.ce_define(this, arg(0), arg(1), arg(2), args.len()),
        N_CE_GET => vm.ce_get(this, arg(0)),
        N_CE_WHEN_DEFINED => vm.ce_when_defined(this, arg(0)),
        N_CE_UPGRADE => vm.ce_upgrade(this, arg(0)),
        N_CE_WHEN_DEFINED_EXECUTOR => {
            vm.ce_when_defined_executor(callee, arg(0), arg(1), construct)
        }
        N_DOM_FRAGMENT_CTOR => vm.dom_node_constructor(
            DomConstructor::Fragment,
            arg(0),
            new_target,
            construct,
            args.len(),
        ),
        N_DOM_TEXT_CTOR => vm.dom_node_constructor(
            DomConstructor::Text,
            arg(0),
            new_target,
            construct,
            args.len(),
        ),
        N_DOM_COMMENT_CTOR => vm.dom_node_constructor(
            DomConstructor::Comment,
            arg(0),
            new_target,
            construct,
            args.len(),
        ),
        N_DOM_PI_CTOR => vm.dom_pi_constructor(arg(0), arg(1), new_target, construct, args.len()),
        N_DOM_DATA_SET => vm.dom_set_data(this, arg(0)),
        N_DOM_DATA_LENGTH => vm.dom_data_length(this),
        N_DOM_APPEND_DATA => vm.dom_append_data(this, arg(0), args.len()),
        N_DOM_INSERT_DATA => vm.dom_insert_data(this, arg(0), arg(1), args.len()),
        N_DOM_DELETE_DATA => vm.dom_delete_data(this, arg(0), arg(1), args.len()),
        N_DOM_REPLACE_DATA => vm.dom_replace_data(this, arg(0), arg(1), arg(2), args.len()),
        N_DOM_SUBSTRING_DATA => vm.dom_substring_data(this, arg(0), arg(1), args.len()),
        N_DOM_SPLIT_TEXT => vm.dom_split_text(this, arg(0), args.len()),
        N_DOM_NORMALIZE => vm.dom_normalize(this),
        N_DOM_BEFORE => vm.dom_before(this, args),
        N_DOM_AFTER => vm.dom_after(this, args),
        N_DOM_REPLACE_WITH => vm.dom_replace_with(this, args),
        N_DOM_CLASS_LIST => vm.dom_class_list(this),
        N_DOM_CLASS_LIST_SET => vm.dom_set_class_list(this, arg(0)),
        N_DOM_TOKEN_LIST_LENGTH => vm.dom_token_list_length(this),
        N_DOM_TOKEN_LIST_VALUE => vm.dom_token_list_value(this),
        N_DOM_TOKEN_LIST_VALUE_SET => vm.dom_set_token_list_value(this, arg(0)),
        N_DOM_REL_LIST => vm.dom_rel_list(this),
        N_DOM_SIZES => vm.dom_sizes(this),
        N_DOM_SANDBOX => vm.dom_sandbox(this),
        N_DOM_HTML_FOR => vm.dom_html_for(this),
        N_DOM_BLOCKING => vm.dom_blocking(this),
        N_DOM_PART => vm.dom_part(this),
        N_DOM_PART_SET => vm.dom_set_part(this, arg(0)),
        N_DOM_DIALOG_OPEN => vm.dom_dialog_open(this),
        N_DOM_DIALOG_OPEN_SET => vm.dom_set_dialog_open(this, arg(0)),
        N_DOM_IFRAME_SRC => vm.dom_iframe_src(this),
        N_DOM_IFRAME_SRC_SET => vm.dom_set_iframe_src(this, arg(0)),
        N_DOM_IMG_ALT => vm.dom_string_attribute(this, "alt"),
        N_DOM_IMG_ALT_SET => vm.dom_set_string_attribute(this, "alt", arg(0)),
        N_DOM_IMG_SRCSET => vm.dom_string_attribute(this, "srcset"),
        N_DOM_IMG_SRCSET_SET => vm.dom_set_string_attribute(this, "srcset", arg(0)),
        N_DOM_IMG_WIDTH => vm.dom_unsigned_attribute(this, "width"),
        N_DOM_IMG_WIDTH_SET => vm.dom_set_unsigned_attribute(this, "width", arg(0)),
        N_DOM_IMG_HEIGHT => vm.dom_unsigned_attribute(this, "height"),
        N_DOM_IMG_HEIGHT_SET => vm.dom_set_unsigned_attribute(this, "height", arg(0)),
        N_DOM_CONTENT_DOCUMENT => vm.dom_content_document(this),
        N_DOM_CONTENT_WINDOW => vm.dom_content_window(this),
        N_DOM_OBJECT_DATA => vm.dom_object_data(this),
        N_DOM_OBJECT_DATA_SET => vm.dom_set_object_data(this, arg(0)),
        id if (N_EVENT_HANDLER_GET_BASE..N_EVENT_HANDLER_GET_BASE + 6).contains(&id) => {
            vm.dom_event_handler_get(this, (id - N_EVENT_HANDLER_GET_BASE) as usize)
        }
        id if (N_EVENT_HANDLER_SET_BASE..N_EVENT_HANDLER_SET_BASE + 6).contains(&id) => {
            vm.dom_event_handler_set(this, arg(0), (id - N_EVENT_HANDLER_SET_BASE) as usize)
        }
        N_DOM_TOKEN_LIST_ITEM => vm.dom_token_list_item(this, arg(0)),
        N_DOM_TOKEN_LIST_CONTAINS => vm.dom_token_list_contains(this, arg(0)),
        N_DOM_TOKEN_LIST_ADD => vm.dom_token_list_add(this, args),
        N_DOM_TOKEN_LIST_REMOVE => vm.dom_token_list_remove(this, args),
        N_DOM_TOKEN_LIST_TOGGLE => vm.dom_token_list_toggle(this, arg(0), arg(1)),
        N_DOM_TOKEN_LIST_REPLACE => vm.dom_token_list_replace(this, arg(0), arg(1)),
        N_DOM_TOKEN_LIST_SUPPORTS => vm.dom_token_list_supports(this, args),
        N_IMPORT_META_RESOLVE => vm.import_meta_resolve(callee, args),
        N_DOM_TOKEN_LIST_FOR_EACH => vm.dom_token_list_for_each(this, arg(0), arg(1)),
        N_DOM_TOKEN_LIST_ITERATOR => vm.dom_token_list_iterator(this, "values"),
        N_DOM_TOKEN_LIST_KEYS => vm.dom_token_list_iterator(this, "keys"),
        N_DOM_TOKEN_LIST_ENTRIES => vm.dom_token_list_iterator(this, "entries"),
        N_DOM_IMPLEMENTATION => vm.dom_implementation(this),
        N_DOM_HAS_FEATURE => vm.dom_has_feature(this),
        N_DOM_IMPL_CREATE_DOCTYPE => {
            vm.dom_implementation_create_document_type(this, arg(0), arg(1), arg(2), args.len())
        }
        N_DOM_IMPL_CREATE_DOCUMENT => {
            vm.dom_implementation_multi_document(this, arg(0), arg(1), arg(2), args.len())
        }
        N_DOM_IMPL_CREATE_HTML_DOCUMENT => {
            vm.dom_implementation_create_html_document(this, arg(0), args.len())
        }
        N_DOM_MUTATION_OBSERVER => {
            vm.dom_mutation_observer_constructor(arg(0), new_target, construct, args.len())
        }
        N_DOM_OBSERVE => vm.dom_observer_observe(this, arg(0), arg(1)),
        N_DOM_DISCONNECT => vm.dom_observer_disconnect(this),
        N_DOM_TAKE_RECORDS => vm.dom_observer_take_records(this),
        N_DOM_CREATE_RANGE => vm.dom_create_range(this),
        N_DOM_RANGE_CTOR => vm.dom_range_constructor(new_target, construct, "Range"),
        N_DOM_STATIC_RANGE_CTOR => vm.dom_static_range_constructor(args, new_target, construct),
        N_DOM_ABSTRACT_START_OFFSET => vm.dom_abstract_range_start_offset(this),
        N_DOM_ABSTRACT_END_OFFSET => vm.dom_abstract_range_end_offset(this),
        N_DOM_ABSTRACT_COLLAPSED => vm.dom_abstract_range_collapsed(this),
        N_DOM_NODE_RANGE_START_CONTAINER => vm.dom_node_range_start_container(this),
        N_DOM_NODE_RANGE_END_CONTAINER => vm.dom_node_range_end_container(this),
        N_DOM_RANGE_START_CONTAINER => vm.dom_range_start_container(this),
        N_DOM_RANGE_START_OFFSET => vm.dom_range_start_offset(this),
        N_DOM_RANGE_END_CONTAINER => vm.dom_range_end_container(this),
        N_DOM_RANGE_END_OFFSET => vm.dom_range_end_offset(this),
        N_DOM_RANGE_COLLAPSED => vm.dom_range_collapsed(this),
        N_DOM_RANGE_COMMON_ANCESTOR => vm.dom_range_common_ancestor(this),
        N_DOM_RANGE_SET_START => vm.dom_range_set_start(this, arg(0), arg(1)),
        N_DOM_RANGE_SET_END => vm.dom_range_set_end(this, arg(0), arg(1)),
        N_DOM_RANGE_SET_START_BEFORE => vm.dom_range_set_start_before(this, arg(0)),
        N_DOM_RANGE_SET_START_AFTER => vm.dom_range_set_start_after(this, arg(0)),
        N_DOM_RANGE_SET_END_BEFORE => vm.dom_range_set_end_before(this, arg(0)),
        N_DOM_RANGE_SET_END_AFTER => vm.dom_range_set_end_after(this, arg(0)),
        N_DOM_RANGE_COLLAPSE => vm.dom_range_collapse(this, arg(0)),
        N_DOM_RANGE_SELECT_NODE => vm.dom_range_select_node(this, arg(0)),
        N_DOM_RANGE_SELECT_NODE_CONTENTS => vm.dom_range_select_node_contents(this, arg(0)),
        N_DOM_RANGE_COMPARE_POINT => vm.dom_range_compare_point(this, arg(0), arg(1)),
        N_DOM_RANGE_COMPARE_BOUNDARY_POINTS => {
            vm.dom_range_compare_boundary_points(this, arg(0), arg(1))
        }
        N_DOM_RANGE_CLONE_CONTENTS => vm.dom_range_clone_contents(this),
        N_DOM_RANGE_DELETE_CONTENTS => vm.dom_range_delete_contents(this),
        N_DOM_RANGE_EXTRACT_CONTENTS => vm.dom_range_extract_contents(this),
        N_DOM_RANGE_CREATE_CONTEXTUAL_FRAGMENT => {
            vm.dom_range_create_contextual_fragment(this, args.first().copied())
        }
        N_DOM_RANGE_INSERT_NODE => vm.dom_range_insert_node(this, arg(0)),
        N_DOM_RANGE_SURROUND_CONTENTS => vm.dom_range_surround_contents(this, arg(0)),
        N_DOM_RANGE_TO_STRING => vm.dom_range_to_string(this),
        N_DOM_RANGE_CLONE_RANGE => vm.dom_range_clone_range(this),
        N_DOM_RANGE_DETACH => vm.dom_range_detach(this),
        N_DOM_RANGE_IS_POINT_IN_RANGE => vm.dom_range_is_point_in_range(this, arg(0), arg(1)),
        N_DOM_RANGE_INTERSECTS_NODE => vm.dom_range_intersects_node(this, arg(0)),
        N_DOM_STATIC_RANGE_START_CONTAINER => vm.dom_static_range_start_container(this),
        N_DOM_STATIC_RANGE_START_OFFSET => vm.dom_static_range_start_offset(this),
        N_DOM_STATIC_RANGE_END_CONTAINER => vm.dom_static_range_end_container(this),
        N_DOM_STATIC_RANGE_END_OFFSET => vm.dom_static_range_end_offset(this),
        N_DOM_STATIC_RANGE_COLLAPSED => vm.dom_static_range_collapsed(this),
        N_DOM_PARSER_CTOR => vm.dom_parser_constructor(new_target, construct),
        N_DOM_PARSER_PARSE => vm.dom_parser_parse_from_string(this, arg(0), arg(1), args.len()),
        N_XML_SERIALIZER_CTOR => vm.xml_serializer_constructor(new_target, construct),
        N_XML_SERIALIZER_SERIALIZE => {
            vm.xml_serializer_serialize_to_string(this, arg(0), args.len())
        }
        N_DOM_HAS_ATTRIBUTES => vm.dom_has_attributes(this),
        N_DOM_INSERT_ADJACENT_ELEMENT => vm.dom_insert_adjacent_element(this, arg(0), arg(1)),
        N_DOM_INSERT_ADJACENT_TEXT => vm.dom_insert_adjacent_text(this, arg(0), arg(1)),
        N_DOM_INSERT_ADJACENT_HTML => vm.dom_insert_adjacent_html(this, arg(0), arg(1)),
        N_DOM_COLLECTION_LENGTH => vm.dom_collection_length(this),
        N_DOM_COLLECTION_ITEM => vm.dom_collection_item(this, arg(0)),
        N_DOM_COLLECTION_NAMED_ITEM => vm.dom_collection_named_item(this, arg(0)),
        N_DOM_NODE_LIST_FOR_EACH => vm.dom_node_list_for_each(this, arg(0), arg(1)),
        N_DOM_NODE_LIST_VALUES => vm.dom_node_list_iterator(this, "values"),
        N_DOM_NODE_LIST_KEYS => vm.dom_node_list_iterator(this, "keys"),
        N_DOM_NODE_LIST_ENTRIES => vm.dom_node_list_iterator(this, "entries"),
        N_DOM_ADD_LISTENER => vm.dom_add_listener(this, arg(0), arg(1), arg(2), args.len()),
        N_DOM_REMOVE_LISTENER => vm.dom_remove_listener(this, arg(0), arg(1), arg(2), args.len()),
        N_DOM_DISPATCH_EVENT => vm.dom_dispatch_event(this, arg(0), args.len()),
        N_WINDOW_ADD_LISTENER => vm.window_add_listener(this, arg(0), arg(1), arg(2), args.len()),
        N_WINDOW_REMOVE_LISTENER => {
            vm.window_remove_listener(this, arg(0), arg(1), arg(2), args.len())
        }
        N_WINDOW_DISPATCH_EVENT => vm.window_dispatch_event(this, arg(0), args.len()),
        N_DOM_CLICK => vm.dom_click(this),
        N_DOM_FOCUS => vm.dom_focus(this),
        N_DOM_BLUR => vm.dom_blur(this),
        N_DOM_ACTIVE_ELEMENT => vm.dom_active_element(this),
        N_DOM_GET_SELECTION => vm.dom_get_selection(this),
        N_DOM_SELECTION_ANCHOR_NODE => vm.dom_selection_anchor_node(this),
        N_DOM_SELECTION_ANCHOR_OFFSET => vm.dom_selection_anchor_offset(this),
        N_DOM_SELECTION_FOCUS_NODE => vm.dom_selection_focus_node(this),
        N_DOM_SELECTION_FOCUS_OFFSET => vm.dom_selection_focus_offset(this),
        N_DOM_SELECTION_IS_COLLAPSED => vm.dom_selection_is_collapsed(this),
        N_DOM_SELECTION_RANGE_COUNT => vm.dom_selection_range_count(this),
        N_DOM_SELECTION_TYPE => vm.dom_selection_type(this),
        N_DOM_SELECTION_DIRECTION => vm.dom_selection_direction(this),
        N_DOM_SELECTION_GET_RANGE_AT => vm.dom_selection_get_range_at(this, arg(0), args.len()),
        N_DOM_SELECTION_ADD_RANGE => vm.dom_selection_add_range(this, arg(0), args.len()),
        N_DOM_SELECTION_REMOVE_RANGE => vm.dom_selection_remove_range(this, arg(0), args.len()),
        N_DOM_SELECTION_REMOVE_ALL_RANGES => vm.dom_selection_remove_all_ranges(this),
        N_DOM_SELECTION_COLLAPSE => vm.dom_selection_collapse(this, arg(0), arg(1), args.len()),
        N_DOM_SELECTION_EXTEND => vm.dom_selection_extend(this, arg(0), arg(1), args.len()),
        N_DOM_SELECTION_CONTAINS_NODE => {
            vm.dom_selection_contains_node(this, arg(0), arg(1), args.len())
        }
        N_DOM_SELECTION_SET_BASE_AND_EXTENT => vm.dom_selection_set_base_and_extent(this, args),
        N_DOM_SELECTION_MODIFY => vm.dom_selection_modify(this, arg(0), arg(1), arg(2)),
        N_DOM_SELECTION_GET_COMPOSED_RANGES => vm.dom_selection_get_composed_ranges(this),
        N_DOM_SELECTION_COLLAPSE_TO_START => vm.dom_selection_collapse_to(this, true),
        N_DOM_SELECTION_COLLAPSE_TO_END => vm.dom_selection_collapse_to(this, false),
        N_DOM_SELECTION_SELECT_ALL_CHILDREN => {
            vm.dom_selection_select_all_children(this, arg(0), args.len())
        }
        N_DOM_SELECTION_DELETE_FROM_DOCUMENT => vm.dom_selection_delete_from_document(this),
        N_DOM_SELECTION_TO_STRING => vm.dom_selection_to_string(this),
        N_DOM_EVENT => vm.dom_event_constructor(
            arg(0),
            arg(1),
            new_target,
            construct,
            false,
            false,
            args.len(),
        ),
        N_DOM_MESSAGE_EVENT => {
            vm.message_event_constructor(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_DOM_MESSAGE_DATA => vm.dom_event_detail_value(this),
        N_DOM_CUSTOM_EVENT => vm.dom_event_constructor(
            arg(0),
            arg(1),
            new_target,
            construct,
            true,
            false,
            args.len(),
        ),
        N_DOM_CREATE_EVENT => vm.dom_document_create_event(this, arg(0), args.len()),
        N_EVENT_INIT_EVENT => vm.dom_event_init_event(this, arg(0), arg(1), arg(2), args.len()),
        N_EVENT_INIT_CUSTOM_EVENT => {
            vm.dom_event_init_custom_event(this, arg(0), arg(1), arg(2), arg(3), args.len())
        }
        N_EVENT_SRC_ELEMENT => vm.dom_event_target(this, false),
        N_EVENT_TARGET_CTOR => vm.dom_event_target_constructor(new_target, construct),
        N_EVENT_TARGET_ADD_LISTENER => {
            vm.dom_event_target_add_listener(this, arg(0), arg(1), arg(2), args.len())
        }
        N_EVENT_TARGET_REMOVE_LISTENER => {
            vm.dom_event_target_remove_listener(this, arg(0), arg(1), arg(2), args.len())
        }
        N_EVENT_TARGET_DISPATCH_EVENT => {
            vm.dom_event_target_dispatch_event(this, arg(0), args.len())
        }
        N_EVENT_PREVENT_DEFAULT => vm.dom_event_prevent_default(this),
        N_EVENT_STOP_PROPAGATION => vm.dom_event_stop_propagation(this),
        N_EVENT_STOP_IMMEDIATE => vm.dom_event_stop_immediate(this),
        N_EVENT_COMPOSED_PATH => vm.dom_event_composed_path(this),
        N_EVENT_TYPE => vm.dom_event_type(this),
        N_EVENT_TARGET => vm.dom_event_target(this, false),
        N_EVENT_CURRENT_TARGET => vm.dom_event_target(this, true),
        N_EVENT_PHASE => vm.dom_event_phase_value(this),
        N_EVENT_BUBBLES => vm.dom_event_bubbles(this),
        N_EVENT_COMPOSED => vm.dom_event_composed(this),
        N_EVENT_CANCELABLE => vm.dom_event_cancelable(this),
        N_EVENT_DEFAULT_PREVENTED => vm.dom_event_default_prevented(this),
        N_EVENT_IS_TRUSTED => vm.dom_event_is_trusted(this),
        N_EVENT_TIME_STAMP => vm.dom_event_time_stamp(this),
        N_EVENT_DETAIL => vm.dom_event_detail_value(this),
        N_EVENT_CANCEL_BUBBLE => vm.dom_event_cancel_bubble(this),
        N_EVENT_CANCEL_BUBBLE_SET => vm.dom_event_set_cancel_bubble(this, arg(0)),
        N_EVENT_RETURN_VALUE => vm.dom_event_return_value(this),
        N_EVENT_RETURN_VALUE_SET => vm.dom_event_set_return_value(this, arg(0)),
        N_UI_EVENT => {
            vm.dom_ui_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_MOUSE_EVENT => {
            vm.dom_mouse_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_KEYBOARD_EVENT => {
            vm.dom_keyboard_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_FOCUS_EVENT => {
            vm.dom_focus_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_WHEEL_EVENT => {
            vm.dom_wheel_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_COMPOSITION_EVENT => {
            vm.dom_composition_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_INPUT_EVENT => {
            vm.dom_input_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_ERROR_EVENT => {
            vm.dom_error_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_TOUCH_EVENT => {
            vm.dom_touch_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_TRANSITION_EVENT => {
            vm.dom_transition_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_ANIMATION_EVENT => {
            vm.dom_animation_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_ANIM_EVENT_NAME => vm.dom_anim_animation_name(this),
        N_ANIM_EVENT_ELAPSED => vm.dom_anim_elapsed_time(this),
        N_ANIM_EVENT_PSEUDO => vm.dom_anim_pseudo_element(this),
        N_DOM_CREATE_PROCESSING_INSTRUCTION => {
            vm.dom_create_processing_instruction(this, arg(0), arg(1), args.len())
        }
        N_DOM_CREATE_CDATA_SECTION => vm.dom_create_cdata_section(this, arg(0)),
        N_DOM_WHOLE_TEXT => vm.dom_whole_text(this),
        N_DOM_PI_TARGET => vm.dom_pi_target(this),
        N_DOM_SET_HTML_UNSAFE => vm.dom_set_html_unsafe(this, arg(0), args.len()),
        N_DOM_PARSE_HTML_UNSAFE => vm.dom_parse_html_unsafe(arg(0), args.len()),
        N_DOM_HYPERLINK_HREF | N_DOM_ANCHOR_TO_STRING => vm.dom_hyperlink_href(this),
        N_DOM_HYPERLINK_HREF_SET => vm.dom_set_hyperlink_href(this, arg(0)),
        N_DOM_ANCHOR_ORIGIN => vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Origin),
        N_DOM_ANCHOR_PROTOCOL => {
            vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Protocol)
        }
        N_DOM_ANCHOR_PROTOCOL_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Protocol, arg(0))
        }
        N_DOM_ANCHOR_USERNAME => {
            vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Username)
        }
        N_DOM_ANCHOR_USERNAME_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Username, arg(0))
        }
        N_DOM_ANCHOR_PASSWORD => {
            vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Password)
        }
        N_DOM_ANCHOR_PASSWORD_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Password, arg(0))
        }
        N_DOM_ANCHOR_HOST => vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Host),
        N_DOM_ANCHOR_HOST_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Host, arg(0))
        }
        N_DOM_ANCHOR_HOSTNAME => {
            vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Hostname)
        }
        N_DOM_ANCHOR_HOSTNAME_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Hostname, arg(0))
        }
        N_DOM_ANCHOR_PORT => vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Port),
        N_DOM_ANCHOR_PORT_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Port, arg(0))
        }
        N_DOM_ANCHOR_PATHNAME => {
            vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Pathname)
        }
        N_DOM_ANCHOR_PATHNAME_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Pathname, arg(0))
        }
        N_DOM_ANCHOR_SEARCH => vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Search),
        N_DOM_ANCHOR_SEARCH_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Search, arg(0))
        }
        N_DOM_ANCHOR_HASH => vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Hash),
        N_DOM_ANCHOR_HASH_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Hash, arg(0))
        }
        N_WINDOW_EVENT_GET => vm.window_event_get(this),
        N_WINDOW_EVENT_SET => vm.window_event_set(this, arg(0)),
        N_FILE_READER_CTOR => vm.dom_file_reader_constructor(new_target, construct),
        N_UI_VIEW => vm.dom_ui_view_value(this),
        N_UI_DETAIL => vm.dom_ui_detail_value(this),
        N_FOCUS_RELATED => vm.dom_focus_related_value(this),
        N_MOUSE_SCREEN_X => vm.dom_mouse_screen_x(this),
        N_MOUSE_SCREEN_Y => vm.dom_mouse_screen_y(this),
        N_MOUSE_CLIENT_X => vm.dom_mouse_client_x(this),
        N_MOUSE_CLIENT_Y => vm.dom_mouse_client_y(this),
        N_MOUSE_BUTTON => vm.dom_mouse_button(this),
        N_MOUSE_BUTTONS => vm.dom_mouse_buttons(this),
        N_MOUSE_RELATED => vm.dom_mouse_related(this),
        N_MOD_CTRL => vm.dom_mod_ctrl(this),
        N_MOD_SHIFT => vm.dom_mod_shift(this),
        N_MOD_ALT => vm.dom_mod_alt(this),
        N_MOD_META => vm.dom_mod_meta(this),
        N_MOD_GET_STATE => vm.dom_mod_get_state(this, arg(0), args.len()),
        N_KEY_KEY => vm.dom_key_key(this),
        N_KEY_CODE => vm.dom_key_code_name(this),
        N_KEY_LOCATION => vm.dom_key_location(this),
        N_KEY_REPEAT => vm.dom_key_repeat(this),
        N_KEY_COMPOSING => vm.dom_key_composing(this),
        N_KEY_KEYCODE => vm.dom_key_keycode(this),
        N_KEY_CHARCODE => vm.dom_key_charcode(this),
        N_KEY_WHICH => vm.dom_key_which(this),
        N_WHEEL_DELTAX => vm.dom_wheel_delta_x(this),
        N_WHEEL_DELTAY => vm.dom_wheel_delta_y(this),
        N_WHEEL_DELTAZ => vm.dom_wheel_delta_z(this),
        N_WHEEL_DELTAMODE => vm.dom_wheel_delta_mode(this),
        N_COMP_DATA => vm.dom_comp_data(this),
        N_INPUT_DATA => vm.dom_input_data(this),
        N_INPUT_ISCOMPOSING => vm.dom_input_composing(this),
        N_INPUT_TYPE => vm.dom_input_type(this),
        N_ERR_MESSAGE => vm.dom_err_message(this),
        N_ERR_FILENAME => vm.dom_err_filename(this),
        N_ERR_LINENO => vm.dom_err_lineno(this),
        N_ERR_COLNO => vm.dom_err_colno(this),
        N_ERR_ERROR => vm.dom_err_error(this),
        N_TRANS_EVENT_PROPERTY_NAME => vm.dom_trans_property_name(this),
        N_TRANS_EVENT_ELAPSED_TIME => vm.dom_trans_elapsed_time(this),
        N_TRANS_EVENT_PSEUDO_ELEMENT => vm.dom_trans_pseudo_element(this),
        N_INIT_UI => vm.dom_ui_init_event(this, arg(0), arg(1), arg(2), arg(3), arg(4), args.len()),
        N_INIT_MOUSE => vm.dom_mouse_init_event(
            this,
            arg(0),
            arg(1),
            arg(2),
            arg(3),
            arg(4),
            arg(5),
            arg(6),
            arg(7),
            arg(8),
            arg(9),
            arg(10),
            arg(11),
            arg(12),
            arg(13),
            arg(14),
            args.len(),
        ),
        N_INIT_KEYBOARD => vm.dom_keyboard_init_event(
            this,
            arg(0),
            arg(1),
            arg(2),
            arg(3),
            arg(4),
            arg(5),
            arg(6),
            arg(7),
            arg(8),
            args.len(),
        ),
        N_INIT_FOCUS => vm.dom_focus_init_event(
            this,
            arg(0),
            arg(1),
            arg(2),
            arg(3),
            arg(4),
            arg(5),
            args.len(),
        ),
        N_INIT_COMPOSITION => {
            vm.dom_composition_init_event(this, arg(0), arg(1), arg(2), arg(3), arg(4), args.len())
        }
        N_INIT_TEXT_EVENT => {
            vm.dom_text_init_event(this, arg(0), arg(1), arg(2), arg(3), arg(4), args.len())
        }
        N_ABORT_CONTROLLER_CTOR => vm.abort_controller_constructor(callee, new_target, construct),
        N_ABORT_CONTROLLER_SIGNAL => vm.abort_controller_signal(this),
        N_ABORT_CONTROLLER_ABORT => vm.abort_controller_abort(this, arg(0), args.len()),
        N_ABORT_SIGNAL_ILLEGAL_CTOR => Err(vm.type_error("Illegal constructor")),
        N_ABORT_SIGNAL_ABORTED => vm.abort_signal_aborted(this),
        N_ABORT_SIGNAL_REASON => vm.abort_signal_reason(this),
        N_ABORT_SIGNAL_THROW_IF_ABORTED => vm.abort_signal_throw_if_aborted(this),
        N_ABORT_SIGNAL_ONABORT => vm.abort_signal_onabort(this),
        N_ABORT_SIGNAL_ONABORT_SET => vm.abort_signal_set_onabort(this, arg(0)),
        N_ABORT_SIGNAL_ABORT_STATIC => vm.abort_signal_abort_static(callee, arg(0), args.len()),
        N_ABORT_SIGNAL_ANY => vm.abort_signal_any(callee, arg(0)),
        N_ABORT_SIGNAL_TIMEOUT => vm.abort_signal_timeout(callee, arg(0), args.len()),
        N_ABORT_TIMEOUT_FIRE => vm.abort_timeout_fire(callee),
        N_ABORT_SIGNAL_OPTION_FIRED => vm.abort_signal_option_fired(callee),
        N_DOM_EXCEPTION => {
            vm.dom_exception_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_DOM_EXCEPTION_NAME => vm.dom_exception_name(this),
        N_DOM_EXCEPTION_MESSAGE => vm.dom_exception_message(this),
        N_DOM_EXCEPTION_CODE => vm.dom_exception_code(this),
        N_ABORT_ADD_LISTENER => vm.abort_add_listener(this, arg(0), arg(1), arg(2), args.len()),
        N_ABORT_REMOVE_LISTENER => {
            vm.abort_remove_listener(this, arg(0), arg(1), arg(2), args.len())
        }
        N_ABORT_DISPATCH_EVENT => vm.abort_dispatch_event(this, arg(0), args.len()),
        N_SET_TIMEOUT => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.timer_schedule(
                arg(0),
                arg(1),
                args.get(2..).unwrap_or(&[]),
                false,
                args.len(),
            )
        }
        N_CLEAR_TIMEOUT => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.timer_clear(arg(0), args.len())
        }
        N_SET_INTERVAL => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.timer_schedule(
                arg(0),
                arg(1),
                args.get(2..).unwrap_or(&[]),
                true,
                args.len(),
            )
        }
        N_CLEAR_INTERVAL => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.timer_clear(arg(0), args.len())
        }
        N_REQUEST_IDLE_CALLBACK => vm.idle_request(arg(0), arg(1), args.len()),
        N_CANCEL_IDLE_CALLBACK => vm.idle_cancel(arg(0), args.len()),
        N_IDLE_DEADLINE_DID_TIMEOUT => vm.idle_deadline_did_timeout(this),
        N_IDLE_DEADLINE_TIME_REMAINING => vm.idle_deadline_time_remaining(this),
        N_BOUND => bound_call(vm, callee, args, new_target, construct),
        crate::exec::N_POINTER_GET_COALESCED => vm.dom_pointer_event_list(this, false),
        crate::exec::N_POINTER_GET_PREDICTED => vm.dom_pointer_event_list(this, true),
        id if is_buffer_native(id) => {
            vm.buffer_native(id, callee, this, args, new_target, construct)
        }
        _ => Err(host(format!("unknown native {id}"))),
    }
}

pub(crate) fn apply_new_target<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(new_target)? {
        return Ok(obj);
    }
    let proto = vm.get_str(new_target, "prototype")?;
    if vm.is_object(proto)? {
        vm.set_prototype(obj, proto, true)?;
    } else if let Some(realm_proto) = vm.ctor_realm_proto(obj, new_target)? {
        // GetPrototypeFromConstructor step 3: a missing or non-object
        // constructor prototype resolves the intrinsic in the constructor's
        // own realm rather than the running one (ECMA-262 §10.1.10).
        vm.set_prototype(obj, Val::from_cell(realm_proto), true)?;
    }
    Ok(obj)
}
