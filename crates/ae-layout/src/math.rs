#![forbid(unsafe_code)]

//! `MathML` Core layout: tokens, rows, scripts and limits, fractions, radicals,
//! spaces, phantoms, and tables.
//!
//! Spec: `MathML` Core §2.1.6 (`displaystyle`/`scriptlevel`), §3.2.4 (operator
//! properties and layout), §3.3.1 (rows and block-axis stretching), §3.3.2
//! (fractions), §3.3.3 (radicals), §3.4.1 (subscripts and superscripts),
//! §3.4.2 (underscripts and overscripts), §3.5 (tables), and §4.3
//! (`math-style`).
//!
//! # Scope
//!
//! A math box is content-sized: a row packs its children left to right, a script
//! box places a smaller script beside a base, a limit box stacks a script above
//! or below a base, and a fraction centers a numerator and denominator on a rule
//! at the math axis. Boxes are baseline-relative internally (`y = 0` is the
//! baseline) and converted to top-left fragments by [`MathBox::into_fragment`].
//!
//! The OpenType MATH table is not read. Scripts use a fixed 0.7 scale and fixed
//! 0.45em/0.2em shifts, fractions use a 0.25em math axis, under/over limits use
//! a 0.12em gap, and radicals use a 0.5em prefix width, so the metrics are
//! deterministic rather than font-derived.
//!
//! Operator properties (`stretchy`, `symmetric`, `largeop`, `movablelimits`) come
//! from a small subset of the operator dictionary in `MathML` Core Appendix B
//! keyed on a single-character `<mo>`: fences, horizontal arrows and accents, and
//! the common large operators. The dictionary attributes (`stretchy`, `accent`,
//! `movablelimits`, `minsize`, `maxsize`, …) cannot override them because
//! [`ElementNode`] carries no attribute map.
//!
//! Stretchy operators are painted with one uniformly scaled glyph rather than a
//! MATH size variant or glyph assembly, and only a bare `<mo>` is stretched: an
//! embellished operator wrapped in a grouping element keeps its natural metrics.
//! A row resolves block-axis stretching from its non-stretchy children; an
//! `<munder>`/`<mover>` resolves inline-axis stretching from its widest script.
//! Stretching never shrinks an operator, and a row of only stretchy operators
//! lacks a reference size and keeps the natural metrics instead of collapsing.
//!
//! A block math container is laid out with `math-style: normal`; an inline math
//! container and every script use `compact`. In compact style a `movablelimits`
//! base turns an under/over limit into a subscript/superscript (§3.4.2.1) and a
//! `largeop` base keeps its natural size. In normal style a `largeop` base is
//! scaled up by 1.5 in place of the missing MATH size variants.
//!
//! Operator spacing (`MathML` Core §3.3.1.2 `lspace`/`rspace`), `mmultiscripts`,
//! `mstyle`, `mpadded`, `maction`, and `semantics` are not modeled and return
//! [`LayoutError::Unsupported`] instead of producing a wrong box.
//!
//! `mtable` centers each cell in its column with no inter-cell or inter-row
//! spacing, and `ms` lays out its text without adding the default quote
//! characters.

use ae_style::computed::{ComputedStyle, PropertyValue};
use ae_text::{FontSet, shape_text_with_settings};

use crate::block::{BoxEnv, FlowState};
use crate::error::LayoutError;
use crate::fragment::{Fragment, FragmentKind, PhysicalRect, PositionedGlyph, translate};
use crate::tree::{ElementNode, Node};
use crate::used::{Display, Inherited, SpecifiedPx, resolve, resolve_specified};

/// Script font scale relative to the base math size.
const SCRIPT_SCALE: f64 = 0.7;
/// Superscript baseline shift, in em of the current math size.
const SCRIPT_SHIFT_UP: f64 = 0.45;
/// Subscript baseline shift, in em of the current math size.
const SCRIPT_SHIFT_DOWN: f64 = 0.2;
/// Fraction/radical rule thickness, in em.
const RULE_THICKNESS: f64 = 0.06;
/// Gap between a fraction rule and its operands, in em.
const FRACTION_GAP: f64 = 0.12;
/// Gap between a base and an under/over limit, in em.
const LIMIT_GAP: f64 = 0.12;
/// Fraction rule offset above the baseline, in em (the math axis).
const MATH_AXIS: f64 = 0.25;
/// Width reserved for the radical prefix, in em.
const RADICAL_PREFIX: f64 = 0.5;
/// Gap between the radical prefix and the radicand, in em.
const RADICAL_GAP: f64 = 0.1;
/// `mroot` index baseline, in em above the box baseline.
const INDEX_RAISE: f64 = 0.75;
/// Display-style scale for a `largeop`, standing in for the `MATH` size variants.
const LARGE_OPERATOR_SCALE: f64 = 1.5;

