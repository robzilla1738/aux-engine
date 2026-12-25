//! CSSOM computed-value serialization (`Window.getComputedStyle`).
//!
//! Spec: CSSOM §6.5 (`getComputedStyle`), §6.7.2 (serializing CSS values),
//! CSS Color Level 4 §15, CSS Color Level 5 §3–§6, and CSS Values Level 4 §5.

use ae_css::color::{
    Rgba, serialize_cssom_color_with_context, serialize_cssom_rgba,
    serialize_typed_om_color_with_context,
};
use ae_css::parser::serialize_component_values;
use ae_css::values::{LengthPercentage, ValueContext};

use crate::computed::{ComputedStyle, PropertyValue, initial_value, is_color_property};

/// Sorted canonical CSS property names exposed on a computed `CSSStyleDeclaration`.
pub const CSSOM_COMPUTED_PROPERTIES: &[&str] = &[
    "align-content",
    "align-items",
    "align-self",
    "animation-name",
    "background-color",
    "background-image",
    "block-size",
    "border-bottom-color",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "border-bottom-style",
    "border-bottom-width",
    "border-collapse",
    "border-image-source",
    "border-left-color",
    "border-left-style",
    "border-left-width",
    "border-right-color",
    "border-right-style",
    "border-right-width",
    "border-spacing",
    "border-top-color",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-top-style",
    "border-top-width",
    "bottom",
    "box-shadow",
    "box-sizing",
    "caption-side",
    "caret-color",
    "clear",
    "color",
    "color-scheme",
    "column-count",
    "column-fill",
    "column-gap",
    "column-rule-color",
    "column-rule-style",
    "column-rule-width",
    "column-width",
    "contain",
    "container-name",
    "container-type",
    "content",
    "cursor",
    "direction",
    "display",
    "display-visibility",
    "empty-cells",
    "fill",
    "flex-basis",
    "flex-direction",
    "flex-grow",
    "flex-shrink",
    "flex-wrap",
    "float",
    "flood-color",
    "font-family",
    "font-feature-settings",
    "font-kerning",
    "font-size",
    "font-stretch",
    "font-style",
    "font-variant-alternates",
    "font-variant-caps",
    "font-variant-east-asian",
    "font-variant-emoji",
    "font-variant-ligatures",
    "font-variant-numeric",
    "font-variant-position",
    "font-weight",
    "grid-auto-columns",
    "grid-auto-flow",
    "grid-auto-rows",
    "grid-column-end",
    "grid-column-start",
    "grid-row-end",
    "grid-row-start",
    "grid-template-columns",
    "grid-template-rows",
    "height",
    "image-orientation",
    "inline-size",
    "inset-block-end",
    "inset-block-start",
    "inset-inline-end",
    "inset-inline-start",
    "isolation",
    "justify-content",
    "justify-items",
    "justify-self",
    "left",
    "letter-spacing",
    "lighting-color",
    "line-height",
    "list-style-image",
    "list-style-position",
    "list-style-type",
    "margin-block-end",
    "margin-block-start",
    "margin-bottom",
    "margin-inline-end",
    "margin-inline-start",
    "margin-left",
    "margin-right",
    "margin-top",
    "max-block-size",
    "max-height",
    "max-inline-size",
    "max-width",
    "min-block-size",
    "min-height",
    "min-inline-size",
    "min-width",
    "opacity",
    "order",
    "orphans",
    "outline-color",
    "outline-offset",
    "outline-style",
    "outline-width",
    "overflow-wrap",
    "overflow-x",
    "overflow-y",
    "padding-block-end",
    "padding-block-start",
    "padding-bottom",
    "padding-inline-end",
    "padding-inline-start",
    "padding-left",
    "padding-right",
    "padding-top",
    "perspective",
    "pointer-events",
    "position",
    "reading-flow",
    "reading-order",
    "quotes",
    "resize",
    "right",
    "row-gap",
    "stop-color",
    "stroke",
    "stroke-width",
    "tab-size",
    "rotate",
    "scale",
    "table-layout",
    "text-align",
    "text-align-last",
    "text-decoration-color",
    "text-decoration-line",
    "text-decoration-style",
    "text-decoration-thickness",
    "text-emphasis-color",
    "text-indent",
    "text-shadow",
    "text-transform",
    "top",
    "transform",
    "translate",
    "unicode-bidi",
    "user-select",
    "vertical-align",
    "visibility",
    "white-space",
    "widows",
    "width",
    "word-break",
    "word-spacing",
    "writing-mode",
    "z-index",
];

