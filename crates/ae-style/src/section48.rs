//! Strict value validators for CSS properties from the modern rendering surface
//! whose grammars are richer than a single `webref` keyword list or primitive token.
//!
//! Reuses existing typed parsers from `ae-css` (`contain`, `anchor`, `values`, `color`)
//! wherever present. Properties validated here are parsed into the single generated
//! property registry; whether `CSS.supports` / `@supports` reports a property as
//! supported is gated separately by [`crate::properties::property_has_effect`].

use ae_css::color::parse_color_from_values;
use ae_css::parser::{ComponentValue, trim_whitespace_slice};
use ae_css::tokenizer::Token;
use ae_css::values::{LengthPercentage, parse_length};

/// Returns `Some(valid)` when `name` has a dedicated validator in this module.
#[must_use]
pub(crate) fn validate_section48(name: &str, trimmed: &[ComponentValue]) -> Option<bool> {
    Some(match name {
        "perspective-origin" => is_position(trimmed),
        "offset-path" => is_offset_path(trimmed),
        "contain-intrinsic-size" => ae_css::contain::parse_contain_intrinsic_size(trimmed).is_ok(),
        "anchor-name" => ae_css::anchor::parse_anchor_name_property(trimmed).is_ok(),
        "anchor-scope" => is_anchor_scope(trimmed),
        "position-area" => ae_css::anchor::parse_position_area(trimmed).is_ok(),
        "position-anchor" => ae_css::anchor::parse_position_anchor(trimmed).is_ok(),
        "position-try-fallbacks" => ae_css::anchor::parse_position_try_fallbacks(trimmed).is_ok(),
        "position-try-order" => ae_css::anchor::parse_position_try_order(trimmed).is_ok(),
        "position-visibility" => is_position_visibility(trimmed),
        "font-variation-settings" => is_font_variation_settings(trimmed),
        "font-palette" => is_font_palette(trimmed),
        "font-size-adjust" => is_font_size_adjust(trimmed),
        "font-variant-alternates" => is_font_variant_alternates(trimmed),
        "font-variant-east-asian" => is_font_variant_east_asian(trimmed),
        "font-variant-ligatures" => is_font_variant_ligatures(trimmed),
        "font-variant-numeric" => is_font_variant_numeric(trimmed),
        "text-emphasis-style" => is_text_emphasis_style(trimmed),
        "text-underline-position" => is_text_underline_position(trimmed),
        "text-autospace" => is_text_autospace(trimmed),
        "text-spacing-trim" => is_single_ident_in(
            trimmed,
            &[
                "normal",
                "space-all",
                "space-first",
                "trim-start",
                "trim-both",
                "trim-all",
                "auto",
            ],
        ),
        "text-box-edge" => is_text_box_edge(trimmed),
        "text-combine-upright" => is_text_combine_upright(trimmed),
        "text-size-adjust" => is_text_size_adjust(trimmed),
        "hanging-punctuation" => is_hanging_punctuation(trimmed),
        "hyphenate-character" => is_auto_or_string(trimmed),
        "hyphenate-limit-chars" => is_hyphenate_limit_chars(trimmed),
        "hyphenate-limit-lines" => {
            is_single_ident_in(trimmed, &["no-limit"]) || is_non_negative_int(trimmed)
        }
        "initial-letter" => is_initial_letter(trimmed),
        "ruby-position" => is_ruby_position(trimmed),
        "-webkit-line-clamp" => is_single_ident_in(trimmed, &["none"]) || is_positive_int(trimmed),
        "scrollbar-color" => is_scrollbar_color(trimmed),
        "scrollbar-gutter" => is_scrollbar_gutter(trimmed),
        "overflow-clip-margin" => is_overflow_clip_margin(trimmed),
        "scroll-margin" => is_box_lengths(trimmed, false),
        "scroll-padding" => is_box_scroll_padding(trimmed),
        "scroll-padding-top"
        | "scroll-padding-right"
        | "scroll-padding-bottom"
        | "scroll-padding-left"
        | "scroll-padding-block-start"
        | "scroll-padding-block-end"
        | "scroll-padding-inline-start"
        | "scroll-padding-inline-end" => is_scroll_padding_edge(trimmed),
        _ => return None,
    })
}

fn non_ws(values: &[ComponentValue]) -> Vec<&ComponentValue> {
    values
        .iter()
        .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect()
}

fn is_single_ident_in(values: &[ComponentValue], allowed: &[&str]) -> bool {
    matches!(
        trim_whitespace_slice(values),
        [ComponentValue::PreservedToken(Token::Ident(id))]
            if allowed.iter().any(|kw| id.eq_ignore_ascii_case(kw))
    )
}

