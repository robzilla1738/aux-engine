use super::super::BuildDiagnostics;
use super::BORDER_STYLE_WORDS;
use super::BoxRect;
use super::CORNER_NAMES;
use super::Corners;
use super::EPS;
use super::Edges;
use super::MAX_DASHES;
use super::Pt;
use super::Radius;
use super::RadiusSpec;
use super::closed_polygon;
use super::fill_item;
use super::gradient;
use super::linear_color;
use super::rect_path;
use super::rounded_rect_path;
use super::shadow::shrink_corners_by_edges;
use crate::display::DisplayItem;
use crate::display::DisplayItemKind;
use crate::properties::EffectNodeId;
use crate::properties::ScrollNodeId;
use crate::properties::TransformNodeId;
use ae_base::NodeSlot;
use ae_css::ComponentValue;
use ae_css::color::CssColor;
use ae_css::color::Rgba;
use ae_css::color::parse_color_from_values;
use ae_css::parser::trim_whitespace_slice;
use ae_css::tokenizer::Token;
use ae_css::values::LengthPercentage;
use ae_css::values::LengthUnit;
use ae_css::values::ValueContext;
use ae_layout::Fragment;
use ae_layout::FragmentKind;
use ae_raster::Path;
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;
/// Resolved border style (CSS Backgrounds 3 §4.2, all 8 visible styles).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::builder) enum BorderStyle {
    Solid,
    Double,
    Dashed,
    Dotted,
    Groove,
    Ridge,
    Inset,
    Outset,
}

/// One paintable border side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct BorderSide {
    pub(super) width: f64,
    pub(super) style: BorderStyle,
    pub(super) color: Rgba,
}

/// A computed `border-*-width` value before it is combined with other sources.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::builder) enum WidthSpec {
    Px(f64),
    /// The `medium` initial value applies.
    Initial,
    Unresolved,
}

/// A computed `border-*-style` or `outline-style` value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::builder) enum StyleSpec {
    Style(BorderStyle),
    /// `none` or `hidden`: the side paints nothing.
    None,
    /// A valid style this phase cannot paint exactly.
    Unsupported,
}

/// A computed `border-*-color` or `outline-color` value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::builder) enum ColorSpec {
    Color(Rgba),
    CurrentColor,
    Unresolved,
}

/// The width, style, and color one `border`/`border-<side>`/`outline` shorthand
/// supplies.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::builder) struct BorderShorthand {
    pub(super) width: WidthSpec,
    pub(super) style: StyleSpec,
    pub(super) color: ColorSpec,
}

/// Resolves the four border sides of a box from longhands and shorthands.
pub(in crate::builder) fn resolve_sides(
    computed: &ComputedStyle,
    diagnostics: &mut BuildDiagnostics,
) -> Edges<Option<BorderSide>> {
    let current = computed.current_color();
    let ctx = gradient::gradient_value_context(computed);
    let border = match computed.get("border") {
        Some(value) => shorthand_or_count(value, current, &ctx, diagnostics),
        None => None,
    };
    let shorthands = SideShorthands {
        border,
        edge_widths: computed
            .get("border-width")
            .and_then(|value| edge_widths(value, &ctx)),
        edge_styles: computed.get("border-style").and_then(edge_styles),
        edge_colors: computed
            .get("border-color")
            .and_then(|value| edge_colors(value, current)),
    };
    let sides: [Option<BorderSide>; 4] =
        std::array::from_fn(|index| resolve_side(computed, index, shorthands, &ctx, diagnostics));
    Edges {
        top: sides[0],
        right: sides[1],
        bottom: sides[2],
        left: sides[3],
    }
}

/// The shorthand values that apply to every side, already split into edges.
#[derive(Debug, Clone, Copy)]
struct SideShorthands {
    border: Option<BorderShorthand>,
    edge_widths: Option<[WidthSpec; 4]>,
    edge_styles: Option<[StyleSpec; 4]>,
    edge_colors: Option<[ColorSpec; 4]>,
}

/// Longhand and `border-<side>` shorthand names, in `[top, right, bottom, left]`
/// order: `(style, width, color, shorthand)`.
const SIDE_PROPERTIES: [(&str, &str, &str, &str); 4] = [
    (
        "border-top-style",
        "border-top-width",
        "border-top-color",
        "border-top",
    ),
    (
        "border-right-style",
        "border-right-width",
        "border-right-color",
        "border-right",
    ),
    (
        "border-bottom-style",
        "border-bottom-width",
        "border-bottom-color",
        "border-bottom",
    ),
    (
        "border-left-style",
        "border-left-width",
        "border-left-color",
        "border-left",
    ),
];

/// Resolves one border side, counting values this phase cannot use.
///
/// Precedence is longhand, then `border-<side>`, then `border-<edge>`, then
/// `border`, then the property's initial value.
fn resolve_side(
    computed: &ComputedStyle,
    index: usize,
    shorthands: SideShorthands,
    ctx: &ValueContext,
    diagnostics: &mut BuildDiagnostics,
) -> Option<BorderSide> {
    let (style_name, width_name, color_name, shorthand_name) = SIDE_PROPERTIES[index];
    let current = computed.current_color();
    let side_shorthand = computed
        .get(shorthand_name)
        .and_then(|value| shorthand_or_count(value, current, ctx, diagnostics));

    let style_spec = computed
        .get(style_name)
        .map(style_spec_from_property)
        .or_else(|| side_shorthand.map(|value| value.style))
        .or_else(|| shorthands.edge_styles.map(|values| values[index]))
        .or_else(|| shorthands.border.map(|value| value.style))
        .unwrap_or(StyleSpec::None);
    let width_spec = computed
        .get(width_name)
        .map(|value| width_spec_from_property(value, ctx))
        .or_else(|| side_shorthand.map(|value| value.width))
        .or_else(|| shorthands.edge_widths.map(|values| values[index]))
        .or_else(|| shorthands.border.map(|value| value.width))
        .unwrap_or(WidthSpec::Initial);
    let color_spec = computed
        .get(color_name)
        .map(|value| color_spec_from_property(value, current))
        .or_else(|| side_shorthand.map(|value| value.color))
        .or_else(|| shorthands.edge_colors.map(|values| values[index]))
        .or_else(|| shorthands.border.map(|value| value.color))
        .unwrap_or(ColorSpec::CurrentColor);

    let style = match style_spec {
        StyleSpec::None => return None,
        StyleSpec::Style(style) => style,
        StyleSpec::Unsupported => {
            diagnostics.unsupported_border_styles += 1;
            return None;
        }
    };
    let width = match width_spec {
        WidthSpec::Px(width) => width.max(0.0),
        WidthSpec::Initial => 3.0,
        WidthSpec::Unresolved => {
            diagnostics.unresolved_borders += 1;
            return None;
        }
    };
    if width <= EPS {
        return None;
    }
    let color = match color_spec {
        ColorSpec::Color(color) => color,
        ColorSpec::CurrentColor => current,
        ColorSpec::Unresolved => {
            diagnostics.unresolved_borders += 1;
            return None;
        }
    };
    if color.a <= 0.0 {
        return None;
    }
    Some(BorderSide {
        width,
        style,
        color,
    })
}