fn format_number(n: f64) -> String {
    if !n.is_finite() || n.abs() < 1e-7 {
        return "0".to_owned();
    }
    let rounded = (n * 1_000_000.0).round() / 1_000_000.0;
    if (rounded - rounded.round()).abs() < 1e-7 {
        format!("{:.0}", rounded.round())
    } else {
        let mut s = format!("{rounded:.6}");
        while s.contains('.') && (s.ends_with('0') || s.ends_with('.')) {
            s.pop();
        }
        s
    }
}

fn format_px(px: f64) -> String {
    format!("{}px", format_number(px))
}

fn value_context(
    font_px: f64,
    root_px: f64,
    viewport: (f64, f64),
    root_metrics: ae_css::values::RootFontMetrics,
) -> ValueContext {
    let mut ctx = ValueContext::with_viewport(viewport.0, viewport.1);
    ctx.font_size = font_px;
    ctx.root_font_size = root_px;
    ctx.line_height = font_px * 1.2;
    ctx.root_line_height = root_px * 1.2;
    ctx.root_metrics = root_metrics;
    ctx
}

fn serialize_length_percentage(
    lp: &LengthPercentage,
    font_px: f64,
    root_px: f64,
    viewport: (f64, f64),
    root_metrics: ae_css::values::RootFontMetrics,
) -> String {
    let ctx = value_context(font_px, root_px, viewport, root_metrics);
    match lp {
        LengthPercentage::Length(v, unit) => format_px(unit.resolve_px(*v, &ctx)),
        LengthPercentage::Percentage(p) => format!("{}%", format_number(*p)),
        LengthPercentage::Calc(calc) => {
            if let Some(pct) = calc.resolve_percentage() {
                format!("{}%", format_number(pct))
            } else if let Some(px) = calc.resolve_length(&ctx) {
                format_px(px)
            } else {
                format!("calc({calc:?})")
            }
        }
    }
}

fn box_four(values: [String; 4]) -> String {
    let [t, r, b, l] = values;
    if r == l {
        if t == b {
            if t == r { t } else { format!("{t} {r}") }
        } else {
            format!("{t} {r} {b}")
        }
    } else {
        format!("{t} {r} {b} {l}")
    }
}

#[allow(clippy::match_same_arms)]
fn cssom_fallback_initial(name: &str) -> Option<&'static str> {
    Some(match name {
        "align-content" | "align-items" | "align-self" | "justify-content" | "justify-items"
        | "justify-self" | "row-gap" | "column-gap" => "normal",
        "animation-name"
        | "background-image"
        | "border-image-source"
        | "box-shadow"
        | "column-rule-style"
        | "container-name"
        | "max-block-size"
        | "max-height"
        | "max-inline-size"
        | "max-width"
        | "outline-style"
        | "quotes"
        | "text-decoration-line"
        | "text-shadow" => "none",
        "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style" => {
            "none"
        }
        "border-top-left-radius"
        | "border-top-right-radius"
        | "border-bottom-right-radius"
        | "border-bottom-left-radius"
        | "margin-top"
        | "margin-right"
        | "margin-bottom"
        | "margin-left"
        | "margin-block-start"
        | "margin-block-end"
        | "margin-inline-start"
        | "margin-inline-end"
        | "min-width"
        | "min-height"
        | "min-inline-size"
        | "min-block-size"
        | "outline-offset"
        | "padding-top"
        | "padding-right"
        | "padding-bottom"
        | "padding-left"
        | "padding-block-start"
        | "padding-block-end"
        | "padding-inline-start"
        | "padding-inline-end"
        | "text-indent" => "0px",
        "color-scheme"
        | "container-type"
        | "font-feature-settings"
        | "font-language-override"
        | "font-variant-alternates"
        | "font-variant-caps"
        | "font-variant-east-asian"
        | "font-variant-emoji"
        | "font-variant-ligatures"
        | "font-variant-numeric"
        | "font-variant-position"
        | "font-variation-settings"
        | "overflow-wrap"
        | "word-break" => "normal",
        "column-count"
        | "column-width"
        | "flex-basis"
        | "font-kerning"
        | "grid-auto-columns"
        | "grid-auto-rows"
        | "grid-column-end"
        | "grid-column-start"
        | "grid-row-end"
        | "grid-row-start"
        | "inset-block-end"
        | "inset-block-start"
        | "inset-inline-end"
        | "inset-inline-start"
        | "text-align-last"
        | "text-decoration-thickness" => "auto",
        "column-fill" => "balance",
        "fill" => "rgb(0, 0, 0)",
        "flex-grow" | "order" => "0",
        "flex-shrink" => "1",
        "flood-color" | "stop-color" => "rgb(0, 0, 0)",
        "font-family" => "serif",
        "font-stretch" => "100%",
        "font-weight" => "400",
        "grid-auto-flow" => "row",
        "grid-template-columns" | "grid-template-rows" => "none",
        "lighting-color" => "rgb(255, 255, 255)",
        "orphans" | "widows" => "2",
        "perspective" | "stroke" => "none",
        "stroke-width" => "1px",
        "tab-size" => "8",
        "text-decoration-style" => "solid",
        "writing-mode" => "horizontal-tb",
        _ => return None,
    })
}