fn is_ident(value: &ComponentValue) -> Option<&str> {
    match value {
        ComponentValue::PreservedToken(Token::Ident(s)) => Some(s.as_str()),
        _ => None,
    }
}

fn is_dashed_ident(value: &ComponentValue) -> bool {
    is_ident(value).is_some_and(|s| s.starts_with("--") && s.len() > 2)
}

fn is_non_negative_int(values: &[ComponentValue]) -> bool {
    matches!(
        trim_whitespace_slice(values),
        [ComponentValue::PreservedToken(Token::Number {
            int_value: Some(n),
            ..
        })] if *n >= 0
    )
}

fn is_positive_int(values: &[ComponentValue]) -> bool {
    matches!(
        trim_whitespace_slice(values),
        [ComponentValue::PreservedToken(Token::Number {
            int_value: Some(n),
            ..
        })] if *n >= 1
    )
}

fn is_non_negative_lp(value: &ComponentValue) -> bool {
    let Ok(lp) = LengthPercentage::parse(std::slice::from_ref(value)) else {
        return false;
    };
    match lp {
        LengthPercentage::Length(v, _) | LengthPercentage::Percentage(v) => v >= 0.0,
        LengthPercentage::Calc(_) => true,
    }
}

/// Validates `<position>` (CSS Values 4 §4.3) for 1–4 component values.
fn is_position(trimmed: &[ComponentValue]) -> bool {
    let items = non_ws(trimmed);
    let x_kw = |s: &str| s.eq_ignore_ascii_case("left") || s.eq_ignore_ascii_case("right");
    let y_kw = |s: &str| s.eq_ignore_ascii_case("top") || s.eq_ignore_ascii_case("bottom");
    let center = |s: &str| s.eq_ignore_ascii_case("center");
    let is_lp = |v: &ComponentValue| LengthPercentage::parse(std::slice::from_ref(v)).is_ok();
    match items.as_slice() {
        [a] => is_ident(a).is_some_and(|s| x_kw(s) || y_kw(s) || center(s)) || is_lp(a),
        [a, b] => {
            let a_id = is_ident(a);
            let b_id = is_ident(b);
            match (a_id, b_id) {
                (Some(sa), Some(sb)) => {
                    ((x_kw(sa) || center(sa)) && (y_kw(sb) || center(sb)))
                        || ((y_kw(sa) || center(sa)) && (x_kw(sb) || center(sb)))
                }
                (Some(sa), None) => (x_kw(sa) || center(sa)) && is_lp(b),
                (None, Some(sb)) => is_lp(a) && (y_kw(sb) || center(sb)),
                (None, None) => is_lp(a) && is_lp(b),
            }
        }
        [a, b, c] => {
            let a_id = is_ident(a);
            let b_id = is_ident(b);
            let c_id = is_ident(c);
            (a_id.is_some_and(x_kw) && is_lp(b) && c_id.is_some_and(|s| y_kw(s) || center(s)))
                || (a_id.is_some_and(y_kw)
                    && is_lp(b)
                    && c_id.is_some_and(|s| x_kw(s) || center(s)))
                || (a_id.is_some_and(|s| x_kw(s) || center(s))
                    && b_id.is_some_and(y_kw)
                    && is_lp(c))
                || (a_id.is_some_and(|s| y_kw(s) || center(s))
                    && b_id.is_some_and(x_kw)
                    && is_lp(c))
        }
        [a, b, c, d] => {
            let a_id = is_ident(a);
            let c_id = is_ident(c);
            ((a_id.is_some_and(x_kw) && c_id.is_some_and(y_kw))
                || (a_id.is_some_and(y_kw) && c_id.is_some_and(x_kw)))
                && is_lp(b)
                && is_lp(d)
        }
        _ => false,
    }
}

/// Validates `offset-path: none | <offset-path> || <coord-box>` (Motion Path 1 §2.1).
fn is_offset_path(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["none"]) {
        return true;
    }
    let items = non_ws(trimmed);
    if !matches!(items.len(), 1 | 2) {
        return false;
    }
    let mut saw_coord = false;
    let mut saw_path = false;
    for item in items {
        if is_ident(item).is_some_and(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "content-box"
                    | "padding-box"
                    | "border-box"
                    | "fill-box"
                    | "stroke-box"
                    | "view-box"
            )
        }) {
            if saw_coord {
                return false;
            }
            saw_coord = true;
        } else if matches!(item, ComponentValue::PreservedToken(Token::Url(_)))
            || matches!(
                item,
                ComponentValue::Function { name, .. } if matches!(
                    name.to_ascii_lowercase().as_str(),
                    "ray"
                        | "path"
                        | "circle"
                        | "ellipse"
                        | "inset"
                        | "rect"
                        | "xywh"
                        | "polygon"
                        | "url"
                )
            )
        {
            if saw_path {
                return false;
            }
            saw_path = true;
        } else {
            return false;
        }
    }
    saw_coord || saw_path
}

