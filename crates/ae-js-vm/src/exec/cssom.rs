//! CSSOM rule hierarchy, constructible `CSSStyleSheet`, `adoptedStyleSheets`,
//! `CSS.supports` / `CSS.escape`, `Window.matchMedia`, `HTMLElement.innerText`,
//! and live `Window` `[id]` named-element lookup.
//!
//! Spec: CSSOM §6.2–§6.4 & §8.1, CSS Conditional Rules Level 3 §6–§7,
//! CSS Nesting Level 1 §3–§5, CSS Cascade Level 5 §6.4, CSS Cascade Level 6 §3.5,
//! CSSOM View Module §4.2, and WHATWG HTML §3.2.7 & §7.3.3.

use std::fmt::Write as _;

use ae_css::conditional::{parse_container_query, parse_supports_condition};
use ae_css::parser::{
    BlockKind, ComponentValue, RawAtRule, RawDeclaration, RawQualifiedRule, RawRule,
    StyleBlockItem, parse_component_values_str, parse_declaration_list_from_values,
    parse_rules_from_values, parse_style_block_contents, parse_stylesheet_rules_with_meta,
    serialize_component_values, split_top_level_commas, trim_whitespace_slice,
};
use ae_css::selector::{
    SelectorParseOptions, component_values_contain_nesting_selector, parse_complex_selector,
    parse_selector_list,
};
use ae_css::starting_style::validate_starting_style;
use ae_css::tokenizer::Token;
use ae_gc::{Gc, GcError, GcScope};

use super::css_style::{StyleDecl, from_raw, serialize_block};
use super::dom::HTML_NAMESPACE_URI;
use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::cell::{
    JsCell, KIND_CSS_RULE, KIND_CSS_RULE_LIST, KIND_DOM_NODE, KIND_DOM_STYLE_SHEET, KIND_ORDINARY,
    Key,
};
use crate::native::{
    DOM_CACHE_ROOT, DOM_STYLE_SHEET_PROTO_ROOT, SYM_ITERATOR, apply_new_target, def_accessor_pair,
    def_gc, def_gc_key, def_num, make_fn,
};
use crate::value;

const NODE_TYPE_DOCUMENT: u16 = 9;

/// DOM-owned `<style>` / `<link>` stylesheet (`cell.primitive_id == 0`).
pub(crate) const SHEET_DOM: u32 = 0;
/// Constructible `new CSSStyleSheet(options)` (`cell.primitive_id == 1`).
pub(crate) const SHEET_CONSTRUCTED: u32 = 1;

// CSSRule legacy type constants (CSSOM §6.4.1).
const RULE_STYLE: u32 = 1;
const RULE_CHARSET: u32 = 2;
const RULE_IMPORT: u32 = 3;
const RULE_MEDIA: u32 = 4;
const RULE_FONT_FACE: u32 = 5;
const RULE_PAGE: u32 = 6;
const RULE_KEYFRAMES: u32 = 7;
const RULE_KEYFRAME: u32 = 8;
const RULE_MARGIN: u32 = 9;
const RULE_NAMESPACE: u32 = 10;
const RULE_COUNTER_STYLE: u32 = 11;
const RULE_SUPPORTS: u32 = 12;

// Post-legacy rule discriminants (`CSSRule.prototype.type` returns `0` per CSSOM §6.4.1).
const RULE_NESTED_DECLARATIONS: u32 = 100;
const RULE_LAYER_BLOCK: u32 = 101;
const RULE_LAYER_STATEMENT: u32 = 102;
const RULE_CONTAINER: u32 = 103;
const RULE_SCOPE: u32 = 104;
const RULE_STARTING_STYLE: u32 = 105;
const RULE_PROPERTY: u32 = 106;

// Hidden prototype cache keys on `DOM_CACHE_ROOT`.
const PROTO_RULE_LIST: &str = "cssom.ruleListProto";
const PROTO_RULE: &str = "cssom.ruleProto";
const PROTO_GROUPING: &str = "cssom.groupingProto";
const PROTO_CONDITION: &str = "cssom.conditionProto";
const PROTO_MEDIA_RULE: &str = "cssom.mediaRuleProto";
const PROTO_SUPPORTS_RULE: &str = "cssom.supportsRuleProto";
const PROTO_CONTAINER_RULE: &str = "cssom.containerRuleProto";
const PROTO_LAYER_BLOCK_RULE: &str = "cssom.layerBlockProto";
const PROTO_LAYER_STMT_RULE: &str = "cssom.layerStmtProto";
const PROTO_SCOPE_RULE: &str = "cssom.scopeRuleProto";
const PROTO_STARTING_STYLE_RULE: &str = "cssom.startingStyleProto";
const PROTO_PROPERTY_RULE: &str = "cssom.propertyRuleProto";
const PROTO_FONT_FACE_RULE: &str = "cssom.fontFaceProto";
const PROTO_NAMESPACE_RULE: &str = "cssom.namespaceProto";
const PROTO_IMPORT_RULE: &str = "cssom.importProto";
const PROTO_KEYFRAMES_RULE: &str = "cssom.keyframesProto";
const PROTO_COUNTER_STYLE_RULE: &str = "cssom.counterStyleProto";
const PROTO_STYLE_RULE: &str = "cssom.styleRuleProto";
const PROTO_NESTED_DECLS: &str = "cssom.nestedDeclsProto";
const PROTO_MEDIA_LIST: &str = "cssom.mediaListProto";
const PROTO_MQL: &str = "cssom.mqlProto";
const PROTO_STYLE_PROP_MAP_RO: &str = "cssom.stylePropMapRoProto";
const PROTO_CSS_STYLE_VALUE: &str = "cssom.cssStyleValueProto";
pub(crate) const PROTO_SVG_ELEMENT: &str = "cssom.svgElementProto";
const ADOPTED_ROOTS_KEY: &str = "cssom.adoptedRoots";
const KEY_LINK_LOAD_TASK_FN: &str = "dom.linkLoadTask";

const BRAND_MEDIA_LIST: &str = "MediaList";
const BRAND_MQL: &str = "MediaQueryList";

/// First native id owned by this module.
pub(crate) const N_CSSOM_BASE: u32 = 3400;
const N_HTML_ELEMENT_INNER_TEXT: u32 = N_CSSOM_BASE;
const N_HTML_ELEMENT_INNER_TEXT_SET: u32 = N_CSSOM_BASE + 1;
const N_CSS_SUPPORTS: u32 = N_CSSOM_BASE + 2;
const N_CSS_ESCAPE: u32 = N_CSSOM_BASE + 3;
const N_WINDOW_MATCH_MEDIA: u32 = N_CSSOM_BASE + 4;
const N_MQL_MEDIA: u32 = N_CSSOM_BASE + 5;
const N_MQL_MATCHES: u32 = N_CSSOM_BASE + 6;
const N_MQL_ADD_LISTENER: u32 = N_CSSOM_BASE + 67;
const N_MQL_REMOVE_LISTENER: u32 = N_CSSOM_BASE + 68;
/// `new CSSStyleSheet(options)` constructor native id.
pub(crate) const N_CSS_STYLE_SHEET_CTOR: u32 = N_CSSOM_BASE + 8;
const N_SHEET_CSS_RULES: u32 = N_CSSOM_BASE + 9;
const N_SHEET_INSERT_RULE: u32 = N_CSSOM_BASE + 10;
const N_SHEET_DELETE_RULE: u32 = N_CSSOM_BASE + 11;
const N_SHEET_REPLACE_SYNC: u32 = N_CSSOM_BASE + 12;
const N_SHEET_REPLACE: u32 = N_CSSOM_BASE + 13;
const N_SHEET_TYPE: u32 = N_CSSOM_BASE + 14;
const N_SHEET_HREF: u32 = N_CSSOM_BASE + 15;
const N_SHEET_TITLE: u32 = N_CSSOM_BASE + 16;
const N_SHEET_MEDIA: u32 = N_CSSOM_BASE + 17;
const N_SHEET_MEDIA_SET: u32 = N_CSSOM_BASE + 18;
const N_ADOPTED_STYLE_SHEETS: u32 = N_CSSOM_BASE + 19;
const N_ADOPTED_STYLE_SHEETS_SET: u32 = N_CSSOM_BASE + 20;
const N_RULE_LIST_LENGTH: u32 = N_CSSOM_BASE + 21;
const N_RULE_LIST_ITEM: u32 = N_CSSOM_BASE + 22;
const N_RULE_LIST_ITER: u32 = N_CSSOM_BASE + 23;
const N_RULE_TYPE: u32 = N_CSSOM_BASE + 24;
const N_RULE_CSS_TEXT: u32 = N_CSSOM_BASE + 25;
const N_RULE_CSS_TEXT_SET: u32 = N_CSSOM_BASE + 26;
const N_RULE_PARENT_RULE: u32 = N_CSSOM_BASE + 27;
const N_RULE_PARENT_STYLE_SHEET: u32 = N_CSSOM_BASE + 28;
const N_GROUPING_CSS_RULES: u32 = N_CSSOM_BASE + 29;
const N_GROUPING_INSERT_RULE: u32 = N_CSSOM_BASE + 30;
const N_GROUPING_DELETE_RULE: u32 = N_CSSOM_BASE + 31;
const N_CONDITION_TEXT: u32 = N_CSSOM_BASE + 32;
const N_MEDIA_RULE_MEDIA: u32 = N_CSSOM_BASE + 33;
const N_MEDIA_RULE_MEDIA_SET: u32 = N_CSSOM_BASE + 34;
const N_STYLE_RULE_SELECTOR_TEXT: u32 = N_CSSOM_BASE + 35;
const N_STYLE_RULE_SELECTOR_TEXT_SET: u32 = N_CSSOM_BASE + 36;
const N_RULE_STYLE: u32 = N_CSSOM_BASE + 37;
const N_RULE_STYLE_SET: u32 = N_CSSOM_BASE + 38;
const N_MEDIA_LIST_MEDIA_TEXT: u32 = N_CSSOM_BASE + 39;
const N_MEDIA_LIST_MEDIA_TEXT_SET: u32 = N_CSSOM_BASE + 40;
const N_MEDIA_LIST_LENGTH: u32 = N_CSSOM_BASE + 41;
const N_MEDIA_LIST_ITEM: u32 = N_CSSOM_BASE + 42;
const N_MEDIA_LIST_APPEND: u32 = N_CSSOM_BASE + 43;
const N_MEDIA_LIST_DELETE: u32 = N_CSSOM_BASE + 44;
const N_LAYER_BLOCK_NAME: u32 = N_CSSOM_BASE + 45;
const N_LAYER_STATEMENT_NAME_LIST: u32 = N_CSSOM_BASE + 46;
const N_SCOPE_START: u32 = N_CSSOM_BASE + 47;
const N_SCOPE_END: u32 = N_CSSOM_BASE + 48;
const N_PROPERTY_NAME: u32 = N_CSSOM_BASE + 49;
const N_PROPERTY_SYNTAX: u32 = N_CSSOM_BASE + 50;
const N_PROPERTY_INHERITS: u32 = N_CSSOM_BASE + 51;
const N_PROPERTY_INITIAL_VALUE: u32 = N_CSSOM_BASE + 52;
const N_NAMESPACE_URI: u32 = N_CSSOM_BASE + 53;
const N_NAMESPACE_PREFIX: u32 = N_CSSOM_BASE + 54;
const N_ILLEGAL_CTOR: u32 = N_CSSOM_BASE + 55;
const N_SHEET_REMOVE_RULE: u32 = N_CSSOM_BASE + 56;
const N_SHEET_ADD_RULE: u32 = N_CSSOM_BASE + 57;
const N_ELEMENT_COMPUTED_STYLE_MAP: u32 = N_CSSOM_BASE + 58;
const N_STYLE_MAP_GET: u32 = N_CSSOM_BASE + 59;
const N_STYLE_MAP_HAS: u32 = N_CSSOM_BASE + 60;
const N_STYLE_MAP_SIZE: u32 = N_CSSOM_BASE + 61;
const N_CSS_STYLE_VALUE_TO_STRING: u32 = N_CSSOM_BASE + 62;
const N_ELEMENT_GET_ANIMATIONS: u32 = N_CSSOM_BASE + 63;
const N_SVG_GET_NUMBER_OF_CHARS: u32 = N_CSSOM_BASE + 64;
const N_SVG_GET_START_POS_OF_CHAR: u32 = N_CSSOM_BASE + 65;
const N_SET_POINTER_POSITION: u32 = N_CSSOM_BASE + 66;
const N_DOM_LINK_LOAD_TASK: u32 = N_CSSOM_BASE + 69;
const N_CSSOM_END: u32 = N_DOM_LINK_LOAD_TASK;