impl ComputedStyle {
    /// Element's computed `font-size` in CSS pixels (defaults to `16px` for `medium`).
    #[must_use]
    pub fn computed_font_size_px(&self, root_font_px: f64, viewport: (f64, f64)) -> f64 {
        let ctx = value_context(
            16.0,
            root_font_px,
            viewport,
            self.root_metrics().unwrap_or_default(),
        );
        match self.properties.get("font-size") {
            Some(PropertyValue::LengthPercentage(LengthPercentage::Length(v, unit))) => {
                unit.resolve_px(*v, &ctx)
            }
            Some(PropertyValue::LengthPercentage(LengthPercentage::Calc(calc))) => {
                calc.resolve_length(&ctx).unwrap_or(16.0)
            }
            Some(PropertyValue::Keyword(kw)) => match kw.as_str() {
                "xx-small" => 9.0,
                "x-small" => 10.0,
                "small" => 13.0,
                "large" => 18.0,
                "x-large" => 24.0,
                "xx-large" => 32.0,
                "xxx-large" => 48.0,
                _ => 16.0,
            },
            _ => 16.0,
        }
    }

    /// Names of all CSS properties exposed on `getComputedStyle(element)` in CSSOM order.
    #[must_use]
    pub fn cssom_property_names(&self) -> Vec<String> {
        let mut out: Vec<String> = CSSOM_COMPUTED_PROPERTIES
            .iter()
            .map(|&name| name.to_owned())
            .collect();
        let mut custom: Vec<&String> = self
            .custom_properties
            .keys()
            .filter(|k| !k.starts_with("--ae-"))
            .collect();
        custom.sort();
        for key in custom {
            out.push(key.clone());
        }
        out
    }