/// Parses a `border`/`border-<side>`/`outline` shorthand, counting a failure.
fn shorthand_or_count(
    value: &PropertyValue,
    current: Rgba,
    ctx: &ValueContext,
    diagnostics: &mut BuildDiagnostics,
) -> Option<BorderShorthand> {
    if let Ok(shorthand) = border_shorthand(value, current, ctx) {
        return Some(shorthand);
    }
    diagnostics.unresolved_borders += 1;
    None
}

/// Parses `<line-width> || <line-style> || <color>` in any order (CSS 2.2
/// §8.5.4). A repeated component makes the value invalid.
pub(in crate::builder) fn border_shorthand(
    value: &PropertyValue,
    current: Rgba,
    ctx: &ValueContext,
) -> Result<BorderShorthand, ()> {
    let owned;
    let values: &[ComponentValue] = match value {
        PropertyValue::Tokens(values) => values,
        PropertyValue::Keyword(keyword) => {
            owned = [tagged_ident(keyword)];
            &owned
        }
        PropertyValue::LengthPercentage(length) => {
            return Ok(BorderShorthand {
                width: width_spec_length(length, ctx),
                style: StyleSpec::None,
                color: ColorSpec::CurrentColor,
            });
        }
        // A bare dynamic color never reaches the `border` shorthand (it computes
        // to deferred tokens instead); reject like `Color`.
        PropertyValue::Percentage(_)
        | PropertyValue::Number(_)
        | PropertyValue::Color(_)
        | PropertyValue::DynamicColor(_) => {
            return Err(());
        }
    };
    let mut width: Option<WidthSpec> = None;
    let mut style: Option<StyleSpec> = None;
    let mut color: Option<ColorSpec> = None;
    for group in value_groups(values) {
        if let [ComponentValue::PreservedToken(Token::Ident(ident))] = group {
            let keyword = ident.to_ascii_lowercase();
            if BORDER_STYLE_WORDS.contains(&keyword.as_str()) {
                set_once(&mut style, style_spec_keyword(&keyword))?;
                continue;
            }
            if matches!(keyword.as_str(), "thin" | "medium" | "thick") {
                set_once(&mut width, width_spec_keyword(&keyword))?;
                continue;
            }
            if let Ok(parsed) = parse_color_from_values(group) {
                set_once(&mut color, color_spec(parsed, current))?;
                continue;
            }
            return Err(());
        }
        if let Ok(parsed) = parse_color_from_values(group) {
            set_once(&mut color, color_spec(parsed, current))?;
            continue;
        }
        if let Ok(length) = LengthPercentage::parse(group) {
            set_once(&mut width, width_spec_length(&length, ctx))?;
            continue;
        }
        return Err(());
    }
    Ok(BorderShorthand {
        width: width.unwrap_or(WidthSpec::Initial),
        style: style.unwrap_or(StyleSpec::None),
        color: color.unwrap_or(ColorSpec::CurrentColor),
    })
}

/// Records `value` in `slot`, rejecting a repeated shorthand component.
fn set_once<T>(slot: &mut Option<T>, value: T) -> Result<(), ()> {
    if slot.is_some() {
        return Err(());
    }
    *slot = Some(value);
    Ok(())
}

/// Wraps a keyword ident as a component value so shorthand helpers can share
/// the token-based parsers.
fn tagged_ident(keyword: &str) -> ComponentValue {
    ComponentValue::PreservedToken(Token::Ident(keyword.to_owned()))
}