/// Whether `id` belongs to the CSSOM native range.
pub(crate) fn owns(id: u32) -> bool {
    (N_CSSOM_BASE..=N_CSSOM_END).contains(&id)
}

/// Bundles prototype handles passed from `native::install_dom`.
pub(crate) struct CssomInstall<'gc> {
    pub(crate) global: Gc<'gc, JsCell>,
    pub(crate) cache: Gc<'gc, JsCell>,
    pub(crate) object_proto: Gc<'gc, JsCell>,
    pub(crate) function_proto: Gc<'gc, JsCell>,
    pub(crate) event_target_proto: Gc<'gc, JsCell>,
    pub(crate) event_target_ctor: Gc<'gc, JsCell>,
    pub(crate) style_sheet_base_proto: Gc<'gc, JsCell>,
    pub(crate) style_sheet_proto: Gc<'gc, JsCell>,
    pub(crate) document_proto: Gc<'gc, JsCell>,
    pub(crate) shadow_root_proto: Gc<'gc, JsCell>,
    pub(crate) element_proto: Gc<'gc, JsCell>,
    pub(crate) html_element_proto: Gc<'gc, JsCell>,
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
        cell.proto = token.field(parent);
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
        scope.write_field(ctor, |c| &c.proto, Some(parent))?;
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
        N_SET_POINTER_POSITION => vm.dom_set_pointer_position(args),
        N_DOM_LINK_LOAD_TASK => vm.dom_link_load_task_run(arg(0)),
        _ => Err(host(format!("unknown CSSOM native {id}"))),
    }
}

/// Nesting context used when parsing or normalizing nested rules and selectors.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NestingMode {
    /// Top-level stylesheet or top-level `@media`/`@supports`/`@layer`/`@container`.
    TopLevel,
    /// Inside a `CSSStyleRule` (nested selectors get implicit `& `, `CSSNestedDeclarations` allowed).
    StyleRule,
    /// Directly inside `@scope` (relative selectors anchor at `:scope` without prepending `& `,
    /// `CSSNestedDeclarations` allowed).
    ScopeBody,
}

/// Pure parsed CSSOM rule blueprint before heap allocation.
struct ParsedCssomRule {
    kind: u32,
    header: String,
    decl_text: String,
    aux: Vec<String>,
    children: Vec<Self>,
}