/// Validates `anchor-scope: none | all | <anchor-name>#` (CSS Anchor Positioning 1 §2.5).
fn is_anchor_scope(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["none", "all"]) {
        return true;
    }
    trimmed
        .split(|v| matches!(v, ComponentValue::PreservedToken(Token::Comma)))
        .all(|part| matches!(trim_whitespace_slice(part), [single] if is_dashed_ident(single)))
}

/// Validates `position-visibility: always | [ anchors-valid || anchors-visible || no-overflow ]`
/// (CSS Anchor Positioning 1 §6).
fn is_position_visibility(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["always"]) {
        return true;
    }
    let items = non_ws(trimmed);
    if items.is_empty() {
        return false;
    }
    let mut seen = 0u8;
    for item in items {
        let Some(id) = is_ident(item) else {
            return false;
        };
        let bit = match id.to_ascii_lowercase().as_str() {
            "anchors-valid" | "anchor-valid" => 1,
            "anchors-visible" | "anchor-visible" => 2,
            "no-overflow" => 4,
            _ => return false,
        };
        if seen & bit != 0 {
            return false;
        }
        seen |= bit;
    }
    seen != 0
}

/// Validates `font-variation-settings: normal | [ <opentype-tag> <number> ]#` (CSS Fonts 4 §6.13).
fn is_font_variation_settings(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["normal"]) {
        return true;
    }
    trimmed
        .split(|v| matches!(v, ComponentValue::PreservedToken(Token::Comma)))
        .all(|entry| {
            let [
                ComponentValue::PreservedToken(Token::String(tag)),
                rest @ ..,
            ] = trim_whitespace_slice(entry)
            else {
                return false;
            };
            tag.len() == 4
                && tag.bytes().all(|b| (0x20..=0x7e).contains(&b))
                && matches!(
                    trim_whitespace_slice(rest),
                    [ComponentValue::PreservedToken(Token::Number { .. })]
                )
        })
}

/// Validates `font-palette: normal | light | dark | <dashed-ident> | palette-mix(...)`
/// (CSS Fonts 4 §11).
fn is_font_palette(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["normal", "light", "dark"]) {
        return true;
    }
    match trimmed {
        [single] if is_dashed_ident(single) => true,
        [ComponentValue::Function { name, value }] => {
            name.eq_ignore_ascii_case("palette-mix") && !trim_whitespace_slice(value).is_empty()
        }
        _ => false,
    }
}

/// Validates `font-size-adjust: none | [ metric ]? [ from-font | <number [0,∞]> ]`
/// (CSS Fonts 5 §2.6).
fn is_font_size_adjust(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["none", "from-font"]) {
        return true;
    }
    let items = non_ws(trimmed);
    let check_num_or_from = |v: &ComponentValue| {
        is_ident(v).is_some_and(|s| s.eq_ignore_ascii_case("from-font"))
            || matches!(
                v,
                ComponentValue::PreservedToken(Token::Number { value, .. }) if *value >= 0.0
            )
            || matches!(
                ae_css::values::resolve_math_number_or_percentage(std::slice::from_ref(v)),
                Some((_, false))
            )
    };
    match items.as_slice() {
        [val] => check_num_or_from(val),
        [metric, val] => {
            is_ident(metric).is_some_and(|m| {
                matches!(
                    m.to_ascii_lowercase().as_str(),
                    "ex-height" | "cap-height" | "ch-width" | "ic-width" | "ic-height"
                )
            }) && check_num_or_from(val)
        }
        _ => false,
    }
}

/// Validates `font-variant-alternates` (CSS Fonts 4 §6.9).
fn is_font_variant_alternates(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["normal"]) {
        return true;
    }
    let items = non_ws(trimmed);
    if items.is_empty() {
        return false;
    }
    let mut seen = 0u8;
    for item in items {
        let bit = match item {
            ComponentValue::PreservedToken(Token::Ident(s))
                if s.eq_ignore_ascii_case("historical-forms") =>
            {
                1
            }
            ComponentValue::Function { name, value }
                if !trim_whitespace_slice(value).is_empty() =>
            {
                match name.to_ascii_lowercase().as_str() {
                    "stylistic" => 2,
                    "styleset" => 4,
                    "character-variant" => 8,
                    "swash" => 16,
                    "ornaments" => 32,
                    "annotation" => 64,
                    _ => return false,
                }
            }
            _ => return false,
        };
        if seen & bit != 0 {
            return false;
        }
        seen |= bit;
    }
    seen != 0
}