    /// Serializes one computed CSS property (longhand, shorthand, or `--*` custom property)
    /// for `Window.getComputedStyle(element)`.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn cssom_property_value(
        &self,
        property: &str,
        root_font_px: f64,
        viewport: (f64, f64),
    ) -> String {
        if property.starts_with("--") {
            if property.starts_with("--ae-") {
                return String::new();
            }
            return self
                .custom_properties
                .get(property)
                .map(|tokens| serialize_component_values(tokens).trim().to_owned())
                .unwrap_or_default();
        }
        let name = property.to_ascii_lowercase();
        let name = name.as_str();

        // Common 4-side & 2-axis shorthands (CSSOM §6.7.2).
        match name {
            "font-variant" => {
                let values = crate::font_variant::FONT_VARIANT_LONGHANDS
                    .map(|name| self.cssom_property_value(name, root_font_px, viewport));
                return crate::font_variant::serialize_font_variant(&values);
            }
            "margin" => {
                return box_four([
                    self.cssom_property_value("margin-top", root_font_px, viewport),
                    self.cssom_property_value("margin-right", root_font_px, viewport),
                    self.cssom_property_value("margin-bottom", root_font_px, viewport),
                    self.cssom_property_value("margin-left", root_font_px, viewport),
                ]);
            }
            "padding" => {
                return box_four([
                    self.cssom_property_value("padding-top", root_font_px, viewport),
                    self.cssom_property_value("padding-right", root_font_px, viewport),
                    self.cssom_property_value("padding-bottom", root_font_px, viewport),
                    self.cssom_property_value("padding-left", root_font_px, viewport),
                ]);
            }
            "border-color" => {
                return box_four([
                    self.cssom_property_value("border-top-color", root_font_px, viewport),
                    self.cssom_property_value("border-right-color", root_font_px, viewport),
                    self.cssom_property_value("border-bottom-color", root_font_px, viewport),
                    self.cssom_property_value("border-left-color", root_font_px, viewport),
                ]);
            }
            "border-style" => {
                return box_four([
                    self.cssom_property_value("border-top-style", root_font_px, viewport),
                    self.cssom_property_value("border-right-style", root_font_px, viewport),
                    self.cssom_property_value("border-bottom-style", root_font_px, viewport),
                    self.cssom_property_value("border-left-style", root_font_px, viewport),
                ]);
            }
            "border-width" => {
                return box_four([
                    self.cssom_property_value("border-top-width", root_font_px, viewport),
                    self.cssom_property_value("border-right-width", root_font_px, viewport),
                    self.cssom_property_value("border-bottom-width", root_font_px, viewport),
                    self.cssom_property_value("border-left-width", root_font_px, viewport),
                ]);
            }
            "inset" => {
                return box_four([
                    self.cssom_property_value("top", root_font_px, viewport),
                    self.cssom_property_value("right", root_font_px, viewport),
                    self.cssom_property_value("bottom", root_font_px, viewport),
                    self.cssom_property_value("left", root_font_px, viewport),
                ]);
            }
            "overflow" => {
                let ox = self.cssom_property_value("overflow-x", root_font_px, viewport);
                let oy = self.cssom_property_value("overflow-y", root_font_px, viewport);
                return if ox == oy { ox } else { format!("{ox} {oy}") };
            }
            "gap" => {
                let rg = self.cssom_property_value("row-gap", root_font_px, viewport);
                let cg = self.cssom_property_value("column-gap", root_font_px, viewport);
                return if rg == cg { rg } else { format!("{rg} {cg}") };
            }
            _ => {}
        }

        // Border/outline/column-rule width depends on the corresponding `*-style`
        // (CSS Backgrounds 3 §3.3 & CSS UI 4 §4.1: `none` or `hidden` computes width to `0px`).
        if let Some(style_prop) = match name {
            "border-top-width" => Some("border-top-style"),
            "border-right-width" => Some("border-right-style"),
            "border-bottom-width" => Some("border-bottom-style"),
            "border-left-width" => Some("border-left-style"),
            "outline-width" => Some("outline-style"),
            "column-rule-width" => Some("column-rule-style"),
            _ => None,
        } {
            let line_style = self
                .properties
                .get(style_prop)
                .map_or_else(|| "none".to_owned(), PropertyValue::serialize);
            if matches!(line_style.as_str(), "none" | "hidden") {
                return "0px".to_owned();
            }
            if !self.properties.contains_key(name) {
                return "3px".to_owned();
            }
        }

        if name == "list-style-image" {
            return self.list_image_css_text();
        }

        let font_px = self.computed_font_size_px(root_font_px, viewport);
        if name == "font-size" {
            return format_px(font_px);
        }
        if name == "font-weight"
            && let Some(PropertyValue::Keyword(kw)) = self.properties.get("font-weight")
        {
            return match kw.as_str() {
                "normal" => "400".to_owned(),
                "bold" => "700".to_owned(),
                other => other.to_owned(),
            };
        }

        // Color properties: prefer CSS Color 4/5 token-backed serialization so modern color
        // spaces (`color()`, `lab()`, `lch()`, `oklab()`, `oklch()`, `color-mix()`, relative
        // colors) and `light-dark()` / `currentcolor` serialize per CSS Color 4 §15.
        if is_color_property(name) {
            let font_px = self.computed_font_size_px(root_font_px, viewport);
            let ctx = value_context(
                font_px,
                root_font_px,
                viewport,
                self.root_metrics().unwrap_or_default(),
            );
            let current = self.current_color();
            let current_tokens = (name != "color")
                .then(|| self.cssom_color_tokens.get("color").map(Vec::as_slice))
                .flatten();
            if let Some(tokens) = self.cssom_color_tokens.get(name)
                && let Some(serialized) = serialize_cssom_color_with_context(
                    tokens,
                    current,
                    current_tokens,
                    self.dark_color_scheme,
                    &ctx,
                )
            {
                return serialized;
            }
            match self.properties.get(name) {
                Some(PropertyValue::Color(rgba)) => return serialize_cssom_rgba(*rgba),
                Some(PropertyValue::DynamicColor(dynamic)) => {
                    return serialize_cssom_rgba(dynamic.resolve_with_context(
                        current,
                        self.dark_color_scheme,
                        &ctx,
                    ));
                }
                Some(PropertyValue::Keyword(kw)) if kw == "currentcolor" => {
                    if let Some(ct) = current_tokens
                        && let Some(serialized) = serialize_cssom_color_with_context(
                            ct,
                            current,
                            None,
                            self.dark_color_scheme,
                            &ctx,
                        )
                    {
                        return serialized;
                    }
                    return serialize_cssom_rgba(current);
                }
                _ => {}
            }
            return match initial_value(name) {
                Some(PropertyValue::Color(rgba)) => {
                    if name == "color" && self.dark_color_scheme {
                        serialize_cssom_rgba(Rgba::WHITE)
                    } else {
                        serialize_cssom_rgba(rgba)
                    }
                }
                Some(PropertyValue::Keyword(kw)) if kw == "currentcolor" => {
                    if let Some(ct) = current_tokens
                        && let Some(serialized) = serialize_cssom_color_with_context(
                            ct,
                            current,
                            None,
                            self.dark_color_scheme,
                            &ctx,
                        )
                    {
                        return serialized;
                    }
                    serialize_cssom_rgba(current)
                }
                _ => cssom_fallback_initial(name)
                    .unwrap_or("rgb(0, 0, 0)")
                    .to_owned(),
            };
        }

        let root_metrics = self.root_metrics().unwrap_or_default();
        if let Some(val) = self.properties.get(name) {
            return Self::serialize_non_color_value(
                name,
                val,
                font_px,
                root_font_px,
                viewport,
                root_metrics,
            );
        }

        if let Some(init) = initial_value(name) {
            return Self::serialize_non_color_value(
                name,
                &init,
                font_px,
                root_font_px,
                viewport,
                root_metrics,
            );
        }

        cssom_fallback_initial(name).unwrap_or("").to_owned()
    }

    fn serialize_non_color_value(
        name: &str,
        value: &PropertyValue,
        font_px: f64,
        root_font_px: f64,
        viewport: (f64, f64),
        root_metrics: ae_css::values::RootFontMetrics,
    ) -> String {
        match value {
            PropertyValue::Keyword(kw) => {
                if matches!(
                    name,
                    "border-top-width"
                        | "border-right-width"
                        | "border-bottom-width"
                        | "border-left-width"
                        | "outline-width"
                        | "column-rule-width"
                ) {
                    match kw.as_str() {
                        "thin" => return "1px".to_owned(),
                        "medium" => return "3px".to_owned(),
                        "thick" => return "5px".to_owned(),
                        _ => {}
                    }
                }
                kw.clone()
            }
            PropertyValue::Color(rgba) => serialize_cssom_rgba(*rgba),
            PropertyValue::DynamicColor(dyn_c) => {
                serialize_cssom_rgba(dyn_c.resolve(Rgba::BLACK, false))
            }
            PropertyValue::Number(n) => format_number(*n),
            PropertyValue::Percentage(p) => format!("{}%", format_number(*p)),
            PropertyValue::LengthPercentage(lp) => {
                serialize_length_percentage(lp, font_px, root_font_px, viewport, root_metrics)
            }
            PropertyValue::Tokens(tokens) => {
                if name == "font-family" {
                    let filtered: Vec<_> = ae_css::parser::split_top_level_commas(tokens)
                        .into_iter()
                        .filter(|part| {
                            !matches!(
                                ae_css::parser::trim_whitespace_slice(part),
                                [ae_css::parser::ComponentValue::PreservedToken(
                                    ae_css::tokenizer::Token::String(s)
                                )] if s.starts_with("__ae_ff_")
                            )
                        })
                        .map(|part| {
                            serialize_component_values(ae_css::parser::trim_whitespace_slice(part))
                        })
                        .collect();
                    return filtered.join(", ");
                }
                if name == "transform" {
                    let ctx = value_context(font_px, root_font_px, viewport, root_metrics);
                    if let Some(serialized) = serialize_cssom_transform(tokens, &ctx) {
                        return serialized;
                    }
                }
                serialize_component_values(tokens).trim().to_owned()
            }
        }
    }

    /// Serializes one computed CSS property for CSS Typed OM (`Element.computedStyleMap()`).
    ///
    /// Unlike `Window.getComputedStyle(element)` (which returns resolved `rgb()`/`color()`
    /// values), CSS Typed OM exposes computed values — keeping `currentcolor` unresolved
    /// inside relative color syntax while resolving `light-dark()` and system colors.
    #[must_use]
    pub fn typed_om_property_value(
        &self,
        property: &str,
        root_font_px: f64,
        viewport: (f64, f64),
    ) -> Option<String> {
        if property.starts_with("--") {
            if property.starts_with("--ae-") {
                return None;
            }
            return self
                .custom_properties
                .get(property)
                .map(|tokens| serialize_component_values(tokens).trim().to_owned());
        }
        let lower = property.to_ascii_lowercase();
        let name = lower.as_str();
        if !crate::properties::is_known_property(name) {
            return None;
        }
        if is_color_property(name) {
            let font_px = self.computed_font_size_px(root_font_px, viewport);
            let ctx = value_context(
                font_px,
                root_font_px,
                viewport,
                self.root_metrics().unwrap_or_default(),
            );
            let current = self.current_color();
            let current_tokens = (name != "color")
                .then(|| self.cssom_color_tokens.get("color").map(Vec::as_slice))
                .flatten();
            if let Some(tokens) = self.cssom_color_tokens.get(name)
                && let Some(serialized) = serialize_typed_om_color_with_context(
                    tokens,
                    current,
                    current_tokens,
                    self.dark_color_scheme,
                    &ctx,
                )
            {
                return Some(serialized);
            }
            match self.properties.get(name) {
                Some(PropertyValue::Keyword(kw)) if kw == "currentcolor" => {
                    return Some("currentcolor".to_owned());
                }
                Some(PropertyValue::DynamicColor(ae_css::color::CssColor::CurrentColor)) => {
                    return Some("currentcolor".to_owned());
                }
                Some(PropertyValue::Color(rgba)) => {
                    return Some(serialize_cssom_rgba(*rgba));
                }
                _ => {}
            }
            if !self.properties.contains_key(name)
                && let Some(PropertyValue::Keyword(kw)) = initial_value(name)
                && kw == "currentcolor"
            {
                return Some("currentcolor".to_owned());
            }
        }
        Some(self.cssom_property_value(name, root_font_px, viewport))
    }
}