/// Splits a value into whitespace-separated component groups.
/// Splits a token slice into individual non-whitespace component values.
///
/// Spec: CSS Syntax 3 §5.3 & CSS Images 3 §3.4 — whitespace is optional between
/// adjacent component values that do not lexically merge (e.g. `rgb(0,0,0)50%`
/// or `var(--c)20.74%` after custom-property substitution).
pub(in crate::builder) fn value_groups(values: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    values
        .iter()
        .enumerate()
        .filter_map(|(index, value)| {
            (!matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
                .then_some(&values[index..=index])
        })
        .collect()
}

/// Expands one to four edge values into `[top, right, bottom, left]` indices.
fn expand_four(count: usize) -> Option<[usize; 4]> {
    match count {
        1 => Some([0, 0, 0, 0]),
        2 => Some([0, 1, 0, 1]),
        3 => Some([0, 1, 2, 1]),
        4 => Some([0, 1, 2, 3]),
        _ => None,
    }
}

/// Applies `parse` to a one-to-four value edge shorthand.
fn four_of<T: Copy>(
    groups: &[&[ComponentValue]],
    parse: impl Fn(&[ComponentValue]) -> T,
) -> Option<[T; 4]> {
    let map = expand_four(groups.len())?;
    Some([
        parse(groups[map[0]]),
        parse(groups[map[1]]),
        parse(groups[map[2]]),
        parse(groups[map[3]]),
    ])
}

/// Expands the `border-width` shorthand into per-edge widths.
pub(in crate::builder) fn edge_widths(
    value: &PropertyValue,
    ctx: &ValueContext,
) -> Option<[WidthSpec; 4]> {
    match value {
        PropertyValue::Keyword(keyword) => Some([width_spec_keyword(keyword); 4]),
        PropertyValue::LengthPercentage(length) => Some([width_spec_length(length, ctx); 4]),
        PropertyValue::Tokens(values) => {
            let groups = value_groups(values);
            four_of(&groups, |group| width_spec_component(group, ctx))
        }
        // `border-*-width` never computes to a color, so a dynamic here only
        // arrives from hand-built styles; treat like an unresolvable width.
        PropertyValue::Percentage(_)
        | PropertyValue::Number(_)
        | PropertyValue::Color(_)
        | PropertyValue::DynamicColor(_) => None,
    }
}

/// Expands the `border-style` shorthand into per-edge styles.
pub(in crate::builder) fn edge_styles(value: &PropertyValue) -> Option<[StyleSpec; 4]> {
    match value {
        PropertyValue::Keyword(keyword) => Some([style_spec_keyword(keyword); 4]),
        PropertyValue::Tokens(values) => {
            let groups = value_groups(values);
            four_of(&groups, style_spec_component)
        }
        _ => None,
    }
}

/// Expands the `border-color` shorthand into per-edge colors.
fn edge_colors(value: &PropertyValue, current: Rgba) -> Option<[ColorSpec; 4]> {
    match value {
        PropertyValue::Color(color) => Some([ColorSpec::Color(*color); 4]),
        PropertyValue::DynamicColor(dynamic) => {
            Some([ColorSpec::Color(dynamic.resolve(current, false)); 4])
        }
        PropertyValue::Keyword(keyword) => Some([color_spec_keyword(keyword); 4]),
        PropertyValue::Tokens(values) => {
            let groups = value_groups(values);
            four_of(&groups, |group| color_spec_component(group, current))
        }
        _ => None,
    }
}

pub(in crate::builder) fn width_spec_from_property(
    value: &PropertyValue,
    ctx: &ValueContext,
) -> WidthSpec {
    match value {
        PropertyValue::Keyword(keyword) => width_spec_keyword(keyword),
        PropertyValue::LengthPercentage(length) => width_spec_length(length, ctx),
        PropertyValue::Number(number) if number.abs() <= EPS => WidthSpec::Px(0.0),
        PropertyValue::Tokens(values) => width_spec_component(values, ctx),
        _ => WidthSpec::Unresolved,
    }
}

fn width_spec_component(component: &[ComponentValue], ctx: &ValueContext) -> WidthSpec {
    if let [ComponentValue::PreservedToken(Token::Ident(ident))] = component {
        return width_spec_keyword(ident);
    }
    match LengthPercentage::parse(component) {
        Ok(length) => width_spec_length(&length, ctx),
        Err(_) => WidthSpec::Unresolved,
    }
}

fn width_spec_keyword(keyword: &str) -> WidthSpec {
    if keyword.eq_ignore_ascii_case("thin") {
        WidthSpec::Px(1.0)
    } else if keyword.eq_ignore_ascii_case("medium") {
        WidthSpec::Px(3.0)
    } else if keyword.eq_ignore_ascii_case("thick") {
        WidthSpec::Px(5.0)
    } else {
        WidthSpec::Unresolved
    }
}

/// Resolves a `<line-width>` length to CSS pixels.
///
/// Spec: CSS Backgrounds 3 §4.3 (`<line-width>` is `<length [0,∞]> | thin | medium | thick`;
/// percentages are invalid) and CSS Values 4 §6, §10 (relative lengths and math functions).
pub(in crate::builder) fn width_spec_length(
    length: &LengthPercentage,
    ctx: &ValueContext,
) -> WidthSpec {
    if matches!(length, LengthPercentage::Percentage(_)) {
        return WidthSpec::Unresolved;
    }
    let no_percent = ValueContext {
        percentage_basis: None,
        ..*ctx
    };
    match length.resolve(&no_percent) {
        Some(px) if px.is_finite() => WidthSpec::Px(px),
        _ => WidthSpec::Unresolved,
    }
}

fn style_spec_from_property(value: &PropertyValue) -> StyleSpec {
    match value {
        PropertyValue::Keyword(keyword) => style_spec_keyword(keyword),
        PropertyValue::Tokens(values) => style_spec_component(values),
        _ => StyleSpec::Unsupported,
    }
}

fn style_spec_component(component: &[ComponentValue]) -> StyleSpec {
    if let [ComponentValue::PreservedToken(Token::Ident(ident))] = component {
        return style_spec_keyword(ident);
    }
    StyleSpec::Unsupported
}

fn style_spec_keyword(keyword: &str) -> StyleSpec {
    let keyword = keyword.to_ascii_lowercase();
    match keyword.as_str() {
        "none" | "hidden" => StyleSpec::None,
        "solid" => StyleSpec::Style(BorderStyle::Solid),
        "double" => StyleSpec::Style(BorderStyle::Double),
        "dashed" => StyleSpec::Style(BorderStyle::Dashed),
        "dotted" => StyleSpec::Style(BorderStyle::Dotted),
        "groove" => StyleSpec::Style(BorderStyle::Groove),
        "ridge" => StyleSpec::Style(BorderStyle::Ridge),
        "inset" => StyleSpec::Style(BorderStyle::Inset),
        "outset" => StyleSpec::Style(BorderStyle::Outset),
        _ => StyleSpec::Unsupported,
    }
}

fn color_spec_from_property(value: &PropertyValue, current: Rgba) -> ColorSpec {
    match value {
        PropertyValue::Color(color) => ColorSpec::Color(*color),
        PropertyValue::DynamicColor(dynamic) => ColorSpec::Color(dynamic.resolve(current, false)),
        PropertyValue::Tokens(values) => color_spec_component(values, current),
        PropertyValue::Keyword(keyword) => color_spec_keyword(keyword),
        _ => ColorSpec::Unresolved,
    }
}

fn color_spec_component(component: &[ComponentValue], current: Rgba) -> ColorSpec {
    match parse_color_from_values(component) {
        Ok(parsed) => color_spec(parsed, current),
        Err(_) => ColorSpec::Unresolved,
    }
}

fn color_spec_keyword(keyword: &str) -> ColorSpec {
    if keyword.eq_ignore_ascii_case("currentcolor") {
        return ColorSpec::CurrentColor;
    }
    match parse_color_from_values(&[tagged_ident(keyword)]) {
        Ok(parsed) => color_spec(parsed, Rgba::BLACK),
        Err(_) => ColorSpec::Unresolved,
    }
}

fn color_spec(parsed: CssColor, current: Rgba) -> ColorSpec {
    match parsed {
        CssColor::CurrentColor => ColorSpec::CurrentColor,
        other => ColorSpec::Color(other.resolve(current, false)),
    }
}

/// Resolves the four `border-radius` corners, normalized against the border box.
pub(in crate::builder) fn resolve_corners(
    computed: &ComputedStyle,
    rect: BoxRect,
    diagnostics: &mut BuildDiagnostics,
) -> Corners {
    let shorthand = if let Some(value) = computed.get("border-radius") {
        if let Ok(corners) = radius_shorthand(value) {
            Some(corners)
        } else {
            diagnostics.unresolved_border_radii += 1;
            None
        }
    } else {
        None
    };
    let ctx = gradient::gradient_value_context(computed);
    let mut corners = Corners::default();
    for (index, name) in CORNER_NAMES.iter().enumerate() {
        let spec = if let Some(value) = computed.get(name) {
            if let Ok(spec) = radius_value(value) {
                Some(spec)
            } else {
                diagnostics.unresolved_border_radii += 1;
                None
            }
        } else {
            shorthand.as_ref().map(|values| values[index].clone())
        };
        let Some((horizontal, vertical)) = spec else {
            continue;
        };
        let resolved = (
            radius_px(&horizontal, rect.width(), &ctx),
            radius_px(&vertical, rect.height(), &ctx),
        );
        let radius = if let (Some(x), Some(y)) = resolved {
            Radius {
                x: x.max(0.0),
                y: y.max(0.0),
            }
        } else {
            diagnostics.unresolved_border_radii += 1;
            Radius::default()
        };
        match index {
            0 => corners.top_left = radius,
            1 => corners.top_right = radius,
            2 => corners.bottom_right = radius,
            _ => corners.bottom_left = radius,
        }
    }
    corners.normalize(rect.width(), rect.height())
}

/// Resolves one `border-*-radius` longhand value.
fn radius_value(value: &PropertyValue) -> Result<RadiusSpec, ()> {
    match value {
        PropertyValue::LengthPercentage(length) => Ok((length.clone(), length.clone())),
        PropertyValue::Percentage(percent) => Ok((
            LengthPercentage::Percentage(*percent),
            LengthPercentage::Percentage(*percent),
        )),
        PropertyValue::Number(number) if number.abs() <= EPS => Ok((
            LengthPercentage::Length(0.0, LengthUnit::Px),
            LengthPercentage::Length(0.0, LengthUnit::Px),
        )),
        PropertyValue::Tokens(values) => {
            let groups = value_groups(values);
            match groups.as_slice() {
                [only] => {
                    let length = LengthPercentage::parse(only).map_err(|_| ())?;
                    Ok((length.clone(), length))
                }
                [horizontal, vertical] => Ok((
                    LengthPercentage::parse(horizontal).map_err(|_| ())?,
                    LengthPercentage::parse(vertical).map_err(|_| ())?,
                )),
                _ => Err(()),
            }
        }
        _ => Err(()),
    }
}

/// Resolves one radius axis to CSS pixels.
///
/// Horizontal percentages resolve against the border-box width and vertical ones
/// against the border-box height (CSS Backgrounds 3 §5.1). Relative lengths and
/// CSS math functions resolve against `ctx` (CSS Values 4 §6, §10).
fn radius_px(length: &LengthPercentage, basis: f64, ctx: &ValueContext) -> Option<f64> {
    let axis_ctx = ValueContext {
        percentage_basis: Some(basis),
        ..*ctx
    };
    length.resolve(&axis_ctx).filter(|px| px.is_finite())
}

/// Parses the `border-radius` shorthand into four corner pairs.
///
/// One to four values expand clockwise from the top-left corner; an optional
/// slash separates the horizontal radii from the vertical ones.
pub(in crate::builder) fn radius_shorthand(value: &PropertyValue) -> Result<[RadiusSpec; 4], ()> {
    let tokens = match value {
        PropertyValue::Tokens(tokens) => tokens,
        PropertyValue::Keyword(_) | PropertyValue::Color(_) => return Err(()),
        _ => {
            let pair = radius_value(value)?;
            return Ok(std::array::from_fn(|_| pair.clone()));
        }
    };
    let trimmed = trim_whitespace_slice(tokens);
    let mut slash = None;
    for (index, component) in trimmed.iter().enumerate() {
        if matches!(component, ComponentValue::PreservedToken(Token::Delim('/'))) {
            if slash.is_some() {
                return Err(());
            }
            slash = Some(index);
        }
    }
    let (horizontal, vertical) = if let Some(index) = slash {
        (
            value_groups(&trimmed[..index]),
            value_groups(&trimmed[index + 1..]),
        )
    } else {
        let groups = value_groups(trimmed);
        (groups.clone(), groups)
    };
    let horizontal_map = expand_four(horizontal.len()).ok_or(())?;
    let vertical_map = expand_four(vertical.len()).ok_or(())?;
    let mut corners: [RadiusSpec; 4] = std::array::from_fn(|_| {
        (
            LengthPercentage::Length(0.0, LengthUnit::Px),
            LengthPercentage::Length(0.0, LengthUnit::Px),
        )
    });
    for index in 0..4 {
        let horizontal =
            LengthPercentage::parse(horizontal[horizontal_map[index]]).map_err(|_| ())?;
        let vertical = LengthPercentage::parse(vertical[vertical_map[index]]).map_err(|_| ())?;
        corners[index] = (horizontal, vertical);
    }
    Ok(corners)
}
/// Paints one solid column rule from `column-rule-color`.
///
/// The initial color is `currentcolor`. A fully transparent color paints
/// nothing and is not an error. Anything else that is not a color is counted.
pub(in crate::builder) fn emit_column_rule(
    fragment: &Fragment,
    slot: NodeSlot,
    computed: &ComputedStyle,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let Some(rect) = BoxRect::from_physical(fragment.rect) else {
        diagnostics.invalid_rects += 1;
        return;
    };
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let Some(rgba) = column_rule_color(computed) else {
        diagnostics.unresolved_column_rules += 1;
        return;
    };
    if rgba.a <= 0.0 {
        return;
    }
    let Some(color) = linear_color(rgba) else {
        diagnostics.unresolved_column_rules += 1;
        return;
    };
    let Some(raster) = rect.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::SolidRect {
            rect: raster,
            color,
        },
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    });
    diagnostics.column_rule_items += 1;
}