fn is_keyword_groups(trimmed: &[ComponentValue], groups: &[&[&str]]) -> bool {
    if is_single_ident_in(trimmed, &["normal"]) {
        return true;
    }
    let items = non_ws(trimmed);
    if items.is_empty() {
        return false;
    }
    let mut seen = 0u16;
    for item in items {
        let Some(id) = is_ident(item) else {
            return false;
        };
        let Some(group_idx) = groups
            .iter()
            .position(|g| g.iter().any(|kw| id.eq_ignore_ascii_case(kw)))
        else {
            return false;
        };
        let bit = 1u16 << group_idx;
        if seen & bit != 0 {
            return false;
        }
        seen |= bit;
    }
    seen != 0
}

fn is_font_variant_east_asian(trimmed: &[ComponentValue]) -> bool {
    is_keyword_groups(
        trimmed,
        &[
            &[
                "jis78",
                "jis83",
                "jis90",
                "jis04",
                "simplified",
                "traditional",
            ],
            &["full-width", "proportional-width"],
            &["ruby"],
        ],
    )
}

fn is_font_variant_ligatures(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["none"]) {
        return true;
    }
    is_keyword_groups(
        trimmed,
        &[
            &["common-ligatures", "no-common-ligatures"],
            &["discretionary-ligatures", "no-discretionary-ligatures"],
            &["historical-ligatures", "no-historical-ligatures"],
            &["contextual", "no-contextual"],
        ],
    )
}

fn is_font_variant_numeric(trimmed: &[ComponentValue]) -> bool {
    is_keyword_groups(
        trimmed,
        &[
            &["lining-nums", "oldstyle-nums"],
            &["proportional-nums", "tabular-nums"],
            &["diagonal-fractions", "stacked-fractions"],
            &["ordinal"],
            &["slashed-zero"],
        ],
    )
}

fn is_text_emphasis_style(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["none"]) {
        return true;
    }
    if matches!(trimmed, [ComponentValue::PreservedToken(Token::String(_))]) {
        return true;
    }
    let items = non_ws(trimmed);
    let fill = |s: &str| matches!(s.to_ascii_lowercase().as_str(), "filled" | "open");
    let shape = |s: &str| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "dot" | "circle" | "double-circle" | "triangle" | "sesame"
        )
    };
    match items.as_slice() {
        [a] => is_ident(a).is_some_and(|s| fill(s) || shape(s)),
        [a, b] => match (is_ident(a), is_ident(b)) {
            (Some(sa), Some(sb)) => (fill(sa) && shape(sb)) || (shape(sa) && fill(sb)),
            _ => false,
        },
        _ => false,
    }
}

fn is_text_underline_position(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["auto"]) {
        return true;
    }
    is_keyword_groups(trimmed, &[&["from-font", "under"], &["left", "right"]])
}

fn is_text_autospace(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["normal", "no-autospace", "auto"]) {
        return true;
    }
    is_keyword_groups(
        trimmed,
        &[
            &["ideograph-alpha"],
            &["ideograph-numeric"],
            &["punctuation"],
            &["insert", "replace"],
        ],
    )
}

fn is_text_box_edge(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["auto"]) {
        return true;
    }
    let over = |s: &str| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "text" | "cap" | "ex" | "ideographic" | "ideographic-ink"
        )
    };
    let under = |s: &str| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "text" | "alphabetic" | "ideographic" | "ideographic-ink"
        )
    };
    match non_ws(trimmed).as_slice() {
        [a] => is_ident(a).is_some_and(over),
        [a, b] => is_ident(a).is_some_and(over) && is_ident(b).is_some_and(under),
        _ => false,
    }
}

fn is_text_combine_upright(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["none", "all", "digits"]) {
        return true;
    }
    match non_ws(trimmed).as_slice() {
        [
            a,
            ComponentValue::PreservedToken(Token::Number {
                int_value: Some(n), ..
            }),
        ] => is_ident(a).is_some_and(|s| s.eq_ignore_ascii_case("digits")) && (2..=4).contains(n),
        _ => false,
    }
}

fn is_text_size_adjust(trimmed: &[ComponentValue]) -> bool {
    is_single_ident_in(trimmed, &["auto", "none"])
        || matches!(
            trimmed,
            [ComponentValue::PreservedToken(Token::Percentage { value, .. })] if *value >= 0.0
        )
}