/// Escapes a CSS identifier per CSSOM §8.1 (`CSS.escape(ident)`).
///
/// Spec: CSSOM §8.1 "serialize an identifier" / `CSS.escape`.
fn css_escape_ident(ident: &str) -> String {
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
fn parse_and_normalize_selector_prelude(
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
    fn cssom_cache_cell(&mut self) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)
    }

    fn cssom_proto(&mut self, key: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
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

    fn parse_single_inserted_rule(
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

    fn alloc_rule_list(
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
            cell.proto = token.field(proto);
            cell.target = token.field(arr_cell);
            cell.parent = token.field(owner);
            cell
        })?;
        Ok((list_cell, arr_cell))
    }

    fn alloc_rule_tree(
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
            cell.proto = token.field(proto);
            cell.primitive_id = kind;
            cell.home = token.field(sheet);
            if let Some(p) = parent_rule {
                cell.parent = token.field(p);
            }
            cell.name = header;
            cell.text = decl_text;
            if !aux.is_empty() {
                cell.extra_mut().keys = aux;
            }
            cell
        })?;

        if matches!(kind, RULE_STYLE | RULE_NESTED_DECLARATIONS | RULE_FONT_FACE) {
            let style_cell = self.alloc_rule_style_declaration(rule_cell)?;
            self.scope
                .mutate_cell(rule_cell, |c, token| {
                    c.env = token.field(style_cell);
                })
                .map_err(fail_gc)?;
        }

        if is_grouping_rule_kind(kind) {
            let (list_cell, arr_cell) = self.alloc_rule_list(rule_cell)?;
            self.scope
                .mutate_cell(rule_cell, |c, token| {
                    c.target = token.field(list_cell);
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

    fn populate_sheet_from_text(
        &mut self,
        sheet_cell: Gc<'gc, JsCell>,
        css_text: &str,
    ) -> Result<(), Fail<'gc>> {
        let list_cell = match self
            .scope
            .read_field(sheet_cell, |c| &c.target)
            .map_err(fail_gc)?
        {
            Some(existing) => existing,
            None => {
                let (new_list, _) = self.alloc_rule_list(sheet_cell)?;
                self.scope
                    .mutate_cell(sheet_cell, |c, token| {
                        c.target = token.field(new_list);
                    })
                    .map_err(fail_gc)?;
                new_list
            }
        };

        // Detach old rules so stale references observe `parentStyleSheet === null`.
        if let Some(old_arr) = self
            .scope
            .read_field(list_cell, |c| &c.target)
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
                c.target = token.field(new_arr_cell);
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
                css_text.clone_into(&mut c.extra_mut().flags);
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    fn detach_rule_subtree(&mut self, rule_cell: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(rule_cell, |c, _| {
                c.home = ae_gc::GcField::null();
                c.parent = ae_gc::GcField::null();
            })
            .map_err(fail_gc)?;
        if let Some(list_cell) = self
            .scope
            .read_field(rule_cell, |c| &c.target)
            .map_err(fail_gc)?
            && let Some(arr_cell) = self
                .scope
                .read_field(list_cell, |c| &c.target)
                .map_err(fail_gc)?
        {
            let len = value::to_uint32(self.length_of(Val::from_cell(arr_cell))?);
            for i in 0..len {
                let child = self.get_index(Val::from_cell(arr_cell), i)?;
                if let Some(child_cell) = child.cell {
                    self.detach_rule_subtree(child_cell)?;
                }
            }
        }
        Ok(())
    }

    /// Initializes or refreshes a DOM-backed `CSSStyleSheet`'s `CSSRuleList`
    /// whenever the underlying connected `<style>` element's text changed.
    pub(crate) fn cssom_ensure_dom_sheet_initialized(
        &mut self,
        sheet_cell: Gc<'gc, JsCell>,
        owner: u64,
    ) -> Result<(), Fail<'gc>> {
        if self.scope.get(sheet_cell).map_err(fail_gc)?.primitive_id == SHEET_CONSTRUCTED {
            return Ok(());
        }
        let has_list = self
            .scope
            .read_field(sheet_cell, |c| &c.target)
            .map_err(fail_gc)?
            .is_some();
        let host_text = match self.dom_host.as_mut() {
            Some(host) => host.style_sheet_css_text(owner).ok().flatten(),
            None => None,
        };
        if let Some(live_text) = host_text {
            let last_synced = self
                .scope
                .get(sheet_cell)
                .map_err(fail_gc)?
                .flags_str()
                .to_owned();
            if !has_list || last_synced != live_text {
                self.populate_sheet_from_text(sheet_cell, &live_text)?;
            }
        } else if !has_list {
            self.populate_sheet_from_text(sheet_cell, "")?;
        }
        Ok(())
    }

    fn serialize_rule_cell(&mut self, rule_cell: Gc<'gc, JsCell>) -> Result<String, Fail<'gc>> {
        let (kind, header, decl_text, aux) = {
            let view = self.scope.get(rule_cell).map_err(fail_gc)?;
            (
                view.primitive_id,
                view.name.clone(),
                view.text.clone(),
                view.keys_slice().to_vec(),
            )
        };
        match kind {
            RULE_NESTED_DECLARATIONS => {
                if decl_text.is_empty() {
                    Ok(String::new())
                } else {
                    Ok(format!("{decl_text};"))
                }
            }
            RULE_STYLE => {
                let child_texts = self.serialize_non_empty_children(rule_cell)?;
                if child_texts.is_empty() {
                    if decl_text.is_empty() {
                        Ok(format!("{header} {{ }}"))
                    } else {
                        Ok(format!("{header} {{ {decl_text}; }}"))
                    }
                } else {
                    let mut lines = Vec::with_capacity(child_texts.len() + 1);
                    if !decl_text.is_empty() {
                        lines.push(format!("{decl_text};"));
                    }
                    lines.extend(child_texts);
                    Ok(format!("{header} {{\n  {}\n}}", lines.join("\n  ")))
                }
            }
            RULE_MEDIA => self.serialize_grouping_block(&format!("@media {header}"), rule_cell),
            RULE_SUPPORTS => {
                self.serialize_grouping_block(&format!("@supports {header}"), rule_cell)
            }
            RULE_CONTAINER => {
                self.serialize_grouping_block(&format!("@container {header}"), rule_cell)
            }
            RULE_LAYER_BLOCK => {
                let prefix = if header.is_empty() {
                    "@layer".to_owned()
                } else {
                    format!("@layer {header}")
                };
                self.serialize_grouping_block(&prefix, rule_cell)
            }
            RULE_LAYER_STATEMENT => Ok(format!("@layer {header};")),
            RULE_SCOPE => {
                let prefix = if header.is_empty() {
                    "@scope".to_owned()
                } else {
                    format!("@scope {header}")
                };
                self.serialize_grouping_block(&prefix, rule_cell)
            }
            RULE_STARTING_STYLE => self.serialize_grouping_block("@starting-style", rule_cell),
            RULE_PROPERTY => {
                let syntax = aux.first().cloned().unwrap_or_else(|| "*".to_owned());
                let inherits = aux.get(1).cloned().unwrap_or_else(|| "false".to_owned());
                let has_init = aux.get(3).is_some_and(|f| f == "1");
                if has_init {
                    let init = aux.get(2).cloned().unwrap_or_default();
                    Ok(format!(
                        "@property {header} {{ syntax: \"{syntax}\"; inherits: {inherits}; initial-value: {init}; }}"
                    ))
                } else {
                    Ok(format!(
                        "@property {header} {{ syntax: \"{syntax}\"; inherits: {inherits}; }}"
                    ))
                }
            }
            RULE_FONT_FACE => {
                if decl_text.is_empty() {
                    Ok("@font-face { }".to_owned())
                } else {
                    Ok(format!("@font-face {{ {decl_text}; }}"))
                }
            }
            RULE_NAMESPACE => {
                let prefix = aux.first().cloned().unwrap_or_default();
                let uri = aux.get(1).cloned().unwrap_or_default();
                if prefix.is_empty() {
                    Ok(format!("@namespace url(\"{uri}\");"))
                } else {
                    Ok(format!("@namespace {prefix} url(\"{uri}\");"))
                }
            }
            RULE_IMPORT => Ok(format!("@import {header};")),
            RULE_KEYFRAMES => Ok(format!("@keyframes {header} {{ {decl_text} }}")),
            RULE_COUNTER_STYLE => Ok(format!("@counter-style {header} {{ {decl_text} }}")),
            _ => Ok(header),
        }
    }

    fn serialize_non_empty_children(
        &mut self,
        grouping_cell: Gc<'gc, JsCell>,
    ) -> Result<Vec<String>, Fail<'gc>> {
        let Some(list_cell) = self
            .scope
            .read_field(grouping_cell, |c| &c.target)
            .map_err(fail_gc)?
        else {
            return Ok(Vec::new());
        };
        let Some(arr_cell) = self
            .scope
            .read_field(list_cell, |c| &c.target)
            .map_err(fail_gc)?
        else {
            return Ok(Vec::new());
        };
        let len = value::to_uint32(self.length_of(Val::from_cell(arr_cell))?);
        let mut out = Vec::new();
        for i in 0..len {
            let item = self.get_index(Val::from_cell(arr_cell), i)?;
            if let Some(child_cell) = item.cell {
                let text = self.serialize_rule_cell(child_cell)?;
                if !text.is_empty() {
                    out.push(text);
                }
            }
        }
        Ok(out)
    }

    fn serialize_grouping_block(
        &mut self,
        prefix: &str,
        grouping_cell: Gc<'gc, JsCell>,
    ) -> Result<String, Fail<'gc>> {
        let children = self.serialize_non_empty_children(grouping_cell)?;
        if children.is_empty() {
            Ok(format!("{prefix} {{\n}}"))
        } else {
            Ok(format!("{prefix} {{\n  {}\n}}", children.join("\n  ")))
        }
    }

    fn serialize_sheet_rules(&mut self, sheet_cell: Gc<'gc, JsCell>) -> Result<String, Fail<'gc>> {
        let Some(list_cell) = self
            .scope
            .read_field(sheet_cell, |c| &c.target)
            .map_err(fail_gc)?
        else {
            return Ok(String::new());
        };
        let Some(arr_cell) = self
            .scope
            .read_field(list_cell, |c| &c.target)
            .map_err(fail_gc)?
        else {
            return Ok(String::new());
        };
        let len = value::to_uint32(self.length_of(Val::from_cell(arr_cell))?);
        let mut out = Vec::new();
        for i in 0..len {
            let item = self.get_index(Val::from_cell(arr_cell), i)?;
            if let Some(rule_cell) = item.cell {
                let text = self.serialize_rule_cell(rule_cell)?;
                if !text.is_empty() {
                    out.push(text);
                }
            }
        }
        let body = out.join("\n");
        let media = self.scope.get(sheet_cell).map_err(fail_gc)?.name.clone();
        if !media.trim().is_empty() && !body.is_empty() {
            Ok(format!("@media {media} {{\n{body}\n}}"))
        } else {
            Ok(body)
        }
    }

    fn flush_sheet(&mut self, sheet_cell: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        let mode = self.scope.get(sheet_cell).map_err(fail_gc)?.primitive_id;
        let css_text = self.serialize_sheet_rules(sheet_cell)?;
        self.scope
            .mutate_cell(sheet_cell, |c, _| {
                css_text.clone_into(&mut c.extra_mut().flags);
            })
            .map_err(fail_gc)?;
        if mode == SHEET_CONSTRUCTED {
            self.cssom_sync_all_adopted_sheets()
        } else {
            let owner = self.dom_cell_handle(sheet_cell)?;
            self.dom_host_call_raw(|host| host.set_style_sheet_css_text(owner, &css_text))
        }
    }

    /// Flushes a rule mutation (such as `rule.style.color = ...` or `selectorText = ...`)
    /// back to its owning `CSSStyleSheet`, if attached.
    pub(crate) fn cssom_flush_rule_mutation(
        &mut self,
        rule_cell: Gc<'gc, JsCell>,
    ) -> Result<(), Fail<'gc>> {
        if let Some(sheet_cell) = self
            .scope
            .read_field(rule_cell, |c| &c.home)
            .map_err(fail_gc)?
        {
            self.flush_sheet(sheet_cell)?;
        }
        Ok(())
    }

    /// Synchronizes all tree scopes with non-empty `adoptedStyleSheets` to the host.
    pub(crate) fn cssom_sync_all_adopted_sheets(&mut self) -> Result<(), Fail<'gc>> {
        if self.dom_host.is_none() {
            return Ok(());
        }
        let Ok(cache) = self.scope.handle_from_named_root::<JsCell>(DOM_CACHE_ROOT) else {
            return Ok(());
        };
        let roots_arr = self.get_str(Val::from_cell(cache), ADOPTED_ROOTS_KEY)?;
        if self.is_undefined(roots_arr) {
            return Ok(());
        }
        let count = value::to_uint32(self.length_of(roots_arr)?);
        for i in 0..count {
            let entry = self.get_index(roots_arr, i)?;
            let root_str = self.to_string(entry)?;
            if let Ok(root_handle) = root_str.parse::<u64>() {
                self.sync_adopted_sheets_for_root(root_handle)?;
            }
        }
        Ok(())
    }

    fn sync_adopted_sheets_for_root(&mut self, root: u64) -> Result<(), Fail<'gc>> {
        let cache = self.cssom_cache_cell()?;
        let key = format!("adopted:{root}");
        let list_val = self.get_str(Val::from_cell(cache), &key)?;
        if self.is_undefined(list_val) {
            return Ok(());
        }
        let len = value::to_uint32(self.length_of(list_val)?);
        let mut active_texts = Vec::new();
        for i in 0..len {
            let item = self.get_index(list_val, i)?;
            let Some(sheet_cell) = item.cell else {
                continue;
            };
            if self.kind(sheet_cell)? != KIND_DOM_STYLE_SHEET {
                continue;
            }
            let disabled = self.scope.get(sheet_cell).map_err(fail_gc)?.iter_done;
            if disabled {
                continue;
            }
            active_texts.push(self.serialize_sheet_rules(sheet_cell)?);
        }
        let _ = self.dom_host_call_raw(|host| host.set_adopted_style_sheets(root, active_texts));
        Ok(())
    }

    /// Live `Window` `[id]` named-element fallback (WHATWG HTML §7.3.3).
    pub(crate) fn dom_window_named_element(
        &mut self,
        name: &str,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if name.is_empty() || self.dom_host.is_none() {
            return Ok(None);
        }
        let Ok(_) = self
            .scope
            .handle_from_named_root::<JsCell>(crate::native::DOM_DOCUMENT_ROOT)
        else {
            return Ok(None);
        };
        let found = match self.dom_host.as_mut() {
            Some(host) => host.get_element_by_id(name).ok().flatten(),
            None => None,
        };
        match found {
            Some(handle) => self.dom_wrap(handle).map(Some),
            None => Ok(None),
        }
    }

    /// `HTMLElement.prototype.innerText` getter (WHATWG HTML §3.2.7).
    pub(crate) fn dom_html_inner_text(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.require_html_element_handle(this)?;
        let text = self.dom_host_call(|host| host.text_content(handle))?;
        self.new_string(&text)
    }

    /// `HTMLElement.prototype.innerText` setter (WHATWG HTML §3.2.7).
    fn dom_html_set_inner_text(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.require_html_element_handle(this)?;
        let text = if self.is_null(value) {
            String::new()
        } else {
            self.to_string(value)?
        };
        // Convert CR / CRLF / LF per HTML §3.2.7; inside `<style>`/`<script>` raw text
        // elements or single-line text, normalizing `\r\n` -> `\n` preserves CSS/script lines.
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let s = self.new_string(&normalized)?;
        self.dom_set_text_content(this, s)
    }

    fn require_html_element_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let ns = self.dom_host_call(|host| host.namespace_uri(handle))?;
        if ns.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// `CSS.supports(property, value)` and `CSS.supports(conditionText)` (CSS Conditional 3 §7.1).
    fn css_supports(&mut self, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        if args.is_empty() {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if args.len() == 1 {
            let cond = self.to_string(args[0])?;
            let ok = if self.dom_host.is_some() {
                self.dom_host_call_raw(|host| Ok(host.css_supports_condition(&cond)))?
            } else {
                parse_supports_condition(&parse_component_values_str(&cond)).is_ok()
            };
            return Ok(Val::bool(ok));
        }
        let prop = self.to_string(args[0])?;
        let val = self.to_string(args[1])?;
        let ok = if self.dom_host.is_some() {
            self.dom_host_call_raw(|host| Ok(host.css_supports_declaration(&prop, &val)))?
        } else {
            !ae_css::parser::parse_declaration_list(&format!("{prop}: {val}")).is_empty()
        };
        Ok(Val::bool(ok))
    }

    /// `CSS.escape(ident)` (CSSOM §8.1).
    fn css_escape(&mut self, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(&first) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let text = self.to_string(first)?;
        self.new_string(&css_escape_ident(&text))
    }

    /// `window.matchMedia(query)` (CSSOM View §4.2).
    fn window_match_media(&mut self, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(&first) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let raw_query = self.to_string(first)?;
        let normalized = if self.dom_host.is_some() {
            let (media, _) =
                self.dom_host_call_raw(|host| Ok(host.media_query_matches(&raw_query)))?;
            media
        } else {
            serialize_component_values(trim_whitespace_slice(&parse_component_values_str(
                &raw_query,
            )))
        };
        let proto = self.cssom_proto(PROTO_MQL)?;
        let key = self.dom_event_target_allocate_key()?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(proto);
            BRAND_MQL.clone_into(&mut cell.name);
            cell.text = normalized;
            cell.extra_mut().keys.push(key.clone());
            cell
        })?;
        let obj = Val::from_cell(cell);
        let cache = self.dom_cache_value()?;
        self.set_str(cache, &key, obj, true)?;
        self.set_str(obj, "onchange", Val::null(), false)?;
        Ok(obj)
    }

    /// Returns the listener-registry key when `this` is a `MediaQueryList`.
    pub(crate) fn mql_event_target_key(&self, this: Val<'gc>) -> Result<Option<String>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Ok(None);
        };
        if self.kind(cell)? != KIND_ORDINARY {
            return Ok(None);
        }
        let obj = self.scope.get(cell).map_err(fail_gc)?;
        if obj.name != BRAND_MQL {
            return Ok(None);
        }
        Ok(obj.keys_slice().first().cloned())
    }

    /// Legacy `MediaQueryList.addListener` / `removeListener` (CSSOM View §4.2).
    fn mql_legacy_listener(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        add: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_mql_cell(this)?;
        let Some(&callback) = args.first() else {
            return Ok(Val::undef());
        };
        if self.is_nullish(callback) {
            return Ok(Val::undef());
        }
        let event_type = self.new_string("change")?;
        if add {
            self.dom_event_target_add_listener(this, event_type, callback, Val::undef(), 2)
        } else {
            self.dom_event_target_remove_listener(this, event_type, callback, Val::undef(), 2)
        }
    }

    fn require_mql_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.name != BRAND_MQL {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn mql_media(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_mql_cell(this)?;
        let media = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        self.new_string(&media)
    }

    fn mql_matches(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_mql_cell(this)?;
        let query = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        let matched = if self.dom_host.is_some() {
            let (_, m) = self.dom_host_call_raw(|host| Ok(host.media_query_matches(&query)))?;
            m
        } else {
            let tokens = parse_component_values_str(&query);
            ae_css::media::parse_media_query_list(&tokens)
                .matches(&ae_css::media::MediaEnvironment::default())
        };
        Ok(Val::bool(matched))
    }

    /// `new CSSStyleSheet(options = {})` (CSSOM §6.2.2).
    fn css_style_sheet_ctor(
        &mut self,
        options: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor CSSStyleSheet requires 'new'"));
        }
        let mut base_url = String::new();
        let mut media_text = String::new();
        let mut disabled = false;
        if !self.is_undefined(options) && !self.is_null(options) {
            if !self.is_object(options)? {
                return Err(self.type_error("CSSStyleSheet options must be an object"));
            }
            let raw_base = self.get_str(options, "baseURL")?;
            if !self.is_undefined(raw_base) && !self.is_null(raw_base) {
                base_url = self.to_string(raw_base)?;
            }
            let raw_media = self.get_str(options, "media")?;
            if !self.is_undefined(raw_media) {
                media_text = self.extract_media_init(raw_media)?;
            }
            let raw_disabled = self.get_str(options, "disabled")?;
            if !self.is_undefined(raw_disabled) {
                disabled = self.to_boolean(raw_disabled)?;
            }
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_STYLE_SHEET_PROTO_ROOT)
            .map_err(fail_gc)?;
        let sheet_cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_STYLE_SHEET);
            cell.proto = token.field(proto);
            cell.primitive_id = SHEET_CONSTRUCTED;
            cell.iter_done = disabled;
            cell.text = base_url;
            cell.name = media_text;
            cell
        })?;
        let (list_cell, _) = self.alloc_rule_list(sheet_cell)?;
        self.scope
            .mutate_cell(sheet_cell, |c, token| {
                c.target = token.field(list_cell);
            })
            .map_err(fail_gc)?;
        apply_new_target(self, Val::from_cell(sheet_cell), new_target)
    }

    fn extract_media_init(&mut self, val: Val<'gc>) -> Result<String, Fail<'gc>> {
        if let Some(cell) = val.cell
            && self.scope.get(cell).map_err(fail_gc)?.name == BRAND_MEDIA_LIST
        {
            return self.media_list_read_text(cell);
        }
        self.to_string(val)
    }

    fn require_sheet_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_STYLE_SHEET {
            return Err(self.type_error("Illegal invocation"));
        }
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id == SHEET_DOM {
            let owner = self.dom_cell_handle(cell)?;
            self.cssom_ensure_dom_sheet_initialized(cell, owner)?;
        }
        Ok(cell)
    }

    fn sheet_rule_list_cell(
        &mut self,
        sheet_cell: Gc<'gc, JsCell>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        match self
            .scope
            .read_field(sheet_cell, |c| &c.target)
            .map_err(fail_gc)?
        {
            Some(list) => Ok(list),
            None => {
                let (list, _) = self.alloc_rule_list(sheet_cell)?;
                self.scope
                    .mutate_cell(sheet_cell, |c, token| {
                        c.target = token.field(list);
                    })
                    .map_err(fail_gc)?;
                Ok(list)
            }
        }
    }

    fn sheet_css_rules(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        let list_cell = self.sheet_rule_list_cell(sheet_cell)?;
        Ok(Val::from_cell(list_cell))
    }

    fn sheet_insert_rule(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        let Some(&rule_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let rule_text = self.to_string(rule_arg)?;
        let index = match args.get(1) {
            Some(&idx) if !self.is_undefined(idx) => self.dom_unsigned_long(idx)?,
            _ => 0,
        };
        let list_cell = self.sheet_rule_list_cell(sheet_cell)?;
        let inserted = self.insert_into_rule_list(
            list_cell,
            sheet_cell,
            None,
            NestingMode::TopLevel,
            &rule_text,
            index,
        )?;
        self.flush_sheet(sheet_cell)?;
        Ok(Val::number(f64::from(inserted)))
    }

    fn sheet_delete_rule(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        let Some(&idx_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let index = self.dom_unsigned_long(idx_arg)?;
        let list_cell = self.sheet_rule_list_cell(sheet_cell)?;
        self.delete_from_rule_list(list_cell, index)?;
        self.flush_sheet(sheet_cell)?;
        Ok(Val::undef())
    }

    /// `CSSStyleSheet.prototype.removeRule(index = 0)` (CSSOM §6.2.2 legacy alias).
    fn sheet_remove_rule(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        let index = match args.first() {
            Some(&idx) if !self.is_undefined(idx) => self.dom_unsigned_long(idx)?,
            _ => 0,
        };
        let list_cell = self.sheet_rule_list_cell(sheet_cell)?;
        self.delete_from_rule_list(list_cell, index)?;
        self.flush_sheet(sheet_cell)?;
        Ok(Val::undef())
    }

    /// `CSSStyleSheet.prototype.addRule(selector = "undefined", style = "undefined", index)` (CSSOM §6.2.2).
    fn sheet_add_rule(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        let sel = match args.first() {
            Some(&v) if !self.is_undefined(v) => self.to_string(v)?,
            _ => "undefined".to_owned(),
        };
        let blk = match args.get(1) {
            Some(&v) if !self.is_undefined(v) => self.to_string(v)?,
            _ => "undefined".to_owned(),
        };
        let list_cell = self.sheet_rule_list_cell(sheet_cell)?;
        let len = self.css_rule_list_len(list_cell)?;
        let index = match args.get(2) {
            Some(&idx) if !self.is_undefined(idx) => self.dom_unsigned_long(idx)?,
            _ => len,
        };
        let rule_text = format!("{sel} {{ {blk} }}");
        self.insert_into_rule_list(
            list_cell,
            sheet_cell,
            None,
            NestingMode::TopLevel,
            &rule_text,
            index,
        )?;
        self.flush_sheet(sheet_cell)?;
        Ok(Val::number(-1.0))
    }

    fn sheet_replace_sync(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        if self.scope.get(sheet_cell).map_err(fail_gc)?.primitive_id != SHEET_CONSTRUCTED {
            return Err(self.dom_exception(
                "NotAllowedError",
                "replaceSync can only be called on a constructed CSSStyleSheet",
            ));
        }
        let Some(&text_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let text = self.to_string(text_arg)?;
        self.populate_sheet_from_text(sheet_cell, &text)?;
        self.flush_sheet(sheet_cell)?;
        Ok(Val::undef())
    }

    fn sheet_replace(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        if self.scope.get(sheet_cell).map_err(fail_gc)?.primitive_id != SHEET_CONSTRUCTED {
            let err = match self.dom_exception(
                "NotAllowedError",
                "replace can only be called on a constructed CSSStyleSheet",
            ) {
                Fail::Throw(v) => v,
                Fail::Host(msg) => return Err(Fail::Host(msg)),
            };
            let promise_ctor = Val::from_cell(self.promise_ctor);
            let reject_fn = self.get_str(promise_ctor, "reject")?;
            return self.call_value(reject_fn, promise_ctor, &[err], CallMode::Call);
        }
        let Some(&text_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let text = self.to_string(text_arg)?;
        self.populate_sheet_from_text(sheet_cell, &text)?;
        self.flush_sheet(sheet_cell)?;
        let promise_ctor = Val::from_cell(self.promise_ctor);
        let resolve_fn = self.get_str(promise_ctor, "resolve")?;
        self.call_value(
            resolve_fn,
            promise_ctor,
            &[Val::from_cell(sheet_cell)],
            CallMode::Call,
        )
    }

    fn sheet_media(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let sheet_cell = self.require_sheet_cell(this)?;
        if let Some(existing) = self
            .scope
            .read_field(sheet_cell, |c| &c.parent)
            .map_err(fail_gc)?
        {
            return Ok(Val::from_cell(existing));
        }
        let ml = self.alloc_media_list(sheet_cell, 0)?;
        self.scope
            .mutate_cell(sheet_cell, |c, token| {
                c.parent = token.field(ml);
            })
            .map_err(fail_gc)?;
        Ok(Val::from_cell(ml))
    }

    fn sheet_set_media(&mut self, this: Val<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let media_list = self.sheet_media(this)?;
        self.media_list_set_media_text(media_list, value)
    }

    /// `Document.prototype.adoptedStyleSheets` & `ShadowRoot.prototype.adoptedStyleSheets`.
    fn require_tree_scope_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("Illegal invocation"));
        }
        let handle = self.dom_cell_handle(cell)?;
        let is_doc = self.dom_host_call_raw(|host| host.node_type(handle))? == NODE_TYPE_DOCUMENT;
        let is_shadow = !is_doc
            && self
                .dom_host_call_raw(|host| host.shadow_root_info(handle))?
                .is_some();
        if !is_doc && !is_shadow {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    fn adopted_style_sheets(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self.require_tree_scope_handle(this)?;
        let cache = self.cssom_cache_cell()?;
        let key = format!("adopted:{root}");
        let existing = self.get_str(Val::from_cell(cache), &key)?;
        if !self.is_undefined(existing) {
            return Ok(existing);
        }
        let arr = self.new_array()?;
        self.def_val(cache, &PKey::Str(key.into()), arr, true, false, true)?;
        Ok(arr)
    }

    fn set_adopted_style_sheets(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self.require_tree_scope_handle(this)?;
        if !self.is_object(value)? {
            return Err(self.type_error("adoptedStyleSheets requires an array or iterable"));
        }
        let len_val = self.get_str(value, "length")?;
        if self.is_undefined(len_val) {
            return Err(self.type_error("adoptedStyleSheets requires an array-like object"));
        }
        let len = value::to_uint32(self.to_number(len_val)?);
        let stored = self.new_array()?;
        for i in 0..len {
            let item = self.get(value, PKey::Index(i), value)?;
            let Some(sheet_cell) = item.cell else {
                return Err(self.type_error("adoptedStyleSheets member is not a CSSStyleSheet"));
            };
            if self.kind(sheet_cell)? != KIND_DOM_STYLE_SHEET {
                return Err(self.type_error("adoptedStyleSheets member is not a CSSStyleSheet"));
            }
            if self.scope.get(sheet_cell).map_err(fail_gc)?.primitive_id != SHEET_CONSTRUCTED {
                return Err(self
                    .dom_exception("NotAllowedError", "Can't adopt non-constructed stylesheets"));
            }
            self.create_data_index(stored, i, item)?;
        }

        let cache = self.cssom_cache_cell()?;
        let key = format!("adopted:{root}");
        self.def_val(cache, &PKey::Str(key.into()), stored, true, false, true)?;

        // Register `root` in `ADOPTED_ROOTS_KEY` so future mutations on any constructed
        // stylesheet re-sync this tree scope automatically.
        let roots_arr = self.get_str(Val::from_cell(cache), ADOPTED_ROOTS_KEY)?;
        if !self.is_undefined(roots_arr) {
            let root_text = root.to_string();
            let rlen = value::to_uint32(self.length_of(roots_arr)?);
            let mut already = false;
            for i in 0..rlen {
                let entry = self.get_index(roots_arr, i)?;
                if self.to_string(entry)? == root_text {
                    already = true;
                    break;
                }
            }
            if !already {
                let s = self.new_string(&root_text)?;
                self.create_data_index(roots_arr, rlen, s)?;
            }
        }

        self.sync_adopted_sheets_for_root(root)?;
        Ok(Val::undef())
    }

    // -----------------------------------------------------------------------
    // CSSRuleList & CSSGroupingRule operations
    // -----------------------------------------------------------------------

    fn require_rule_list_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_CSS_RULE_LIST {
            return Err(self.type_error("Illegal invocation"));
        }
        self.refresh_rule_list_owner_if_needed(cell)?;
        Ok(cell)
    }

    fn refresh_rule_list_owner_if_needed(
        &mut self,
        list_cell: Gc<'gc, JsCell>,
    ) -> Result<(), Fail<'gc>> {
        if let Some(owner) = self
            .scope
            .read_field(list_cell, |c| &c.parent)
            .map_err(fail_gc)?
            && self.kind(owner)? == KIND_DOM_STYLE_SHEET
            && self.scope.get(owner).map_err(fail_gc)?.primitive_id == SHEET_DOM
        {
            let handle = self.dom_cell_handle(owner)?;
            self.cssom_ensure_dom_sheet_initialized(owner, handle)?;
        }
        Ok(())
    }

    /// Number of rules in a `KIND_CSS_RULE_LIST` cell (used by `dom_collections` & `exec_ops`).
    pub(crate) fn css_rule_list_len(
        &mut self,
        list_cell: Gc<'gc, JsCell>,
    ) -> Result<u32, Fail<'gc>> {
        self.refresh_rule_list_owner_if_needed(list_cell)?;
        let Some(arr_cell) = self
            .scope
            .read_field(list_cell, |c| &c.target)
            .map_err(fail_gc)?
        else {
            return Ok(0);
        };
        Ok(value::to_uint32(self.length_of(Val::from_cell(arr_cell))?))
    }

    /// Indexed getter for `KIND_CSS_RULE_LIST` (`0 <= index < length`).
    pub(crate) fn css_rule_list_index(
        &mut self,
        list_cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let len = self.css_rule_list_len(list_cell)?;
        if index >= len {
            return Ok(None);
        }
        let Some(arr_cell) = self
            .scope
            .read_field(list_cell, |c| &c.target)
            .map_err(fail_gc)?
        else {
            return Ok(None);
        };
        self.get_index(Val::from_cell(arr_cell), index).map(Some)
    }

    fn rule_list_length_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let list_cell = self.require_rule_list_cell(this)?;
        let len = self.css_rule_list_len(list_cell)?;
        Ok(Val::number(f64::from(len)))
    }

    fn rule_list_item(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let list_cell = self.require_rule_list_cell(this)?;
        let Some(&idx_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let index = self.dom_unsigned_long(idx_arg)?;
        match self.css_rule_list_index(list_cell, index)? {
            Some(rule) => Ok(rule),
            None => Ok(Val::null()),
        }
    }

    fn rule_list_iterator(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let list_cell = self.require_rule_list_cell(this)?;
        let len = self.css_rule_list_len(list_cell)?;
        let snap = self.new_array()?;
        for i in 0..len {
            if let Some(v) = self.css_rule_list_index(list_cell, i)? {
                self.create_data_index(snap, i, v)?;
            }
        }
        let values_fn = self.get_str(snap, "values")?;
        self.call_value(values_fn, snap, &[], CallMode::Call)
    }

    fn insert_into_rule_list(
        &mut self,
        list_cell: Gc<'gc, JsCell>,
        sheet_cell: Gc<'gc, JsCell>,
        parent_rule: Option<Gc<'gc, JsCell>>,
        mode: NestingMode,
        rule_text: &str,
        index: u32,
    ) -> Result<u32, Fail<'gc>> {
        let len = self.css_rule_list_len(list_cell)?;
        if index > len {
            return Err(self.dom_exception(
                "IndexSizeError",
                "The index provided is greater than the maximum bound",
            ));
        }
        let Some(parsed) = self.parse_single_inserted_rule(rule_text, mode)? else {
            if mode != NestingMode::TopLevel
                && self
                    .parse_single_inserted_rule(rule_text, NestingMode::TopLevel)?
                    .is_some()
            {
                return Err(self.dom_exception(
                    "HierarchyRequestError",
                    "Rule cannot be nested inside a style rule",
                ));
            }
            return Err(self.dom_exception("SyntaxError", "Failed to parse CSS rule"));
        };
        // CSSOM §6.4.3: `@import` cannot follow any rule other than `@import`,
        // and `@namespace` cannot follow any rule other than `@import` or `@namespace`.
        if mode == NestingMode::TopLevel {
            self.validate_top_level_ordering(list_cell, len, index, parsed.kind)?;
        }

        let new_rule = self.alloc_rule_tree(parsed, sheet_cell, parent_rule)?;
        let old_arr = self
            .scope
            .read_field(list_cell, |c| &c.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("CSSRuleList lost its backing array"))?;
        let next_arr = self.new_array()?;
        let next_arr_cell = next_arr
            .cell
            .ok_or_else(|| host("CSSRuleList array missing cell"))?;
        let mut dst = 0u32;
        for i in 0..len {
            if i == index {
                self.create_data_index(next_arr, dst, Val::from_cell(new_rule))?;
                dst = dst.saturating_add(1);
            }
            let existing = self.get_index(Val::from_cell(old_arr), i)?;
            self.create_data_index(next_arr, dst, existing)?;
            dst = dst.saturating_add(1);
        }
        if index == len {
            self.create_data_index(next_arr, dst, Val::from_cell(new_rule))?;
        }
        self.scope
            .mutate_cell(list_cell, |c, token| {
                c.target = token.field(next_arr_cell);
            })
            .map_err(fail_gc)?;
        Ok(index)
    }

    fn validate_top_level_ordering(
        &mut self,
        list_cell: Gc<'gc, JsCell>,
        len: u32,
        index: u32,
        new_kind: u32,
    ) -> Result<(), Fail<'gc>> {
        let Some(arr_cell) = self
            .scope
            .read_field(list_cell, |c| &c.target)
            .map_err(fail_gc)?
        else {
            return Ok(());
        };
        if new_kind == RULE_IMPORT {
            for i in 0..index {
                let r = self.get_index(Val::from_cell(arr_cell), i)?;
                if let Some(rc) = r.cell
                    && !matches!(
                        self.scope.get(rc).map_err(fail_gc)?.primitive_id,
                        RULE_IMPORT | RULE_LAYER_STATEMENT
                    )
                {
                    return Err(self.dom_exception(
                        "HierarchyRequestError",
                        "@import rules must precede all other rules",
                    ));
                }
            }
        } else if new_kind == RULE_NAMESPACE {
            for i in 0..index {
                let r = self.get_index(Val::from_cell(arr_cell), i)?;
                if let Some(rc) = r.cell
                    && !matches!(
                        self.scope.get(rc).map_err(fail_gc)?.primitive_id,
                        RULE_IMPORT | RULE_NAMESPACE | RULE_LAYER_STATEMENT
                    )
                {
                    return Err(self.dom_exception(
                        "InvalidStateError",
                        "@namespace rules must precede style rules",
                    ));
                }
            }
            for i in index..len {
                let r = self.get_index(Val::from_cell(arr_cell), i)?;
                if let Some(rc) = r.cell
                    && self.scope.get(rc).map_err(fail_gc)?.primitive_id == RULE_IMPORT
                {
                    return Err(self.dom_exception(
                        "InvalidStateError",
                        "@namespace rules cannot precede @import rules",
                    ));
                }
            }
        } else {
            for i in index..len {
                let r = self.get_index(Val::from_cell(arr_cell), i)?;
                if let Some(rc) = r.cell
                    && matches!(
                        self.scope.get(rc).map_err(fail_gc)?.primitive_id,
                        RULE_IMPORT | RULE_NAMESPACE
                    )
                {
                    if new_kind == RULE_LAYER_STATEMENT
                        && self.scope.get(rc).map_err(fail_gc)?.primitive_id == RULE_IMPORT
                    {
                        continue;
                    }
                    return Err(self.dom_exception(
                        "HierarchyRequestError",
                        "Rule cannot be inserted before @import or @namespace",
                    ));
                }
            }
        }
        Ok(())
    }

    fn delete_from_rule_list(
        &mut self,
        list_cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<(), Fail<'gc>> {
        let len = self.css_rule_list_len(list_cell)?;
        if index >= len {
            return Err(self.dom_exception(
                "IndexSizeError",
                "The index provided is greater than the maximum bound",
            ));
        }
        let old_arr = self
            .scope
            .read_field(list_cell, |c| &c.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("CSSRuleList lost its backing array"))?;
        let next_arr = self.new_array()?;
        let next_arr_cell = next_arr
            .cell
            .ok_or_else(|| host("CSSRuleList array missing cell"))?;
        let mut dst = 0u32;
        for i in 0..len {
            let item = self.get_index(Val::from_cell(old_arr), i)?;
            if i == index {
                if let Some(removed_cell) = item.cell {
                    self.detach_rule_subtree(removed_cell)?;
                }
            } else {
                self.create_data_index(next_arr, dst, item)?;
                dst = dst.saturating_add(1);
            }
        }
        self.scope
            .mutate_cell(list_cell, |c, token| {
                c.target = token.field(next_arr_cell);
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // CSSRule & subclasses
    // -----------------------------------------------------------------------

    fn require_rule_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_CSS_RULE {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn require_rule_of(
        &mut self,
        this: Val<'gc>,
        pred: impl FnOnce(u32) -> bool,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cell = self.require_rule_cell(this)?;
        let kind = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
        if !pred(kind) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn rule_type_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_cell(this)?;
        let kind = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
        let legacy_type = if kind <= RULE_SUPPORTS { kind } else { 0 };
        Ok(Val::number(f64::from(legacy_type)))
    }

    fn rule_css_text_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_cell(this)?;
        let text = self.serialize_rule_cell(cell)?;
        self.new_string(&text)
    }

    fn rule_parent_rule_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_cell(this)?;
        match self
            .scope
            .read_field(cell, |c| &c.parent)
            .map_err(fail_gc)?
        {
            Some(parent) => Ok(Val::from_cell(parent)),
            None => Ok(Val::null()),
        }
    }

    fn rule_parent_sheet_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_cell(this)?;
        match self.scope.read_field(cell, |c| &c.home).map_err(fail_gc)? {
            Some(sheet) => Ok(Val::from_cell(sheet)),
            None => Ok(Val::null()),
        }
    }

    fn grouping_nesting_mode(
        &mut self,
        rule_cell: Gc<'gc, JsCell>,
    ) -> Result<NestingMode, Fail<'gc>> {
        let mut cursor = Some(rule_cell);
        while let Some(curr) = cursor {
            let kind = self.scope.get(curr).map_err(fail_gc)?.primitive_id;
            if kind == RULE_STYLE {
                return Ok(NestingMode::StyleRule);
            }
            if kind == RULE_SCOPE {
                return Ok(NestingMode::ScopeBody);
            }
            cursor = self
                .scope
                .read_field(curr, |c| &c.parent)
                .map_err(fail_gc)?;
        }
        Ok(NestingMode::TopLevel)
    }

    fn grouping_css_rules_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, is_grouping_rule_kind)?;
        let list = self
            .scope
            .read_field(cell, |c| &c.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("CSSGroupingRule missing CSSRuleList"))?;
        Ok(Val::from_cell(list))
    }

    fn grouping_insert_rule(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let group_cell = self.require_rule_of(this, is_grouping_rule_kind)?;
        let Some(&rule_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let rule_text = self.to_string(rule_arg)?;
        let index = match args.get(1) {
            Some(&idx) if !self.is_undefined(idx) => self.dom_unsigned_long(idx)?,
            _ => 0,
        };
        let list_cell = self
            .scope
            .read_field(group_cell, |c| &c.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("CSSGroupingRule missing CSSRuleList"))?;
        let sheet_cell = match self
            .scope
            .read_field(group_cell, |c| &c.home)
            .map_err(fail_gc)?
        {
            Some(s) => s,
            None => {
                // Detached grouping rule still holds a dummy sheet reference if needed;
                // use `group_cell` only if sheet was detached, then clear `home` on child.
                group_cell
            }
        };
        let mode = self.grouping_nesting_mode(group_cell)?;
        let inserted = self.insert_into_rule_list(
            list_cell,
            sheet_cell,
            Some(group_cell),
            mode,
            &rule_text,
            index,
        )?;
        if sheet_cell.compressed().raw() == group_cell.compressed().raw() {
            if let Some(child_val) = self.css_rule_list_index(list_cell, inserted)?
                && let Some(child_cell) = child_val.cell
            {
                self.scope
                    .mutate_cell(child_cell, |c, _| {
                        c.home = ae_gc::GcField::null();
                    })
                    .map_err(fail_gc)?;
            }
        } else {
            self.flush_sheet(sheet_cell)?;
        }
        Ok(Val::number(f64::from(inserted)))
    }

    fn grouping_delete_rule(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let group_cell = self.require_rule_of(this, is_grouping_rule_kind)?;
        let Some(&idx_arg) = args.first() else {
            return Err(self.type_error("1 argument required, but only 0 present"));
        };
        let index = self.dom_unsigned_long(idx_arg)?;
        let list_cell = self
            .scope
            .read_field(group_cell, |c| &c.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("CSSGroupingRule missing CSSRuleList"))?;
        self.delete_from_rule_list(list_cell, index)?;
        self.cssom_flush_rule_mutation(group_cell)?;
        Ok(Val::undef())
    }

    fn condition_rule_text_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| {
            matches!(k, RULE_MEDIA | RULE_SUPPORTS | RULE_CONTAINER)
        })?;
        let text = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        self.new_string(&text)
    }

    fn media_rule_media_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_MEDIA)?;
        if let Some(existing) = self
            .scope
            .read_field(cell, JsCell::captured_this_field)
            .map_err(fail_gc)?
        {
            return Ok(Val::from_cell(existing));
        }
        let ml = self.alloc_media_list(cell, 1)?;
        self.scope
            .mutate_cell(cell, |c, token| {
                c.extra_mut().captured_this = token.field(ml);
            })
            .map_err(fail_gc)?;
        Ok(Val::from_cell(ml))
    }

    fn media_rule_set_media(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.media_rule_media_getter(this)?;
        self.media_list_set_media_text(ml, value)
    }

    fn style_rule_selector_text(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_STYLE)?;
        let text = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        self.new_string(&text)
    }

    /// `CSSStyleRule.prototype.selectorText` setter (CSSOM §6.4.2 & CSS Nesting 1 §4.3).
    fn style_rule_set_selector_text(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_STYLE)?;
        let raw_sel = self.to_string(value)?;
        let parent_mode = match self
            .scope
            .read_field(cell, |c| &c.parent)
            .map_err(fail_gc)?
        {
            Some(parent_rule) => self.grouping_nesting_mode(parent_rule)?,
            None => NestingMode::TopLevel,
        };
        let tokens = parse_component_values_str(&raw_sel);
        if let Some(normalized) = parse_and_normalize_selector_prelude(&tokens, parent_mode) {
            self.scope
                .mutate_cell(cell, |c, _| {
                    c.name = normalized;
                })
                .map_err(fail_gc)?;
            self.cssom_flush_rule_mutation(cell)?;
        }
        Ok(Val::undef())
    }

    fn rule_style_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| {
            matches!(k, RULE_STYLE | RULE_NESTED_DECLARATIONS | RULE_FONT_FACE)
        })?;
        if let Some(style) = self.scope.read_field(cell, |c| &c.env).map_err(fail_gc)? {
            return Ok(Val::from_cell(style));
        }
        let style = self.alloc_rule_style_declaration(cell)?;
        self.scope
            .mutate_cell(cell, |c, token| {
                c.env = token.field(style);
            })
            .map_err(fail_gc)?;
        Ok(Val::from_cell(style))
    }

    fn rule_set_style(&mut self, this: Val<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let style = self.rule_style_getter(this)?;
        self.style_set_css_text(style, value)
    }

    fn layer_block_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_LAYER_BLOCK)?;
        let name = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        self.new_string(&name)
    }

    fn layer_statement_name_list(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_LAYER_STATEMENT)?;
        let names = self.scope.get(cell).map_err(fail_gc)?.keys_slice().to_vec();
        let arr = self.new_array()?;
        for (i, n) in names.iter().enumerate() {
            let s = self.new_string(n)?;
            let idx = u32::try_from(i).unwrap_or(u32::MAX);
            self.create_data_index(arr, idx, s)?;
        }
        Ok(arr)
    }

    fn scope_bound_getter(
        &mut self,
        this: Val<'gc>,
        bound_idx: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_SCOPE)?;
        let keys = self.scope.get(cell).map_err(fail_gc)?.keys_slice().to_vec();
        let present = keys.get(bound_idx + 2).is_some_and(|f| f == "1");
        if !present {
            return Ok(Val::null());
        }
        let val = keys.get(bound_idx).cloned().unwrap_or_default();
        self.new_string(&val)
    }

    fn property_rule_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_PROPERTY)?;
        let name = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        self.new_string(&name)
    }

    fn property_rule_field(&mut self, this: Val<'gc>, idx: usize) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_PROPERTY)?;
        let val = self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .keys_slice()
            .get(idx)
            .cloned()
            .unwrap_or_default();
        self.new_string(&val)
    }

    fn property_rule_inherits(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_PROPERTY)?;
        let flag = self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .keys_slice()
            .get(1)
            .is_some_and(|v| v == "true");
        Ok(Val::bool(flag))
    }

    fn property_rule_initial_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_PROPERTY)?;
        let keys = self.scope.get(cell).map_err(fail_gc)?.keys_slice().to_vec();
        if keys.get(3).is_some_and(|f| f == "1") {
            let val = keys.get(2).cloned().unwrap_or_default();
            self.new_string(&val)
        } else {
            Ok(Val::null())
        }
    }

    fn namespace_rule_uri(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_NAMESPACE)?;
        let uri = self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .keys_slice()
            .get(1)
            .cloned()
            .unwrap_or_default();
        self.new_string(&uri)
    }

    fn namespace_rule_prefix(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_rule_of(this, |k| k == RULE_NAMESPACE)?;
        let prefix = self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .keys_slice()
            .first()
            .cloned()
            .unwrap_or_default();
        self.new_string(&prefix)
    }

    // -----------------------------------------------------------------------
    // MediaList (CSSOM §6.1)
    // -----------------------------------------------------------------------

    /// `owner_kind`: `0` = `CSSStyleSheet` (`owner.name`), `1` = `CSSMediaRule` (`owner.name`).
    fn alloc_media_list(
        &mut self,
        owner: Gc<'gc, JsCell>,
        owner_kind: u32,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let proto = self.cssom_proto(PROTO_MEDIA_LIST)?;
        self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(proto);
            BRAND_MEDIA_LIST.clone_into(&mut cell.name);
            cell.primitive_id = owner_kind;
            cell.target = token.field(owner);
            cell
        })
    }

    fn require_media_list_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.name != BRAND_MEDIA_LIST {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn media_list_read_text(&mut self, ml_cell: Gc<'gc, JsCell>) -> Result<String, Fail<'gc>> {
        let Some(owner) = self
            .scope
            .read_field(ml_cell, |c| &c.target)
            .map_err(fail_gc)?
        else {
            return Ok(String::new());
        };
        Ok(self.scope.get(owner).map_err(fail_gc)?.name.clone())
    }

    fn media_list_write_text(
        &mut self,
        ml_cell: Gc<'gc, JsCell>,
        new_text: String,
    ) -> Result<(), Fail<'gc>> {
        let owner_kind = self.scope.get(ml_cell).map_err(fail_gc)?.primitive_id;
        let Some(owner) = self
            .scope
            .read_field(ml_cell, |c| &c.target)
            .map_err(fail_gc)?
        else {
            return Ok(());
        };
        self.scope
            .mutate_cell(owner, |c, _| {
                c.name = new_text;
            })
            .map_err(fail_gc)?;
        if owner_kind == 0 {
            self.flush_sheet(owner)
        } else {
            self.cssom_flush_rule_mutation(owner)
        }
    }

    fn media_list_items_vec(&mut self, ml_cell: Gc<'gc, JsCell>) -> Result<Vec<String>, Fail<'gc>> {
        let text = self.media_list_read_text(ml_cell)?;
        if text.trim().is_empty() {
            return Ok(Vec::new());
        }
        let cvs = parse_component_values_str(&text);
        Ok(split_top_level_commas(&cvs)
            .into_iter()
            .map(|part| serialize_component_values(trim_whitespace_slice(part)))
            .filter(|s| !s.is_empty())
            .collect())
    }

    fn media_list_media_text(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.require_media_list_cell(this)?;
        let text = self.media_list_read_text(ml)?;
        self.new_string(&text)
    }

    fn media_list_set_media_text(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.require_media_list_cell(this)?;
        let raw = if self.is_null(value) {
            String::new()
        } else {
            self.to_string(value)?
        };
        let normalized = if raw.trim().is_empty() {
            String::new()
        } else {
            split_top_level_commas(&parse_component_values_str(&raw))
                .into_iter()
                .map(|p| serialize_component_values(trim_whitespace_slice(p)))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        };
        self.media_list_write_text(ml, normalized)?;
        Ok(Val::undef())
    }

    fn media_list_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.require_media_list_cell(this)?;
        let len = u32::try_from(self.media_list_items_vec(ml)?.len()).unwrap_or(u32::MAX);
        Ok(Val::number(f64::from(len)))
    }

    fn media_list_item(&mut self, this: Val<'gc>, index: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.require_media_list_cell(this)?;
        let idx = usize::try_from(self.dom_unsigned_long(index)?).unwrap_or(usize::MAX);
        let items = self.media_list_items_vec(ml)?;
        match items.get(idx) {
            Some(item) => self.new_string(item),
            None => Ok(Val::null()),
        }
    }

    fn media_list_append(
        &mut self,
        this: Val<'gc>,
        medium: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.require_media_list_cell(this)?;
        let med = serialize_component_values(trim_whitespace_slice(&parse_component_values_str(
            &self.to_string(medium)?,
        )));
        let mut items = self.media_list_items_vec(ml)?;
        items.retain(|m| !m.eq_ignore_ascii_case(&med));
        if !med.is_empty() {
            items.push(med);
        }
        self.media_list_write_text(ml, items.join(", "))?;
        Ok(Val::undef())
    }

    fn media_list_delete(
        &mut self,
        this: Val<'gc>,
        medium: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ml = self.require_media_list_cell(this)?;
        let med = serialize_component_values(trim_whitespace_slice(&parse_component_values_str(
            &self.to_string(medium)?,
        )));
        let mut items = self.media_list_items_vec(ml)?;
        let before = items.len();
        items.retain(|m| !m.eq_ignore_ascii_case(&med));
        if items.len() == before {
            return Err(self.dom_exception("NotFoundError", "Medium not found in MediaList"));
        }
        self.media_list_write_text(ml, items.join(", "))?;
        Ok(Val::undef())
    }

    fn element_computed_style_map(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let proto = self
            .get_str(Val::from_cell(cache), PROTO_STYLE_PROP_MAP_RO)?
            .cell
            .ok_or_else(|| host("StylePropertyMapReadOnly prototype missing"))?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(proto);
            "StylePropertyMapReadOnly".clone_into(&mut cell.name);
            cell.text = handle.to_string();
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    fn style_map_element_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let borrowed = self.scope.get(cell).map_err(fail_gc)?;
        if borrowed.name != "StylePropertyMapReadOnly" {
            return Err(self.type_error("Illegal invocation"));
        }
        let raw = borrowed.text.clone();
        raw.parse::<u64>()
            .map_err(|_| self.type_error("Illegal invocation"))
    }

    fn style_property_map_get(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.style_map_element_handle(this)?;
        let Some(&prop_arg) = args.first() else {
            return Err(self.type_error("StylePropertyMapReadOnly.get requires 1 argument"));
        };
        let property = self.to_string(prop_arg)?;
        if !property.starts_with("--")
            && !self.dom_host_call_raw(|h| {
                Ok::<bool, crate::DomHostError>(h.css_supports_declaration(&property, "initial"))
            })?
        {
            return Err(self.type_error(&format!("Invalid property name: {property}")));
        }
        let val = self.dom_host_call(|h| h.typed_om_property_value(handle, &property))?;
        let Some(serialized) = val else {
            return Ok(Val::undef());
        };
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let proto = self
            .get_str(Val::from_cell(cache), PROTO_CSS_STYLE_VALUE)?
            .cell
            .ok_or_else(|| host("CSSStyleValue prototype missing"))?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(proto);
            "CSSStyleValue".clone_into(&mut cell.name);
            cell.text = serialized;
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    fn style_property_map_has(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let got = self.style_property_map_get(this, args)?;
        Ok(Val::bool(!self.is_undefined(got)))
    }

    fn style_property_map_size(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.style_map_element_handle(this)?;
        let names = self.dom_host_call(|h| h.computed_property_names(handle, None))?;
        #[allow(clippy::cast_precision_loss)]
        Ok(Val::number(names.len() as f64))
    }

    fn css_style_value_to_string(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let borrowed = self.scope.get(cell).map_err(fail_gc)?;
        if borrowed.name != "CSSStyleValue" {
            return Err(self.type_error("Illegal invocation"));
        }
        let text = borrowed.text.clone();
        self.new_string(&text)
    }

    fn element_get_animations(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let names = self.dom_host_call(|h| h.active_css_animations(handle))?;
        let arr = self.new_array()?;
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let anim_proto = self
            .get_str(Val::from_cell(cache), "waAnimationProto")?
            .cell;
        for (idx, name) in names.into_iter().enumerate() {
            let anim = self.new_object()?;
            if let Some(anim_cell) = anim.cell {
                if let Some(proto_cell) = anim_proto {
                    self.scope
                        .write_field(anim_cell, |c| &c.proto, Some(proto_cell))
                        .map_err(fail_gc)?;
                }
                let name_val = self.new_string(&name)?;
                self.def_val(
                    anim_cell,
                    &PKey::Str("animationName".into()),
                    name_val,
                    false,
                    true,
                    true,
                )?;
            }
            let idx_u32 = u32::try_from(idx).unwrap_or(u32::MAX);
            self.create_data_index(arr, idx_u32, anim)?;
        }
        Ok(arr)
    }

    fn require_svg_text_content_element(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let ns = self.dom_host_call(|h| h.namespace_uri(handle))?;
        let local = self.dom_host_call(|h| h.local_name(handle))?;
        if ns.as_deref() != Some("http://www.w3.org/2000/svg")
            || !matches!(local.as_str(), "text" | "tspan" | "textPath")
        {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    fn svg_get_number_of_chars(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.require_svg_text_content_element(this)?;
        let count = self.dom_host_call(|h| h.svg_text_char_count(handle))?;
        Ok(Val::number(f64::from(count)))
    }

    fn svg_get_start_pos_of_char(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.require_svg_text_content_element(this)?;
        let Some(&idx_arg) = args.first() else {
            return Err(self.type_error("getStartPositionOfChar requires 1 argument"));
        };
        let n = self.to_number(idx_arg)?;
        let charnum = value::to_uint32(n);
        let (x, y) = self.dom_host_call(|h| h.svg_text_char_start_pos(handle, charnum))?;
        let pt = self.new_object()?;
        if let Some(pt_cell) = pt.cell {
            self.def_val(
                pt_cell,
                &PKey::Str("x".into()),
                Val::number(x),
                false,
                true,
                true,
            )?;
            self.def_val(
                pt_cell,
                &PKey::Str("y".into()),
                Val::number(y),
                false,
                true,
                true,
            )?;
        }
        Ok(pt)
    }
}

impl crate::Realm {
    /// Updates the host pointer position and fires synthetic mouse boundary/move
    /// events without exposing a non-standard global to page scripts.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when a dispatched mouse listener throws.
    pub fn set_pointer_position(&mut self, x: f64, y: f64) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.dom_set_pointer_position(&[Val::number(x), Val::number(y)])
                .map(|_| ())
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }
}

impl<'gc> Interp<'gc> {
    fn dom_set_pointer_position(&mut self, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let x = self.to_number(args.first().copied().unwrap_or_else(Val::undef))?;
        let y = self.to_number(args.get(1).copied().unwrap_or_else(Val::undef))?;
        if x.is_finite() && y.is_finite() {
            let (previous, current) = self.dom_host_call(|h| h.set_pointer_position(x, y))?;
            if previous != current {
                if let Some(previous) = previous {
                    self.dom_fire_pointer_mouse_event(previous, "mouseout", x, y, current)?;
                }
                if let Some(current) = current {
                    self.dom_fire_pointer_mouse_event(current, "mouseover", x, y, previous)?;
                }
            }
            if let Some(current) = current {
                self.dom_fire_pointer_mouse_event(current, "mousemove", x, y, None)?;
            }
        }
        Ok(Val::undef())
    }

    /// Fires one untrusted mouse event produced by the synthetic pointer
    /// position bridge. The event uses the real `MouseEvent` constructor and
    /// dispatch machinery; only its input provenance is synthetic.
    fn dom_fire_pointer_mouse_event(
        &mut self,
        target_handle: u64,
        type_name: &str,
        x: f64,
        y: f64,
        related_handle: Option<u64>,
    ) -> Result<(), Fail<'gc>> {
        let target = self.dom_wrap(target_handle)?;
        let name = self.new_string(type_name)?;
        let init = self.new_object()?;
        self.set_str(init, "bubbles", Val::bool(true), true)?;
        self.set_str(init, "cancelable", Val::bool(true), true)?;
        self.set_str(init, "composed", Val::bool(true), true)?;
        self.set_str(init, "clientX", Val::number(x), true)?;
        self.set_str(init, "clientY", Val::number(y), true)?;
        self.set_str(init, "screenX", Val::number(x), true)?;
        self.set_str(init, "screenY", Val::number(y), true)?;
        self.set_str(init, "button", Val::number(0.0), true)?;
        self.set_str(init, "buttons", Val::number(0.0), true)?;
        let related = match related_handle {
            Some(handle) => self.dom_wrap(handle)?,
            None => Val::null(),
        };
        self.set_str(init, "relatedTarget", related, true)?;
        let event = self.dom_mouse_event_constructor(name, init, Val::undef(), true, 1)?;
        self.dom_dispatch_event(target, event, 1)?;
        Ok(())
    }

    /// Queues asynchronous event-loop tasks for any `<link rel="stylesheet">`
    /// elements connected or mutated by the immediately preceding DOM call.
    ///
    /// Spec: WHATWG HTML §4.2.4 & §4.2.4.11 — stylesheet `load` / `error`
    /// events fire on a queued networking task so listeners attached
    /// synchronously after `appendChild(link)` observe the event.
    pub(crate) fn queue_pending_stylesheet_links(&mut self) {
        let handles = match self.dom_host.as_mut() {
            Some(dom) => dom.take_pending_stylesheet_links(),
            None => return,
        };
        if handles.is_empty() {
            return;
        }
        let Ok(cache) = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map(Val::from_cell)
        else {
            return;
        };
        let Ok(task_fn) = self.get_str(cache, KEY_LINK_LOAD_TASK_FN) else {
            return;
        };
        if task_fn.cell.is_none() {
            return;
        }
        let _ = self.with_native_roots(|vm| {
            let task_fn_root = vm.root_native(task_fn);
            for handle in handles {
                let handle_arg = vm.new_string(&handle.to_string())?;
                vm.queue_event_loop_task(task_fn_root.get(vm), &[handle_arg])?;
            }
            Ok(())
        });
    }

    /// Executes one queued `<link rel="stylesheet">` resource load task and
    /// dispatches `load` or `error` on the `<link>` element.
    ///
    /// Spec: WHATWG HTML §4.2.4.11 ("Link type `stylesheet`").
    fn dom_link_load_task_run(&mut self, handle_val: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Ok(handle) = self.to_string(handle_val)?.parse::<u64>() else {
            return Ok(Val::undef());
        };
        let outcome = self.dom_host_call_raw(|host| host.load_linked_stylesheet(handle))?;
        match outcome {
            crate::LinkedStylesheetOutcome::Skip => {}
            crate::LinkedStylesheetOutcome::Loaded => {
                self.fire_element_load(handle)?;
            }
            crate::LinkedStylesheetOutcome::Failed => {
                self.fire_element_error(handle)?;
            }
        }
        Ok(Val::undef())
    }
}

const fn is_grouping_rule_kind(kind: u32) -> bool {
    matches!(
        kind,
        RULE_STYLE
            | RULE_MEDIA
            | RULE_SUPPORTS
            | RULE_CONTAINER
            | RULE_LAYER_BLOCK
            | RULE_SCOPE
            | RULE_STARTING_STYLE
    )
}