fn column_rule_color(computed: &ComputedStyle) -> Option<Rgba> {
    match computed.get("column-rule-color") {
        None => Some(computed.current_color()),
        Some(PropertyValue::Color(rgba)) => Some(*rgba),
        Some(PropertyValue::DynamicColor(dynamic)) => {
            Some(dynamic.resolve(computed.current_color(), false))
        }
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("currentcolor") => {
            Some(computed.current_color())
        }
        Some(_) => None,
    }
}
#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn emit_borders_with_sides(
    kind: &FragmentKind,
    rect: BoxRect,
    corners: Corners,
    sides: Edges<Option<BorderSide>>,
    computed: &ComputedStyle,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let painted = [sides.top, sides.right, sides.bottom, sides.left]
        .iter()
        .flatten()
        .count();
    if painted == 0 {
        return;
    }
    if is_collapsing_table(kind, computed) {
        diagnostics.collapsed_table_borders += 1;
        return;
    }
    let Some(uniform) = uniform_side(sides) else {
        emit_split_borders(rect, sides, corners, slot, diagnostics, items);
        return;
    };
    match uniform.style {
        BorderStyle::Solid => {
            push_ring(
                rect,
                corners,
                uniform.width,
                uniform.color,
                slot,
                diagnostics,
                items,
            );
        }
        BorderStyle::Double => {
            emit_double_ring(rect, corners, uniform, slot, diagnostics, items);
        }
        BorderStyle::Dashed | BorderStyle::Dotted => {
            if !corners.is_zero() {
                // Dashes that follow a corner arc need perimeter dash placement.
                diagnostics.unsupported_border_styles += 1;
                return;
            }
            for band in dash_bands(rect, Edges::all(uniform.width), uniform.style) {
                push_solid_band(band, uniform.color, Count::Border, slot, diagnostics, items);
            }
        }
        BorderStyle::Groove | BorderStyle::Ridge | BorderStyle::Inset | BorderStyle::Outset => {
            emit_bevel_border(
                rect,
                Edges::all(uniform.width),
                uniform.style,
                uniform.color,
                slot,
                diagnostics,
                items,
            );
        }
    }
}