/// The `math-style` a box is laid out with.
///
/// Spec: `MathML` Core §4.3 — `normal` in display context and `compact` in
/// inline math and inside scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MathStyle {
    /// Display style: full-size operators and real above/below limits.
    Normal,
    /// Compact style: scripts and movable limits drop to the script position.
    Compact,
}

/// The axis an embellished operator stretches along.
///
/// Spec: `MathML` Core §3.2.4.1 — the stretch axis of an operator whose core
/// content is one character with an inline intrinsic stretch axis is inline;
/// every other operator stretches along the block axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StretchAxis {
    /// Horizontal stretching (arrows, accents).
    Inline,
    /// Vertical stretching (fences).
    Block,
}

/// Where a base places its under- and overscripts.
///
/// Spec: `MathML` Core §3.4.2.1 — the `movablelimits` property moves the scripts
/// to the subscript/superscript position in compact style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Limits {
    /// Scripts always stack above or below the base.
    Stacked,
    /// Scripts move to the script position in compact style.
    Movable,
}

/// Operator dictionary properties this layout consults.
///
/// Spec: `MathML` Core §3.2.4.2 and Appendix B.1.
#[derive(Debug, Clone, Copy)]
struct OperatorProps {
    /// The operator stretches to its constraint.
    stretchy: bool,
    /// The operator stretches symmetrically about the math axis.
    symmetric: bool,
    /// The operator is a large operator.
    largeop: bool,
    /// Whether above/below limits move in compact style.
    limits: Limits,
    /// Axis the operator stretches along.
    axis: StretchAxis,
}

impl OperatorProps {
    /// No property is set.
    const NONE: Self = Self {
        stretchy: false,
        symmetric: false,
        largeop: false,
        limits: Limits::Stacked,
        axis: StretchAxis::Block,
    };
}

/// A laid-out math box. Children are baseline-relative; `y = 0` is the box baseline.
pub(crate) struct MathBox {
    width: f64,
    ascent: f64,
    descent: f64,
    children: Vec<Fragment>,
}

impl MathBox {
    fn empty() -> Self {
        Self {
            width: 0.0,
            ascent: 0.0,
            descent: 0.0,
            children: Vec::new(),
        }
    }

    pub(crate) fn width(&self) -> f64 {
        self.width
    }

    pub(crate) fn ascent(&self) -> f64 {
        self.ascent
    }

    pub(crate) fn descent(&self) -> f64 {
        self.descent
    }

    fn height(&self) -> f64 {
        self.ascent + self.descent
    }

    /// Converts the baseline-relative box into a top-left fragment.
    pub(crate) fn into_fragment(mut self, kind: FragmentKind) -> Fragment {
        let height = self.height();
        for child in &mut self.children {
            translate(child, 0.0, self.ascent);
        }
        let mut fragment =
            Fragment::new(kind, PhysicalRect::new(0.0, 0.0, self.width, height), None);
        fragment.children = self.children;
        fragment
    }
}

/// Lays out a block-level math container.
///
/// Spec: `MathML` Core §2.1.1, §2.2, and §4.3. The math row is the block's
/// content; box decorations and fragments around the math box are the block
/// formatter's responsibility. The `math-style` follows the computed `display`
/// keyword so a blockified `inline math` container stays compact.
pub(crate) fn layout_block(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let style = container_style(element);
    let math = layout_element(element, &env.ctx.inherited, env.ctx.fonts, 1.0, style)?;
    let height = math.height();
    let x = env.style.border.left + env.metrics.padding.left;
    let mut fragment = math.into_fragment(FragmentKind::Math);
    fragment.node = element.node;
    translate(&mut fragment, x, state.cursor);
    state.children.push(fragment);
    state.placed_in_flow = true;
    state.cursor += height;
    Ok(())
}

/// Lays out an inline-level math container for its atomic line slot.
///
/// Spec: `MathML` Core §2.1.1, §2.2, and §4.3. An inline math container is
/// compact, and the caller places the fragment so the box baseline sits on the
/// line baseline.
pub(crate) fn layout_inline(
    element: &ElementNode<'_>,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<MathBox, LayoutError> {
    layout_element(element, inherited, fonts, 1.0, MathStyle::Compact)
}

/// The `math-style` of a block-level math container.
///
/// Spec: `MathML` Core §4.3 — the user-agent sheet makes `block math` normal and
/// `inline math` compact. Blockification keeps the computed `display` keyword, so
/// the keyword, not the used display, decides.
fn container_style(element: &ElementNode<'_>) -> MathStyle {
    match element.style.get("display") {
        Some(PropertyValue::Keyword(display)) if display.eq_ignore_ascii_case("inline math") => {
            MathStyle::Compact
        }
        _ => MathStyle::Normal,
    }
}

