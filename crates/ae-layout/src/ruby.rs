#![forbid(unsafe_code)]

//! Ruby base and annotation layout.
//!
//! Spec: CSS Ruby Annotation Layout 1 §2.3 (annotation pairing), §3.1.1 (inline-axis
//! interlinear layout), §3.1.2 (block-axis interlinear layout), §3.2 (inter-character
//! layout), §4.1 (`ruby-position`), and §4.3 (`ruby-align`).
//!
//! The engine composes a ruby container from the base level's lines and one line group
//! per annotation container, as `crate::inline` measures them. This module owns the
//! two axes of that composition. The inline axis sizes each ruby column to its widest
//! box and distributes the extra space inside each box with `ruby-align`; the block axis
//! stacks annotation containers outward over or under the base container with no
//! intervening space. The caller supplies measured ink, so shaping stays in
//! `crate::inline` and spanning annotations (§2.3.2) stay the caller's column solution.

use ae_css::{ComponentValue, Token};
use ae_style::computed::{ComputedStyle, PropertyValue};

use crate::error::LayoutError;

/// The block-axis side an interlinear annotation level sits on.
///
/// Spec: CSS Ruby 1 §4.1 (`over` and `under`). Line-relative sides are physical here
/// because the engine lays ruby out on a horizontal inline axis only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RubySide {
    /// Line-over the base: above it in horizontal text.
    Over,
    /// Line-under the base: below it in horizontal text.
    Under,
}

impl RubySide {
    fn opposite(self) -> Self {
        match self {
            Self::Over => Self::Under,
            Self::Under => Self::Over,
        }
    }
}

/// A `ruby-position` value.
///
/// Spec: CSS Ruby 1 §4.1. The grammar is
/// `[ alternate || [ over | under ] ] | inter-character` and the initial value is
/// `alternate`, which starts over and flips for each following interlinear level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RubyPosition {
    /// `alternate [|| over | under]`: following interlinear levels alternate sides.
    Alternate {
        /// Side taken by the first interlinear level of the ruby segment.
        first: RubySide,
    },
    /// `over`: the annotation sits line-over the base.
    Over,
    /// `under`: the annotation sits line-under the base.
    Under,
    /// `inter-character`: the annotation is spliced into the base level after its base
    /// (§3.2) and does not take part in the alternation.
    InterCharacter,
}

impl RubyPosition {
    /// The initial value, `alternate`.
    pub const INITIAL: Self = Self::Alternate {
        first: RubySide::Over,
    };

    /// Reads `ruby-position` from a computed style. An absent property is the initial value.
    ///
    /// # Errors
    /// Returns [`LayoutError::Unsupported`] for a value outside the §4.1 grammar.
    pub fn from_style(style: &ComputedStyle) -> Result<Self, LayoutError> {
        let Some(value) = style.get("ruby-position") else {
            return Ok(Self::INITIAL);
        };
        match keywords(value, "ruby-position")?.as_slice() {
            [keyword] => match keyword.as_str() {
                "alternate" => Ok(Self::INITIAL),
                "over" => Ok(Self::Over),
                "under" => Ok(Self::Under),
                "inter-character" => Ok(Self::InterCharacter),
                other => Err(LayoutError::unsupported("ruby-position", other)),
            },
            // §4.1 grammar: `alternate` combines with one explicit side in either order.
            [left, right] => {
                let (("alternate", side) | (side, "alternate")) = (left.as_str(), right.as_str())
                else {
                    return Err(LayoutError::unsupported(
                        "ruby-position",
                        &value.serialize(),
                    ));
                };
                match side {
                    "over" => Ok(Self::Alternate {
                        first: RubySide::Over,
                    }),
                    "under" => Ok(Self::Alternate {
                        first: RubySide::Under,
                    }),
                    other => Err(LayoutError::unsupported("ruby-position", other)),
                }
            }
            _ => Err(LayoutError::unsupported(
                "ruby-position",
                &value.serialize(),
            )),
        }
    }
}

