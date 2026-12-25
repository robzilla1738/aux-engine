use super::*;

/// Whether `id` belongs to the CSSOM native range.
pub(crate) fn owns(id: u32) -> bool {
    (N_CSSOM_BASE..=N_CSSOM_END).contains(&id)
}

/// Installs CSSOM constructors, prototypes, `CSS.supports` / `CSS.escape`,
/// `matchMedia`, `adoptedStyleSheets`, and `HTMLElement.prototype.innerText`.
#[allow(clippy::too_many_lines)]
pub(crate) fn install_globals<'gc>(
    scope: &mut GcScope<'gc>,
    env: &CssomInstall<'gc>,
) -> Result<(), GcError> {
    let fp = env.function_proto;
    let op = env.object_proto;

    // HTMLElement.prototype.innerText (WHATWG HTML §3.2.7).
    def_rw_accessor(
        scope,
        env.html_element_proto,
        "innerText",
        N_HTML_ELEMENT_INNER_TEXT,
        Some(N_HTML_ELEMENT_INNER_TEXT_SET),
        fp,
    )?;

    // Internal task callback for dynamically connected `<link rel="stylesheet">`
    // `load` / `error` event delivery (WHATWG HTML §4.2.4.11).
    let link_load_fn = make_fn(scope, "linkLoadTask", 1, N_DOM_LINK_LOAD_TASK, fp, false)?;
    def_gc(
        scope,
        env.cache,
        KEY_LINK_LOAD_TASK_FN,
        link_load_fn,
        false,
        false,
        false,
    )?;

    // window.CSS namespace (CSSOM §8.1 & CSS Conditional 3 §7).
    let css_ns = new_proto(scope, op)?;
    def_method(scope, css_ns, "supports", 1, N_CSS_SUPPORTS, fp)?;
    def_method(scope, css_ns, "escape", 1, N_CSS_ESCAPE, fp)?;
    def_gc(scope, env.global, "CSS", css_ns, true, false, true)?;

    // window.matchMedia & MediaQueryList (CSSOM View §4.2).
    def_method(scope, env.global, "matchMedia", 1, N_WINDOW_MATCH_MEDIA, fp)?;
    let mql_proto = new_proto(scope, env.event_target_proto)?;
    def_rw_accessor(scope, mql_proto, "media", N_MQL_MEDIA, None, fp)?;
    def_rw_accessor(scope, mql_proto, "matches", N_MQL_MATCHES, None, fp)?;
    def_method(scope, mql_proto, "addListener", 1, N_MQL_ADD_LISTENER, fp)?;
    def_method(
        scope,
        mql_proto,
        "removeListener",
        1,
        N_MQL_REMOVE_LISTENER,
        fp,
    )?;
    let mql_ctor = make_illegal_interface(
        scope,
        "MediaQueryList",
        mql_proto,
        fp,
        Some(env.event_target_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "MediaQueryList",
        mql_ctor,
        true,
        false,
        true,
    )?;
    def_gc(scope, env.cache, PROTO_MQL, mql_proto, true, false, true)?;

    // MediaList (CSSOM §6.1).
    let media_list_proto = new_proto(scope, op)?;
    def_rw_accessor(
        scope,
        media_list_proto,
        "mediaText",
        N_MEDIA_LIST_MEDIA_TEXT,
        Some(N_MEDIA_LIST_MEDIA_TEXT_SET),
        fp,
    )?;
    def_rw_accessor(
        scope,
        media_list_proto,
        "length",
        N_MEDIA_LIST_LENGTH,
        None,
        fp,
    )?;
    def_method(scope, media_list_proto, "item", 1, N_MEDIA_LIST_ITEM, fp)?;
    def_method(
        scope,
        media_list_proto,
        "appendMedium",
        1,
        N_MEDIA_LIST_APPEND,
        fp,
    )?;
    def_method(
        scope,
        media_list_proto,
        "deleteMedium",
        1,
        N_MEDIA_LIST_DELETE,
        fp,
    )?;
    def_method(
        scope,
        media_list_proto,
        "toString",
        0,
        N_MEDIA_LIST_MEDIA_TEXT,
        fp,
    )?;
    let media_list_ctor = make_illegal_interface(scope, "MediaList", media_list_proto, fp, None)?;
    def_gc(
        scope,
        env.global,
        "MediaList",
        media_list_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_MEDIA_LIST,
        media_list_proto,
        true,
        false,
        true,
    )?;

    // StyleSheet & CSSStyleSheet additions (CSSOM §6.2.1–§6.2.2).
    def_rw_accessor(
        scope,
        env.style_sheet_base_proto,
        "type",
        N_SHEET_TYPE,
        None,
        fp,
    )?;
    def_rw_accessor(
        scope,
        env.style_sheet_base_proto,
        "href",
        N_SHEET_HREF,
        None,
        fp,
    )?;
    def_rw_accessor(
        scope,
        env.style_sheet_base_proto,
        "title",
        N_SHEET_TITLE,
        None,
        fp,
    )?;
    def_rw_accessor(
        scope,
        env.style_sheet_base_proto,
        "media",
        N_SHEET_MEDIA,
        Some(N_SHEET_MEDIA_SET),
        fp,
    )?;
    def_rw_accessor(
        scope,
        env.style_sheet_proto,
        "cssRules",
        N_SHEET_CSS_RULES,
        None,
        fp,
    )?;
    def_rw_accessor(
        scope,
        env.style_sheet_proto,
        "rules",
        N_SHEET_CSS_RULES,
        None,
        fp,
    )?;
    def_method(
        scope,
        env.style_sheet_proto,
        "insertRule",
        1,
        N_SHEET_INSERT_RULE,
        fp,
    )?;
    def_method(
        scope,
        env.style_sheet_proto,
        "deleteRule",
        1,
        N_SHEET_DELETE_RULE,
        fp,
    )?;
    def_method(
        scope,
        env.style_sheet_proto,
        "removeRule",
        0,
        N_SHEET_REMOVE_RULE,
        fp,
    )?;
    def_method(
        scope,
        env.style_sheet_proto,
        "addRule",
        0,
        N_SHEET_ADD_RULE,
        fp,
    )?;
    def_method(
        scope,
        env.style_sheet_proto,
        "replaceSync",
        1,
        N_SHEET_REPLACE_SYNC,
        fp,
    )?;
    def_method(
        scope,
        env.style_sheet_proto,
        "replace",
        1,
        N_SHEET_REPLACE,
        fp,
    )?;

    // Document & ShadowRoot adoptedStyleSheets (CSSOM §6.2.3).
    def_rw_accessor(
        scope,
        env.document_proto,
        "adoptedStyleSheets",
        N_ADOPTED_STYLE_SHEETS,
        Some(N_ADOPTED_STYLE_SHEETS_SET),
        fp,
    )?;
    def_rw_accessor(
        scope,
        env.shadow_root_proto,
        "adoptedStyleSheets",
        N_ADOPTED_STYLE_SHEETS,
        Some(N_ADOPTED_STYLE_SHEETS_SET),
        fp,
    )?;
    let adopted_roots = scope.alloc(JsCell::blank(crate::cell::KIND_ARRAY))?;
    def_gc(
        scope,
        env.cache,
        ADOPTED_ROOTS_KEY,
        adopted_roots,
        true,
        false,
        true,
    )?;

    // CSSRuleList (CSSOM §6.3).
    let rule_list_proto = new_proto(scope, op)?;
    def_rw_accessor(
        scope,
        rule_list_proto,
        "length",
        N_RULE_LIST_LENGTH,
        None,
        fp,
    )?;
    def_method(scope, rule_list_proto, "item", 1, N_RULE_LIST_ITEM, fp)?;
    let iter_fn = make_fn(scope, "[Symbol.iterator]", 0, N_RULE_LIST_ITER, fp, false)?;
    def_gc_key(
        scope,
        rule_list_proto,
        Key::Sym(SYM_ITERATOR),
        iter_fn,
        true,
        false,
        true,
    )?;
    let rule_list_ctor = make_illegal_interface(scope, "CSSRuleList", rule_list_proto, fp, None)?;
    def_gc(
        scope,
        env.global,
        "CSSRuleList",
        rule_list_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_RULE_LIST,
        rule_list_proto,
        true,
        false,
        true,
    )?;

    // CSSRule (CSSOM §6.4.1).
    let rule_proto = new_proto(scope, op)?;
    def_rw_accessor(scope, rule_proto, "type", N_RULE_TYPE, None, fp)?;
    def_rw_accessor(
        scope,
        rule_proto,
        "cssText",
        N_RULE_CSS_TEXT,
        Some(N_RULE_CSS_TEXT_SET),
        fp,
    )?;
    def_rw_accessor(
        scope,
        rule_proto,
        "parentRule",
        N_RULE_PARENT_RULE,
        None,
        fp,
    )?;
    def_rw_accessor(
        scope,
        rule_proto,
        "parentStyleSheet",
        N_RULE_PARENT_STYLE_SHEET,
        None,
        fp,
    )?;
    let rule_ctor = make_illegal_interface(scope, "CSSRule", rule_proto, fp, None)?;
    for (const_name, num) in [
        ("STYLE_RULE", RULE_STYLE),
        ("CHARSET_RULE", RULE_CHARSET),
        ("IMPORT_RULE", RULE_IMPORT),
        ("MEDIA_RULE", RULE_MEDIA),
        ("FONT_FACE_RULE", RULE_FONT_FACE),
        ("PAGE_RULE", RULE_PAGE),
        ("KEYFRAMES_RULE", RULE_KEYFRAMES),
        ("KEYFRAME_RULE", RULE_KEYFRAME),
        ("MARGIN_RULE", RULE_MARGIN),
        ("NAMESPACE_RULE", RULE_NAMESPACE),
        ("COUNTER_STYLE_RULE", RULE_COUNTER_STYLE),
        ("SUPPORTS_RULE", RULE_SUPPORTS),
        ("FONT_FEATURE_VALUES_RULE", RULE_FONT_FEATURE_VALUES),
    ] {
        let bits = value::float_bits(f64::from(num));
        def_num(scope, rule_ctor, const_name, bits, false, true, false)?;
        def_num(scope, rule_proto, const_name, bits, false, true, false)?;
    }
    def_gc(scope, env.global, "CSSRule", rule_ctor, true, false, true)?;
    def_gc(scope, env.cache, PROTO_RULE, rule_proto, true, false, true)?;

    // CSSGroupingRule (CSSOM §6.4.2).
    let grouping_proto = new_proto(scope, rule_proto)?;
    def_rw_accessor(
        scope,
        grouping_proto,
        "cssRules",
        N_GROUPING_CSS_RULES,
        None,
        fp,
    )?;
    def_method(
        scope,
        grouping_proto,
        "insertRule",
        1,
        N_GROUPING_INSERT_RULE,
        fp,
    )?;
    def_method(
        scope,
        grouping_proto,
        "deleteRule",
        1,
        N_GROUPING_DELETE_RULE,
        fp,
    )?;
    let grouping_ctor = make_illegal_interface(
        scope,
        "CSSGroupingRule",
        grouping_proto,
        fp,
        Some(rule_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSGroupingRule",
        grouping_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_GROUPING,
        grouping_proto,
        true,
        false,
        true,
    )?;

    // CSSConditionRule (CSS Conditional 3 §6.1).
    let condition_proto = new_proto(scope, grouping_proto)?;
    def_rw_accessor(
        scope,
        condition_proto,
        "conditionText",
        N_CONDITION_TEXT,
        None,
        fp,
    )?;
    let condition_ctor = make_illegal_interface(
        scope,
        "CSSConditionRule",
        condition_proto,
        fp,
        Some(grouping_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSConditionRule",
        condition_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_CONDITION,
        condition_proto,
        true,
        false,
        true,
    )?;

    // CSSMediaRule (CSS Conditional 3 §6.2).
    let media_rule_proto = new_proto(scope, condition_proto)?;
    def_rw_accessor(
        scope,
        media_rule_proto,
        "media",
        N_MEDIA_RULE_MEDIA,
        Some(N_MEDIA_RULE_MEDIA_SET),
        fp,
    )?;
    let media_rule_ctor = make_illegal_interface(
        scope,
        "CSSMediaRule",
        media_rule_proto,
        fp,
        Some(condition_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSMediaRule",
        media_rule_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_MEDIA_RULE,
        media_rule_proto,
        true,
        false,
        true,
    )?;

    // CSSSupportsRule (CSS Conditional 3 §6.3).
    let supports_rule_proto = new_proto(scope, condition_proto)?;
    let supports_rule_ctor = make_illegal_interface(
        scope,
        "CSSSupportsRule",
        supports_rule_proto,
        fp,
        Some(condition_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSSupportsRule",
        supports_rule_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_SUPPORTS_RULE,
        supports_rule_proto,
        true,
        false,
        true,
    )?;

    // CSSContainerRule (CSS Containment 3 §4.5).
    let container_rule_proto = new_proto(scope, condition_proto)?;
    let container_rule_ctor = make_illegal_interface(
        scope,
        "CSSContainerRule",
        container_rule_proto,
        fp,
        Some(condition_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSContainerRule",
        container_rule_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_CONTAINER_RULE,
        container_rule_proto,
        true,
        false,
        true,
    )?;

    // CSSLayerBlockRule & CSSLayerStatementRule (CSS Cascade 5 §6.4.5).
    let layer_block_proto = new_proto(scope, grouping_proto)?;
    def_rw_accessor(
        scope,
        layer_block_proto,
        "name",
        N_LAYER_BLOCK_NAME,
        None,
        fp,
    )?;
    let layer_block_ctor = make_illegal_interface(
        scope,
        "CSSLayerBlockRule",
        layer_block_proto,
        fp,
        Some(grouping_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSLayerBlockRule",
        layer_block_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_LAYER_BLOCK_RULE,
        layer_block_proto,
        true,
        false,
        true,
    )?;

    let layer_stmt_proto = new_proto(scope, rule_proto)?;
    def_rw_accessor(
        scope,
        layer_stmt_proto,
        "nameList",
        N_LAYER_STATEMENT_NAME_LIST,
        None,
        fp,
    )?;
    let layer_stmt_ctor = make_illegal_interface(
        scope,
        "CSSLayerStatementRule",
        layer_stmt_proto,
        fp,
        Some(rule_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSLayerStatementRule",
        layer_stmt_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_LAYER_STMT_RULE,
        layer_stmt_proto,
        true,
        false,
        true,
    )?;

    // CSSScopeRule (CSS Cascade 6 §3.5.7).
    let scope_rule_proto = new_proto(scope, grouping_proto)?;
    def_rw_accessor(scope, scope_rule_proto, "start", N_SCOPE_START, None, fp)?;
    def_rw_accessor(scope, scope_rule_proto, "end", N_SCOPE_END, None, fp)?;
    let scope_rule_ctor = make_illegal_interface(
        scope,
        "CSSScopeRule",
        scope_rule_proto,
        fp,
        Some(grouping_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSScopeRule",
        scope_rule_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_SCOPE_RULE,
        scope_rule_proto,
        true,
        false,
        true,
    )?;

    // CSSStartingStyleRule (CSS Transitions 2 §3.3.2).
    let starting_style_proto = new_proto(scope, grouping_proto)?;
    let starting_style_ctor = make_illegal_interface(
        scope,
        "CSSStartingStyleRule",
        starting_style_proto,
        fp,
        Some(grouping_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSStartingStyleRule",
        starting_style_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_STARTING_STYLE_RULE,
        starting_style_proto,
        true,
        false,
        true,
    )?;

    // CSSPropertyRule (CSS Properties and Values API 1 §6).
    let property_rule_proto = new_proto(scope, rule_proto)?;
    def_rw_accessor(
        scope,
        property_rule_proto,
        "name",
        N_PROPERTY_NAME,
        None,
        fp,
    )?;
    def_rw_accessor(
        scope,
        property_rule_proto,
        "syntax",
        N_PROPERTY_SYNTAX,
        None,
        fp,
    )?;
    def_rw_accessor(
        scope,
        property_rule_proto,
        "inherits",
        N_PROPERTY_INHERITS,
        None,
        fp,
    )?;
    def_rw_accessor(
        scope,
        property_rule_proto,
        "initialValue",
        N_PROPERTY_INITIAL_VALUE,
        None,
        fp,
    )?;
    let property_rule_ctor = make_illegal_interface(
        scope,
        "CSSPropertyRule",
        property_rule_proto,
        fp,
        Some(rule_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSPropertyRule",
        property_rule_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_PROPERTY_RULE,
        property_rule_proto,
        true,
        false,
        true,
    )?;

    // CSSFontFaceRule, CSSNamespaceRule, CSSImportRule, CSSKeyframesRule, CSSCounterStyleRule.
    let font_face_proto = new_proto(scope, rule_proto)?;
    def_rw_accessor(
        scope,
        font_face_proto,
        "style",
        N_RULE_STYLE,
        Some(N_RULE_STYLE_SET),
        fp,
    )?;
    let font_face_ctor = make_illegal_interface(
        scope,
        "CSSFontFaceRule",
        font_face_proto,
        fp,
        Some(rule_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSFontFaceRule",
        font_face_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_FONT_FACE_RULE,
        font_face_proto,
        true,
        false,
        true,
    )?;

    let namespace_proto = new_proto(scope, rule_proto)?;
    def_rw_accessor(
        scope,
        namespace_proto,
        "namespaceURI",
        N_NAMESPACE_URI,
        None,
        fp,
    )?;
    def_rw_accessor(
        scope,
        namespace_proto,
        "prefix",
        N_NAMESPACE_PREFIX,
        None,
        fp,
    )?;
    let namespace_ctor = make_illegal_interface(
        scope,
        "CSSNamespaceRule",
        namespace_proto,
        fp,
        Some(rule_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSNamespaceRule",
        namespace_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_NAMESPACE_RULE,
        namespace_proto,
        true,
        false,
        true,
    )?;

    for (global_name, cache_key) in [
        ("CSSImportRule", PROTO_IMPORT_RULE),
        ("CSSKeyframesRule", PROTO_KEYFRAMES_RULE),
        ("CSSCounterStyleRule", PROTO_COUNTER_STYLE_RULE),
        ("CSSFontFeatureValuesRule", PROTO_FONT_FEATURE_VALUES_RULE),
        ("CSSFontPaletteValuesRule", PROTO_FONT_PALETTE_VALUES_RULE),
    ] {
        let proto = new_proto(scope, rule_proto)?;
        let ctor = make_illegal_interface(scope, global_name, proto, fp, Some(rule_ctor))?;
        def_gc(scope, env.global, global_name, ctor, true, false, true)?;
        def_gc(scope, env.cache, cache_key, proto, true, false, true)?;
    }

    // CSSStyleRule inherits CSSGroupingRule (CSS Nesting 1 §4.2).
    let style_rule_proto = new_proto(scope, grouping_proto)?;
    def_rw_accessor(
        scope,
        style_rule_proto,
        "selectorText",
        N_STYLE_RULE_SELECTOR_TEXT,
        Some(N_STYLE_RULE_SELECTOR_TEXT_SET),
        fp,
    )?;
    def_rw_accessor(
        scope,
        style_rule_proto,
        "style",
        N_RULE_STYLE,
        Some(N_RULE_STYLE_SET),
        fp,
    )?;
    let style_rule_ctor = make_illegal_interface(
        scope,
        "CSSStyleRule",
        style_rule_proto,
        fp,
        Some(grouping_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSStyleRule",
        style_rule_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_STYLE_RULE,
        style_rule_proto,
        true,
        false,
        true,
    )?;

    // CSSNestedDeclarations (CSS Nesting 1 §5).
    let nested_decls_proto = new_proto(scope, rule_proto)?;
    def_rw_accessor(
        scope,
        nested_decls_proto,
        "style",
        N_RULE_STYLE,
        Some(N_RULE_STYLE_SET),
        fp,
    )?;
    let nested_decls_ctor = make_illegal_interface(
        scope,
        "CSSNestedDeclarations",
        nested_decls_proto,
        fp,
        Some(rule_ctor),
    )?;
    def_gc(
        scope,
        env.global,
        "CSSNestedDeclarations",
        nested_decls_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_NESTED_DECLS,
        nested_decls_proto,
        true,
        false,
        true,
    )?;

    // CSS Typed OM Level 1 §3 & §4: `Element.prototype.computedStyleMap()`,
    // `StylePropertyMapReadOnly`, and `CSSStyleValue`.
    def_method(
        scope,
        env.element_proto,
        "computedStyleMap",
        0,
        N_ELEMENT_COMPUTED_STYLE_MAP,
        fp,
    )?;
    let style_map_ro_proto = new_proto(scope, env.object_proto)?;
    def_method(scope, style_map_ro_proto, "get", 1, N_STYLE_MAP_GET, fp)?;
    def_method(scope, style_map_ro_proto, "has", 1, N_STYLE_MAP_HAS, fp)?;
    def_rw_accessor(
        scope,
        style_map_ro_proto,
        "size",
        N_STYLE_MAP_SIZE,
        None,
        fp,
    )?;
    let style_map_ro_ctor = make_illegal_interface(
        scope,
        "StylePropertyMapReadOnly",
        style_map_ro_proto,
        fp,
        None,
    )?;
    def_gc(
        scope,
        env.global,
        "StylePropertyMapReadOnly",
        style_map_ro_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_STYLE_PROP_MAP_RO,
        style_map_ro_proto,
        true,
        false,
        true,
    )?;

    let style_val_proto = new_proto(scope, env.object_proto)?;
    def_method(
        scope,
        style_val_proto,
        "toString",
        0,
        N_CSS_STYLE_VALUE_TO_STRING,
        fp,
    )?;
    let style_val_ctor = make_illegal_interface(scope, "CSSStyleValue", style_val_proto, fp, None)?;
    def_gc(
        scope,
        env.global,
        "CSSStyleValue",
        style_val_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_CSS_STYLE_VALUE,
        style_val_proto,
        true,
        false,
        true,
    )?;

    def_method(
        scope,
        env.element_proto,
        "getAnimations",
        0,
        N_ELEMENT_GET_ANIMATIONS,
        fp,
    )?;

    let svg_element_proto = new_proto(scope, env.element_proto)?;
    def_rw_accessor(
        scope,
        svg_element_proto,
        "style",
        crate::native::N_DOM_STYLE,
        Some(crate::native::N_DOM_STYLE_SET),
        fp,
    )?;
    def_method(
        scope,
        svg_element_proto,
        "getNumberOfChars",
        0,
        N_SVG_GET_NUMBER_OF_CHARS,
        fp,
    )?;
    def_method(
        scope,
        svg_element_proto,
        "getStartPositionOfChar",
        1,
        N_SVG_GET_START_POS_OF_CHAR,
        fp,
    )?;
    for (name, arity, id) in [
        ("setCurrentTime", 1, N_SVG_SET_CURRENT_TIME),
        ("getCurrentTime", 0, N_SVG_GET_CURRENT_TIME),
        ("pauseAnimations", 0, N_SVG_PAUSE_ANIMATIONS),
        ("unpauseAnimations", 0, N_SVG_UNPAUSE_ANIMATIONS),
        ("animationsPaused", 0, N_SVG_ANIMATIONS_PAUSED),
        ("beginElement", 0, N_SVG_BEGIN_ELEMENT),
        ("beginElementAt", 1, N_SVG_BEGIN_ELEMENT),
        ("endElement", 0, N_SVG_END_ELEMENT),
        ("endElementAt", 1, N_SVG_END_ELEMENT),
    ] {
        def_method(scope, svg_element_proto, name, arity, id, fp)?;
    }
    let svg_element_ctor =
        make_illegal_interface(scope, "SVGElement", svg_element_proto, fp, None)?;
    def_gc(
        scope,
        env.global,
        "SVGElement",
        svg_element_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        env.cache,
        PROTO_SVG_ELEMENT,
        svg_element_proto,
        true,
        false,
        true,
    )?;

    Ok(())
}

fn new_proto<'gc>(
    scope: &mut GcScope<'gc>,
    parent: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(parent));
        cell
    })
}

fn def_method<'gc>(
    scope: &mut GcScope<'gc>,
    target: Gc<'gc, JsCell>,
    name: &str,
    length: u32,
    id: u32,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let func = make_fn(scope, name, length, id, function_proto, false)?;
    // Spec: WHATWG Web IDL §3.7.4: operation properties are enumerable.
    def_gc(scope, target, name, func, true, true, true)
}

fn def_rw_accessor<'gc>(
    scope: &mut GcScope<'gc>,
    target: Gc<'gc, JsCell>,
    name: &str,
    getter_id: u32,
    setter_id: Option<u32>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let getter = make_fn(
        scope,
        &format!("get {name}"),
        0,
        getter_id,
        function_proto,
        false,
    )?;
    let setter = match setter_id {
        Some(id) => Some(make_fn(
            scope,
            &format!("set {name}"),
            1,
            id,
            function_proto,
            false,
        )?),
        None => None,
    };
    def_accessor_pair(scope, target, name, Some(getter), setter)
}

fn make_illegal_interface<'gc>(
    scope: &mut GcScope<'gc>,
    name: &str,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    parent: Option<Gc<'gc, JsCell>>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = make_fn(scope, name, 0, N_ILLEGAL_CTOR, function_proto, true)?;
    if let Some(parent) = parent {
        scope.write_field(ctor, |c| c.proto(), Some(parent))?;
    }
    def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    def_gc(scope, proto, "constructor", ctor, true, false, true)?;
    Ok(ctor)
}

/// Dispatches CSSOM native invocations.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_ILLEGAL_CTOR => Err(vm.type_error("Illegal constructor")),
        N_HTML_ELEMENT_INNER_TEXT => vm.dom_html_inner_text(this),
        N_HTML_ELEMENT_INNER_TEXT_SET => vm.dom_html_set_inner_text(this, arg(0)),
        N_CSS_SUPPORTS => vm.css_supports(args),
        N_CSS_ESCAPE => vm.css_escape(args),
        N_WINDOW_MATCH_MEDIA => vm.window_match_media(args),
        N_MQL_MEDIA => vm.mql_media(this),
        N_MQL_MATCHES => vm.mql_matches(this),
        N_MQL_ADD_LISTENER => vm.mql_legacy_listener(this, args, true),
        N_MQL_REMOVE_LISTENER => vm.mql_legacy_listener(this, args, false),
        N_CSS_STYLE_SHEET_CTOR => vm.css_style_sheet_ctor(arg(0), new_target, construct),
        N_SHEET_CSS_RULES => vm.sheet_css_rules(this),
        N_SHEET_INSERT_RULE => vm.sheet_insert_rule(this, args),
        N_SHEET_DELETE_RULE => vm.sheet_delete_rule(this, args),
        N_SHEET_REMOVE_RULE => vm.sheet_remove_rule(this, args),
        N_SHEET_ADD_RULE => vm.sheet_add_rule(this, args),
        N_SHEET_REPLACE_SYNC => vm.sheet_replace_sync(this, args),
        N_SHEET_REPLACE => vm.sheet_replace(this, args),
        N_SHEET_TYPE => {
            vm.require_sheet_cell(this)?;
            vm.new_string("text/css")
        }
        N_SHEET_HREF | N_SHEET_TITLE => {
            vm.require_sheet_cell(this)?;
            Ok(Val::null())
        }
        N_SHEET_MEDIA => vm.sheet_media(this),
        N_SHEET_MEDIA_SET => vm.sheet_set_media(this, arg(0)),
        N_ADOPTED_STYLE_SHEETS => vm.adopted_style_sheets(this),
        N_ADOPTED_STYLE_SHEETS_SET => vm.set_adopted_style_sheets(this, arg(0)),
        N_RULE_LIST_LENGTH => vm.rule_list_length_getter(this),
        N_RULE_LIST_ITEM => vm.rule_list_item(this, args),
        N_RULE_LIST_ITER => vm.rule_list_iterator(this),
        N_RULE_TYPE => vm.rule_type_getter(this),
        N_RULE_CSS_TEXT => vm.rule_css_text_getter(this),
        N_RULE_CSS_TEXT_SET => {
            vm.require_rule_cell(this)?;
            Ok(Val::undef())
        }
        N_RULE_PARENT_RULE => vm.rule_parent_rule_getter(this),
        N_RULE_PARENT_STYLE_SHEET => vm.rule_parent_sheet_getter(this),
        N_GROUPING_CSS_RULES => vm.grouping_css_rules_getter(this),
        N_GROUPING_INSERT_RULE => vm.grouping_insert_rule(this, args),
        N_GROUPING_DELETE_RULE => vm.grouping_delete_rule(this, args),
        N_CONDITION_TEXT => vm.condition_rule_text_getter(this),
        N_MEDIA_RULE_MEDIA => vm.media_rule_media_getter(this),
        N_MEDIA_RULE_MEDIA_SET => vm.media_rule_set_media(this, arg(0)),
        N_STYLE_RULE_SELECTOR_TEXT => vm.style_rule_selector_text(this),
        N_STYLE_RULE_SELECTOR_TEXT_SET => vm.style_rule_set_selector_text(this, arg(0)),
        N_RULE_STYLE => vm.rule_style_getter(this),
        N_RULE_STYLE_SET => vm.rule_set_style(this, arg(0)),
        N_MEDIA_LIST_MEDIA_TEXT => vm.media_list_media_text(this),
        N_MEDIA_LIST_MEDIA_TEXT_SET => vm.media_list_set_media_text(this, arg(0)),
        N_MEDIA_LIST_LENGTH => vm.media_list_length(this),
        N_MEDIA_LIST_ITEM => vm.media_list_item(this, arg(0)),
        N_MEDIA_LIST_APPEND => vm.media_list_append(this, arg(0)),
        N_MEDIA_LIST_DELETE => vm.media_list_delete(this, arg(0)),
        N_LAYER_BLOCK_NAME => vm.layer_block_name(this),
        N_LAYER_STATEMENT_NAME_LIST => vm.layer_statement_name_list(this),
        N_SCOPE_START => vm.scope_bound_getter(this, 0),
        N_SCOPE_END => vm.scope_bound_getter(this, 1),
        N_PROPERTY_NAME => vm.property_rule_name(this),
        N_PROPERTY_SYNTAX => vm.property_rule_field(this, 0),
        N_PROPERTY_INHERITS => vm.property_rule_inherits(this),
        N_PROPERTY_INITIAL_VALUE => vm.property_rule_initial_value(this),
        N_NAMESPACE_URI => vm.namespace_rule_uri(this),
        N_NAMESPACE_PREFIX => vm.namespace_rule_prefix(this),
        N_ELEMENT_COMPUTED_STYLE_MAP => vm.element_computed_style_map(this),
        N_STYLE_MAP_GET => vm.style_property_map_get(this, args),
        N_STYLE_MAP_HAS => vm.style_property_map_has(this, args),
        N_STYLE_MAP_SIZE => vm.style_property_map_size(this),
        N_CSS_STYLE_VALUE_TO_STRING => vm.css_style_value_to_string(this),
        N_ELEMENT_GET_ANIMATIONS => vm.element_get_animations(this),
        N_SVG_GET_NUMBER_OF_CHARS => vm.svg_get_number_of_chars(this),
        N_SVG_GET_START_POS_OF_CHAR => vm.svg_get_start_pos_of_char(this, args),
        N_SVG_SET_CURRENT_TIME => vm.svg_set_current_time(this, args),
        N_SVG_GET_CURRENT_TIME => vm.svg_get_current_time(this),
        N_SVG_PAUSE_ANIMATIONS => vm.svg_set_paused(this, true),
        N_SVG_UNPAUSE_ANIMATIONS => vm.svg_set_paused(this, false),
        N_SVG_ANIMATIONS_PAUSED => vm.svg_animations_paused_native(this),
        N_SVG_BEGIN_ELEMENT => vm.svg_begin_or_end_element(this, args, false),
        N_SVG_END_ELEMENT => vm.svg_begin_or_end_element(this, args, true),
        N_SET_POINTER_POSITION => vm.dom_set_pointer_position(args),
        N_DOM_LINK_LOAD_TASK => vm.dom_link_load_task_run(arg(0)),
        _ => Err(host(format!("unknown CSSOM native {id}"))),
    }
}

/// A `@font-feature-values` or `@font-palette-values` rule, or `None` when its
/// prelude is invalid or it is nested in a style rule. The body is kept as
/// written so serializing the sheet loses nothing.
///
/// Spec: CSS Fonts 4 §6.9 and §9.2.
fn font_values_rule(at: &RawAtRule, mode: NestingMode) -> Option<ParsedCssomRule> {
    if mode != NestingMode::TopLevel {
        return None;
    }
    let block = at.block.as_deref()?;
    let header = serialize_component_values(trim_whitespace_slice(&at.prelude));
    let kind = if at.name.eq_ignore_ascii_case("font-feature-values") {
        ae_css::FontFeatureValuesRule::parse(at)?;
        RULE_FONT_FEATURE_VALUES
    } else {
        let parsed =
            ae_css::stylesheet::Stylesheet::parse(&format!("@font-palette-values {header} {{}}"));
        let Some(ae_css::stylesheet::CssRule::FontPaletteValues(_)) = parsed.rules.first() else {
            return None;
        };
        RULE_FONT_PALETTE_VALUES
    };
    Some(ParsedCssomRule {
        kind,
        header,
        decl_text: serialize_component_values(trim_whitespace_slice(block)),
        aux: Vec::new(),
        children: Vec::new(),
    })
}

/// Escapes a CSS identifier per CSSOM §8.1 (`CSS.escape(ident)`).
///
/// Spec: CSSOM §8.1 "serialize an identifier" / `CSS.escape`.
pub(super) fn css_escape_ident(ident: &str) -> String {
    if ident.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = ident.chars().collect();
    if chars.as_slice() == ['-'] {
        return "\\-".to_owned();
    }
    let mut out = String::with_capacity(ident.len() + 4);
    for (index, &ch) in chars.iter().enumerate() {
        let code = ch as u32;
        if code == 0 {
            out.push('\u{FFFD}');
        } else if (0x0001..=0x001F).contains(&code)
            || code == 0x007F
            || (index == 0 && ch.is_ascii_digit())
            || (index == 1 && ch.is_ascii_digit() && chars[0] == '-')
        {
            out.push('\\');
            let _ = write!(out, "{code:x} ");
        } else if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || code >= 0x0080 {
            out.push(ch);
        } else {
            out.push('\\');
            out.push(ch);
        }
    }
    out
}

/// Serializes one component value in selector context.
///
/// Unlike declaration serialization, identifiers in selectors are CSSOM identifiers:
/// escapes introduced by the author are not preserved as spelling, so the canonical
/// representation must re-escape code points that cannot appear literally. `::part()`
/// arguments additionally collapse whitespace because their grammar is `<ident>+`
/// rather than a general component-value sequence (CSS Shadow Parts §5.1, CSSOM §6.4.2).
fn serialize_selector_component_value(value: &ComponentValue, out: &mut String) {
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident)) => {
            out.push_str(&css_escape_ident(ident));
        }
        ComponentValue::PreservedToken(Token::Hash { value, is_id: true }) => {
            out.push('#');
            out.push_str(&css_escape_ident(value));
        }
        ComponentValue::PreservedToken(_) => {
            out.push_str(&serialize_component_values(std::slice::from_ref(value)));
        }
        ComponentValue::SimpleBlock { kind, value } => {
            let (open, close) = match kind {
                BlockKind::Curly => ('{', '}'),
                BlockKind::Square => ('[', ']'),
                BlockKind::Paren => ('(', ')'),
            };
            out.push(open);
            serialize_selector_component_values(value, out);
            out.push(close);
        }
        ComponentValue::Function { name, value } => {
            out.push_str(name);
            out.push('(');
            if name.eq_ignore_ascii_case("part") {
                let parts = trim_whitespace_slice(value)
                    .iter()
                    .filter_map(|item| match item {
                        ComponentValue::PreservedToken(Token::Ident(part)) => {
                            Some(css_escape_ident(part))
                        }
                        ComponentValue::PreservedToken(Token::Whitespace) => None,
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                out.push_str(&parts.join(" "));
            } else {
                serialize_selector_component_values(value, out);
            }
            out.push(')');
        }
    }
}

/// Serializes selector component values with CSSOM identifier escaping.
fn serialize_selector_component_values(values: &[ComponentValue], out: &mut String) {
    for value in values {
        serialize_selector_component_value(value, out);
    }
}

/// Serializes a selector prelude arm for CSSOM `selectorText`.
fn serialize_selector_arm(values: &[ComponentValue]) -> String {
    let mut out = String::new();
    serialize_selector_component_values(values, &mut out);
    out
}

/// Normalizes and validates a `CSSStyleRule` selector list prelude for `mode`.
///
/// Spec: CSS Nesting Level 1 §3.1 & §4.3 — in a `StyleRule` nesting context,
/// any selector arm that does not contain the `&` nesting selector acquires an
/// implied leading `& ` in CSSOM `selectorText`. Directly inside `@scope`
/// (`ScopeBody`), relative arms anchor at `:scope` and keep their relative spelling.
pub(super) fn parse_and_normalize_selector_prelude(
    prelude: &[ComponentValue],
    mode: NestingMode,
) -> Option<String> {
    let trimmed_all = trim_whitespace_slice(prelude);
    if trimmed_all.is_empty() {
        return None;
    }
    if mode == NestingMode::TopLevel {
        parse_selector_list(trimmed_all, SelectorParseOptions::default()).ok()?;
        let arms: Vec<String> = split_top_level_commas(trimmed_all)
            .into_iter()
            .map(|arm| serialize_selector_arm(trim_whitespace_slice(arm)))
            .collect();
        return Some(arms.join(", "));
    }
    let mut normalized_arms = Vec::new();
    for part in split_top_level_commas(trimmed_all) {
        let trimmed = trim_whitespace_slice(part);
        if trimmed.is_empty() {
            return None;
        }
        let start = leading_combinator_offset(trimmed);
        if trimmed[start..].is_empty() {
            return None;
        }
        parse_complex_selector(&trimmed[start..], SelectorParseOptions::default()).ok()?;
        let contains_amp = component_values_contain_nesting_selector(trimmed);
        let raw_arm = serialize_selector_arm(trimmed);
        if mode == NestingMode::StyleRule && (!contains_amp || start > 0) {
            normalized_arms.push(format!("& {raw_arm}"));
        } else {
            normalized_arms.push(raw_arm);
        }
    }
    if normalized_arms.is_empty() {
        None
    } else {
        Some(normalized_arms.join(", "))
    }
}

fn leading_combinator_offset(values: &[ComponentValue]) -> usize {
    let mut start = match values.first() {
        Some(ComponentValue::PreservedToken(Token::Delim('>' | '+' | '~'))) => 1,
        Some(ComponentValue::PreservedToken(Token::Delim('|')))
            if matches!(
                values.get(1),
                Some(ComponentValue::PreservedToken(Token::Delim('|')))
            ) =>
        {
            2
        }
        _ => 0,
    };
    while matches!(
        values.get(start),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        start += 1;
    }
    start
}

fn parse_scope_bounds_text(
    prelude: &[ComponentValue],
    nested: bool,
) -> Option<(String, Option<String>, Option<String>)> {
    // Validate via `ae_css::Stylesheet::parse` in matching nesting context so
    // unforgiving selector checks and pseudo-element exclusions match cascade.
    let probe = if nested {
        format!(
            ".probe {{ @scope {} {{ p {{ color: red; }} }} }}",
            serialize_component_values(prelude)
        )
    } else {
        format!(
            "@scope {} {{ p {{ color: red; }} }}",
            serialize_component_values(prelude)
        )
    };
    let parsed = ae_css::stylesheet::Stylesheet::parse(&probe);
    if parsed.style_rules.is_empty() {
        return None;
    }
    let trimmed = trim_whitespace_slice(prelude);
    if trimmed.is_empty() {
        return Some((String::new(), None, None));
    }
    let mut pos = 0usize;
    let start_sel = if let Some(ComponentValue::SimpleBlock {
        kind: BlockKind::Paren,
        value,
    }) = trimmed.first()
    {
        pos = 1;
        Some(serialize_component_values(trim_whitespace_slice(value)))
    } else {
        None
    };
    while matches!(
        trimmed.get(pos),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        pos += 1;
    }
    let end_sel = if pos < trimmed.len() {
        pos += 1; // `to`
        while matches!(
            trimmed.get(pos),
            Some(ComponentValue::PreservedToken(Token::Whitespace))
        ) {
            pos += 1;
        }
        if let Some(ComponentValue::SimpleBlock {
            kind: BlockKind::Paren,
            value,
        }) = trimmed.get(pos)
        {
            Some(serialize_component_values(trim_whitespace_slice(value)))
        } else {
            None
        }
    } else {
        None
    };
    let header_tail = match (&start_sel, &end_sel) {
        (Some(s), Some(e)) => format!("({s}) to ({e})"),
        (Some(s), None) => format!("({s})"),
        (None, Some(e)) => format!("to ({e})"),
        (None, None) => String::new(),
    };
    Some((header_tail, start_sel, end_sel))
}

fn parse_layer_names_list(prelude: &[ComponentValue]) -> Option<Vec<String>> {
    let trimmed = trim_whitespace_slice(prelude);
    if trimmed.is_empty() {
        return None;
    }
    let parts = split_top_level_commas(trimmed);
    if parts.is_empty() {
        return None;
    }
    let mut names = Vec::with_capacity(parts.len());
    for part in parts {
        let mut segments = Vec::new();
        let mut expect_ident = true;
        for cv in trim_whitespace_slice(part) {
            match cv {
                ComponentValue::PreservedToken(Token::Ident(s)) if expect_ident => {
                    segments.push(s.clone());
                    expect_ident = false;
                }
                ComponentValue::PreservedToken(Token::Delim('.')) if !expect_ident => {
                    expect_ident = true;
                }
                ComponentValue::PreservedToken(Token::Whitespace) => {}
                _ => return None,
            }
        }
        if segments.is_empty() || expect_ident {
            return None;
        }
        names.push(segments.join("."));
    }
    Some(names)
}

impl<'gc> Interp<'gc> {
    pub(super) fn cssom_cache_cell(&mut self) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)
    }

    pub(super) fn cssom_proto(&mut self, key: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cache = self.cssom_cache_cell()?;
        let val = self.get_str(Val::from_cell(cache), key)?;
        val.cell
            .ok_or_else(|| host(format!("missing CSSOM prototype {key}")))
    }

    fn proto_for_rule_kind(&mut self, kind: u32) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let key = match kind {
            RULE_STYLE => PROTO_STYLE_RULE,
            RULE_MEDIA => PROTO_MEDIA_RULE,
            RULE_SUPPORTS => PROTO_SUPPORTS_RULE,
            RULE_CONTAINER => PROTO_CONTAINER_RULE,
            RULE_LAYER_BLOCK => PROTO_LAYER_BLOCK_RULE,
            RULE_LAYER_STATEMENT => PROTO_LAYER_STMT_RULE,
            RULE_SCOPE => PROTO_SCOPE_RULE,
            RULE_STARTING_STYLE => PROTO_STARTING_STYLE_RULE,
            RULE_PROPERTY => PROTO_PROPERTY_RULE,
            RULE_FONT_FACE => PROTO_FONT_FACE_RULE,
            RULE_NAMESPACE => PROTO_NAMESPACE_RULE,
            RULE_IMPORT => PROTO_IMPORT_RULE,
            RULE_KEYFRAMES => PROTO_KEYFRAMES_RULE,
            RULE_COUNTER_STYLE => PROTO_COUNTER_STYLE_RULE,
            RULE_FONT_FEATURE_VALUES => PROTO_FONT_FEATURE_VALUES_RULE,
            RULE_FONT_PALETTE_VALUES => PROTO_FONT_PALETTE_VALUES_RULE,
            RULE_NESTED_DECLARATIONS => PROTO_NESTED_DECLS,
            _ => PROTO_RULE,
        };
        self.cssom_proto(key)
    }

    fn validate_decl_list(&mut self, raw_decls: &[RawDeclaration]) -> Result<String, Fail<'gc>> {
        let mut kept: Vec<StyleDecl> = Vec::new();
        for raw in raw_decls {
            let entry = from_raw(raw);
            let ok = if entry.name.starts_with("--") {
                entry.name.len() > 2
            } else if self.dom_host.is_none() {
                true
            } else {
                self.dom_host_call_raw(|host| {
                    Ok(host.css_supports_declaration(&entry.name, &entry.value))
                })?
            };
            if !ok {
                continue;
            }
            if let Some(existing) = kept.iter_mut().find(|d| {
                if d.name.starts_with("--") || entry.name.starts_with("--") {
                    d.name == entry.name
                } else {
                    d.name.eq_ignore_ascii_case(&entry.name)
                }
            }) {
                if existing.important && !entry.important {
                    continue;
                }
                *existing = entry;
            } else {
                kept.push(entry);
            }
        }
        Ok(serialize_block(&kept))
    }

    fn parse_raw_rule_to_cssom(
        &mut self,
        raw: &RawRule,
        mode: NestingMode,
    ) -> Result<Option<ParsedCssomRule>, Fail<'gc>> {
        self.check_stack()?;
        match raw {
            RawRule::Qualified(q) => self.parse_qualified_rule_to_cssom(q, mode),
            RawRule::At(at) => self.parse_at_rule_to_cssom(at, mode),
        }
    }

    fn parse_qualified_rule_to_cssom(
        &mut self,
        raw: &RawQualifiedRule,
        mode: NestingMode,
    ) -> Result<Option<ParsedCssomRule>, Fail<'gc>> {
        let Some(selector_text) = parse_and_normalize_selector_prelude(&raw.prelude, mode) else {
            return Ok(None);
        };
        let items = parse_style_block_contents(&raw.block);
        let mut leading_raw = Vec::new();
        let mut trailing_run = Vec::new();
        let mut in_leading = true;
        let mut children = Vec::new();
        for item in items {
            match item {
                StyleBlockItem::Declaration(decl) => {
                    if in_leading {
                        leading_raw.push(decl);
                    } else {
                        trailing_run.push(decl);
                    }
                }
                StyleBlockItem::Rule(child_raw) => {
                    if !in_leading && !trailing_run.is_empty() {
                        let text = self.validate_decl_list(&trailing_run)?;
                        trailing_run.clear();
                        if !text.is_empty() {
                            children.push(ParsedCssomRule {
                                kind: RULE_NESTED_DECLARATIONS,
                                header: String::new(),
                                decl_text: text,
                                aux: Vec::new(),
                                children: Vec::new(),
                            });
                        }
                    }
                    in_leading = false;
                    if let Some(child) =
                        self.parse_raw_rule_to_cssom(&child_raw, NestingMode::StyleRule)?
                    {
                        children.push(child);
                    }
                }
            }
        }
        if !in_leading && !trailing_run.is_empty() {
            let text = self.validate_decl_list(&trailing_run)?;
            if !text.is_empty() {
                children.push(ParsedCssomRule {
                    kind: RULE_NESTED_DECLARATIONS,
                    header: String::new(),
                    decl_text: text,
                    aux: Vec::new(),
                    children: Vec::new(),
                });
            }
        }
        let decl_text = self.validate_decl_list(&leading_raw)?;
        Ok(Some(ParsedCssomRule {
            kind: RULE_STYLE,
            header: selector_text,
            decl_text,
            aux: Vec::new(),
            children,
        }))
    }

    #[allow(clippy::too_many_lines)]
    fn parse_at_rule_to_cssom(
        &mut self,
        at: &RawAtRule,
        mode: NestingMode,
    ) -> Result<Option<ParsedCssomRule>, Fail<'gc>> {
        let lower = at.name.to_ascii_lowercase();
        match lower.as_str() {
            "media" => {
                let Some(block) = &at.block else {
                    return Ok(None);
                };
                let cond = serialize_component_values(trim_whitespace_slice(&at.prelude));
                let children = self.parse_group_block_to_cssom(block, mode)?;
                Ok(Some(ParsedCssomRule {
                    kind: RULE_MEDIA,
                    header: cond,
                    decl_text: String::new(),
                    aux: Vec::new(),
                    children,
                }))
            }
            "supports" => {
                let Some(block) = &at.block else {
                    return Ok(None);
                };
                if parse_supports_condition(&at.prelude).is_err() {
                    return Ok(None);
                }
                let cond = serialize_component_values(trim_whitespace_slice(&at.prelude));
                let children = self.parse_group_block_to_cssom(block, mode)?;
                Ok(Some(ParsedCssomRule {
                    kind: RULE_SUPPORTS,
                    header: cond,
                    decl_text: String::new(),
                    aux: Vec::new(),
                    children,
                }))
            }
            "container" => {
                let Some(block) = &at.block else {
                    return Ok(None);
                };
                if parse_container_query(&at.prelude).is_err() {
                    return Ok(None);
                }
                let cond = serialize_component_values(trim_whitespace_slice(&at.prelude));
                let children = self.parse_group_block_to_cssom(block, mode)?;
                Ok(Some(ParsedCssomRule {
                    kind: RULE_CONTAINER,
                    header: cond,
                    decl_text: String::new(),
                    aux: Vec::new(),
                    children,
                }))
            }
            "layer" => {
                let trimmed = trim_whitespace_slice(&at.prelude);
                if let Some(block) = &at.block {
                    let layer_name = if trimmed.is_empty() {
                        String::new()
                    } else {
                        let Some(mut names) = parse_layer_names_list(trimmed) else {
                            return Ok(None);
                        };
                        if names.len() != 1 {
                            return Ok(None);
                        }
                        names.pop().unwrap_or_default()
                    };
                    let children = self.parse_group_block_to_cssom(block, mode)?;
                    Ok(Some(ParsedCssomRule {
                        kind: RULE_LAYER_BLOCK,
                        header: layer_name,
                        decl_text: String::new(),
                        aux: Vec::new(),
                        children,
                    }))
                } else {
                    if mode != NestingMode::TopLevel {
                        return Ok(None);
                    }
                    let Some(names) = parse_layer_names_list(trimmed) else {
                        return Ok(None);
                    };
                    Ok(Some(ParsedCssomRule {
                        kind: RULE_LAYER_STATEMENT,
                        header: names.join(", "),
                        decl_text: String::new(),
                        aux: names,
                        children: Vec::new(),
                    }))
                }
            }
            "scope" => {
                let Some(block) = &at.block else {
                    return Ok(None);
                };
                let nested = mode != NestingMode::TopLevel;
                let Some((header_tail, start_sel, end_sel)) =
                    parse_scope_bounds_text(&at.prelude, nested)
                else {
                    return Ok(None);
                };
                let children = self.parse_group_block_to_cssom(block, NestingMode::ScopeBody)?;
                Ok(Some(ParsedCssomRule {
                    kind: RULE_SCOPE,
                    header: header_tail,
                    decl_text: String::new(),
                    aux: {
                        let has_start = start_sel.is_some();
                        let has_end = end_sel.is_some();
                        vec![
                            start_sel.unwrap_or_default(),
                            end_sel.unwrap_or_default(),
                            if has_start { "1" } else { "0" }.to_owned(),
                            if has_end { "1" } else { "0" }.to_owned(),
                        ]
                    },
                    children,
                }))
            }
            "starting-style" => {
                let Some(block) = &at.block else {
                    return Ok(None);
                };
                if validate_starting_style(&at.prelude, true).is_err() {
                    return Ok(None);
                }
                let children = self.parse_group_block_to_cssom(block, mode)?;
                Ok(Some(ParsedCssomRule {
                    kind: RULE_STARTING_STYLE,
                    header: String::new(),
                    decl_text: String::new(),
                    aux: Vec::new(),
                    children,
                }))
            }
            "property" => {
                if mode != NestingMode::TopLevel || at.block.is_none() {
                    return Ok(None);
                }
                let src = format!(
                    "@property {} {{ {} }}",
                    serialize_component_values(&at.prelude),
                    serialize_component_values(at.block.as_deref().unwrap_or_default())
                );
                let parsed = ae_css::stylesheet::Stylesheet::parse(&src);
                let Some(prop) = parsed.property_rules.first() else {
                    return Ok(None);
                };
                let init_str = prop
                    .initial_value
                    .as_ref()
                    .map(|v| serialize_component_values(trim_whitespace_slice(v)));
                Ok(Some(ParsedCssomRule {
                    kind: RULE_PROPERTY,
                    header: prop.name.clone(),
                    decl_text: String::new(),
                    aux: vec![
                        prop.syntax.clone(),
                        if prop.inherits { "true" } else { "false" }.to_owned(),
                        init_str.clone().unwrap_or_default(),
                        if init_str.is_some() { "1" } else { "0" }.to_owned(),
                    ],
                    children: Vec::new(),
                }))
            }
            "font-face" => {
                if mode != NestingMode::TopLevel {
                    return Ok(None);
                }
                let Some(block) = &at.block else {
                    return Ok(None);
                };
                let raw_decls = parse_declaration_list_from_values(block);
                let decl_text =
                    serialize_block(&raw_decls.iter().map(from_raw).collect::<Vec<_>>());
                Ok(Some(ParsedCssomRule {
                    kind: RULE_FONT_FACE,
                    header: String::new(),
                    decl_text,
                    aux: Vec::new(),
                    children: Vec::new(),
                }))
            }
            "font-feature-values" | "font-palette-values" => Ok(font_values_rule(at, mode)),
            "namespace" => {
                if mode != NestingMode::TopLevel || at.block.is_some() {
                    return Ok(None);
                }
                let src = format!("@namespace {};", serialize_component_values(&at.prelude));
                let parsed = ae_css::stylesheet::Stylesheet::parse(&src);
                let Some(ae_css::stylesheet::CssRule::Namespace(ns)) = parsed.rules.first() else {
                    return Ok(None);
                };
                Ok(Some(ParsedCssomRule {
                    kind: RULE_NAMESPACE,
                    header: String::new(),
                    decl_text: String::new(),
                    aux: vec![ns.prefix.clone().unwrap_or_default(), ns.url.clone()],
                    children: Vec::new(),
                }))
            }
            "import" => {
                if mode != NestingMode::TopLevel || at.block.is_some() {
                    return Ok(None);
                }
                let prelude_text = serialize_component_values(trim_whitespace_slice(&at.prelude));
                if prelude_text.is_empty() {
                    return Ok(None);
                }
                Ok(Some(ParsedCssomRule {
                    kind: RULE_IMPORT,
                    header: prelude_text,
                    decl_text: String::new(),
                    aux: Vec::new(),
                    children: Vec::new(),
                }))
            }
            "keyframes" | "-webkit-keyframes" | "-moz-keyframes" | "-o-keyframes" => {
                if mode != NestingMode::TopLevel {
                    return Ok(None);
                }
                let Some(block) = &at.block else {
                    return Ok(None);
                };
                let name = match ae_css::parse_keyframes_name(&at.prelude) {
                    Ok(n) => n.as_str().to_owned(),
                    Err(_) => return Ok(None),
                };
                let body = serialize_component_values(trim_whitespace_slice(block));
                Ok(Some(ParsedCssomRule {
                    kind: RULE_KEYFRAMES,
                    header: name,
                    decl_text: body,
                    aux: Vec::new(),
                    children: Vec::new(),
                }))
            }
            "counter-style" => {
                if mode != NestingMode::TopLevel || at.block.is_none() {
                    return Ok(None);
                }
                let Ok(rule) = ae_css::CounterStyleRule::parse(at) else {
                    return Ok(None);
                };
                let body = serialize_component_values(trim_whitespace_slice(
                    at.block.as_deref().unwrap_or_default(),
                ));
                Ok(Some(ParsedCssomRule {
                    kind: RULE_COUNTER_STYLE,
                    header: rule.name.clone(),
                    decl_text: body,
                    aux: Vec::new(),
                    children: Vec::new(),
                }))
            }
            _ => Ok(None),
        }
    }

    fn parse_group_block_to_cssom(
        &mut self,
        values: &[ComponentValue],
        mode: NestingMode,
    ) -> Result<Vec<ParsedCssomRule>, Fail<'gc>> {
        if mode == NestingMode::TopLevel {
            let raw_rules = parse_rules_from_values(values);
            let mut out = Vec::new();
            for raw in &raw_rules {
                if let Some(parsed) = self.parse_raw_rule_to_cssom(raw, NestingMode::TopLevel)? {
                    out.push(parsed);
                }
            }
            return Ok(out);
        }
        let mut out = Vec::new();
        let mut decl_run: Vec<RawDeclaration> = Vec::new();
        for item in parse_style_block_contents(values) {
            match item {
                StyleBlockItem::Declaration(d) => decl_run.push(d),
                StyleBlockItem::Rule(r) => {
                    if !decl_run.is_empty() {
                        let text = self.validate_decl_list(&decl_run)?;
                        decl_run.clear();
                        if !text.is_empty() {
                            out.push(ParsedCssomRule {
                                kind: RULE_NESTED_DECLARATIONS,
                                header: String::new(),
                                decl_text: text,
                                aux: Vec::new(),
                                children: Vec::new(),
                            });
                        }
                    }
                    if let Some(parsed) = self.parse_raw_rule_to_cssom(&r, mode)? {
                        out.push(parsed);
                    }
                }
            }
        }
        if !decl_run.is_empty() {
            let text = self.validate_decl_list(&decl_run)?;
            if !text.is_empty() {
                out.push(ParsedCssomRule {
                    kind: RULE_NESTED_DECLARATIONS,
                    header: String::new(),
                    decl_text: text,
                    aux: Vec::new(),
                    children: Vec::new(),
                });
            }
        }
        Ok(out)
    }

    pub(super) fn parse_single_inserted_rule(
        &mut self,
        rule_text: &str,
        mode: NestingMode,
    ) -> Result<Option<ParsedCssomRule>, Fail<'gc>> {
        let trimmed_str = rule_text.trim();
        if trimmed_str.is_empty() {
            return Ok(None);
        }
        if mode == NestingMode::TopLevel {
            let (raw_rules, _) = parse_stylesheet_rules_with_meta(trimmed_str);
            if raw_rules.len() != 1 {
                return Ok(None);
            }
            return self.parse_raw_rule_to_cssom(&raw_rules[0], NestingMode::TopLevel);
        }
        let values = parse_component_values_str(trimmed_str);
        let items = parse_style_block_contents(&values);
        if items.is_empty() {
            return Ok(None);
        }
        if items.len() == 1
            && let StyleBlockItem::Rule(raw) = &items[0]
        {
            return self.parse_raw_rule_to_cssom(raw, mode);
        }
        // CSS Nesting 1 §4.2 & §5: inside a style rule or nested group rule,
        // inserting a list of declarations creates a `CSSNestedDeclarations` rule
        // if at least one valid declaration parses and no nested rules appear.
        let mut decls = Vec::new();
        for item in items {
            match item {
                StyleBlockItem::Declaration(d) => decls.push(d),
                StyleBlockItem::Rule(_) => return Ok(None),
            }
        }
        let decl_text = self.validate_decl_list(&decls)?;
        if decl_text.is_empty() {
            return Ok(None);
        }
        Ok(Some(ParsedCssomRule {
            kind: RULE_NESTED_DECLARATIONS,
            header: String::new(),
            decl_text,
            aux: Vec::new(),
            children: Vec::new(),
        }))
    }

    pub(super) fn alloc_rule_list(
        &mut self,
        owner: Gc<'gc, JsCell>,
    ) -> Result<(Gc<'gc, JsCell>, Gc<'gc, JsCell>), Fail<'gc>> {
        let arr_val = self.new_array()?;
        let arr_cell = arr_val
            .cell
            .ok_or_else(|| host("CSSRuleList array missing cell"))?;
        let proto = self.cssom_proto(PROTO_RULE_LIST)?;
        let list_cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_CSS_RULE_LIST);
            cell.set_proto(token.field(proto));
            cell.set_target(token.field(arr_cell));
            cell.set_parent(token.field(owner));
            cell
        })?;
        Ok((list_cell, arr_cell))
    }

    pub(super) fn alloc_rule_tree(
        &mut self,
        parsed: ParsedCssomRule,
        sheet: Gc<'gc, JsCell>,
        parent_rule: Option<Gc<'gc, JsCell>>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let proto = self.proto_for_rule_kind(parsed.kind)?;
        let kind = parsed.kind;
        let header = parsed.header;
        let decl_text = parsed.decl_text;
        let aux = parsed.aux;
        let children = parsed.children;

        let rule_cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_CSS_RULE);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(kind);
            cell.set_home(token.field(sheet));
            if let Some(p) = parent_rule {
                cell.set_parent(token.field(p));
            }
            cell.set_name(header);
            cell.set_text(decl_text);
            if !aux.is_empty() {
                cell.extra_mut().set_keys(aux);
            }
            cell
        })?;

        if matches!(kind, RULE_STYLE | RULE_NESTED_DECLARATIONS | RULE_FONT_FACE) {
            let style_cell = self.alloc_rule_style_declaration(rule_cell)?;
            self.scope
                .mutate_cell(rule_cell, |c, token| {
                    c.set_env(token.field(style_cell));
                })
                .map_err(fail_gc)?;
        }

        if is_grouping_rule_kind(kind) {
            let (list_cell, arr_cell) = self.alloc_rule_list(rule_cell)?;
            self.scope
                .mutate_cell(rule_cell, |c, token| {
                    c.set_target(token.field(list_cell));
                })
                .map_err(fail_gc)?;
            for (idx, child) in children.into_iter().enumerate() {
                let child_cell = self.alloc_rule_tree(child, sheet, Some(rule_cell))?;
                let idx_u32 = u32::try_from(idx).unwrap_or(u32::MAX);
                self.create_data_index(
                    Val::from_cell(arr_cell),
                    idx_u32,
                    Val::from_cell(child_cell),
                )?;
            }
        }

        Ok(rule_cell)
    }

    pub(super) fn populate_sheet_from_text(
        &mut self,
        sheet_cell: Gc<'gc, JsCell>,
        css_text: &str,
    ) -> Result<(), Fail<'gc>> {
        let list_cell = match self
            .scope
            .read_field(sheet_cell, |c| c.target())
            .map_err(fail_gc)?
        {
            Some(existing) => existing,
            None => {
                let (new_list, _) = self.alloc_rule_list(sheet_cell)?;
                self.scope
                    .mutate_cell(sheet_cell, |c, token| {
                        c.set_target(token.field(new_list));
                    })
                    .map_err(fail_gc)?;
                new_list
            }
        };

        // Detach old rules so stale references observe `parentStyleSheet === null`.
        if let Some(old_arr) = self
            .scope
            .read_field(list_cell, |c| c.target())
            .map_err(fail_gc)?
        {
            let old_len = value::to_uint32(self.length_of(Val::from_cell(old_arr))?);
            for i in 0..old_len {
                let item = self.get_index(Val::from_cell(old_arr), i)?;
                if let Some(rule_cell) = item.cell {
                    self.detach_rule_subtree(rule_cell)?;
                }
            }
        }

        let new_arr_val = self.new_array()?;
        let new_arr_cell = new_arr_val
            .cell
            .ok_or_else(|| host("CSSRuleList array missing cell"))?;
        self.scope
            .mutate_cell(list_cell, |c, token| {
                c.set_target(token.field(new_arr_cell));
            })
            .map_err(fail_gc)?;

        let (raw_rules, _) = parse_stylesheet_rules_with_meta(css_text);
        let mut out_idx = 0u32;
        for raw in &raw_rules {
            if let Some(parsed) = self.parse_raw_rule_to_cssom(raw, NestingMode::TopLevel)? {
                let rule_cell = self.alloc_rule_tree(parsed, sheet_cell, None)?;
                self.create_data_index(new_arr_val, out_idx, Val::from_cell(rule_cell))?;
                out_idx = out_idx.saturating_add(1);
            }
        }

        self.scope
            .mutate_cell(sheet_cell, |c, _| {
                c.extra_mut().assign_flags(css_text);
            })
            .map_err(fail_gc)?;
        Ok(())
    }
}
