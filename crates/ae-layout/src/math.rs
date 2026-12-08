#![forbid(unsafe_code)]

//! Basic `MathML` Core layout.
//!
//! Spec: `MathML` Core §2.2 (`math` display types), §3.2 (token elements),
//! §3.3 (scripts and fractions), §3.4 (radicals), §3.5 (`mspace`), and §3.6
//! (`mtable`).
//!
//! # Scope
//!
//! A math box is content-sized: a row packs its children left to right, a script
//! box places a smaller script beside a base, and a fraction centers a numerator
//! and denominator on a rule at the math axis. Boxes are baseline-relative
//! internally (`y = 0` is the baseline) and converted to top-left fragments by
//! [`MathBox::into_fragment`].
//!
//! The OpenType MATH table is not read. Scripts use a fixed 0.7 scale and fixed
//! 0.45em/0.2em shifts, fractions use a 0.25em math axis, and radicals use a
//! 0.5em prefix width, so the metrics are deterministic rather than
//! font-derived. Operator spacing (`MathML` Core §3.3.2), under/over scripts,
//! multiscripts, `mstyle`, `maction`, and `semantics` are not modeled and return
//! [`LayoutError::Unsupported`] instead of producing a wrong box.
//!
//! `mtable` centers each cell in its column with no inter-cell or inter-row
//! spacing, and `ms` lays out its text without adding the default quote
//! characters.

use ae_style::computed::ComputedStyle;
use ae_text::{FontSet, shape_text};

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
/// Fraction rule offset above the baseline, in em (the math axis).
const MATH_AXIS: f64 = 0.25;
/// Width reserved for the radical prefix, in em.
const RADICAL_PREFIX: f64 = 0.5;
/// Gap between the radical prefix and the radicand, in em.
const RADICAL_GAP: f64 = 0.1;
/// `mroot` index baseline, in em above the box baseline.
const INDEX_RAISE: f64 = 0.75;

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
        let mut fragment = Fragment::new(kind, PhysicalRect::new(0.0, 0.0, self.width, height));
        fragment.children = self.children;
        fragment
    }
}

/// Lays out a block-level math container.
///
/// Spec: `MathML` Core §2.2. The math row is the block's content; box decorations
/// and fragments around the math box are the block formatter's responsibility.
pub(crate) fn layout_block(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let math = layout_element(element, &env.ctx.inherited, env.ctx.fonts, 1.0)?;
    let height = math.height();
    let x = env.style.border.left + env.metrics.padding.left;
    let mut fragment = math.into_fragment(FragmentKind::Math);
    translate(&mut fragment, x, state.cursor);
    state.children.push(fragment);
    state.placed_in_flow = true;
    state.cursor += height;
    Ok(())
}

/// Lays out an inline-level math container for its atomic line slot.
///
/// Spec: `MathML` Core §2.2. The caller places the fragment so the box baseline
/// sits on the line baseline.
pub(crate) fn layout_inline(
    element: &ElementNode<'_>,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<MathBox, LayoutError> {
    layout_element(element, inherited, fonts, 1.0)
}

fn layout_element(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
) -> Result<MathBox, LayoutError> {
    let used = resolve(element.style, inherited)?;
    if used.display == Display::None {
        return Ok(MathBox::empty());
    }
    let name = element.name;
    if is_token(name) {
        return layout_token(element, inherited, fonts, scale);
    }
    if name.is_empty()
        || name.eq_ignore_ascii_case("math")
        || name.eq_ignore_ascii_case("mrow")
        || name.eq_ignore_ascii_case("merror")
        || name.eq_ignore_ascii_case("mtr")
        || name.eq_ignore_ascii_case("mtd")
    {
        return layout_row(&element.children, element, inherited, fonts, scale);
    }
    if name.eq_ignore_ascii_case("msup") {
        return layout_scripts(element, inherited, fonts, scale, true, false);
    }
    if name.eq_ignore_ascii_case("msub") {
        return layout_scripts(element, inherited, fonts, scale, false, true);
    }
    if name.eq_ignore_ascii_case("msubsup") {
        return layout_scripts(element, inherited, fonts, scale, true, true);
    }
    if name.eq_ignore_ascii_case("mfrac") {
        return layout_fraction(element, inherited, fonts, scale);
    }
    if name.eq_ignore_ascii_case("msqrt") {
        return layout_sqrt(element, inherited, fonts, scale);
    }
    if name.eq_ignore_ascii_case("mroot") {
        return layout_root(element, inherited, fonts, scale);
    }
    if name.eq_ignore_ascii_case("mspace") {
        return layout_space(element, inherited, scale);
    }
    if name.eq_ignore_ascii_case("mphantom") {
        let mut math = layout_row(&element.children, element, inherited, fonts, scale)?;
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

fn layout_token(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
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
    let shaped = shape_text(text, &query, fonts)?;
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
) -> Result<MathBox, LayoutError> {
    let mut x = 0.0;
    let mut ascent: f64 = 0.0;
    let mut descent: f64 = 0.0;
    let mut fragments = Vec::new();
    for child in children {
        let math = match child {
            Node::Text(text) => layout_text(element.style, text.trim(), inherited, fonts, scale)?,
            Node::Element(nested) => layout_element(nested, inherited, fonts, scale)?,
        };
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

fn layout_scripts(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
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
    let base = layout_element(kids[0], inherited, fonts, scale)?;
    let mut width = base.width;
    let mut ascent = base.ascent;
    let mut descent = base.descent;
    let mut children = base.children;
    let mut script_width: f64 = 0.0;
    if sup {
        let script = layout_element(kids[1], inherited, fonts, scale * SCRIPT_SCALE)?;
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
        let script = layout_element(kid, inherited, fonts, scale * SCRIPT_SCALE)?;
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

fn layout_fraction(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
) -> Result<MathBox, LayoutError> {
    let kids = element_children(element)?;
    if kids.len() != 2 {
        return Err(LayoutError::unsupported("math", "fraction-arity"));
    }
    let used = resolve(element.style, inherited)?;
    let size = used.font_size * scale;
    let numerator = layout_element(kids[0], inherited, fonts, scale)?;
    let denominator = layout_element(kids[1], inherited, fonts, scale)?;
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
        ),
        Fragment::new(
            FragmentKind::MathRule,
            PhysicalRect::new(
                0.0,
                rule_y,
                thickness,
                content.ascent + gap + thickness + content.descent,
            ),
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
) -> Result<MathBox, LayoutError> {
    let used = resolve(element.style, inherited)?;
    let content = layout_row(&element.children, element, inherited, fonts, scale)?;
    Ok(radical(content, used.font_size * scale))
}

fn layout_root(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    scale: f64,
) -> Result<MathBox, LayoutError> {
    let kids = element_children(element)?;
    if kids.len() != 2 {
        return Err(LayoutError::unsupported("math", "root-arity"));
    }
    let used = resolve(element.style, inherited)?;
    let size = used.font_size * scale;
    let radicand = layout_element(kids[0], inherited, fonts, scale)?;
    let index = layout_element(kids[1], inherited, fonts, scale * SCRIPT_SCALE)?;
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
            cells.push(layout_row(&cell.children, cell, inherited, fonts, scale)?);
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