/// A `ruby-align` value.
///
/// Spec: CSS Ruby 1 §4.3. It distributes the extra space inside a ruby base or
/// annotation box when its content does not fill it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RubyAlign {
    /// `start`: content flush with the box's inline-start edge.
    Start,
    /// `center`: content centered in the box.
    Center,
    /// `space-between`: content justified, centered when it has no opportunity.
    SpaceBetween,
    /// `space-around`: as `space-between` plus one opportunity split before and after.
    SpaceAround,
}

impl RubyAlign {
    /// The initial value, `space-around`.
    pub const INITIAL: Self = Self::SpaceAround;

    /// Reads `ruby-align` from a computed style. An absent property is the initial value.
    ///
    /// # Errors
    /// Returns [`LayoutError::Unsupported`] for a value outside the §4.3 grammar.
    pub fn from_style(style: &ComputedStyle) -> Result<Self, LayoutError> {
        let Some(value) = style.get("ruby-align") else {
            return Ok(Self::INITIAL);
        };
        match keywords(value, "ruby-align")?.as_slice() {
            [keyword] => match keyword.as_str() {
                "start" => Ok(Self::Start),
                "center" => Ok(Self::Center),
                "space-between" => Ok(Self::SpaceBetween),
                "space-around" => Ok(Self::SpaceAround),
                other => Err(LayoutError::unsupported("ruby-align", other)),
            },
            _ => Err(LayoutError::unsupported("ruby-align", &value.serialize())),
        }
    }
}

/// Measured ink of one ruby base or annotation content.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RubyInk {
    /// Inline-axis extent.
    pub width: f64,
    /// Block-axis extent.
    pub height: f64,
    /// Distance from the content's block-start edge to its baseline.
    pub ascent: f64,
}

impl RubyInk {
    /// Builds the measured ink of a ruby base or annotation.
    #[must_use]
    pub fn new(width: f64, height: f64, ascent: f64) -> Self {
        Self {
            width,
            height,
            ascent,
        }
    }
}

/// One annotation container of a ruby container, as measured by the caller.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RubyLevel {
    /// `ruby-position` of the annotation container.
    pub position: RubyPosition,
    /// `ruby-align` of the annotation container, and of its annotations.
    pub align: RubyAlign,
    /// Measured ink of the level's annotations.
    pub ink: RubyInk,
    /// Justification opportunities inside the level's content.
    ///
    /// Spec: CSS Ruby 1 §4.3. The default style sheet gives annotations
    /// `text-justify: ruby`, so a CJK annotation has one opportunity between each pair of
    /// adjacent characters and a Latin or Bopomofo annotation has none.
    pub opportunities: u32,
}

/// A box in the ruby container's border-box coordinate space; `y` grows toward line-under.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RubyBox {
    /// Inline-start edge.
    pub x: f64,
    /// Block-start edge.
    pub y: f64,
    /// Inline size.
    pub width: f64,
    /// Block size.
    pub height: f64,
}

/// How a ruby box distributes content that is narrower than the box.
///
/// Spec: CSS Ruby 1 §4.3.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RubyDistribution {
    /// Inline-axis offset of the content from the box's inline-start edge.
    pub offset: f64,
    /// Extra space inserted at each of the content's justification opportunities, on top
    /// of the opportunity's own advance.
    pub spread: f64,
}

/// One placed annotation container.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacedAnnotation {
    /// Resolved block-axis side, or `None` for an inter-character level (§3.2).
    pub side: Option<RubySide>,
    /// The annotation box, sized to its ruby column. An inter-character box is at least
    /// as tall as its base box (§3.2).
    pub rect: RubyBox,
    /// Inline-axis content distribution inside `rect`. Inter-character levels wrap their
    /// content exactly, so their distribution is always zero.
    pub distribution: RubyDistribution,
}