fn layout_element(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
    style: MathStyle,
) -> Result<MathBox, LayoutError> {
    let used = resolve(element.style, inherited)?;
    if used.display == Display::None {
        return Ok(MathBox::empty());
    }
    let name = element.name;
    if is_token(name) {
        return layout_token(element, inherited, fonts, scale, style);
    }
    if is_row(name) {
        return layout_row(&element.children, element, inherited, fonts, scale, style);
    }
    if name.eq_ignore_ascii_case("msup") {
        return layout_scripts(element, inherited, fonts, scale, style, true, false);
    }
    if name.eq_ignore_ascii_case("msub") {
        return layout_scripts(element, inherited, fonts, scale, style, false, true);
    }
    if name.eq_ignore_ascii_case("msubsup") {
        return layout_scripts(element, inherited, fonts, scale, style, true, true);
    }
    if name.eq_ignore_ascii_case("munder") {
        return layout_limits(element, inherited, fonts, scale, style, true, false);
    }
    if name.eq_ignore_ascii_case("mover") {
        return layout_limits(element, inherited, fonts, scale, style, false, true);
    }
    if name.eq_ignore_ascii_case("munderover") {
        return layout_limits(element, inherited, fonts, scale, style, true, true);
    }
    if name.eq_ignore_ascii_case("mfrac") {
        return layout_fraction(element, inherited, fonts, scale, style);
    }
    if name.eq_ignore_ascii_case("msqrt") {
        return layout_sqrt(element, inherited, fonts, scale, style);
    }
    if name.eq_ignore_ascii_case("mroot") {
        return layout_root(element, inherited, fonts, scale, style);
    }
    if name.eq_ignore_ascii_case("mspace") {
        return layout_space(element, inherited, scale);
    }
    if name.eq_ignore_ascii_case("mphantom") {
        let mut math = layout_row(&element.children, element, inherited, fonts, scale, style)?;
        math.children.clear();
        return Ok(math);
    }
    if name.eq_ignore_ascii_case("mtable") {
        return layout_table(element, inherited, fonts, scale);
    }
    Err(LayoutError::unsupported("math", name))
}

fn is_token(name: &str) -> bool {
    ["mi", "mn", "mo", "mtext", "ms"]
        .iter()
        .any(|token| name.eq_ignore_ascii_case(token))
}

/// A construct laid out as a row of baseline-aligned children.
///
/// Spec: `MathML` Core §3.3.1 and §3.3.5. An empty name is an anonymous box.
fn is_row(name: &str) -> bool {
    name.is_empty()
        || name.eq_ignore_ascii_case("math")
        || name.eq_ignore_ascii_case("mrow")
        || name.eq_ignore_ascii_case("merror")
        || name.eq_ignore_ascii_case("mtr")
        || name.eq_ignore_ascii_case("mtd")
}

/// A scripted element.
///
/// Spec: `MathML` Core §3.4.
fn is_scripted(name: &str) -> bool {
    [
        "msub",
        "msup",
        "msubsup",
        "munder",
        "mover",
        "munderover",
        "mmultiscripts",
    ]
    .iter()
    .any(|scripted| name.eq_ignore_ascii_case(scripted))
}

/// A grouping element for the embellished-operator definition.
///
/// Spec: `MathML` Core §2.1 and §3.2.4.1.
fn is_grouping(name: &str) -> bool {
    name.is_empty()
        || name.eq_ignore_ascii_case("math")
        || name.eq_ignore_ascii_case("mrow")
        || name.eq_ignore_ascii_case("merror")
        || name.eq_ignore_ascii_case("mphantom")
        || name.eq_ignore_ascii_case("mstyle")
        || name.eq_ignore_ascii_case("maction")
        || name.eq_ignore_ascii_case("semantics")
        || name.eq_ignore_ascii_case("mpadded")
}

/// The core `<mo>` of an embellished operator.
///
/// Spec: `MathML` Core §3.2.4.1 — an `<mo>`, an embellished scripted element or
/// `mfrac` through its first in-flow child, and an embellished grouping element
/// through its single non-space-like child.
fn core_operator<'a>(element: &'a ElementNode<'a>) -> Option<&'a ElementNode<'a>> {
    let name = element.name;
    if name.eq_ignore_ascii_case("mo") {
        return Some(element);
    }
    if is_scripted(name) || name.eq_ignore_ascii_case("mfrac") {
        let kids = element_children(element).ok()?;
        return kids.first().and_then(|child| core_operator(child));
    }
    if is_grouping(name) {
        let kids = element_children(element).ok()?;
        if kids.len() == 1 {
            return core_operator(kids[0]);
        }
    }
    None
}