/// Derives darkened and lightened bevel colors for CSS 3D border styles.
fn bevel_colors(color: Rgba) -> (Rgba, Rgba) {
    let scale = |c: f32, factor: f32, lift: f32| (c * factor + lift).clamp(0.0, 1.0);
    let lum = 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b;
    let dark = if lum < 0.15 {
        Rgba {
            r: scale(color.r, 1.0, 0.2),
            g: scale(color.g, 1.0, 0.2),
            b: scale(color.b, 1.0, 0.2),
            a: color.a,
        }
    } else {
        Rgba {
            r: scale(color.r, 0.55, 0.0),
            g: scale(color.g, 0.55, 0.0),
            b: scale(color.b, 0.55, 0.0),
            a: color.a,
        }
    };
    let light = if lum > 0.85 {
        Rgba {
            r: scale(color.r, 0.8, 0.0),
            g: scale(color.g, 0.8, 0.0),
            b: scale(color.b, 0.8, 0.0),
            a: color.a,
        }
    } else {
        Rgba {
            r: scale(color.r, 0.55, 0.45),
            g: scale(color.g, 0.55, 0.45),
            b: scale(color.b, 0.55, 0.45),
            a: color.a,
        }
    };
    if lum < 0.15 || lum > 0.85 {
        (light.min_pair(dark), light.max_pair(dark))
    } else {
        (dark, light)
    }
}

trait RgbaPairOrd {
    fn min_pair(self, other: Rgba) -> Rgba;
    fn max_pair(self, other: Rgba) -> Rgba;
}