/// A laid-out ruby container.
#[derive(Debug, Clone, PartialEq)]
pub struct RubyLayout {
    /// Container inline size: every ruby column plus the inter-character columns.
    pub width: f64,
    /// Container block size: the stacked annotation extents around the base band.
    pub height: f64,
    /// Distance from the container's block-start edge to the base's first baseline.
    pub baseline: f64,
    /// The base box, one ruby column wide and as tall as the base content.
    pub base: RubyBox,
    /// Inline-axis content distribution inside [`Self::base`].
    pub base_distribution: RubyDistribution,
    /// Placed annotation containers in document order.
    pub annotations: Vec<PlacedAnnotation>,
}

/// Sizes and places the base and annotation boxes of one ruby container.
///
/// `levels` are the annotation containers in document order, so the first entry is the
/// first annotation level of the ruby segment (§2.3.1). The base box and each annotation
/// box are as wide as their ruby column (§3.1.1); annotation containers stack outward
/// from the base container without intervening space (§3.1.2). The returned baseline is
/// the base's first baseline, which is what the line box aligns on.
#[must_use]
pub fn layout(
    base: RubyInk,
    base_align: RubyAlign,
    base_opportunities: u32,
    levels: &[RubyLevel],
) -> RubyLayout {
    let positions: Vec<RubyPosition> = levels.iter().map(|level| level.position).collect();
    let sides = resolve_sides(&positions);

    // §3.1.1: a ruby column is as wide as the widest of its base and interlinear
    // annotations. Inter-character annotations form columns of their own (§3.2).
    let mut column = base.width;
    for (level, side) in levels.iter().zip(&sides) {
        if side.is_some() {
            column = column.max(level.ink.width);
        }
    }
    let mut width = column;

    let mut over = 0.0;
    let mut under = 0.0;
    for (level, side) in levels.iter().zip(&sides) {
        match side {
            Some(RubySide::Over) => over += level.ink.height,
            Some(RubySide::Under) => under += level.ink.height,
            None => width += level.ink.width,
        }
    }

    // §3.1.2: the base container also holds the inter-character annotation boxes, so the
    // base band is as tall as the tallest of them.
    let band = levels
        .iter()
        .zip(&sides)
        .filter(|(_, side)| side.is_none())
        .fold(base.height, |tallest, (level, _)| {
            band_height(tallest, level.ink.height)
        });
    let base_y = over + (band - base.height) / 2.0;

    let mut annotations = Vec::with_capacity(levels.len());
    let mut cursor_over = over;
    let mut cursor_under = over + band;
    let mut cursor_inter_character = column;
    for (level, side) in levels.iter().zip(&sides) {
        let (rect, distribution) = match side {
            Some(RubySide::Over) => {
                cursor_over -= level.ink.height;
                let rect = RubyBox {
                    x: 0.0,
                    y: cursor_over,
                    width: column,
                    height: level.ink.height,
                };
                (
                    rect,
                    distribute(level.align, column, level.ink.width, level.opportunities),
                )
            }
            Some(RubySide::Under) => {
                let rect = RubyBox {
                    x: 0.0,
                    y: cursor_under,
                    width: column,
                    height: level.ink.height,
                };
                cursor_under += level.ink.height;
                (
                    rect,
                    distribute(level.align, column, level.ink.width, level.opportunities),
                )
            }
            None => {
                let height = band_height(base.height, level.ink.height);
                // §3.2: `start` aligns the annotation's block-start edge with the base
                // box's; any other value centers it on the base box.
                let y = match level.align {
                    RubyAlign::Start => base_y,
                    _ => base_y + (base.height - height) / 2.0,
                };
                let rect = RubyBox {
                    x: cursor_inter_character,
                    y,
                    width: level.ink.width,
                    height,
                };
                cursor_inter_character += level.ink.width;
                (
                    rect,
                    RubyDistribution {
                        offset: 0.0,
                        spread: 0.0,
                    },
                )
            }
        };
        annotations.push(PlacedAnnotation {
            side: *side,
            rect,
            distribution,
        });
    }

    RubyLayout {
        width,
        height: over + band + under,
        baseline: base_y + base.ascent,
        base: RubyBox {
            x: 0.0,
            y: base_y,
            width: column,
            height: base.height,
        },
        base_distribution: distribute(base_align, column, base.width, base_opportunities),
        annotations,
    }
}