/// Text content of a token element when it is one trimming text child.
fn token_text<'a>(element: &'a ElementNode<'a>) -> Option<&'a str> {
    let mut text: Option<&'a str> = None;
    for child in &element.children {
        match child {
            Node::Text(run) => {
                let run: &'a str = run;
                let trimmed = run.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if text.is_some() {
                    return None;
                }
                text = Some(trimmed);
            }
            Node::Element(_) => return None,
        }
    }
    text
}

/// Dictionary properties of an embellished operator.
fn operator_props_of(element: &ElementNode<'_>) -> Option<OperatorProps> {
    let core = core_operator(element)?;
    token_text(core).map(operator_props)
}

/// Dictionary properties for one operator character.
///
/// Spec: `MathML` Core Appendix B.1 and Figure 28. Only the entries this layout
/// consults are modeled: fences (block stretch, symmetric), arrows and accents
/// (inline stretch), the large operators with movable limits, and the integrals
/// (large but not movable).
fn operator_props(text: &str) -> OperatorProps {
    let mut chars = text.chars();
    let Some(character) = chars.next() else {
        return OperatorProps::NONE;
    };
    if chars.next().is_some() {
        return OperatorProps::NONE;
    }
    match character {
        '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\u{2016}' | '\u{27E8}' | '\u{27E9}'
        | '\u{2308}' | '\u{2309}' | '\u{230A}' | '\u{230B}' => OperatorProps {
            stretchy: true,
            symmetric: true,
            axis: StretchAxis::Block,
            ..OperatorProps::NONE
        },
        '\u{2190}' | '\u{2192}' | '\u{2194}' | '\u{27F5}' | '\u{27F6}' | '\u{27F7}' | '^' | '~'
        | '\u{00AF}' | '_' => OperatorProps {
            stretchy: true,
            axis: StretchAxis::Inline,
            ..OperatorProps::NONE
        },
        '\u{2211}' | '\u{220F}' | '\u{2210}' | '\u{22C0}' | '\u{22C1}' | '\u{22C2}'
        | '\u{22C3}' => OperatorProps {
            symmetric: true,
            largeop: true,
            limits: Limits::Movable,
            ..OperatorProps::NONE
        },
        '\u{222B}'..='\u{2233}' | '\u{2A0B}' | '\u{2A0C}' => OperatorProps {
            symmetric: true,
            largeop: true,
            ..OperatorProps::NONE
        },
        _ => OperatorProps::NONE,
    }
}

fn layout_token(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
    style: MathStyle,
) -> Result<MathBox, LayoutError> {
    let mut text = String::new();
    for child in &element.children {
        match child {
            Node::Text(run) => text.push_str(run),
            Node::Element(_) => {
                return Err(LayoutError::unsupported("math", "token-child"));
            }
        }
    }
    let mut scale = scale;
    if element.name.eq_ignore_ascii_case("mo")
        && style == MathStyle::Normal
        && operator_props(text.trim()).largeop
    {
        scale *= LARGE_OPERATOR_SCALE;
    }
    layout_text(element.style, text.trim(), inherited, fonts, scale)
}

fn layout_text(
    style: &ComputedStyle,
    text: &str,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
) -> Result<MathBox, LayoutError> {
    if text.is_empty() {
        return Ok(MathBox::empty());
    }
    let used = resolve(style, inherited)?;
    let mut query = used.font.clone();
    query.size_px = used.font_size * scale;
    let shaped = shape_text_with_settings(text, &query, fonts, &used.features)?;
    let mut glyphs = Vec::new();
    let mut pen = 0.0;
    let mut ascent: f64 = 0.0;
    let mut descent: f64 = 0.0;
    for cluster in &shaped.clusters {
        if cluster.is_newline {
            continue;
        }
        for glyph in &cluster.glyphs {
            glyphs.push(PositionedGlyph {
                glyph_id: glyph.glyph_id,
                cluster: glyph.cluster,
                x: pen + glyph.x_offset,
                y: -glyph.y_offset,
                advance: glyph.advance,
                missing: glyph.missing,
                face_index: Some(cluster.face_index),
                size_scale: cluster.size_scale * scale,
            });
        }
        pen += cluster.advance;
        ascent = ascent.max(cluster.ascent);
        descent = descent.max(cluster.descent);
    }
    if ascent + descent <= 0.0 {
        ascent = query.size_px * 0.8;
        descent = query.size_px * 0.2;
    }
    let mut fragment = Fragment::new(
        FragmentKind::Text,
        PhysicalRect::new(0.0, -ascent, pen, ascent + descent),
        None,
    );
    fragment.glyphs = glyphs;
    Ok(MathBox {
        width: pen,
        ascent,
        descent,
        children: vec![fragment],
    })
}