impl RgbaPairOrd for Rgba {
    fn min_pair(self, other: Rgba) -> Rgba {
        let la = 0.2126 * self.r + 0.7152 * self.g + 0.0722 * self.b;
        let lb = 0.2126 * other.r + 0.7152 * other.g + 0.0722 * other.b;
        if la <= lb { self } else { other }
    }
    fn max_pair(self, other: Rgba) -> Rgba {
        let la = 0.2126 * self.r + 0.7152 * self.g + 0.0722 * self.b;
        let lb = 0.2126 * other.r + 0.7152 * other.g + 0.0722 * other.b;
        if la >= lb { self } else { other }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_bevel_border(
    rect: BoxRect,
    widths: Edges<f64>,
    style: BorderStyle,
    color: Rgba,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let (dark, light) = bevel_colors(color);
    let inner = rect.inset(widths);
    let push_band = |outer: BoxRect,
                     inner_b: BoxRect,
                     side: Side,
                     rgba: Rgba,
                     items: &mut Vec<DisplayItem>,
                     diag: &mut BuildDiagnostics| {
        if let Some(lin) = linear_color(rgba) {
            let mut builder = Path::builder();
            if closed_polygon(&mut builder, &side_quad(outer, inner_b, side)).is_ok() {
                items.push(fill_item(slot, builder.finish(), lin));
                diag.border_items += 1;
            }
        }
    };
    let (outer_tl, outer_br, inner_tl, inner_br) = match style {
        BorderStyle::Inset => (dark, light, dark, light),
        BorderStyle::Outset => (light, dark, light, dark),
        BorderStyle::Groove => (dark, light, light, dark),
        _ => (light, dark, dark, light),
    };
    if matches!(style, BorderStyle::Groove | BorderStyle::Ridge) {
        let half = Edges {
            top: widths.top * 0.5,
            right: widths.right * 0.5,
            bottom: widths.bottom * 0.5,
            left: widths.left * 0.5,
        };
        let mid = rect.inset(half);
        for (side, oc, ic) in [
            (Side::Top, outer_tl, inner_tl),
            (Side::Right, outer_br, inner_br),
            (Side::Bottom, outer_br, inner_br),
            (Side::Left, outer_tl, inner_tl),
        ] {
            push_band(rect, mid, side, oc, items, diagnostics);
            push_band(mid, inner, side, ic, items, diagnostics);
        }
    } else {
        for (side, c) in [
            (Side::Top, outer_tl),
            (Side::Right, outer_br),
            (Side::Bottom, outer_br),
            (Side::Left, outer_tl),
        ] {
            push_band(rect, inner, side, c, items, diagnostics);
        }
    }
}

/// Whether this box is inside a collapsing table model.
///
/// Spec: CSS 2.2 §17.6.2.1 — the border at a grid line is chosen by conflict
/// resolution across the whole table, so a cell's own computed style is not the
/// painted border. Layout resolves that but keeps the result private.
fn is_collapsing_table(kind: &FragmentKind, computed: &ComputedStyle) -> bool {
    let table_box = matches!(
        kind,
        FragmentKind::Table
            | FragmentKind::TableRowGroup
            | FragmentKind::TableRow
            | FragmentKind::TableCell
    );
    table_box
        && matches!(
            computed.get("border-collapse"),
            Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("collapse")
        )
}

/// Returns the common side when all four sides share one paintable decoration.
fn uniform_side(sides: Edges<Option<BorderSide>>) -> Option<BorderSide> {
    let top = sides.top?;
    if sides.right == sides.top && sides.bottom == sides.top && sides.left == sides.top {
        Some(top)
    } else {
        None
    }
}

/// Emits one mitered trapezoid per side for boxes whose sides differ.
///
/// Spec: CSS 2.2 §8.5.3 — adjacent borders meet along the corner diagonal, which
/// is exactly the shared edge of two neighbouring trapezoids.
fn emit_split_borders(
    rect: BoxRect,
    sides: Edges<Option<BorderSide>>,
    corners: Corners,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let widths = Edges {
        top: sides.top.map_or(0.0, |side| side.width),
        right: sides.right.map_or(0.0, |side| side.width),
        bottom: sides.bottom.map_or(0.0, |side| side.width),
        left: sides.left.map_or(0.0, |side| side.width),
    };
    let inner = rect.inset(widths);
    // Spec: CSS Backgrounds 3 §4.4 & §5.2 — when every painted side is solid
    // with the same color there is no color transition at any corner, so the
    // outer border box minus the inner padding-edge box paints the exact ring
    // (including partial or asymmetric sides with border-radius) without
    // diagonal seam antialiasing.
    let present = [sides.top, sides.right, sides.bottom, sides.left];
    if let Some(first) = present.iter().flatten().next()
        && present
            .iter()
            .flatten()
            .all(|border| border.style == BorderStyle::Solid && border.color == first.color)
    {
        push_ring_item(
            Ring {
                outer: rect,
                outer_corners: corners,
                inner,
                inner_corners: shrink_corners_by_edges(corners, widths),
            },
            first.color,
            Count::Border,
            slot,
            diagnostics,
            items,
        );
        return;
    }
    if !corners.is_zero() {
        diagnostics.unsupported_radius_borders += 1;
        return;
    }
    for (side, border) in [
        (Side::Top, sides.top),
        (Side::Right, sides.right),
        (Side::Bottom, sides.bottom),
        (Side::Left, sides.left),
    ] {
        let Some(border) = border else {
            continue;
        };
        if border.style != BorderStyle::Solid {
            if matches!(
                border.style,
                BorderStyle::Groove | BorderStyle::Ridge | BorderStyle::Inset | BorderStyle::Outset
            ) {
                let (dark, light) = bevel_colors(border.color);
                let top_left = matches!(side, Side::Top | Side::Left);
                let chosen = match border.style {
                    BorderStyle::Inset | BorderStyle::Groove => {
                        if top_left {
                            dark
                        } else {
                            light
                        }
                    }
                    _ => {
                        if top_left {
                            light
                        } else {
                            dark
                        }
                    }
                };
                if let Some(lin) = linear_color(chosen) {
                    let mut builder = Path::builder();
                    if closed_polygon(&mut builder, &side_quad(rect, inner, side)).is_ok() {
                        items.push(fill_item(slot, builder.finish(), lin));
                        diagnostics.border_items += 1;
                        continue;
                    }
                }
            }
            // A split ring needs the uniform ring path to repeat a dash or double
            // band around all four corners.
            diagnostics.unsupported_border_styles += 1;
            continue;
        }
        let Some(color) = linear_color(border.color) else {
            diagnostics.unresolved_borders += 1;
            continue;
        };
        let mut builder = Path::builder();
        if closed_polygon(&mut builder, &side_quad(rect, inner, side)).is_err() {
            diagnostics.invalid_rects += 1;
            continue;
        }
        items.push(fill_item(slot, builder.finish(), color));
        diagnostics.border_items += 1;
    }
}

/// Emits the two bands of a `double` border.
fn emit_double_ring(
    rect: BoxRect,
    corners: Corners,
    side: BorderSide,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let width = side.width;
    if width < 3.0 {
        // Below 3 px the two bands cannot be resolved; the documented rule is a
        // solid border.
        push_ring(rect, corners, width, side.color, slot, diagnostics, items);
        return;
    }
    let third = width / 3.0;
    push_ring(rect, corners, third, side.color, slot, diagnostics, items);
    push_ring_item(
        Ring {
            outer: rect.inset(Edges::all(2.0 * third)),
            outer_corners: corners.shrink(2.0 * third),
            inner: rect.inset(Edges::all(width)),
            inner_corners: corners.shrink(width),
        },
        side.color,
        Count::Border,
        slot,
        diagnostics,
        items,
    );
}

/// Emits one ring between `rect` and `rect` inset by `width`.
fn push_ring(
    rect: BoxRect,
    corners: Corners,
    width: f64,
    color: Rgba,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    push_ring_item(
        Ring {
            outer: rect,
            outer_corners: corners,
            inner: rect.inset(Edges::all(width)),
            inner_corners: corners.shrink(width),
        },
        color,
        Count::Border,
        slot,
        diagnostics,
        items,
    );
}

/// An outer and inner rectangle that bound one painted ring.
#[derive(Debug, Clone, Copy)]
struct Ring {
    outer: BoxRect,
    outer_corners: Corners,
    inner: BoxRect,
    inner_corners: Corners,
}

/// Which diagnostics counter an emitted item belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Count {
    Border,
    Outline,
}

/// Emits one ring item built from an outer and an inner rounded rectangle.
fn push_ring_item(
    ring: Ring,
    color: Rgba,
    count: Count,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let Some(color) = linear_color(color) else {
        match count {
            Count::Border => diagnostics.unresolved_borders += 1,
            Count::Outline => diagnostics.unresolved_outlines += 1,
        }
        return;
    };
    let inner_corners = ring
        .inner_corners
        .normalize(ring.inner.width(), ring.inner.height());
    let mut builder = Path::builder();
    let outer_built = if ring.outer_corners.is_zero() {
        rect_path(&mut builder, ring.outer, true)
    } else {
        rounded_rect_path(&mut builder, ring.outer, ring.outer_corners, true)
    };
    if outer_built.is_err() {
        diagnostics.invalid_rects += 1;
        return;
    }
    if !ring.inner.is_empty() {
        let inner_built = if inner_corners.is_zero() {
            rect_path(&mut builder, ring.inner, false)
        } else {
            rounded_rect_path(&mut builder, ring.inner, inner_corners, false)
        };
        if inner_built.is_err() {
            diagnostics.invalid_rects += 1;
            return;
        }
    }
    items.push(fill_item(slot, builder.finish(), color));
    match count {
        Count::Border => diagnostics.border_items += 1,
        Count::Outline => diagnostics.outline_items += 1,
    }
}

/// Emits one solid dash band.
fn push_solid_band(
    band: BoxRect,
    color: Rgba,
    count: Count,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let Some(color) = linear_color(color) else {
        match count {
            Count::Border => diagnostics.unresolved_borders += 1,
            Count::Outline => diagnostics.unresolved_outlines += 1,
        }
        return;
    };
    let Some(raster) = band.raster() else {
        diagnostics.invalid_rects += 1;
        return;
    };
    if raster.is_empty() {
        return;
    }
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::SolidRect {
            rect: raster,
            color,
        },
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    });
    match count {
        Count::Border => diagnostics.border_items += 1,
        Count::Outline => diagnostics.outline_items += 1,
    }
}