/// Resolves the block-axis side of every annotation level, in document order.
///
/// Spec: CSS Ruby 1 §4.1. `alternate` alone, with `over`, or with `under` is `over` (or
/// `under`) for the first level of a ruby segment and the opposite of the preceding
/// interlinear level afterwards. Inter-character levels return `None`: they are spliced
/// into the base level (§3.2) and never take part in the alternation.
#[must_use]
pub fn resolve_sides(positions: &[RubyPosition]) -> Vec<Option<RubySide>> {
    let mut previous: Option<RubySide> = None;
    positions
        .iter()
        .map(|position| {
            let side = match *position {
                RubyPosition::Over => Some(RubySide::Over),
                RubyPosition::Under => Some(RubySide::Under),
                RubyPosition::InterCharacter => None,
                RubyPosition::Alternate { first } => Some(match previous {
                    Some(last) => last.opposite(),
                    None => first,
                }),
            };
            if let Some(side) = side {
                previous = Some(side);
            }
            side
        })
        .collect()
}

/// Distributes content of `content_width` inside a box of `box_width`.
///
/// `opportunities` counts the justification opportunities inside the content (§4.3).
/// `space-between` justifies the content and falls back to centering when there is no
/// opportunity; `space-around` adds one more opportunity whose space is split half before
/// and half after the content. Content that fills or overflows the box is not moved.
#[must_use]
pub fn distribute(
    align: RubyAlign,
    box_width: f64,
    content_width: f64,
    opportunities: u32,
) -> RubyDistribution {
    let extra = box_width - content_width;
    if extra <= f64::EPSILON {
        return RubyDistribution {
            offset: 0.0,
            spread: 0.0,
        };
    }
    let centered = RubyDistribution {
        offset: extra / 2.0,
        spread: 0.0,
    };
    match align {
        RubyAlign::Start => RubyDistribution {
            offset: 0.0,
            spread: 0.0,
        },
        RubyAlign::Center => centered,
        RubyAlign::SpaceBetween if opportunities == 0 => centered,
        RubyAlign::SpaceBetween => RubyDistribution {
            offset: 0.0,
            spread: extra / f64::from(opportunities),
        },
        RubyAlign::SpaceAround => {
            let slot = extra / (f64::from(opportunities) + 1.0);
            RubyDistribution {
                offset: slot / 2.0,
                spread: slot,
            }
        }
    }
}

/// Tallest box needed to hold a base and an inter-character annotation (§3.2).
fn band_height(base: f64, annotation: f64) -> f64 {
    base.max(annotation)
}