fn layout_row(
    children: &[Node<'_>],
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
    style: MathStyle,
) -> Result<MathBox, LayoutError> {
    // Spec: MathML Core §3.3.1.1 — lay out the non-stretchy children first, then
    // stretch the block-axis operators to the row's ink ascent and descent.
    let mut boxes: Vec<Option<MathBox>> = Vec::with_capacity(children.len());
    let mut stretch: Vec<bool> = Vec::with_capacity(children.len());
    let mut target_ascent: f64 = 0.0;
    let mut target_descent: f64 = 0.0;
    let mut have_reference = false;
    for child in children {
        match child {
            Node::Text(text) => {
                let math = layout_text(element.style, text.trim(), inherited, fonts, scale)?;
                target_ascent = target_ascent.max(math.ascent);
                target_descent = target_descent.max(math.descent);
                have_reference = true;
                boxes.push(Some(math));
                stretch.push(false);
            }
            Node::Element(nested) => {
                if stretches_along(nested, StretchAxis::Block) {
                    boxes.push(None);
                    stretch.push(true);
                } else {
                    let math = layout_element(nested, inherited, fonts, scale, style)?;
                    target_ascent = target_ascent.max(math.ascent);
                    target_descent = target_descent.max(math.descent);
                    have_reference = true;
                    boxes.push(Some(math));
                    stretch.push(false);
                }
            }
        }
    }
    for (index, child) in children.iter().enumerate() {
        if !stretch[index] {
            continue;
        }
        let Node::Element(nested) = child else {
            continue;
        };
        let math = if have_reference {
            layout_stretchy_block(
                nested,
                inherited,
                fonts,
                scale,
                style,
                target_ascent,
                target_descent,
            )?
        } else {
            layout_element(nested, inherited, fonts, scale, style)?
        };
        boxes[index] = Some(math);
    }
    let mut x = 0.0;
    let mut ascent: f64 = 0.0;
    let mut descent: f64 = 0.0;
    let mut fragments = Vec::new();
    for math in boxes.into_iter().flatten() {
        let width = math.width;
        ascent = ascent.max(math.ascent);
        descent = descent.max(math.descent);
        for mut fragment in math.children {
            translate(&mut fragment, x, 0.0);
            fragments.push(fragment);
        }
        x += width;
    }
    Ok(MathBox {
        width: x,
        ascent,
        descent,
        children: fragments,
    })
}

/// Whether an element is an embellished operator that stretches along `axis`.
fn stretches_along(element: &ElementNode<'_>, axis: StretchAxis) -> bool {
    operator_props_of(element).is_some_and(|props| props.stretchy && props.axis == axis)
}

/// Stretches a block-axis operator to cover a row's ink ascent and descent.
///
/// Spec: `MathML` Core §3.2.4.3 steps 4–6 and §3.3.1.1. A symmetric operator is
/// first made symmetric about the math axis; the glyph is then scaled uniformly
/// and shifted towards the line-under so its ink center matches the target. The
/// uniform scale stands in for the MATH glyph assembly that is not read, and a
/// target that does not exceed the natural height keeps the natural glyph.
fn layout_stretchy_block(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
    style: MathStyle,
    target_ascent: f64,
    target_descent: f64,
) -> Result<MathBox, LayoutError> {
    let natural = layout_element(element, inherited, fonts, scale, style)?;
    if !element.name.eq_ignore_ascii_case("mo") {
        return Ok(natural);
    }
    let properties = operator_props_of(element).unwrap_or(OperatorProps::NONE);
    let used = resolve(element.style, inherited)?;
    let axis = MATH_AXIS * used.font_size * scale;
    let (want_ascent, want_descent) = if properties.symmetric {
        let extent = (target_ascent - axis).max(target_descent + axis);
        (extent + axis, extent - axis)
    } else {
        (target_ascent, target_descent)
    };
    let want = want_ascent + want_descent;
    let natural_height = natural.ascent + natural.descent;
    if want <= natural_height || natural_height <= 0.0 {
        return Ok(natural);
    }
    let factor = want / natural_height;
    let mut stretched = layout_token(element, inherited, fonts, scale * factor, style)?;
    let shift = ((stretched.ascent - stretched.descent) - (want_ascent - want_descent)) / 2.0;
    for child in &mut stretched.children {
        translate(child, 0.0, shift);
    }
    stretched.ascent -= shift;
    stretched.descent += shift;
    Ok(stretched)
}

/// Stretches an inline-axis base operator to the width of its widest script.
///
/// Spec: `MathML` Core §3.4.2.2 and §3.4.2.3–§3.4.2.5. Only a bare `<mo>` is
/// stretched, and the glyph is scaled uniformly because the MATH glyph assembly
/// is not read.
fn stretch_inline_base(
    element: &ElementNode<'_>,
    natural: MathBox,
    target_width: f64,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
    style: MathStyle,
) -> Result<MathBox, LayoutError> {
    if target_width <= natural.width || natural.width <= 0.0 {
        return Ok(natural);
    }
    let Some(properties) = operator_props_of(element) else {
        return Ok(natural);
    };
    if !properties.stretchy || properties.axis != StretchAxis::Inline {
        return Ok(natural);
    }
    if !element.name.eq_ignore_ascii_case("mo") {
        return Ok(natural);
    }
    let factor = target_width / natural.width;
    layout_token(element, inherited, fonts, scale * factor, style)
}

/// The element children of a `MathML` construct, ignoring whitespace-only text.
fn element_children<'a>(
    element: &'a ElementNode<'a>,
) -> Result<Vec<&'a ElementNode<'a>>, LayoutError> {
    let mut out = Vec::new();
    for child in &element.children {
        match child {
            Node::Text(text) if text.trim().is_empty() => {}
            Node::Text(_) => return Err(LayoutError::unsupported("math", "stray-text")),
            Node::Element(nested) => out.push(nested),
        }
    }
    Ok(out)
}