fn is_hanging_punctuation(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["none"]) {
        return true;
    }
    is_keyword_groups(
        trimmed,
        &[&["first"], &["force-end", "allow-end"], &["last"]],
    )
}

fn is_auto_or_string(trimmed: &[ComponentValue]) -> bool {
    is_single_ident_in(trimmed, &["auto"])
        || matches!(trimmed, [ComponentValue::PreservedToken(Token::String(_))])
}

fn is_hyphenate_limit_chars(trimmed: &[ComponentValue]) -> bool {
    let items = non_ws(trimmed);
    if !matches!(items.len(), 1..=3) {
        return false;
    }
    items.iter().all(|v| {
        is_ident(v).is_some_and(|s| s.eq_ignore_ascii_case("auto"))
            || matches!(
                v,
                ComponentValue::PreservedToken(Token::Number {
                    int_value: Some(n),
                    ..
                }) if *n >= 0
            )
    })
}

fn is_initial_letter(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["normal"]) {
        return true;
    }
    let items = non_ws(trimmed);
    let size_ok = |v: &ComponentValue| {
        matches!(
            v,
            ComponentValue::PreservedToken(Token::Number { value, .. }) if *value >= 1.0
        )
    };
    let sink_kw = |v: &ComponentValue| {
        is_ident(v).is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "drop" | "raise"))
    };
    let sink_int = |v: &ComponentValue| {
        matches!(
            v,
            ComponentValue::PreservedToken(Token::Number {
                int_value: Some(n),
                ..
            }) if *n >= 1
        )
    };
    match items.as_slice() {
        [a] => size_ok(a),
        [a, b] => (size_ok(a) && (sink_int(b) || sink_kw(b))) || (sink_kw(a) && size_ok(b)),
        _ => false,
    }
}

fn is_ruby_position(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["inter-character"]) {
        return true;
    }
    is_keyword_groups(trimmed, &[&["alternate"], &["over", "under"]])
}

fn is_scrollbar_color(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["auto"]) {
        return true;
    }
    let items = non_ws(trimmed);
    items.len() == 2
        && items
            .iter()
            .all(|v| parse_color_from_values(std::slice::from_ref(v)).is_ok())
}

fn is_scrollbar_gutter(trimmed: &[ComponentValue]) -> bool {
    if is_single_ident_in(trimmed, &["auto", "stable"]) {
        return true;
    }
    match non_ws(trimmed).as_slice() {
        [a, b] => match (is_ident(a), is_ident(b)) {
            (Some(sa), Some(sb)) => {
                (sa.eq_ignore_ascii_case("stable") && sb.eq_ignore_ascii_case("both-edges"))
                    || (sa.eq_ignore_ascii_case("both-edges") && sb.eq_ignore_ascii_case("stable"))
            }
            _ => false,
        },
        _ => false,
    }
}

fn is_overflow_clip_margin(trimmed: &[ComponentValue]) -> bool {
    let items = non_ws(trimmed);
    if !matches!(items.len(), 1 | 2) {
        return false;
    }
    let mut saw_box = false;
    let mut saw_len = false;
    for item in items {
        if is_ident(item).is_some_and(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "content-box" | "padding-box" | "border-box"
            )
        }) {
            if saw_box {
                return false;
            }
            saw_box = true;
        } else if parse_length(std::slice::from_ref(item)).is_ok() && is_non_negative_lp(item) {
            if saw_len {
                return false;
            }
            saw_len = true;
        } else {
            return false;
        }
    }
    saw_box || saw_len
}

fn is_box_lengths(trimmed: &[ComponentValue], non_negative: bool) -> bool {
    let items = non_ws(trimmed);
    if !matches!(items.len(), 1..=4) {
        return false;
    }
    items.iter().all(|v| {
        parse_length(std::slice::from_ref(v)).is_ok() && (!non_negative || is_non_negative_lp(v))
    })
}

fn is_scroll_padding_edge(trimmed: &[ComponentValue]) -> bool {
    is_single_ident_in(trimmed, &["auto"])
        || matches!(non_ws(trimmed).as_slice(), [single] if is_non_negative_lp(single))
}

fn is_box_scroll_padding(trimmed: &[ComponentValue]) -> bool {
    let items = non_ws(trimmed);
    if !matches!(items.len(), 1..=4) {
        return false;
    }
    items.iter().all(|v| {
        is_ident(v).is_some_and(|s| s.eq_ignore_ascii_case("auto")) || is_non_negative_lp(v)
    })
}