/// Lowercased keyword list of a value that must be made of idents only.
fn keywords(value: &PropertyValue, property: &str) -> Result<Vec<String>, LayoutError> {
    match value {
        PropertyValue::Keyword(keyword) => Ok(vec![keyword.clone()]),
        PropertyValue::Tokens(tokens) => {
            let mut names = Vec::new();
            for token in tokens {
                match token {
                    ComponentValue::PreservedToken(Token::Whitespace) => {}
                    ComponentValue::PreservedToken(Token::Ident(ident)) => {
                        names.push(ident.to_ascii_lowercase());
                    }
                    _ => return Err(LayoutError::unsupported(property, &value.serialize())),
                }
            }
            Ok(names)
        }
        other => Err(LayoutError::unsupported(property, &other.serialize())),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use ae_css::parse_component_values_str;
    use ae_style::computed::{ComputedStyle, compute_value};
    use ae_text::{FontSet, builtin_face};

    use crate::{
        ConstraintSpace, ElementNode, Fragment, FragmentKind, Node, layout as layout_tree,
    };

    use super::{
        RubyAlign, RubyDistribution, RubyInk, RubyLevel, RubyPosition, RubySide, distribute,
        layout, resolve_sides,
    };

    fn near(label: &str, actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() <= 0.01,
            "{label}: {actual} != {expected}"
        );
    }

    fn style(pairs: &[(&str, &str)]) -> ComputedStyle {
        let mut properties = HashMap::new();
        for (name, value) in pairs {
            properties.insert(
                (*name).to_owned(),
                compute_value(name, &parse_component_values_str(value)),
            );
        }
        ComputedStyle {
            properties,
            custom_properties: HashMap::new(),
            had_invalid_var: false,
            ..ComputedStyle::default()
        }
    }

    fn level(
        position: RubyPosition,
        align: RubyAlign,
        ink: RubyInk,
        opportunities: u32,
    ) -> RubyLevel {
        RubyLevel {
            position,
            align,
            ink,
            opportunities,
        }
    }

    fn base() -> RubyInk {
        RubyInk::new(40.0, 20.0, 16.0)
    }

    fn annotation() -> RubyInk {
        RubyInk::new(20.0, 10.0, 8.0)
    }

    fn fonts() -> FontSet {
        let mut faces = Vec::new();
        if let Ok(face) = builtin_face() {
            faces.push(face);
        }
        FontSet::new(faces)
    }

    fn collect<'a>(fragment: &'a Fragment, out: &mut Vec<&'a Fragment>) {
        out.push(fragment);
        for child in &fragment.children {
            collect(child, out);
        }
    }

    /// Ink of a line the way the ruby formatter measures it: inline extent, block extent,
    /// and the first baseline relative to the line box.
    fn line_ink(line: &Fragment) -> RubyInk {
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut height = 0.0_f64;
        let mut ascent = 0.0_f64;
        for child in &line.children {
            min_x = min_x.min(child.rect.x);
            max_x = max_x.max(child.rect.x + child.rect.width);
            height = height.max(child.rect.y + child.rect.height - line.rect.y);
            if let Some(glyph) = child.glyphs.last() {
                ascent = ascent.max(glyph.y - line.rect.y);
            }
        }
        RubyInk::new((max_x - min_x).max(0.0), height, ascent)
    }

    fn first_baseline(fragment: &Fragment) -> Option<f64> {
        let mut baseline = None;
        let mut all = Vec::new();
        collect(fragment, &mut all);
        for descendant in all {
            if let Some(glyph) = descendant.glyphs.last() {
                baseline = Some(glyph.y);
            }
        }
        baseline
    }

    #[test]
    fn the_initial_values_are_alternate_and_space_around() {
        assert_eq!(
            RubyPosition::from_style(&style(&[])).ok(),
            Some(RubyPosition::Alternate {
                first: RubySide::Over
            })
        );
        assert_eq!(
            RubyAlign::from_style(&style(&[])).ok(),
            Some(RubyAlign::SpaceAround)
        );
    }

    #[test]
    fn ruby_position_reads_every_grammar_form() {
        assert_eq!(
            RubyPosition::from_style(&style(&[("ruby-position", "alternate")])).ok(),
            Some(RubyPosition::Alternate {
                first: RubySide::Over
            })
        );
        assert_eq!(
            RubyPosition::from_style(&style(&[("ruby-position", "alternate under")])).ok(),
            Some(RubyPosition::Alternate {
                first: RubySide::Under
            })
        );
        assert_eq!(
            RubyPosition::from_style(&style(&[("ruby-position", "under alternate")])).ok(),
            Some(RubyPosition::Alternate {
                first: RubySide::Under
            })
        );
        assert_eq!(
            RubyPosition::from_style(&style(&[("ruby-position", "over")])).ok(),
            Some(RubyPosition::Over)
        );
        assert_eq!(
            RubyPosition::from_style(&style(&[("ruby-position", "under")])).ok(),
            Some(RubyPosition::Under)
        );
        assert_eq!(
            RubyPosition::from_style(&style(&[("ruby-position", "inter-character")])).ok(),
            Some(RubyPosition::InterCharacter)
        );
    }

    #[test]
    fn an_unknown_ruby_position_is_unsupported() {
        let err = RubyPosition::from_style(&style(&[("ruby-position", "over under")]));
        assert!(
            matches!(
                err,
                Err(super::LayoutError::Unsupported {
                    ref property,
                    ..
                }) if property == "ruby-position"
            ),
            "{err:?}"
        );
    }

    #[test]
    fn ruby_align_reads_every_keyword() {
        for (keyword, expected) in [
            ("start", RubyAlign::Start),
            ("center", RubyAlign::Center),
            ("space-between", RubyAlign::SpaceBetween),
            ("space-around", RubyAlign::SpaceAround),
        ] {
            assert_eq!(
                RubyAlign::from_style(&style(&[("ruby-align", keyword)])).ok(),
                Some(expected),
                "{keyword}"
            );
        }
        assert!(
            RubyAlign::from_style(&style(&[("ruby-align", "distribute")])).is_err(),
            "an unknown ruby-align is unsupported"
        );
    }

    #[test]
    fn a_single_annotation_stacks_above_the_base() {
        let levels = [level(
            RubyPosition::Over,
            RubyAlign::SpaceAround,
            annotation(),
            0,
        )];
        let ruby = layout(base(), RubyAlign::SpaceAround, 0, &levels);
        near("width", ruby.width, 40.0);
        near("height", ruby.height, 30.0);
        near("baseline", ruby.baseline, 26.0);
        near("base y", ruby.base.y, 10.0);
        near("base width", ruby.base.width, 40.0);
        near("base height", ruby.base.height, 20.0);
        near("base offset", ruby.base_distribution.offset, 0.0);
        assert_eq!(ruby.annotations.len(), 1);
        let placed = ruby.annotations[0];
        assert_eq!(placed.side, Some(RubySide::Over));
        near("annotation y", placed.rect.y, 0.0);
        near("annotation width", placed.rect.width, 40.0);
        near("annotation height", placed.rect.height, 10.0);
        // §4.3: space-around centres a single annotation with no opportunity, half of the
        // 20px of extra space on each side.
        near("annotation offset", placed.distribution.offset, 10.0);
        near("annotation spread", placed.distribution.spread, 20.0);
    }

    #[test]
    fn an_under_annotation_sits_below_the_base() {
        let levels = [level(
            RubyPosition::Under,
            RubyAlign::Center,
            annotation(),
            0,
        )];
        let ruby = layout(base(), RubyAlign::Center, 0, &levels);
        near("height", ruby.height, 30.0);
        near("baseline", ruby.baseline, 16.0);
        near("base y", ruby.base.y, 0.0);
        let placed = ruby.annotations[0];
        assert_eq!(placed.side, Some(RubySide::Under));
        near("annotation y", placed.rect.y, 20.0);
        near("annotation offset", placed.distribution.offset, 10.0);
    }

    #[test]
    fn levels_stack_outwards_without_a_gap() {
        let levels = [
            level(
                RubyPosition::Over,
                RubyAlign::SpaceAround,
                RubyInk::new(20.0, 10.0, 8.0),
                0,
            ),
            level(
                RubyPosition::Over,
                RubyAlign::SpaceAround,
                RubyInk::new(10.0, 6.0, 5.0),
                0,
            ),
        ];
        let ruby = layout(base(), RubyAlign::SpaceAround, 0, &levels);
        // §3.1.2: the first level is closest to the base and the second stacks outward.
        near("height", ruby.height, 36.0);
        near("baseline", ruby.baseline, 32.0);
        near("first y", ruby.annotations[0].rect.y, 6.0);
        near("second y", ruby.annotations[1].rect.y, 0.0);
    }

    #[test]
    fn alternate_flips_every_interlinear_level() {
        assert_eq!(
            resolve_sides(&[
                RubyPosition::Alternate {
                    first: RubySide::Over
                },
                RubyPosition::Alternate {
                    first: RubySide::Over
                },
                RubyPosition::Alternate {
                    first: RubySide::Over
                },
            ]),
            vec![
                Some(RubySide::Over),
                Some(RubySide::Under),
                Some(RubySide::Over)
            ]
        );
        assert_eq!(
            resolve_sides(&[
                RubyPosition::Alternate {
                    first: RubySide::Under
                },
                RubyPosition::Alternate {
                    first: RubySide::Under
                },
            ]),
            vec![Some(RubySide::Under), Some(RubySide::Over)]
        );
    }

    #[test]
    fn alternate_ignores_inter_character_levels() {
        // §4.1: inter-character levels are not interlinear, so the flip looks past them.
        assert_eq!(
            resolve_sides(&[
                RubyPosition::Alternate {
                    first: RubySide::Over
                },
                RubyPosition::InterCharacter,
                RubyPosition::Alternate {
                    first: RubySide::Over
                },
            ]),
            vec![Some(RubySide::Over), None, Some(RubySide::Under)]
        );
    }

    #[test]
    fn an_explicit_position_does_not_alternate() {
        assert_eq!(
            resolve_sides(&[
                RubyPosition::Over,
                RubyPosition::Over,
                RubyPosition::Under,
                RubyPosition::Under,
            ]),
            vec![
                Some(RubySide::Over),
                Some(RubySide::Over),
                Some(RubySide::Under),
                Some(RubySide::Under)
            ]
        );
    }

    #[test]
    fn a_wider_annotation_widens_the_column_and_centres_the_base() {
        let levels = [level(
            RubyPosition::Over,
            RubyAlign::SpaceAround,
            RubyInk::new(30.0, 10.0, 8.0),
            0,
        )];
        let ruby = layout(
            RubyInk::new(10.0, 20.0, 16.0),
            RubyAlign::SpaceAround,
            0,
            &levels,
        );
        near("width", ruby.width, 30.0);
        near("base width", ruby.base.width, 30.0);
        // §4.3: the narrower base is centered in the column, 10px of extra space per side.
        near("base offset", ruby.base_distribution.offset, 10.0);
        near(
            "annotation offset",
            ruby.annotations[0].distribution.offset,
            0.0,
        );
    }

    #[test]
    fn inter_character_annotations_take_their_own_columns() {
        let levels = [level(
            RubyPosition::InterCharacter,
            RubyAlign::Center,
            RubyInk::new(8.0, 20.0, 0.0),
            0,
        )];
        let ruby = layout(base(), RubyAlign::SpaceAround, 0, &levels);
        near("width", ruby.width, 48.0);
        near("height", ruby.height, 20.0);
        near("baseline", ruby.baseline, 16.0);
        let placed = ruby.annotations[0];
        assert_eq!(placed.side, None);
        near("annotation x", placed.rect.x, 40.0);
        near("annotation y", placed.rect.y, 0.0);
        near("annotation height", placed.rect.height, 20.0);
    }

    #[test]
    fn an_inter_character_annotation_stretches_to_its_base() {
        let levels = [
            level(
                RubyPosition::InterCharacter,
                RubyAlign::Start,
                RubyInk::new(6.0, 8.0, 0.0),
                0,
            ),
            level(
                RubyPosition::InterCharacter,
                RubyAlign::Center,
                RubyInk::new(4.0, 8.0, 0.0),
                0,
            ),
        ];
        let ruby = layout(base(), RubyAlign::SpaceAround, 0, &levels);
        near("width", ruby.width, 50.0);
        // §3.2: each box grows to the base's content height, and `start` pins its
        // block-start edge to the base box's.
        near("first x", ruby.annotations[0].rect.x, 40.0);
        near("first y", ruby.annotations[0].rect.y, 0.0);
        near("first height", ruby.annotations[0].rect.height, 20.0);
        near("second x", ruby.annotations[1].rect.x, 46.0);
        near("second height", ruby.annotations[1].rect.height, 20.0);
    }

    #[test]
    fn space_between_justifies_each_opportunity() {
        let spread = distribute(RubyAlign::SpaceBetween, 40.0, 20.0, 2);
        assert_eq!(
            spread,
            RubyDistribution {
                offset: 0.0,
                spread: 10.0
            }
        );
    }

    #[test]
    fn space_between_centres_without_an_opportunity() {
        assert_eq!(
            distribute(RubyAlign::SpaceBetween, 40.0, 20.0, 0),
            RubyDistribution {
                offset: 10.0,
                spread: 0.0
            }
        );
    }

    #[test]
    fn space_around_splits_one_extra_opportunity() {
        // Three opportunities consume the whole 40px: 10px each, and the extra one is
        // split into 5px before and after the content.
        let around = distribute(RubyAlign::SpaceAround, 60.0, 20.0, 3);
        near("offset", around.offset, 5.0);
        near("spread", around.spread, 10.0);

        let none = distribute(RubyAlign::SpaceAround, 40.0, 20.0, 0);
        near("centered offset", none.offset, 10.0);
        near("centered spread", none.spread, 20.0);
    }

    #[test]
    fn content_that_fills_the_box_is_not_moved() {
        for align in [
            RubyAlign::Start,
            RubyAlign::Center,
            RubyAlign::SpaceBetween,
            RubyAlign::SpaceAround,
        ] {
            assert_eq!(
                distribute(align, 20.0, 20.0, 3),
                RubyDistribution {
                    offset: 0.0,
                    spread: 0.0
                },
                "{align:?}"
            );
        }
    }

    #[test]
    fn the_ruby_formatter_composes_the_container_this_module_predicts() {
        let root_style = style(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
        let ruby_style = style(&[
            ("display", "ruby"),
            ("font-size", "20px"),
            ("font-family", "Aux Mono"),
        ]);
        let text_style = style(&[
            ("display", "ruby-text"),
            ("font-size", "10px"),
            ("font-family", "Aux Mono"),
        ]);
        let ruby = ElementNode {
            name: "",
            style: &ruby_style,
            node: None,
            first_line: None,
            marker: None,
            children: vec![
                Node::Text("AB"),
                Node::Element(ElementNode {
                    name: "",
                    style: &text_style,
                    node: None,
                    first_line: None,
                    marker: None,
                    children: vec![Node::Text("CD")],
                }),
            ],
        };
        let root = ElementNode {
            name: "",
            style: &root_style,
            node: None,
            first_line: None,
            marker: None,
            children: vec![Node::Element(ruby)],
        };

        let laid = layout_tree(&root, &fonts(), &ConstraintSpace::horizontal(200.0));
        assert!(laid.is_ok(), "{laid:?}");
        let Ok(laid) = laid else { return };
        let mut all = Vec::new();
        collect(&laid.fragment_tree.root, &mut all);
        let containers: Vec<&Fragment> = all
            .iter()
            .copied()
            .filter(|fragment| matches!(fragment.kind, FragmentKind::InlineBlock))
            .collect();
        assert_eq!(containers.len(), 1, "one ruby container box");
        let container = containers[0];
        assert_eq!(
            container.children.len(),
            2,
            "one annotation and one base line"
        );
        let annotation_line = &container.children[0];
        let base_line = &container.children[1];

        // Feed the model the ink the formatter measured for each level, then require the
        // same container size, baseline, and line offsets. This is the numeric contract a
        // caller that swaps the hand-rolled composition for this module relies on.
        let levels = [level(
            RubyPosition::Alternate {
                first: RubySide::Over,
            },
            RubyAlign::SpaceAround,
            line_ink(annotation_line),
            0,
        )];
        let model = layout(line_ink(base_line), RubyAlign::SpaceAround, 0, &levels);
        near("width", model.width, container.rect.width);
        near("height", model.height, container.rect.height);
        near(
            "annotation y",
            model.annotations[0].rect.y,
            annotation_line.rect.y - container.rect.y,
        );
        near("base y", model.base.y, base_line.rect.y - container.rect.y);
        let base_baseline = first_baseline(base_line);
        assert!(base_baseline.is_some(), "base text has glyphs");
        if let Some(baseline) = base_baseline {
            near("baseline", model.baseline, baseline - container.rect.y);
        }
    }
}