/// Whether an embellished operator has the `movablelimits` property.
fn has_movable_limits(element: &ElementNode<'_>) -> bool {
    operator_props_of(element).is_some_and(|props| props.limits == Limits::Movable)
}

fn layout_scripts(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
    style: MathStyle,
    sup: bool,
    sub: bool,
) -> Result<MathBox, LayoutError> {
    let expected = if sup && sub { 3 } else { 2 };
    let kids = element_children(element)?;
    if kids.len() != expected {
        return Err(LayoutError::unsupported("math", "script-arity"));
    }
    let used = resolve(element.style, inherited)?;
    let size = used.font_size * scale;
    let base = layout_element(kids[0], inherited, fonts, scale, style)?;
    let mut width = base.width;
    let mut ascent = base.ascent;
    let mut descent = base.descent;
    let mut children = base.children;
    let mut script_width: f64 = 0.0;
    if sup {
        let script = layout_element(
            kids[1],
            inherited,
            fonts,
            scale * SCRIPT_SCALE,
            MathStyle::Compact,
        )?;
        let shift = SCRIPT_SHIFT_UP * size;
        ascent = ascent.max(shift + script.ascent);
        descent = descent.max(script.descent - shift);
        for mut fragment in script.children {
            translate(&mut fragment, width, -shift);
            children.push(fragment);
        }
        script_width = script_width.max(script.width);
    }
    if sub {
        let kid = if sup { kids[2] } else { kids[1] };
        let script = layout_element(
            kid,
            inherited,
            fonts,
            scale * SCRIPT_SCALE,
            MathStyle::Compact,
        )?;
        let shift = SCRIPT_SHIFT_DOWN * size;
        ascent = ascent.max(script.ascent - shift);
        descent = descent.max(shift + script.descent);
        for mut fragment in script.children {
            translate(&mut fragment, width, shift);
            children.push(fragment);
        }
        script_width = script_width.max(script.width);
    }
    width += script_width;
    Ok(MathBox {
        width,
        ascent,
        descent,
        children,
    })
}

