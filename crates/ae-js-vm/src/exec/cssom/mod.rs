//! CSSOM rule hierarchy, constructible `CSSStyleSheet`, `adoptedStyleSheets`,
//! `CSS.supports` / `CSS.escape`, `Window.matchMedia`, `HTMLElement.innerText`,
//! and live `Window` `[id]` named-element lookup.
//!
//! Spec: CSSOM §6.2–§6.4 & §8.1, CSS Conditional Rules Level 3 §6–§7,
//! CSS Nesting Level 1 §3–§5, CSS Cascade Level 5 §6.4, CSS Cascade Level 6 §3.5,
//! CSSOM View Module §4.2, and WHATWG HTML §3.2.7 & §7.3.3.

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
use std::fmt::Write as _;

mod install;
mod style;

pub(crate) use self::install::*;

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

const RULE_FONT_FEATURE_VALUES: u32 = 14;

// Post-legacy rule discriminants (`CSSRule.prototype.type` returns `0` per CSSOM §6.4.1).
const RULE_NESTED_DECLARATIONS: u32 = 100;

const RULE_LAYER_BLOCK: u32 = 101;

const RULE_LAYER_STATEMENT: u32 = 102;

const RULE_CONTAINER: u32 = 103;

const RULE_SCOPE: u32 = 104;

const RULE_STARTING_STYLE: u32 = 105;

const RULE_PROPERTY: u32 = 106;

const RULE_FONT_PALETTE_VALUES: u32 = 107;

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

const PROTO_FONT_FEATURE_VALUES_RULE: &str = "cssom.fontFeatureValuesProto";

const PROTO_FONT_PALETTE_VALUES_RULE: &str = "cssom.fontPaletteValuesProto";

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

const N_SVG_SET_CURRENT_TIME: u32 = N_CSSOM_BASE + 70;

const N_SVG_GET_CURRENT_TIME: u32 = N_CSSOM_BASE + 71;

const N_SVG_PAUSE_ANIMATIONS: u32 = N_CSSOM_BASE + 72;

const N_SVG_UNPAUSE_ANIMATIONS: u32 = N_CSSOM_BASE + 73;

const N_SVG_ANIMATIONS_PAUSED: u32 = N_CSSOM_BASE + 74;

const N_SVG_BEGIN_ELEMENT: u32 = N_CSSOM_BASE + 75;

const N_SVG_END_ELEMENT: u32 = N_CSSOM_BASE + 76;

const N_DOM_LINK_LOAD_TASK: u32 = N_CSSOM_BASE + 69;

const N_CSSOM_END: u32 = N_SVG_END_ELEMENT;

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