/// The four sides in CSS painting order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

/// Builds the mitered trapezoid of one side.
fn side_quad(outer: BoxRect, inner: BoxRect, side: Side) -> [Pt; 4] {
    let (x0, y0, x1, y1) = (outer.x0, outer.y0, outer.x1, outer.y1);
    let (ix0, iy0, ix1, iy1) = (inner.x0, inner.y0, inner.x1, inner.y1);
    match side {
        Side::Top => [
            Pt::new(x0, y0),
            Pt::new(x1, y0),
            Pt::new(ix1, iy0),
            Pt::new(ix0, iy0),
        ],
        Side::Right => [
            Pt::new(x1, y0),
            Pt::new(x1, y1),
            Pt::new(ix1, iy1),
            Pt::new(ix1, iy0),
        ],
        Side::Bottom => [
            Pt::new(x1, y1),
            Pt::new(x0, y1),
            Pt::new(ix0, iy1),
            Pt::new(ix1, iy1),
        ],
        Side::Left => [
            Pt::new(x0, y1),
            Pt::new(x0, y0),
            Pt::new(ix0, iy0),
            Pt::new(ix0, iy1),
        ],
    }
}

/// Splits the ring around `rect` into dash rectangles for `dotted`/`dashed`.
///
/// The ring is tiled without overlap: the top and bottom bands own the corner
/// squares, and the side bands run between them. Dotted and dashed borders are
/// always painted with one color, so corner ownership is not visible.
fn dash_bands(rect: BoxRect, edges: Edges<f64>, style: BorderStyle) -> Vec<BoxRect> {
    let dotted = style == BorderStyle::Dotted;
    let top = edges.top.max(0.0);
    let right = edges.right.max(0.0);
    let bottom = edges.bottom.max(0.0);
    let left = edges.left.max(0.0);
    let side_start = rect.y0 + top;
    let side_height = rect.y1 - bottom - side_start;
    let mut bands = Vec::new();
    for (start, length) in dash_spans(rect.width(), top, dotted) {
        bands.push(BoxRect {
            x0: rect.x0 + start,
            y0: rect.y0,
            x1: rect.x0 + start + length,
            y1: rect.y0 + top,
        });
    }
    for (start, length) in dash_spans(side_height, right, dotted) {
        bands.push(BoxRect {
            x0: rect.x1 - right,
            y0: side_start + start,
            x1: rect.x1,
            y1: side_start + start + length,
        });
    }
    for (start, length) in dash_spans(rect.width(), bottom, dotted) {
        bands.push(BoxRect {
            x0: rect.x0 + start,
            y0: rect.y1 - bottom,
            x1: rect.x0 + start + length,
            y1: rect.y1,
        });
    }
    for (start, length) in dash_spans(side_height, left, dotted) {
        bands.push(BoxRect {
            x0: rect.x0,
            y0: side_start + start,
            x1: rect.x0 + left,
            y1: side_start + start + length,
        });
    }
    bands
}

/// Fits a whole number of dashes into `extent`, starting and ending with a dash.
///
/// `dotted` uses a 1:1 dash-to-gap ratio near a 2x width pitch; `dashed` uses
/// 3:1 near a 4x width pitch.
pub(in crate::builder) fn dash_spans(extent: f64, unit: f64, dotted: bool) -> Vec<(f64, f64)> {
    if extent <= EPS || unit <= EPS {
        return Vec::new();
    }
    let pitch = if dotted { 2.0 * unit } else { 4.0 * unit };
    let count = (extent / pitch).round().clamp(1.0, MAX_DASHES);
    let step = extent / count;
    let length = if dotted { step * 0.5 } else { step * 0.75 };
    (0..count as usize)
        .map(|index| (index as f64 * step, length))
        .collect()
}