/// Stacks an under- and/or overscript on a base.
///
/// Spec: `MathML` Core §3.4.2. In compact style an embellished operator with the
/// `movablelimits` property falls back to the subscript/superscript algorithm
/// (§3.4.2.1). Otherwise the scripts are centered on the base, separated by
/// [`LIMIT_GAP`], and a stretchy inline-axis base widens to its widest script.
fn layout_limits(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
    style: MathStyle,
    under: bool,
    over: bool,
) -> Result<MathBox, LayoutError> {
    let expected = if under && over { 3 } else { 2 };
    let kids = element_children(element)?;
    if kids.len() != expected {
        return Err(LayoutError::unsupported("math", "limit-arity"));
    }
    if style == MathStyle::Compact && has_movable_limits(kids[0]) {
        return layout_scripts(element, inherited, fonts, scale, style, over, under);
    }
    let used = resolve(element.style, inherited)?;
    let size = used.font_size * scale;
    let base = layout_element(kids[0], inherited, fonts, scale, style)?;
    let under_script = if under {
        Some(layout_element(
            kids[1],
            inherited,
            fonts,
            scale * SCRIPT_SCALE,
            MathStyle::Compact,
        )?)
    } else {
        None
    };
    let over_index = if under { 2 } else { 1 };
    let over_script = if over {
        Some(layout_element(
            kids[over_index],
            inherited,
            fonts,
            scale * SCRIPT_SCALE,
            MathStyle::Compact,
        )?)
    } else {
        None
    };
    let script_width = under_script
        .as_ref()
        .map_or(0.0, |script| script.width)
        .max(over_script.as_ref().map_or(0.0, |script| script.width));
    let base = stretch_inline_base(kids[0], base, script_width, inherited, fonts, scale, style)?;
    let width = base.width.max(script_width);
    let gap = LIMIT_GAP * size;
    let base_ascent = base.ascent;
    let base_descent = base.descent;
    let base_width = base.width;
    let mut ascent = base_ascent;
    let mut descent = base_descent;
    let mut children = Vec::new();
    let base_x = (width - base_width) / 2.0;
    for mut fragment in base.children {
        translate(&mut fragment, base_x, 0.0);
        children.push(fragment);
    }
    if let Some(script) = under_script {
        let baseline = base_descent + gap + script.ascent;
        descent = descent.max(baseline + script.descent);
        let x = (width - script.width) / 2.0;
        for mut fragment in script.children {
            translate(&mut fragment, x, baseline);
            children.push(fragment);
        }
    }
    if let Some(script) = over_script {
        let baseline = -(base_ascent + gap + script.descent);
        ascent = ascent.max(-baseline + script.ascent);
        let x = (width - script.width) / 2.0;
        for mut fragment in script.children {
            translate(&mut fragment, x, baseline);
            children.push(fragment);
        }
    }
    Ok(MathBox {
        width,
        ascent,
        descent,
        children,
    })
}

/// Centers a numerator and denominator on a rule at the math axis.
///
/// Spec: `MathML` Core §3.3.2.1. The operands are always laid out in compact
/// style; in compact context they also take the script scale because `mfrac`
/// increments `scriptlevel` when `displaystyle` is already false (§3.3.2).
fn layout_fraction(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
    style: MathStyle,
) -> Result<MathBox, LayoutError> {
    let kids = element_children(element)?;
    if kids.len() != 2 {
        return Err(LayoutError::unsupported("math", "fraction-arity"));
    }
    let used = resolve(element.style, inherited)?;
    let size = used.font_size * scale;
    let operand_scale = if style == MathStyle::Compact {
        scale * SCRIPT_SCALE
    } else {
        scale
    };
    let numerator = layout_element(kids[0], inherited, fonts, operand_scale, MathStyle::Compact)?;
    let denominator = layout_element(kids[1], inherited, fonts, operand_scale, MathStyle::Compact)?;
    let thickness = RULE_THICKNESS * size;
    let gap = FRACTION_GAP * size;
    let axis = MATH_AXIS * size;
    let width = numerator.width.max(denominator.width);
    let bar_top = -axis - thickness / 2.0;
    let bar_bottom = -axis + thickness / 2.0;
    let numerator_baseline = bar_top - gap - numerator.descent;
    let denominator_baseline = bar_bottom + gap + denominator.ascent;
    let mut children = vec![Fragment::new(
        FragmentKind::MathRule,
        PhysicalRect::new(0.0, bar_top, width, thickness),
        None,
    )];
    let numerator_x = (width - numerator.width) / 2.0;
    for mut fragment in numerator.children {
        translate(&mut fragment, numerator_x, numerator_baseline);
        children.push(fragment);
    }
    let denominator_x = (width - denominator.width) / 2.0;
    for mut fragment in denominator.children {
        translate(&mut fragment, denominator_x, denominator_baseline);
        children.push(fragment);
    }
    Ok(MathBox {
        width,
        ascent: numerator_baseline.abs() + numerator.ascent,
        descent: denominator_baseline + denominator.descent,
        children,
    })
}

/// Adds a radical prefix and overbar around `content`.
fn radical(content: MathBox, size: f64) -> MathBox {
    let thickness = RULE_THICKNESS * size;
    let gap = RADICAL_GAP * size;
    let prefix = RADICAL_PREFIX * size;
    let rule_y = -(content.ascent + gap + thickness);
    let mut children = vec![
        Fragment::new(
            FragmentKind::MathRule,
            PhysicalRect::new(0.0, rule_y, prefix + content.width, thickness),
            None,
        ),
        Fragment::new(
            FragmentKind::MathRule,
            PhysicalRect::new(
                0.0,
                rule_y,
                thickness,
                content.ascent + gap + thickness + content.descent,
            ),
            None,
        ),
    ];
    for mut fragment in content.children {
        translate(&mut fragment, prefix, 0.0);
        children.push(fragment);
    }
    MathBox {
        width: prefix + content.width,
        ascent: content.ascent + gap + thickness,
        descent: content.descent,
        children,
    }
}