const MAT4_IDENTITY: [f64; 16] = [
    1.0, 0.0, 0.0, 0.0, // col 0
    0.0, 1.0, 0.0, 0.0, // col 1
    0.0, 0.0, 1.0, 0.0, // col 2
    0.0, 0.0, 0.0, 1.0, // col 3
];

fn mul_mat4(a: [f64; 16], b: [f64; 16]) -> [f64; 16] {
    let mut out = [0.0; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

fn mat4_2d(a: f64, b: f64, c: f64, d: f64, tx: f64, ty: f64) -> [f64; 16] {
    [
        a, b, 0.0, 0.0, // col 0
        c, d, 0.0, 0.0, // col 1
        0.0, 0.0, 1.0, 0.0, // col 2
        tx, ty, 0.0, 1.0, // col 3
    ]
}

fn parse_transform_number(slice: &[ae_css::parser::ComponentValue]) -> Option<f64> {
    match ae_css::parser::trim_whitespace_slice(slice) {
        [
            ae_css::parser::ComponentValue::PreservedToken(ae_css::tokenizer::Token::Number {
                value,
                ..
            }),
        ] if value.is_finite() => Some(*value),
        _ => None,
    }
}

fn parse_transform_scale(slice: &[ae_css::parser::ComponentValue]) -> Option<f64> {
    match ae_css::parser::trim_whitespace_slice(slice) {
        [
            ae_css::parser::ComponentValue::PreservedToken(ae_css::tokenizer::Token::Number {
                value,
                ..
            }),
        ] if value.is_finite() => Some(*value),
        [
            ae_css::parser::ComponentValue::PreservedToken(ae_css::tokenizer::Token::Percentage {
                value,
                ..
            }),
        ] if value.is_finite() => Some(*value / 100.0),
        _ => None,
    }
}

fn parse_transform_length(
    slice: &[ae_css::parser::ComponentValue],
    ctx: &ValueContext,
    allow_percent: bool,
) -> Option<f64> {
    let trimmed = ae_css::parser::trim_whitespace_slice(slice);
    let lp = LengthPercentage::parse(trimmed).ok()?;
    if matches!(lp, LengthPercentage::Percentage(_)) {
        return allow_percent.then_some(0.0);
    }
    lp.resolve(ctx).filter(|v| v.is_finite())
}

fn parse_transform_angle_rad(slice: &[ae_css::parser::ComponentValue]) -> Option<f64> {
    match ae_css::parser::trim_whitespace_slice(slice) {
        [
            ae_css::parser::ComponentValue::PreservedToken(ae_css::tokenizer::Token::Number {
                value,
                ..
            }),
        ] if *value == 0.0 => Some(0.0),
        [
            ae_css::parser::ComponentValue::PreservedToken(ae_css::tokenizer::Token::Dimension {
                value,
                unit,
                ..
            }),
        ] if value.is_finite() => match unit.to_ascii_lowercase().as_str() {
            "deg" => Some(value.to_radians()),
            "rad" => Some(*value),
            "grad" => Some(*value * std::f64::consts::PI / 200.0),
            "turn" => Some(*value * std::f64::consts::TAU),
            _ => None,
        },
        _ => None,
    }
}

fn rotate3d_mat4(ax: f64, ay: f64, az: f64, angle: f64) -> [f64; 16] {
    let len = (ax * ax + ay * ay + az * az).sqrt();
    if len <= f64::EPSILON || !len.is_finite() {
        return MAT4_IDENTITY;
    }
    let (ux, uy, uz) = (ax / len, ay / len, az / len);
    let (sin, cos) = angle.sin_cos();
    let omc = 1.0 - cos;
    [
        omc * ux * ux + cos,
        omc * ux * uy + uz * sin,
        omc * ux * uz - uy * sin,
        0.0,
        omc * ux * uy - uz * sin,
        omc * uy * uy + cos,
        omc * uy * uz + ux * sin,
        0.0,
        omc * ux * uz + uy * sin,
        omc * uy * uz - ux * sin,
        omc * uz * uz + cos,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
    ]
}

fn parse_transform_fn(
    name: &str,
    value: &[ae_css::parser::ComponentValue],
    ctx: &ValueContext,
) -> Option<[f64; 16]> {
    let args = ae_css::parser::split_top_level_commas(value);
    let lower = name.to_ascii_lowercase();
    parse_2d_transform_fn(lower.as_str(), &args, ctx)
        .or_else(|| parse_3d_transform_fn(lower.as_str(), &args, ctx))
}

fn parse_2d_transform_fn(
    name: &str,
    args: &[&[ae_css::parser::ComponentValue]],
    ctx: &ValueContext,
) -> Option<[f64; 16]> {
    match name {
        "matrix" if args.len() == 6 => Some(mat4_2d(
            parse_transform_number(args[0])?,
            parse_transform_number(args[1])?,
            parse_transform_number(args[2])?,
            parse_transform_number(args[3])?,
            parse_transform_number(args[4])?,
            parse_transform_number(args[5])?,
        )),
        "translate" if args.len() == 1 || args.len() == 2 => {
            let tx = parse_transform_length(args[0], ctx, true)?;
            let ty = if args.len() == 2 {
                parse_transform_length(args[1], ctx, true)?
            } else {
                0.0
            };
            Some(mat4_2d(1.0, 0.0, 0.0, 1.0, tx, ty))
        }
        "translatex" if args.len() == 1 => Some(mat4_2d(
            1.0,
            0.0,
            0.0,
            1.0,
            parse_transform_length(args[0], ctx, true)?,
            0.0,
        )),
        "translatey" if args.len() == 1 => Some(mat4_2d(
            1.0,
            0.0,
            0.0,
            1.0,
            0.0,
            parse_transform_length(args[0], ctx, true)?,
        )),
        "scale" if args.len() == 1 || args.len() == 2 => {
            let sx = parse_transform_scale(args[0])?;
            let sy = if args.len() == 2 {
                parse_transform_scale(args[1])?
            } else {
                sx
            };
            Some(mat4_2d(sx, 0.0, 0.0, sy, 0.0, 0.0))
        }
        "scalex" if args.len() == 1 => Some(mat4_2d(
            parse_transform_scale(args[0])?,
            0.0,
            0.0,
            1.0,
            0.0,
            0.0,
        )),
        "scaley" if args.len() == 1 => Some(mat4_2d(
            1.0,
            0.0,
            0.0,
            parse_transform_scale(args[0])?,
            0.0,
            0.0,
        )),
        "rotate" | "rotatez" if args.len() == 1 => {
            let (sin, cos) = parse_transform_angle_rad(args[0])?.sin_cos();
            Some(mat4_2d(cos, sin, -sin, cos, 0.0, 0.0))
        }
        "skew" if args.len() == 1 || args.len() == 2 => {
            let ax = parse_transform_angle_rad(args[0])?.tan();
            let ay = if args.len() == 2 {
                parse_transform_angle_rad(args[1])?.tan()
            } else {
                0.0
            };
            Some(mat4_2d(1.0, ay, ax, 1.0, 0.0, 0.0))
        }
        "skewx" if args.len() == 1 => Some(mat4_2d(
            1.0,
            0.0,
            parse_transform_angle_rad(args[0])?.tan(),
            1.0,
            0.0,
            0.0,
        )),
        "skewy" if args.len() == 1 => Some(mat4_2d(
            1.0,
            parse_transform_angle_rad(args[0])?.tan(),
            0.0,
            1.0,
            0.0,
            0.0,
        )),
        _ => None,
    }
}

fn parse_3d_transform_fn(
    name: &str,
    args: &[&[ae_css::parser::ComponentValue]],
    ctx: &ValueContext,
) -> Option<[f64; 16]> {
    match name {
        "matrix3d" if args.len() == 16 => {
            let mut m = [0.0; 16];
            for (slot, arg) in m.iter_mut().zip(args.iter()) {
                *slot = parse_transform_number(arg)?;
            }
            Some(m)
        }
        "translatez" if args.len() == 1 => {
            let mut m = MAT4_IDENTITY;
            m[14] = parse_transform_length(args[0], ctx, false)?;
            Some(m)
        }
        "translate3d" if args.len() == 3 => {
            let mut m = MAT4_IDENTITY;
            m[12] = parse_transform_length(args[0], ctx, true)?;
            m[13] = parse_transform_length(args[1], ctx, true)?;
            m[14] = parse_transform_length(args[2], ctx, false)?;
            Some(m)
        }
        "scalez" if args.len() == 1 => {
            let mut m = MAT4_IDENTITY;
            m[10] = parse_transform_scale(args[0])?;
            Some(m)
        }
        "scale3d" if args.len() == 3 => {
            let mut m = MAT4_IDENTITY;
            m[0] = parse_transform_scale(args[0])?;
            m[5] = parse_transform_scale(args[1])?;
            m[10] = parse_transform_scale(args[2])?;
            Some(m)
        }
        "rotatex" if args.len() == 1 => Some(rotate3d_mat4(
            1.0,
            0.0,
            0.0,
            parse_transform_angle_rad(args[0])?,
        )),
        "rotatey" if args.len() == 1 => Some(rotate3d_mat4(
            0.0,
            1.0,
            0.0,
            parse_transform_angle_rad(args[0])?,
        )),
        "rotate3d" if args.len() == 4 => Some(rotate3d_mat4(
            parse_transform_number(args[0])?,
            parse_transform_number(args[1])?,
            parse_transform_number(args[2])?,
            parse_transform_angle_rad(args[3])?,
        )),
        "perspective" if args.len() == 1 => {
            if matches!(
                ae_css::parser::trim_whitespace_slice(args[0]),
                [ae_css::parser::ComponentValue::PreservedToken(
                    ae_css::tokenizer::Token::Ident(kw)
                )] if kw.eq_ignore_ascii_case("none")
            ) {
                return Some(MAT4_IDENTITY);
            }
            let d = parse_transform_length(args[0], ctx, false)?;
            if d <= 0.0 {
                return None;
            }
            let mut m = MAT4_IDENTITY;
            m[11] = -1.0 / d;
            Some(m)
        }
        _ => None,
    }
}

/// Serializes CSS `transform` as resolved `matrix(...)` or `matrix3d(...)` per
/// CSS Transforms 1 §9 & CSS Transforms 2 §3.
fn serialize_cssom_transform(
    tokens: &[ae_css::parser::ComponentValue],
    ctx: &ValueContext,
) -> Option<String> {
    let items: Vec<&ae_css::parser::ComponentValue> = tokens
        .iter()
        .filter(|cv| {
            !matches!(
                cv,
                ae_css::parser::ComponentValue::PreservedToken(
                    ae_css::tokenizer::Token::Whitespace
                )
            )
        })
        .collect();
    if items.is_empty() {
        return None;
    }
    if let [ae_css::parser::ComponentValue::PreservedToken(ae_css::tokenizer::Token::Ident(kw))] =
        items.as_slice()
        && kw.eq_ignore_ascii_case("none")
    {
        return Some("none".to_owned());
    }
    let mut acc = MAT4_IDENTITY;
    for item in items {
        let ae_css::parser::ComponentValue::Function { name, value } = item else {
            return None;
        };
        let next = parse_transform_fn(name, value, ctx)?;
        acc = mul_mat4(acc, next);
    }
    if !acc.iter().all(|v| v.is_finite()) {
        return None;
    }
    let is_2d = acc[2].abs() < 1e-7
        && acc[3].abs() < 1e-7
        && acc[6].abs() < 1e-7
        && acc[7].abs() < 1e-7
        && acc[8].abs() < 1e-7
        && acc[9].abs() < 1e-7
        && (acc[10] - 1.0).abs() < 1e-7
        && acc[11].abs() < 1e-7
        && acc[14].abs() < 1e-7
        && (acc[15] - 1.0).abs() < 1e-7;
    if is_2d {
        Some(format!(
            "matrix({}, {}, {}, {}, {}, {})",
            format_number(acc[0]),
            format_number(acc[1]),
            format_number(acc[4]),
            format_number(acc[5]),
            format_number(acc[12]),
            format_number(acc[13]),
        ))
    } else {
        let parts: Vec<String> = acc.iter().map(|v| format_number(*v)).collect();
        Some(format!("matrix3d({})", parts.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_css::parser::parse_component_values_str;

    #[test]
    fn cssom_transform_serializes_2d_and_3d_matrices() {
        // Spec: CSS Transforms 1 §9 & CSS Transforms 2 §3 — `getComputedStyle().transform`
        // serializes resolved 2D transforms as `matrix(...)` and 3D transforms as `matrix3d(...)`.
        let mut style = ComputedStyle::default();
        let eval = |raw: &str, style: &mut ComputedStyle| {
            style.properties.insert(
                "transform",
                PropertyValue::Tokens(parse_component_values_str(raw)),
            );
            style.cssom_property_value("transform", 16.0, (1280.0, 800.0))
        };

        assert_eq!(eval("none", &mut style), "none");
        assert_eq!(eval("scale(0)", &mut style), "matrix(0, 0, 0, 0, 0, 0)");
        assert_eq!(
            eval("translate(10px, 20px) scale(2)", &mut style),
            "matrix(2, 0, 0, 2, 10, 20)"
        );
        assert_eq!(
            eval("rotate(90deg)", &mut style),
            "matrix(0, 1, -1, 0, 0, 0)"
        );
        assert_eq!(
            eval("translate3d(10px, 20px, 30px)", &mut style),
            "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 10, 20, 30, 1)"
        );
        assert_eq!(
            eval("translateY(-50%)", &mut style),
            "matrix(1, 0, 0, 1, 0, 0)"
        );
    }
}