/// Emits the outline item for a box.
///
/// Spec: CSS UI 4 §2 — an outline is painted outside the border box, offset by
/// `outline-offset`, and does not affect layout. The rule details are in the
/// module documentation.
pub(in crate::builder) fn emit_outline(
    rect: BoxRect,
    corners: Corners,
    computed: &ComputedStyle,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let current = computed.current_color();
    let ctx = gradient::gradient_value_context(computed);
    let shorthand = computed.get("outline").and_then(|value| {
        if let Ok(shorthand) = border_shorthand(value, current, &ctx) {
            Some(shorthand)
        } else {
            diagnostics.unresolved_outlines += 1;
            None
        }
    });
    let style_spec = computed
        .get("outline-style")
        .map(style_spec_from_property)
        .or_else(|| shorthand.map(|value| value.style))
        .unwrap_or(StyleSpec::None);
    let width_spec = computed
        .get("outline-width")
        .map(|value| width_spec_from_property(value, &ctx))
        .or_else(|| shorthand.map(|value| value.width))
        .unwrap_or(WidthSpec::Initial);
    let color_spec = computed
        .get("outline-color")
        .map(|value| color_spec_from_property(value, current))
        .or_else(|| shorthand.map(|value| value.color))
        .unwrap_or(ColorSpec::CurrentColor);

    let style = match style_spec {
        StyleSpec::None => return,
        StyleSpec::Style(style) => style,
        StyleSpec::Unsupported => {
            diagnostics.unsupported_border_styles += 1;
            return;
        }
    };
    let width = match width_spec {
        WidthSpec::Px(width) => width.max(0.0),
        WidthSpec::Initial => 3.0,
        WidthSpec::Unresolved => {
            diagnostics.unresolved_outlines += 1;
            return;
        }
    };
    if width <= EPS {
        return;
    }
    let Some(offset) = outline_offset(computed, &ctx) else {
        diagnostics.unresolved_outlines += 1;
        return;
    };
    let color = match color_spec {
        ColorSpec::Color(color) => color,
        ColorSpec::CurrentColor => current,
        ColorSpec::Unresolved => {
            diagnostics.unresolved_outlines += 1;
            return;
        }
    };
    if color.a <= 0.0 {
        return;
    }
    let inner = rect.expand(offset);
    let outer = inner.expand(width);
    // An outline only follows a border radius when the box has one: a square
    // border box keeps square outline corners (CSS UI 4 §2 leaves the outline
    // shape to the UA, and a radius would be a visible deviation here).
    let (inner_corners, outer_corners) = if corners.is_zero() {
        (Corners::default(), Corners::default())
    } else {
        let inner_corners = corners
            .grow(offset)
            .normalize(inner.width(), inner.height());
        let outer_corners = inner_corners
            .grow(width)
            .normalize(outer.width(), outer.height());
        (inner_corners, outer_corners)
    };
    let ring = Ring {
        outer,
        outer_corners,
        inner,
        inner_corners,
    };
    match style {
        BorderStyle::Solid => {
            push_ring_item(ring, color, Count::Outline, slot, diagnostics, items);
        }
        BorderStyle::Double => {
            if width < 3.0 {
                push_ring_item(ring, color, Count::Outline, slot, diagnostics, items);
            } else {
                // Two thirds of the width, separated by the middle third.
                let first_outer = inner.expand(width / 3.0);
                let first_outer_corners = inner_corners
                    .grow(width / 3.0)
                    .normalize(first_outer.width(), first_outer.height());
                push_ring_item(
                    Ring {
                        outer: first_outer,
                        outer_corners: first_outer_corners,
                        inner,
                        inner_corners,
                    },
                    color,
                    Count::Outline,
                    slot,
                    diagnostics,
                    items,
                );
                let second_inner = inner.expand(2.0 * width / 3.0);
                let second_inner_corners = inner_corners
                    .grow(2.0 * width / 3.0)
                    .normalize(second_inner.width(), second_inner.height());
                push_ring_item(
                    Ring {
                        outer,
                        outer_corners,
                        inner: second_inner,
                        inner_corners: second_inner_corners,
                    },
                    color,
                    Count::Outline,
                    slot,
                    diagnostics,
                    items,
                );
            }
        }
        BorderStyle::Dashed | BorderStyle::Dotted => {
            if !corners.is_zero() {
                diagnostics.unresolved_outlines += 1;
                return;
            }
            for band in dash_bands(inner, Edges::all(width), style) {
                push_solid_band(band, color, Count::Outline, slot, diagnostics, items);
            }
        }
        BorderStyle::Groove | BorderStyle::Ridge | BorderStyle::Inset | BorderStyle::Outset => {
            emit_bevel_border(
                outer,
                Edges::all(width),
                style,
                color,
                slot,
                diagnostics,
                items,
            );
        }
    }
}

/// Resolves `outline-offset`, which has no shorthand and is a `<length>`.
///
/// Spec: CSS UI 4 §4.4 — `<length>` (negative values are valid; percentages are
/// invalid) and CSS Values 4 §6, §10 (relative lengths and math functions).
fn outline_offset(computed: &ComputedStyle, ctx: &ValueContext) -> Option<f64> {
    let no_percent = ValueContext {
        percentage_basis: None,
        ..*ctx
    };
    let resolve_length = |length: &LengthPercentage| {
        if matches!(length, LengthPercentage::Percentage(_)) {
            return None;
        }
        length.resolve(&no_percent).filter(|px| px.is_finite())
    };
    match computed.get("outline-offset") {
        None => Some(0.0),
        Some(PropertyValue::LengthPercentage(length)) => resolve_length(length),
        Some(PropertyValue::Number(number)) if number.abs() <= EPS => Some(0.0),
        Some(PropertyValue::Tokens(values)) => LengthPercentage::parse(values)
            .ok()
            .and_then(|length| resolve_length(&length)),
        Some(_) => None,
    }
}