fn layout_sqrt(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
    style: MathStyle,
) -> Result<MathBox, LayoutError> {
    let used = resolve(element.style, inherited)?;
    let content = layout_row(&element.children, element, inherited, fonts, scale, style)?;
    Ok(radical(content, used.font_size * scale))
}

fn layout_root(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
    style: MathStyle,
) -> Result<MathBox, LayoutError> {
    let kids = element_children(element)?;
    if kids.len() != 2 {
        return Err(LayoutError::unsupported("math", "root-arity"));
    }
    let used = resolve(element.style, inherited)?;
    let size = used.font_size * scale;
    let radicand = layout_element(kids[0], inherited, fonts, scale, style)?;
    let index = layout_element(
        kids[1],
        inherited,
        fonts,
        scale * SCRIPT_SCALE,
        MathStyle::Compact,
    )?;
    let math = radical(radicand, size);
    let index_baseline = -INDEX_RAISE * size;
    let index_width = index.width;
    let index_ascent = index.ascent;
    let index_descent = index.descent;
    let mut children = Vec::new();
    for mut fragment in index.children {
        translate(&mut fragment, 0.0, index_baseline);
        children.push(fragment);
    }
    for mut fragment in math.children {
        translate(&mut fragment, index_width, 0.0);
        children.push(fragment);
    }
    Ok(MathBox {
        width: math.width + index_width,
        ascent: math.ascent.max(-index_baseline + index_ascent),
        descent: math.descent.max(index_baseline + index_descent),
        children,
    })
}

fn layout_space(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    scale: f64,
) -> Result<MathBox, LayoutError> {
    let used = resolve(element.style, inherited)?;
    let width = match resolve_specified(
        &used.width,
        used.font_size * scale,
        used.root_font_size,
        None,
    ) {
        SpecifiedPx::Px(value) => value.max(0.0),
        SpecifiedPx::Auto | SpecifiedPx::None => 0.0,
    };
    Ok(MathBox {
        width,
        ascent: 0.0,
        descent: 0.0,
        children: Vec::new(),
    })
}

fn layout_table(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
) -> Result<MathBox, LayoutError> {
    let rows = element_children(element)?;
    let mut grid: Vec<Vec<MathBox>> = Vec::new();
    for row in rows {
        if !row.name.eq_ignore_ascii_case("mtr") {
            return Err(LayoutError::unsupported("math", row.name));
        }
        let mut cells = Vec::new();
        for cell in element_children(row)? {
            if !cell.name.eq_ignore_ascii_case("mtd") {
                return Err(LayoutError::unsupported("math", cell.name));
            }
            cells.push(layout_row(
                &cell.children,
                cell,
                inherited,
                fonts,
                scale,
                MathStyle::Compact,
            )?);
        }
        grid.push(cells);
    }
    let columns = grid.iter().map(Vec::len).max().unwrap_or(0);
    let mut widths = vec![0.0_f64; columns];
    for cells in &grid {
        for (index, cell) in cells.iter().enumerate() {
            widths[index] = widths[index].max(cell.width);
        }
    }
    let width = widths.iter().sum();
    if grid.is_empty() {
        return Ok(MathBox {
            width,
            ascent: 0.0,
            descent: 0.0,
            children: Vec::new(),
        });
    }
    let row_ascent: Vec<f64> = grid
        .iter()
        .map(|cells| cells.iter().map(|cell| cell.ascent).fold(0.0, f64::max))
        .collect();
    let row_heights: Vec<f64> = grid
        .iter()
        .enumerate()
        .map(|(index, cells)| {
            let descent = cells.iter().map(|cell| cell.descent).fold(0.0, f64::max);
            row_ascent[index] + descent
        })
        .collect();
    let mut children = Vec::new();
    let mut top = -row_ascent[0];
    for (row_index, cells) in grid.into_iter().enumerate() {
        let baseline = top + row_ascent[row_index];
        let mut column_x = 0.0;
        for (column, cell) in cells.into_iter().enumerate() {
            let x = column_x + (widths[column] - cell.width) / 2.0;
            children.push(place(cell, x, baseline));
            column_x += widths[column];
        }
        top += row_heights[row_index];
    }
    let total: f64 = row_heights.iter().sum();
    Ok(MathBox {
        width,
        ascent: row_ascent[0],
        descent: total - row_ascent[0],
        children,
    })
}

/// Wraps `math` in a [`FragmentKind::Math`] box placed so its baseline is `baseline`.
fn place(math: MathBox, x: f64, baseline: f64) -> Fragment {
    let ascent = math.ascent;
    let mut fragment = math.into_fragment(FragmentKind::Math);
    translate(&mut fragment, x, baseline - ascent);
    fragment
}
