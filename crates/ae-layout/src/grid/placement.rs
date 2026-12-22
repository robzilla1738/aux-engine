use super::ContentAlign;
use super::GridCtx;
use super::GridMargins;
use super::GridSource;
use super::ItemAlign;
use super::Placed;
use super::axis_border_offset;
use super::edge_sum;
use super::flip_item_align;
use super::item_margins;
use super::self_alignment;
use super::sizing::Tracks;
use super::sizing::bad;
use super::sizing::finite_i32;
use super::sizing::number_token;
use super::sizing::positive_usize;
use super::subgrid::adopted_grid;
use super::subgrid::axis_insets;
use super::subgrid::column_adopted;
use super::subgrid::establishes_subgrid;
use super::subgrid::subgrid_axis;
use super::subgrid::subgrid_row_blocks;
use crate::block;
use crate::block::FlowState;
use crate::error::LayoutError;
use crate::flex;
use crate::flex::BaselineGroup;
use crate::flow;
use crate::flow::content_width_spec;
use crate::flow::shift_fragment;
use crate::flow::unit_px;
use crate::fragment::Fragment;
use crate::tree::ElementNode;
use crate::tree::LaidQueryContainer;
use crate::used;
use crate::used::Role;
use crate::used::UsedMargin;
use crate::used::UsedStyle;
use crate::used::resolve;
use crate::used::resolve_specified;
use ae_css::CalcExpr;
use ae_css::ComponentValue;
use ae_css::Token;
use ae_style::computed::ComputedStyle;
use ae_style::computed::PropertyValue;
use std::rc::Rc;
pub(super) fn place_children<'a>(
    element: &'a ElementNode<'a>,
    inherited: &crate::used::Inherited,
    columns: usize,
    column_lines: &[Vec<String>],
    lock_columns: bool,
) -> Result<Vec<Placed<'a>>, LayoutError> {
    let mut needed = columns;
    let mut specs = Vec::new();
    for child in crate::anonymous::flow_children(&element.children) {
        match child {
            crate::anonymous::Child::Text(run) => specs.push(Spec {
                index: run.index,
                order: 0,
                source: GridSource::Text(run.source),
                col: AxisPos::Auto(1),
                row: AxisPos::Fixed(0, 1),
            }),
            crate::anonymous::Child::Element {
                index,
                element: child,
            } => {
                let used = resolve(child.style, inherited)?;
                if used.display == crate::used::Display::None || used.position.is_out_of_flow() {
                    continue;
                }
                // Spec: CSS Grid 1 §6 — `float` has no effect on a grid item.
                let (start, end) = bind_lines(
                    axis_lines(
                        child.style,
                        "grid-column",
                        "grid-column-start",
                        "grid-column-end",
                    )?,
                    column_lines,
                )?;
                let col = resolve_axis(
                    start,
                    end,
                    columns,
                    !lock_columns,
                    lock_columns,
                    &mut needed,
                )?;
                specs.push(Spec {
                    index,
                    order: used::integer_of(child.style, "order", 0)?,
                    source: GridSource::Element(child),
                    col,
                    row: AxisPos::Fixed(0, 1),
                });
            }
        }
    }
    let width = if lock_columns {
        columns
    } else {
        needed.max(columns)
    };
    let mut row_count = 1_usize;
    place_specs(specs, width, &mut row_count)
}

fn place_specs<'a>(
    specs: Vec<Spec<'a>>,
    columns: usize,
    row_count: &mut usize,
) -> Result<Vec<Placed<'a>>, LayoutError> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    if columns == 0 {
        return Err(LayoutError::unsupported("grid-template-columns", "missing"));
    }
    let mut occupied = vec![vec![false; columns]];
    let mut placed = Vec::new();
    let mut autos = Vec::new();
    for spec in specs {
        match spec.col {
            AxisPos::Fixed(start, end) => {
                mark(&mut occupied, start, end, 0, 1, columns);
                placed.push(spec.placed(start, end, 0, 1));
            }
            AxisPos::Auto(_) => autos.push(spec),
        }
    }
    autos.sort_by_key(|spec| (spec.order, spec.index));
    let mut row = 0_usize;
    for spec in autos {
        // Spec: CSS Grid 1 §8.5. A subgrid child occupies one row of the
        // subgrid, so an automatic column takes the first free span. When the
        // current row is full the auto-placement cursor advances to the next
        // row; CSS Grid 2 §9.2 keeps the item inside the subgrid's span
        // instead of refusing the page.
        let (span, _) = axis_query(&spec.col);
        let span = span.clamp(1, columns);
        let col = loop {
            if let Some(col) = first_col(&occupied, row, 1, span, columns) {
                break col;
            }
            row = row.saturating_add(1);
        };
        mark(&mut occupied, col, col + span, row, row + 1, columns);
        *row_count = (*row_count).max(row + 1);
        placed.push(spec.placed(col, col + span, row, row + 1));
    }
    Ok(placed)
}

fn first_col(
    occupied: &[Vec<bool>],
    row: usize,
    row_span: usize,
    col_span: usize,
    columns: usize,
) -> Option<usize> {
    (0..=columns.saturating_sub(col_span))
        .find(|&col| fits(occupied, col, col + col_span, row, row + row_span))
}
/// `grid-auto-flow` keywords.
///
/// Spec: CSS Grid 1 §7.7. `row` and `column` are mutually exclusive; `dense`
/// may appear before or after the axis keyword. The initial value is `row`.
#[derive(Clone, Copy)]
pub(super) struct AutoFlow {
    column: bool,
    dense: bool,
}

pub(super) fn auto_flow(style: &ComputedStyle) -> Result<AutoFlow, LayoutError> {
    const NAME: &str = "grid-auto-flow";
    let mut flow = AutoFlow {
        column: false,
        dense: false,
    };
    let mut seen_axis = false;
    let mut seen_dense = false;
    match style.get(NAME) {
        None => {}
        Some(PropertyValue::Keyword(keyword)) => {
            flow_keyword(&mut flow, &mut seen_axis, &mut seen_dense, keyword)?;
        }
        Some(PropertyValue::Tokens(tokens)) => {
            for token in tokens {
                match token {
                    ComponentValue::PreservedToken(Token::Whitespace) => {}
                    ComponentValue::PreservedToken(Token::Ident(ident)) => {
                        flow_keyword(&mut flow, &mut seen_axis, &mut seen_dense, ident)?;
                    }
                    other => return Err(bad(NAME, std::slice::from_ref(other))),
                }
            }
        }
        Some(other) => return Err(LayoutError::unsupported(NAME, &other.serialize())),
    }
    Ok(flow)
}

fn flow_keyword(
    flow: &mut AutoFlow,
    seen_axis: &mut bool,
    seen_dense: &mut bool,
    keyword: &str,
) -> Result<(), LayoutError> {
    const NAME: &str = "grid-auto-flow";
    match keyword {
        "row" if !*seen_axis => {
            *seen_axis = true;
            flow.column = false;
        }
        "column" if !*seen_axis => {
            *seen_axis = true;
            flow.column = true;
        }
        "dense" if !*seen_dense => {
            *seen_dense = true;
            flow.dense = true;
        }
        other => return Err(LayoutError::unsupported(NAME, other)),
    }
    Ok(())
}

/// Places items using `grid-auto-flow`.
///
/// Spec: CSS Grid 1 §8.5. Definite positions are honored first; the remaining
/// items are auto-placed in order-modified document order. `dense` restarts the
/// placement cursor for every item, while the default sparse packing keeps a
/// forward-only cursor.
pub(super) fn place_items<'a>(
    element: &'a ElementNode<'a>,
    ctx: &GridCtx<'_>,
    columns: usize,
    row_count: &mut usize,
) -> Result<Vec<Placed<'a>>, LayoutError> {
    let (specs, needed) = collect(element, ctx, columns, row_count)?;
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    let columns = if !ctx.flow.column && needed > columns {
        if ctx.column_sub.lock {
            columns
        } else if ctx.auto_columns.is_empty() {
            return Err(LayoutError::unsupported("grid-auto-columns", "auto"));
        } else {
            needed
        }
    } else {
        columns
    };
    // Spec: CSS Grid 1 §7.7. In `column` flow the two axes trade roles: items
    // fill each column and implicit columns are added to the end.
    let flows_down = !ctx.flow.column;
    let mut slots = SlotGrid::new(columns);
    let mut placed = Vec::new();
    let mut autos = Vec::new();
    for spec in specs {
        let (major, minor) = flow_axes(&spec, flows_down);
        match (major, minor) {
            (AxisPos::Fixed(major, major_end), AxisPos::Fixed(minor, minor_end)) => {
                let (major, major_end, minor, minor_end) = (*major, *major_end, *minor, *minor_end);
                slots.mark(major, major_end - major, minor, minor_end - minor);
                placed.push(spec.placed_at(flows_down, major, major_end, minor, minor_end));
            }
            _ => autos.push(spec),
        }
    }
    autos.sort_by_key(|spec| (spec.order, spec.index));
    let minor_count = if flows_down {
        columns
    } else {
        (*row_count).max(1)
    };
    let mut cursor = Cursor { major: 0, minor: 0 };
    for spec in autos {
        let (major_pos, minor_pos) = flow_axes(&spec, flows_down);
        let (major_span, major_fixed) = axis_query(major_pos);
        let (minor_span, minor_fixed) = axis_query(minor_pos);
        if major_span == 0 || minor_span == 0 {
            return Err(LayoutError::unsupported("grid-line", "span"));
        }
        let (major, minor) = if ctx.flow.dense {
            let mut origin = Cursor { major: 0, minor: 0 };
            slots.next(
                &mut origin,
                major_span,
                major_fixed,
                minor_span,
                minor_fixed,
                minor_count,
            )
        } else {
            slots.next(
                &mut cursor,
                major_span,
                major_fixed,
                minor_span,
                minor_fixed,
                minor_count,
            )
        };
        slots.mark(major, major_span, minor, minor_span);
        if flows_down {
            *row_count = (*row_count).max(major + major_span);
        } else {
            *row_count = (*row_count).max(minor_count).max(minor + minor_span);
        }
        placed.push(spec.placed_at(
            flows_down,
            major,
            major + major_span,
            minor,
            minor + minor_span,
        ));
    }
    Ok(placed)
}

fn flow_axes<'s>(spec: &'s Spec<'_>, flows_down: bool) -> (&'s AxisPos, &'s AxisPos) {
    if flows_down {
        (&spec.row, &spec.col)
    } else {
        (&spec.col, &spec.row)
    }
}

struct Spec<'a> {
    index: usize,
    order: i32,
    source: GridSource<'a>,
    col: AxisPos,
    row: AxisPos,
}

impl<'a> Spec<'a> {
    fn placed(self, col: usize, col_end: usize, row: usize, row_end: usize) -> Placed<'a> {
        Placed {
            index: self.index,
            source: self.source,
            col,
            row,
            col_end,
            row_end,
        }
    }

    /// Converts flow-axis coordinates back to grid coordinates.
    fn placed_at(
        self,
        flows_down: bool,
        major: usize,
        major_end: usize,
        minor: usize,
        minor_end: usize,
    ) -> Placed<'a> {
        if flows_down {
            self.placed(minor, minor_end, major, major_end)
        } else {
            self.placed(major, major_end, minor, minor_end)
        }
    }
}

/// Auto-placement cursor on the flow axis (`major`) and the other axis.
struct Cursor {
    major: usize,
    minor: usize,
}

/// Occupied cells in flow-axis coordinates.
struct SlotGrid {
    rows: Vec<Vec<bool>>,
    width: usize,
}

impl SlotGrid {
    fn new(width: usize) -> Self {
        Self {
            rows: Vec::new(),
            width,
        }
    }

    fn fits(&self, major: usize, major_span: usize, minor: usize, minor_span: usize) -> bool {
        !self
            .rows
            .iter()
            .skip(major)
            .take(major_span)
            .any(|cells| cells.iter().skip(minor).take(minor_span).any(|cell| *cell))
    }

    fn mark(&mut self, major: usize, major_span: usize, minor: usize, minor_span: usize) {
        let end = minor.saturating_add(minor_span);
        if end > self.width {
            self.width = end;
            for cells in &mut self.rows {
                cells.resize(end, false);
            }
        }
        while self.rows.len() < major.saturating_add(major_span) {
            self.rows.push(vec![false; self.width]);
        }
        for cells in self.rows.iter_mut().skip(major).take(major_span) {
            if minor < cells.len() {
                let stop = end.min(cells.len());
                cells[minor..stop].fill(true);
            }
        }
    }

    /// Places one item at the earliest slot at or after the cursor.
    ///
    /// Spec: CSS Grid 1 §8.5 step 4. A definite major position sets the cursor's
    /// major coordinate; a definite minor position sets its minor coordinate and
    /// only moves the major coordinate forward when the minor coordinate moves
    /// backwards.
    fn next(
        &self,
        cursor: &mut Cursor,
        major_span: usize,
        major_fixed: Option<usize>,
        minor_span: usize,
        minor_fixed: Option<usize>,
        minor_count: usize,
    ) -> (usize, usize) {
        match (major_fixed, minor_fixed) {
            (Some(major), None) => {
                if major < cursor.major {
                    cursor.minor += 1;
                }
                cursor.major = major;
                let mut minor = cursor.minor;
                while !self.fits(major, major_span, minor, minor_span) {
                    minor += 1;
                }
                cursor.minor = minor;
                (major, minor)
            }
            (None, Some(minor)) => {
                if minor < cursor.minor {
                    cursor.major += 1;
                }
                cursor.minor = minor;
                let mut major = cursor.major;
                while !self.fits(major, major_span, minor, minor_span) {
                    major += 1;
                }
                cursor.major = major;
                (major, minor)
            }
            (None, None) => {
                let limit = minor_count.max(minor_span);
                let mut major = cursor.major;
                let mut minor = cursor.minor;
                loop {
                    if minor + minor_span > limit {
                        major += 1;
                        minor = 0;
                        continue;
                    }
                    if self.fits(major, major_span, minor, minor_span) {
                        break;
                    }
                    minor += 1;
                }
                cursor.major = major;
                cursor.minor = minor;
                (major, minor)
            }
            (Some(major), Some(minor)) => (major, minor),
        }
    }
}

fn collect<'a>(
    element: &'a ElementNode<'a>,
    ctx: &GridCtx<'_>,
    columns: usize,
    row_count: &mut usize,
) -> Result<(Vec<Spec<'a>>, usize), LayoutError> {
    let mut specs = Vec::new();
    let mut needed = columns;
    for child in crate::anonymous::flow_children(&element.children) {
        match child {
            crate::anonymous::Child::Text(run) => {
                // Anonymous items are auto-placed. A span of 1 can force the
                // first implicit column when the explicit grid is empty.
                needed = if ctx.column_sub.lock {
                    needed.max(1.min(columns))
                } else {
                    needed.max(1)
                };
                specs.push(Spec {
                    index: run.index,
                    order: 0,
                    source: GridSource::Text(run.source),
                    col: AxisPos::Auto(1),
                    row: AxisPos::Auto(1),
                });
            }
            crate::anonymous::Child::Element {
                index,
                element: child,
            } => {
                let used = crate::used::resolve_cached(
                    child.style,
                    &ctx.inherited,
                    Some(ctx.env.ctx.cache.as_ref()),
                )?;
                if used.display == crate::used::Display::None || used.position.is_out_of_flow() {
                    continue;
                }
                // Spec: CSS Grid 1 §6 — `float` has no effect on a grid item.
                let (col_start, col_end) = bind_lines(
                    axis_lines(
                        child.style,
                        "grid-column",
                        "grid-column-start",
                        "grid-column-end",
                    )?,
                    &ctx.column_lines,
                )?;
                let (row_start, row_end) = bind_lines(
                    axis_lines(child.style, "grid-row", "grid-row-start", "grid-row-end")?,
                    &ctx.row_lines,
                )?;
                let col = resolve_axis(
                    col_start,
                    col_end,
                    columns,
                    !ctx.column_sub.lock,
                    ctx.column_sub.lock,
                    &mut needed,
                )?;
                if let AxisPos::Auto(span) = col {
                    needed = if ctx.column_sub.lock {
                        needed.max(span.min(columns))
                    } else {
                        needed.max(span)
                    };
                }
                specs.push(Spec {
                    index,
                    order: used::integer_of(child.style, "order", 0)?,
                    source: GridSource::Element(child),
                    col,
                    row: resolve_axis(
                        row_start,
                        row_end,
                        ctx.rows.len(),
                        !ctx.row_sub.lock,
                        ctx.row_sub.lock,
                        row_count,
                    )?,
                });
            }
        }
    }
    Ok((specs, needed))
}

fn axis_query(pos: &AxisPos) -> (usize, Option<usize>) {
    match pos {
        AxisPos::Auto(span) => (*span, None),
        AxisPos::Fixed(start, end) => (end.saturating_sub(*start), Some(*start)),
    }
}

fn fits(occupied: &[Vec<bool>], col: usize, col_end: usize, row: usize, row_end: usize) -> bool {
    for cells in occupied.iter().skip(row).take(row_end.saturating_sub(row)) {
        if cells
            .iter()
            .skip(col)
            .take(col_end.saturating_sub(col))
            .any(|cell| *cell)
        {
            return false;
        }
    }
    true
}

fn mark(
    occupied: &mut Vec<Vec<bool>>,
    col: usize,
    col_end: usize,
    row: usize,
    row_end: usize,
    columns: usize,
) {
    while occupied.len() < row_end {
        occupied.push(vec![false; columns]);
    }
    for cells in occupied
        .iter_mut()
        .skip(row)
        .take(row_end.saturating_sub(row))
    {
        for cell in cells.iter_mut().skip(col).take(col_end.saturating_sub(col)) {
            *cell = true;
        }
    }
}

pub(super) struct Measured {
    pub(super) blocks: Vec<BlockSpan>,
}

pub(super) struct BlockSpan {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) outer: f64,
    /// Baseline participation of a single-row item (CSS Box Alignment 3 §9.2).
    pub(super) baseline: Option<RowBaseline>,
}

/// One grid item's baseline preference and offset from its block-start margin edge.
#[derive(Clone, Copy)]
pub(super) struct RowBaseline {
    /// The item participates in last-baseline alignment instead of first.
    last: bool,
    /// Distance from the block-start margin edge to the chosen baseline.
    offset: f64,
}

pub(super) fn measure(
    items: &[Placed<'_>],
    ctx: &GridCtx<'_>,
    columns: &[f64],
    col_collapsed: &[bool],
) -> Result<Measured, LayoutError> {
    // Content distribution changes the gap between tracks, so a spanning
    // item's area grows with it (CSS Box Alignment 3 §5.2).
    let inline_place = axis_placement(
        ctx.tracks.inline,
        columns,
        ctx.col_gap,
        col_collapsed,
        Some(ctx.content_width),
        ctx.column_sub.lock,
    );
    let col_gap = ctx.col_gap + inline_place.gap;
    let mut blocks = Vec::with_capacity(items.len());
    for item in items {
        if subgrid_axis(&item.source, "grid-template-rows") {
            blocks.extend(subgrid_row_blocks(item, ctx, columns, col_collapsed)?);
            continue;
        }
        let area = span_size(columns, item.col, item.col_end, col_gap, col_collapsed);
        let (laid, margins, align_h) = match &item.source {
            GridSource::Element(element) => {
                let used = crate::used::resolve_cached(
                    element.style,
                    &ctx.inherited,
                    Some(ctx.env.ctx.cache.as_ref()),
                )?;
                let margins = item_margins(&used, area);
                let rtl = ctx.env.style.direction == ae_text::BaseDirection::Rtl;
                let align = self_alignment(element.style, "justify-self", ctx.items.inline, rtl)?;
                let width = force_width(element, &used, area, align, ctx, &margins)?;
                let adopted = column_adopted(item, ctx, columns, col_collapsed);
                let laid = layout_item(element, ctx, width, None, area, adopted)?;
                let align_h = self_alignment(element.style, "align-self", ctx.items.block, false)?;
                (laid, margins, align_h)
            }
            GridSource::Text(text) => {
                let margins = zero_margins();
                let width = text_inline_size(text, area, ctx.items.inline, ctx)?;
                let laid = layout_grid_text(text, ctx, ctx.env.style, &ctx.inherited, width, None)?;
                (laid, margins, ctx.items.block)
            }
        };
        // Spec: CSS Grid 1 §10.2. Auto margins are zero while track sizes
        // are calculated; definite margins still contribute.
        let outer = laid.fragment.rect.height + margins.top.fixed + margins.bottom.fixed;
        let baseline = row_baseline(item, align_h, &laid.fragment, &margins);
        blocks.push(BlockSpan {
            start: item.row,
            end: item.row_end,
            outer,
            baseline,
        });
    }
    apply_row_baselines(&mut blocks);
    Ok(Measured { blocks })
}

/// Resolves one grid item's block-axis baseline metric.
///
/// Spec: CSS Box Alignment 3 §9.1 and §9.2. A block container with no line box
/// synthesizes its baseline from the line-under border edge; only items that
/// occupy a single row join that row's baseline-sharing group.
fn row_baseline(
    item: &Placed<'_>,
    align: ItemAlign,
    fragment: &Fragment,
    margins: &GridMargins,
) -> Option<RowBaseline> {
    if !align.is_baseline() || item.row_end != item.row + 1 {
        return None;
    }
    // A subgrid's own size comes from its adopted tracks; it has no single
    // border-box baseline to contribute here.
    if subgrid_axis(&item.source, "grid-template-rows") {
        return None;
    }
    let top = fragment.rect.y;
    let (first, last) = flex::first_last_baseline(fragment).map_or(
        (fragment.rect.height, fragment.rect.height),
        |(first, last)| (first - top, last - top),
    );
    let last_align = align == ItemAlign::LastBaseline;
    let inside = if last_align { last } else { first };
    Some(RowBaseline {
        last: last_align,
        offset: margins.top.fixed + inside,
    })
}

/// Grows baseline-aligned items to their row's baseline-group extent.
///
/// Spec: CSS Box Alignment 3 §9.3 and CSS Grid 1 §11.5. Baseline alignment can
/// make a row taller than the items' own outer sizes ("baseline shim"), so the
/// group's extent replaces each member's extent while its rows are sized.
fn apply_row_baselines(blocks: &mut [BlockSpan]) {
    let rows = blocks.iter().map(|span| span.end).max().unwrap_or(0);
    let mut first = vec![None::<BaselineGroup>; rows];
    let mut last = vec![None::<BaselineGroup>; rows];
    for span in blocks.iter() {
        let Some(baseline) = span.baseline else {
            continue;
        };
        let slot = if baseline.last { &mut last } else { &mut first };
        if let Some(row) = slot.get_mut(span.start) {
            let group = row.get_or_insert(BaselineGroup::default());
            group.add(baseline.offset, span.outer - baseline.offset);
        }
    }
    for span in blocks.iter_mut() {
        let Some(baseline) = span.baseline else {
            continue;
        };
        let group = if baseline.last {
            last.get(span.start).copied().flatten()
        } else {
            first.get(span.start).copied().flatten()
        };
        if let Some(group) = group {
            span.outer = span.outer.max(group.span());
        }
    }
}

/// A laid-out grid item that still needs its area offset.
struct PendingItem {
    index: usize,
    row: usize,
    laid: crate::block::LaidBox,
    area_x: f64,
    area_y: f64,
    area_w: f64,
    area_h: f64,
    align_w: ItemAlign,
    align_h: ItemAlign,
    margins: GridMargins,
    baseline: Option<RowBaseline>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn put_items(
    ctx: &GridCtx<'_>,
    items: &[Placed<'_>],
    tracks: &Tracks<'_>,
    origin_y: f64,
    state: &mut FlowState,
    fragments: &mut Vec<Fragment>,
    containers: &mut Vec<LaidQueryContainer>,
) -> Result<(), LayoutError> {
    let inline_place = axis_placement(
        ctx.tracks.inline,
        tracks.columns,
        ctx.col_gap,
        tracks.col_collapsed,
        Some(ctx.content_width),
        ctx.column_sub.lock,
    );
    let block_place = axis_placement(
        ctx.tracks.block,
        tracks.rows,
        ctx.row_gap,
        tracks.row_collapsed,
        ctx.content_height,
        ctx.row_sub.lock,
    );
    let origin_x = if ctx.column_sub.lock {
        0.0
    } else {
        ctx.env.style.border.left + ctx.env.metrics.padding.left + inline_place.offset
    };
    let origin_y = if ctx.row_sub.lock {
        0.0
    } else {
        origin_y + block_place.offset
    };
    let mut pending = Vec::with_capacity(items.len());
    for item in items {
        pending.push(prepare_item(
            item,
            ctx,
            tracks,
            origin_x,
            origin_y,
            inline_place,
            block_place,
        )?);
    }
    // Spec: CSS Grid 1 §10.4 and CSS Box Alignment 3 §9.3. Items that share a
    // row and a baseline preference form a group; a first-baseline group sits
    // at the row's block-start edge and a last-baseline group at its block-end.
    let first = row_baseline_groups(&pending, false);
    let last = row_baseline_groups(&pending, true);
    let rtl = ctx.env.style.direction == ae_text::BaseDirection::Rtl;
    for item in pending {
        let physical_align_w = if rtl {
            flip_item_align(item.align_w)
        } else {
            item.align_w
        };
        let x = item.area_x
            + axis_border_offset(
                item.area_w,
                item.laid.fragment.rect.width,
                item.margins.left,
                item.margins.right,
                physical_align_w,
            );
        let y = item.area_y + block_offset(&item, &first, &last);
        let mut laid = item.laid;
        // The item's inline boxes and out-of-flow records are relative to its
        // own border box, so they join the container's flow state under the
        // item's path index before the box is shifted into place.
        state.adopt_laid_flow_records(&[item.index], &mut laid, x, y);
        shift_fragment(&mut laid.fragment, x, y);
        for container in &mut laid.containers {
            container.path.insert(0, item.index);
        }
        containers.append(&mut laid.containers);
        fragments.push(laid.fragment);
    }
    Ok(())
}

/// Lays out one grid item and records where its grid area starts.
///
/// Spec: CSS Grid 1 §6.2 and §6.4. The grid area is the item's containing
/// block, so its percentage margins and padding resolve against the area's
/// inline size.
fn prepare_item(
    item: &Placed<'_>,
    ctx: &GridCtx<'_>,
    tracks: &Tracks<'_>,
    origin_x: f64,
    origin_y: f64,
    inline_place: AxisPlacement,
    block_place: AxisPlacement,
) -> Result<PendingItem, LayoutError> {
    let col_gap = ctx.col_gap + inline_place.gap;
    let row_gap = ctx.row_gap + block_place.gap;
    let span_w = span_size(
        tracks.columns,
        item.col,
        item.col_end,
        col_gap,
        tracks.col_collapsed,
    );
    let (lead_x, tail_x) = axis_insets(
        &ctx.column_sub,
        item.col,
        item.col_end,
        tracks.columns.len(),
    );
    let area_w = (span_w - lead_x - tail_x).max(0.0);
    let span_h = span_size(
        tracks.rows,
        item.row,
        item.row_end,
        row_gap,
        tracks.row_collapsed,
    );
    let (lead_y, tail_y) = axis_insets(&ctx.row_sub, item.row, item.row_end, tracks.rows.len());
    let area_h = (span_h - lead_y - tail_y).max(0.0);
    let (laid, margins, align_w, align_h) = match &item.source {
        GridSource::Element(element) => {
            let used = crate::used::resolve_cached(
                element.style,
                &ctx.inherited,
                Some(ctx.env.ctx.cache.as_ref()),
            )?;
            let margins = item_margins(&used, area_w);
            let rtl = ctx.env.style.direction == ae_text::BaseDirection::Rtl;
            let align_w = self_alignment(element.style, "justify-self", ctx.items.inline, rtl)?;
            let align_h = self_alignment(element.style, "align-self", ctx.items.block, false)?;
            let width = force_width(element, &used, area_w, align_w, ctx, &margins)?;
            let height = force_height(element, &used, area_h, align_h, &margins, area_w);
            let adopted = adopted_grid(item, ctx, tracks);
            let laid = layout_item(element, ctx, width, height, area_w, adopted)?;
            (laid, margins, align_w, align_h)
        }
        GridSource::Text(text) => {
            // Spec: CSS Grid 1 §6. An anonymous item has no own box properties,
            // so it uses the container's justify-items and align-items.
            let margins = zero_margins();
            let align_w = ctx.items.inline;
            let align_h = ctx.items.block;
            let width = text_inline_size(text, area_w, align_w, ctx)?;
            let height = if align_h == ItemAlign::Stretch {
                Some(area_h.max(0.0))
            } else {
                None
            };
            let laid = layout_grid_text(text, ctx, ctx.env.style, &ctx.inherited, width, height)?;
            (laid, margins, align_w, align_h)
        }
    };
    let track_start =
        track_offset(tracks.columns, item.col, col_gap, tracks.col_collapsed) + lead_x;
    // Spec: CSS Grid 1 §4 & §11 — in `direction: rtl`, column track 1 begins at
    // the inline-start (right) edge of the grid container and advances right-to-left.
    let area_x = if ctx.env.style.direction == ae_text::BaseDirection::Rtl {
        if ctx.column_sub.lock {
            let total = span_size(
                tracks.columns,
                0,
                tracks.columns.len(),
                col_gap,
                tracks.col_collapsed,
            );
            total - (track_start + area_w)
        } else {
            let content_left = ctx.env.style.border.left + ctx.env.metrics.padding.left;
            content_left + ctx.content_width - (inline_place.offset + track_start + area_w)
        }
    } else {
        origin_x + track_start
    };
    let area_y =
        origin_y + track_offset(tracks.rows, item.row, row_gap, tracks.row_collapsed) + lead_y;
    let baseline = row_baseline(item, align_h, &laid.fragment, &margins);
    Ok(PendingItem {
        index: item.index,
        row: item.row,
        laid,
        area_x,
        area_y,
        area_w,
        area_h,
        align_w,
        align_h,
        margins,
        baseline,
    })
}

/// Block-axis offset of an item's border box inside its grid area.
///
/// Spec: CSS Box Alignment 3 §9.3. A baseline-aligned item is shifted so its
/// chosen baseline sits on its row's baseline; otherwise the item self-aligns.
fn block_offset(
    item: &PendingItem,
    first: &[Option<BaselineGroup>],
    last: &[Option<BaselineGroup>],
) -> f64 {
    let height = item.laid.fragment.rect.height;
    let Some(baseline) = item.baseline else {
        return axis_border_offset(
            item.area_h,
            height,
            item.margins.top,
            item.margins.bottom,
            item.align_h,
        );
    };
    let groups = if baseline.last { last } else { first };
    let Some(group) = groups.get(item.row).copied().flatten() else {
        return axis_border_offset(
            item.area_h,
            height,
            item.margins.top,
            item.margins.bottom,
            item.align_h,
        );
    };
    let edge = if baseline.last {
        item.area_h - group.end
    } else {
        group.start
    };
    edge - baseline.offset + item.margins.top.fixed
}

/// Extents of each row's baseline-sharing group for one preference.
///
/// Spec: CSS Box Alignment 3 §9.3. The group's extent is the largest baseline
/// offset plus the largest descent below the baseline among its members.
fn row_baseline_groups(pending: &[PendingItem], last: bool) -> Vec<Option<BaselineGroup>> {
    let rows = pending.iter().map(|item| item.row + 1).max().unwrap_or(0);
    let mut groups = vec![None::<BaselineGroup>; rows];
    for item in pending {
        let Some(baseline) = item.baseline else {
            continue;
        };
        if baseline.last != last {
            continue;
        }
        if let Some(slot) = groups.get_mut(item.row) {
            let outer =
                item.laid.fragment.rect.height + item.margins.top.fixed + item.margins.bottom.fixed;
            slot.get_or_insert(BaselineGroup::default())
                .add(baseline.offset, outer - baseline.offset);
        }
    }
    groups
}

/// Lays out an item with the grid area as its percentage inline-size basis.
///
/// Spec: CSS Grid 1 §6.2 and §6.4. The grid area is the item's containing
/// block, so its margin and padding percentages use the area's inline size.
fn layout_item(
    element: &ElementNode<'_>,
    ctx: &GridCtx<'_>,
    width: Option<f64>,
    height: Option<f64>,
    area_width: f64,
    adopted: Option<block::AdoptedGrid>,
) -> Result<crate::block::LaidBox, LayoutError> {
    block::layout_in_context_adopted(
        element,
        ctx.env,
        &ctx.inherited,
        &block::ItemLayout {
            role: Role::GridItem,
            width,
            height,
            percentage_inline_basis: area_width,
            adopted,
        },
    )
}

/// Lays out one anonymous grid item's text.
///
/// Spec: CSS Grid 1 §6. The item is an anonymous block box with the
/// container's inherited font and `white-space`, and zero margin, border,
/// and padding.
pub(super) fn layout_grid_text(
    text: &str,
    ctx: &GridCtx<'_>,
    used: &UsedStyle,
    inherited: &crate::used::Inherited,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<crate::block::LaidBox, LayoutError> {
    let fragment = crate::anonymous::layout_text(&crate::anonymous::TextLayout {
        text,
        used,
        inherited,
        fonts: ctx.env.ctx.fonts,
        constraint: ctx.env.ctx.constraint,
        width,
        height,
        node: ctx.node,
        box_pseudo: ctx.box_pseudo,
        cache: Some(Rc::clone(&ctx.env.ctx.cache)),
    })?;
    Ok(block::fragment_box(fragment))
}

fn zero_margins() -> GridMargins {
    let edge = UsedMargin {
        fixed: 0.0,
        auto: false,
    };
    GridMargins {
        top: edge,
        right: edge,
        bottom: edge,
        left: edge,
    }
}

/// Inline size of an anonymous text item inside a grid area.
///
/// Spec: CSS Grid 1 §6.2 and CSS Box Alignment 3 §6.1. `stretch` fills the
/// area. Any other alignment uses the fit-content size, since the item has
/// no definite width of its own.
fn text_inline_size(
    text: &str,
    area: f64,
    align: ItemAlign,
    ctx: &GridCtx<'_>,
) -> Result<Option<f64>, LayoutError> {
    if align == ItemAlign::Stretch {
        return Ok(Some(area.max(0.0)));
    }
    let (min, max) = crate::inline::measure_text_cached(
        text,
        ctx.env.style,
        ctx.env.ctx.fonts,
        Some(ctx.env.ctx.cache.as_ref()),
    )?;
    let available = area.max(0.0);
    let fit = min.max(available).min(max.max(min));
    Ok(Some(fit.max(0.0)))
}

/// Clamps a grid item's used content size against its `min-*`/`max-*` bounds.
///
/// Spec: CSS Grid 1 §6.2 & CSS Box Sizing 3 §4.1.
fn clamp_content_range(
    content: f64,
    min_spec: &used::Specified,
    max_spec: &used::Specified,
    used: &UsedStyle,
    basis: Option<f64>,
    extra: f64,
) -> f64 {
    let min = content_width_spec(
        resolve_specified(min_spec, used.font_size, used.root_font_size, basis),
        used.box_sizing,
        extra,
    )
    .unwrap_or(0.0);
    let clamped = match content_width_spec(
        resolve_specified(max_spec, used.font_size, used.root_font_size, basis),
        used.box_sizing,
        extra,
    ) {
        Some(max) => content.min(max),
        None => content,
    };
    clamped.max(min).max(0.0)
}

/// Resolves the automatic inline size of a grid item.
///
/// Spec: CSS Grid 1 §6.2 and CSS Box Alignment 3 §6.1. `stretch` fills the
/// grid area only when neither inline margin is `auto`; otherwise an automatic
/// size uses fit-content sizing. Definite sizes are clamped by `min-width` and
/// `max-width`.
fn force_width(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    area: f64,
    align: ItemAlign,
    ctx: &GridCtx<'_>,
    margins: &GridMargins,
) -> Result<Option<f64>, LayoutError> {
    // Spec: CSS Grid 2 §9. A subgrid is stretched; its width is ignored.
    if establishes_subgrid(element.style, "grid-template-columns") {
        return Ok(Some(fill_content(area, used, area, false, margins)));
    }
    let extra = edge_sum(used, false, area);
    let raw = if let Some(content) = block::definite_content_width(used, Some(area)) {
        content.max(0.0)
    } else if align == ItemAlign::Stretch && !margins.left.auto && !margins.right.auto {
        fill_content(area, used, area, false, margins)
    } else {
        let (min, max) = crate::flex::inline_intrinsic_cached(
            element,
            ctx.env.ctx.fonts,
            &ctx.inherited,
            Some(ctx.env.ctx.cache.as_ref()),
        )?;
        let available = (area - margins.left.fixed - margins.right.fixed - extra).max(0.0);
        min.max(available).min(max.max(min)).max(0.0)
    };
    Ok(Some(clamp_content_range(
        raw,
        &used.min_width,
        &used.max_width,
        used,
        Some(area),
        extra,
    )))
}

/// Resolves the automatic block size of a grid item.
///
/// Spec: CSS Grid 1 §6.2 and CSS Box Alignment 3 §6.2. As in the inline axis,
/// an auto margin disables stretch sizing in this axis.
fn force_height(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    area: f64,
    align: ItemAlign,
    margins: &GridMargins,
    inline_basis: f64,
) -> Option<f64> {
    if establishes_subgrid(element.style, "grid-template-rows") {
        return Some(fill_content(area, used, inline_basis, true, margins));
    }
    let spec = resolve_specified(
        &used.height,
        used.font_size,
        used.root_font_size,
        Some(area),
    );
    let extra = edge_sum(used, true, inline_basis);
    let raw = if let Some(content) = content_width_spec(spec, used.box_sizing, extra) {
        content.max(0.0)
    } else if align == ItemAlign::Stretch && !margins.top.auto && !margins.bottom.auto {
        fill_content(area, used, inline_basis, true, margins)
    } else {
        return None;
    };
    Some(clamp_content_range(
        raw,
        &used.min_height,
        &used.max_height,
        used,
        Some(area),
        extra,
    ))
}

fn fill_content(
    area: f64,
    used: &UsedStyle,
    basis: f64,
    vertical: bool,
    margins: &GridMargins,
) -> f64 {
    let margin = if vertical {
        margins.top.fixed + margins.bottom.fixed
    } else {
        margins.left.fixed + margins.right.fixed
    };
    (area - margin - edge_sum(used, vertical, basis)).max(0.0)
}

/// Offset and extra between-track gap produced by content distribution.
#[derive(Clone, Copy)]
struct AxisPlacement {
    offset: f64,
    gap: f64,
}

impl AxisPlacement {
    const NONE: Self = Self {
        offset: 0.0,
        gap: 0.0,
    };
}

/// Places a track band of `tracks` inside `content` according to `align`.
///
/// Spec: CSS Box Alignment 3 §5.2 and §5.3. `stretch` is handled while track
/// sizes are resolved; every other value leaves the tracks at their natural
/// size and distributes the remaining space here. A locked subgrid axis is
/// placed by its parent grid, so it never adds its own offset.
fn axis_placement(
    align: ContentAlign,
    tracks: &[f64],
    gap: f64,
    collapsed: &[bool],
    content: Option<f64>,
    locked: bool,
) -> AxisPlacement {
    if locked {
        return AxisPlacement::NONE;
    }
    let Some(content) = content else {
        return AxisPlacement::NONE;
    };
    let free = (content - span_size(tracks, 0, tracks.len(), gap, collapsed)).max(0.0);
    if free <= flow::EPS {
        return AxisPlacement::NONE;
    }
    let count = tracks
        .iter()
        .enumerate()
        .filter(|(index, _)| collapsed.get(*index) != Some(&true))
        .count();
    let (offset, extra) = match align {
        ContentAlign::End => (free, 0.0),
        ContentAlign::SpaceBetween if count > 1 => (0.0, free / unit_px(count - 1)),
        ContentAlign::SpaceAround if count > 0 => {
            let step = free / unit_px(count);
            (step / 2.0, step)
        }
        ContentAlign::SpaceEvenly if count > 0 => {
            let step = free / unit_px(count + 1);
            (step, step)
        }
        // `center` always centers the band; `space-around` and `space-evenly`
        // behave as `center` when there is only one track (CSS Box Alignment 3
        // §5.2).
        ContentAlign::Center | ContentAlign::SpaceAround | ContentAlign::SpaceEvenly => {
            (free / 2.0, 0.0)
        }
        // `stretch` and `start` keep the band at the start edge; `space-between`
        // with a single track behaves as `start`.
        ContentAlign::Stretch | ContentAlign::Start | ContentAlign::SpaceBetween => (0.0, 0.0),
    };
    AxisPlacement { offset, gap: extra }
}

pub(super) fn span_size(
    tracks: &[f64],
    start: usize,
    end: usize,
    gap: f64,
    collapsed: &[bool],
) -> f64 {
    if end <= start {
        return 0.0;
    }
    let mut sum = 0.0;
    let mut seen = false;
    for (index, size) in tracks.iter().enumerate().take(end).skip(start) {
        if collapsed.get(index) == Some(&true) {
            continue;
        }
        if seen {
            sum += gap;
        }
        sum += size;
        seen = true;
    }
    sum
}

fn track_offset(tracks: &[f64], index: usize, gap: f64, collapsed: &[bool]) -> f64 {
    let before = span_size(tracks, 0, index, gap, collapsed);
    let lead = index < tracks.len()
        && collapsed.get(index) != Some(&true)
        && (0..index).any(|slot| collapsed.get(slot) != Some(&true) && slot < tracks.len());
    if lead { before + gap } else { before }
}

pub(super) fn fit_mask(
    range: Option<std::ops::Range<usize>>,
    len: usize,
    placed: &[Placed<'_>],
    columns: bool,
) -> Vec<bool> {
    let mut mask = vec![false; len];
    let Some(range) = range else {
        return mask;
    };
    for index in range {
        if index >= len {
            break;
        }
        let occupied = placed.iter().any(|item| {
            if columns {
                item.col <= index && index < item.col_end
            } else {
                item.row <= index && index < item.row_end
            }
        });
        mask[index] = !occupied;
    }
    mask
}

pub(super) fn zero_collapsed(sizes: &mut [f64], collapsed: &[bool]) {
    for (size, empty) in sizes.iter_mut().zip(collapsed) {
        if *empty {
            *size = 0.0;
        }
    }
}
#[derive(Clone)]
pub(super) enum RawLine {
    Auto,
    Index(i32),
    Span(usize),
    /// A `<custom-ident>` line reference. `nth` is `None` for the bare form,
    /// which may match a named grid area before a line.
    Name {
        nth: Option<i32>,
        name: String,
    },
    SpanName {
        nth: i32,
        name: String,
    },
}

#[derive(Clone, Copy)]
pub(super) enum GridLine {
    Auto,
    Index(i32),
    Span(usize),
}

#[derive(Clone, Copy)]
pub(super) enum AxisPos {
    Fixed(usize, usize),
    Auto(usize),
}

pub(super) fn axis_lines(
    style: &ComputedStyle,
    shorthand: &str,
    start: &str,
    end: &str,
) -> Result<(RawLine, RawLine), LayoutError> {
    // Spec: CSS Grid 1 §8.4. The `grid-area` shorthand sets row-start,
    // column-start, row-end, and column-end in that order; omitted values
    // duplicate a bare `<custom-ident>` or default to `auto`.
    if let Some(value) = style.get("grid-area") {
        let parts = area_parts(value)?;
        let row_start = parts.first().cloned().unwrap_or(RawLine::Auto);
        let column_start = parts
            .get(1)
            .cloned()
            .unwrap_or_else(|| omitted_grid_line(&row_start));
        let row_end = parts
            .get(2)
            .cloned()
            .unwrap_or_else(|| omitted_grid_line(&row_start));
        let column_end = parts
            .get(3)
            .cloned()
            .unwrap_or_else(|| omitted_grid_line(&column_start));
        let (from, to) = if shorthand == "grid-column" {
            (column_start, column_end)
        } else {
            (row_start, row_end)
        };
        return Ok((from, to));
    }
    if let Some(value) = style.get(shorthand) {
        return parse_axis_value(value, shorthand);
    }
    Ok((
        parse_single(style.get(start), start)?,
        parse_single(style.get(end), end)?,
    ))
}

/// Splits a `grid-area` value into one to four line contributions.
fn area_parts(value: &PropertyValue) -> Result<Vec<RawLine>, LayoutError> {
    const NAME: &str = "grid-area";
    match value {
        PropertyValue::Keyword(keyword) if keyword == "auto" => Ok(vec![RawLine::Auto]),
        PropertyValue::Keyword(keyword) => Ok(vec![RawLine::Name {
            nth: None,
            name: keyword.clone(),
        }]),
        PropertyValue::Number(number) => Ok(vec![RawLine::Index(finite_i32(*number, NAME)?)]),
        PropertyValue::Tokens(tokens) => {
            let mut parts = Vec::new();
            let mut index = 0;
            loop {
                let (line, next) = read_line(tokens, index, NAME)?;
                parts.push(line);
                index = skip_ws(tokens, next);
                if index == tokens.len() {
                    break;
                }
                if !matches!(
                    tokens.get(index),
                    Some(ComponentValue::PreservedToken(Token::Delim('/')))
                ) || parts.len() == 4
                {
                    return Err(bad(NAME, tokens));
                }
                index += 1;
            }
            Ok(parts)
        }
        other => Err(LayoutError::unsupported(NAME, &other.serialize())),
    }
}

fn parse_single(value: Option<&PropertyValue>, name: &str) -> Result<RawLine, LayoutError> {
    let Some(value) = value else {
        return Ok(RawLine::Auto);
    };
    match value {
        PropertyValue::Keyword(keyword) if keyword == "auto" => Ok(RawLine::Auto),
        PropertyValue::Keyword(keyword) => Ok(RawLine::Name {
            nth: None,
            name: keyword.clone(),
        }),
        PropertyValue::Number(number) => Ok(RawLine::Index(finite_i32(*number, name)?)),
        PropertyValue::Tokens(tokens) => {
            let (line, next) = read_line(tokens, 0, name)?;
            if skip_ws(tokens, next) != tokens.len() {
                return Err(bad(name, tokens));
            }
            Ok(line)
        }
        other => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

/// Spec: CSS Grid 1 §8.4 — when an end (or `grid-area` secondary) `<grid-line>`
/// is omitted, it copies a bare `<custom-ident>` from its paired start line;
/// otherwise it defaults to `auto`.
fn omitted_grid_line(source: &RawLine) -> RawLine {
    match source {
        RawLine::Name { nth: None, name } => RawLine::Name {
            nth: None,
            name: name.clone(),
        },
        _ => RawLine::Auto,
    }
}

fn parse_axis_value(value: &PropertyValue, name: &str) -> Result<(RawLine, RawLine), LayoutError> {
    match value {
        PropertyValue::Keyword(keyword) if keyword == "auto" => Ok((RawLine::Auto, RawLine::Auto)),
        PropertyValue::Keyword(keyword) => {
            let start = RawLine::Name {
                nth: None,
                name: keyword.clone(),
            };
            let end = omitted_grid_line(&start);
            Ok((start, end))
        }
        PropertyValue::Number(number) => {
            Ok((RawLine::Index(finite_i32(*number, name)?), RawLine::Auto))
        }
        PropertyValue::Tokens(tokens) => parse_axis_tokens(tokens, name),
        other => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

fn parse_axis_tokens(
    tokens: &[ComponentValue],
    name: &str,
) -> Result<(RawLine, RawLine), LayoutError> {
    let (first, mut index) = read_line(tokens, 0, name)?;
    index = skip_ws(tokens, index);
    if index == tokens.len() {
        let second = omitted_grid_line(&first);
        return Ok((first, second));
    }
    if !matches!(
        tokens.get(index),
        Some(ComponentValue::PreservedToken(Token::Delim('/')))
    ) {
        return Err(bad(name, tokens));
    }
    let (second, index) = read_line(tokens, index + 1, name)?;
    if skip_ws(tokens, index) != tokens.len() {
        return Err(bad(name, tokens));
    }
    Ok((first, second))
}

fn read_line(
    tokens: &[ComponentValue],
    index: usize,
    name: &str,
) -> Result<(RawLine, usize), LayoutError> {
    let index = skip_ws(tokens, index);
    let Some(value) = tokens.get(index) else {
        return Err(LayoutError::unsupported(name, "missing"));
    };
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident)) if ident == "auto" => {
            Ok((RawLine::Auto, index + 1))
        }
        ComponentValue::PreservedToken(Token::Ident(ident)) if ident == "span" => {
            read_span(tokens, index + 1, name)
        }
        ComponentValue::PreservedToken(Token::Ident(ident)) => {
            let (nth, next) = trailing_nth(tokens, index + 1, name)?;
            Ok((
                RawLine::Name {
                    nth,
                    name: ident.to_ascii_lowercase(),
                },
                next,
            ))
        }
        _ => {
            let line = line_number_value(value)
                .map(|val| finite_i32(val, name))
                .transpose()?
                .ok_or_else(|| bad(name, tokens))?;
            let next = skip_ws(tokens, index + 1);
            if let Some(ComponentValue::PreservedToken(Token::Ident(ident))) = tokens.get(next)
                && ident != "span"
                && ident != "auto"
            {
                return Ok((
                    RawLine::Name {
                        nth: Some(line),
                        name: ident.to_ascii_lowercase(),
                    },
                    next + 1,
                ));
            }
            Ok((RawLine::Index(line), index + 1))
        }
    }
}

fn line_number_value(component: &ComponentValue) -> Option<f64> {
    match component {
        ComponentValue::PreservedToken(token) => number_token(token),
        ComponentValue::Function { name, value } => {
            CalcExpr::parse_function(name, value).ok()?.resolve_number()
        }
        ComponentValue::SimpleBlock { .. } => None,
    }
}

pub(super) fn skip_ws(tokens: &[ComponentValue], mut index: usize) -> usize {
    while matches!(
        tokens.get(index),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        index += 1;
    }
    index
}

fn read_span(
    tokens: &[ComponentValue],
    index: usize,
    name: &str,
) -> Result<(RawLine, usize), LayoutError> {
    let index = skip_ws(tokens, index);
    let Some(value) = tokens.get(index) else {
        return Err(bad(name, tokens));
    };
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident))
            if ident != "auto" && ident != "span" =>
        {
            let (nth, next) = trailing_nth(tokens, index + 1, name)?;
            Ok((
                RawLine::SpanName {
                    nth: nth.unwrap_or(1),
                    name: ident.to_ascii_lowercase(),
                },
                next,
            ))
        }
        _ => {
            let span = line_number_value(value)
                .and_then(positive_usize)
                .ok_or_else(|| bad(name, tokens))?;
            let next = skip_ws(tokens, index + 1);
            if let Some(ComponentValue::PreservedToken(Token::Ident(ident))) = tokens.get(next)
                && ident != "auto"
                && ident != "span"
            {
                return Ok((
                    RawLine::SpanName {
                        nth: i32::try_from(span)
                            .map_err(|_| LayoutError::unsupported("grid-line", "range"))?,
                        name: ident.to_ascii_lowercase(),
                    },
                    next + 1,
                ));
            }
            Ok((RawLine::Span(span), index + 1))
        }
    }
}

/// Reads an optional trailing `<integer>` after a line name.
///
/// The integer is `None` when absent, which distinguishes the bare
/// `<custom-ident>` form that may name a grid area.
fn trailing_nth(
    tokens: &[ComponentValue],
    index: usize,
    name: &str,
) -> Result<(Option<i32>, usize), LayoutError> {
    let index = skip_ws(tokens, index);
    let Some(component) = tokens.get(index) else {
        return Ok((None, index));
    };
    let Some(value) = line_number_value(component) else {
        return Ok((None, index));
    };
    Ok((Some(finite_i32(value, name)?), index + 1))
}

pub(super) fn bind_lines(
    lines: (RawLine, RawLine),
    names: &[Vec<String>],
) -> Result<(GridLine, GridLine), LayoutError> {
    let start = bind_line(lines.0, names, None, LineSide::Start)?;
    let origin = match start {
        GridLine::Index(index) if index > 0 => Some(usize_from_i32(index - 1)?),
        _ => None,
    };
    let end = bind_line(lines.1, names, origin, LineSide::End)?;
    Ok((start, end))
}

#[derive(Clone, Copy)]
enum LineSide {
    Start,
    End,
}

fn bind_line(
    line: RawLine,
    names: &[Vec<String>],
    after: Option<usize>,
    side: LineSide,
) -> Result<GridLine, LayoutError> {
    match line {
        RawLine::Auto => Ok(GridLine::Auto),
        RawLine::Index(index) => Ok(GridLine::Index(index)),
        RawLine::Span(span) => Ok(GridLine::Span(span)),
        RawLine::Name { nth, name } => css_line(area_or_named_line(names, &name, nth, side)?),
        RawLine::SpanName { nth, name } => {
            if !names
                .iter()
                .any(|line| line.iter().any(|item| item == &name))
            {
                // Spec: CSS Grid 1 §8.3 — when no line carries the name, all
                // implicit lines do, so `span <n> <name>` is an ordinary span.
                let span = usize::try_from(nth)
                    .map_err(|_| LayoutError::unsupported("grid-line", "span"))?;
                if span == 0 {
                    return Err(LayoutError::unsupported("grid-line", "span"));
                }
                return Ok(GridLine::Span(span));
            }
            let Some(after) = after else {
                return Err(LayoutError::unsupported("grid-line", "name"));
            };
            css_line(named_line(names, &name, nth, Some(after))?)
        }
    }
}

/// Resolves a `<custom-ident>` placement against a named grid area first.
///
/// Spec: CSS Grid 1 §8.3. A bare `grid-row-start: foo` prefers the first line
/// named `foo-start` (`foo-end` for an end property), which named grid areas
/// generate implicitly. The numbered form and the fallback count lines named
/// `foo`.
fn area_or_named_line(
    names: &[Vec<String>],
    name: &str,
    nth: Option<i32>,
    side: LineSide,
) -> Result<usize, LayoutError> {
    if nth.is_none() {
        let suffix = match side {
            LineSide::Start => "-start",
            LineSide::End => "-end",
        };
        let prefixed = format!("{name}{suffix}");
        if names
            .iter()
            .any(|line| line.iter().any(|item| item == &prefixed))
        {
            return named_line(names, &prefixed, 1, None);
        }
    }
    named_line(names, name, nth.unwrap_or(1), None)
}

fn css_line(index: usize) -> Result<GridLine, LayoutError> {
    let number = i32::try_from(index.saturating_add(1))
        .map_err(|_| LayoutError::unsupported("grid-line", "range"))?;
    Ok(GridLine::Index(number))
}

fn named_line(
    lines: &[Vec<String>],
    name: &str,
    nth: i32,
    after: Option<usize>,
) -> Result<usize, LayoutError> {
    if nth == 0 {
        return Err(LayoutError::unsupported("grid-line", "0"));
    }
    let hits: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(index, names)| {
            after.is_none_or(|start| *index > start) && names.iter().any(|item| item == name)
        })
        .map(|(index, _)| index)
        .collect();
    let chosen = if nth > 0 {
        let slot =
            usize::try_from(nth - 1).map_err(|_| LayoutError::unsupported("grid-line", "name"))?;
        hits.get(slot).copied()
    } else {
        let mag = usize::try_from(nth.unsigned_abs())
            .map_err(|_| LayoutError::unsupported("grid-line", "name"))?;
        hits.len()
            .checked_sub(mag)
            .and_then(|slot| hits.get(slot).copied())
    };
    if let Some(chosen) = chosen {
        return Ok(chosen);
    }
    if after.is_some() {
        return Err(LayoutError::unsupported("grid-line", "name"));
    }
    // Spec: CSS Grid 1 §8.3 — "If not enough lines with that name exist, all
    // implicit grid lines are assumed to have that name". The first implicit
    // line on the end side sits one track past the explicit grid; both
    // Chromium and the CSS Grid WPT
    // (`grid-placement-unknown-named-area-001`) place a named start there.
    if nth > 0 {
        let offset =
            usize::try_from(nth - 1).map_err(|_| LayoutError::unsupported("grid-line", "name"))?;
        return Ok(lines.len().saturating_add(offset));
    }
    // Lines before the explicit grid are not modeled; the nearest
    // representable implicit line is the start edge.
    Ok(0)
}

pub(super) fn resolve_axis(
    start: GridLine,
    end: GridLine,
    explicit: usize,
    grow: bool,
    clamp: bool,
    count: &mut usize,
) -> Result<AxisPos, LayoutError> {
    match (start, end) {
        (GridLine::Auto, GridLine::Auto) => Ok(AxisPos::Auto(1)),
        // Spec: CSS Grid 1 §8.3.1 — if the placement contains two spans, the
        // end span is discarded, so `span 2 / span 2` places as `span 2`.
        (GridLine::Span(span), GridLine::Auto | GridLine::Span(_))
        | (GridLine::Auto, GridLine::Span(span)) => {
            if span == 0 {
                return Err(LayoutError::unsupported("grid-line", "span"));
            }
            let span = if clamp {
                span.min(explicit.max(1))
            } else {
                span
            };
            Ok(AxisPos::Auto(span))
        }
        (start, end) => {
            let (start, end) = definite_span(start, end, explicit, grow, clamp, count)?;
            Ok(AxisPos::Fixed(start, end))
        }
    }
}

fn definite_span(
    start: GridLine,
    end: GridLine,
    explicit: usize,
    grow: bool,
    clamp: bool,
    count: &mut usize,
) -> Result<(usize, usize), LayoutError> {
    let lines = explicit.saturating_add(1);
    let (start, end) = match (start, end) {
        (GridLine::Index(start), GridLine::Index(end)) => {
            (line_index(start, lines)?, line_index(end, lines)?)
        }
        (GridLine::Index(start), GridLine::Span(span)) => {
            let start = line_index(start, lines)?;
            (start, start.saturating_add(span))
        }
        (GridLine::Index(start), GridLine::Auto) => {
            let start = line_index(start, lines)?;
            (start, start.saturating_add(1))
        }
        (GridLine::Span(span), GridLine::Index(end)) => {
            let end = line_index(end, lines)?;
            // Spec: CSS Grid 1 §8.3.1 — a span that reaches before line 1
            // grows into the implicit grid. This formatter does not model
            // lines before the first explicit line, so it clamps there.
            (end.saturating_sub(span), end)
        }
        (GridLine::Auto, GridLine::Index(end)) => {
            let end = line_index(end, lines)?;
            (end.saturating_sub(1), end)
        }
        _ => return Err(LayoutError::unsupported("grid-line", "span")),
    };
    let (start, end) = ordered(start, end);
    if end > *count {
        if clamp {
            if *count == 0 {
                return Err(LayoutError::unsupported("grid-column", "missing"));
            }
            let end = (*count).min(end);
            let start = start.min(end.saturating_sub(1));
            return Ok((start, end));
        }
        if !grow {
            return Err(LayoutError::unsupported("grid-column", "implicit"));
        }
        *count = end;
    }
    Ok((start, end))
}

fn ordered(start: usize, end: usize) -> (usize, usize) {
    if start == end {
        // Spec: CSS Grid 1 §8.3.1 — a placement that names the same line
        // twice is invalid. Keep a one-track footprint at that line instead
        // of refusing the whole page.
        return (start, start.saturating_add(1));
    }
    if start < end {
        (start, end)
    } else {
        (end, start)
    }
}

fn line_index(line: i32, line_count: usize) -> Result<usize, LayoutError> {
    if line > 0 {
        return usize_from_i32(line - 1);
    }
    if line < 0 {
        // Spec: CSS Grid 1 §8.3.1 — negative integers count backwards from the
        // explicit grid's end edge (`line_count`). A negative line that reaches
        // before line 1 grows into the implicit grid; like `named_line` and
        // `Span / Index`, this formatter clamps lines before the explicit start
        // edge to `0` instead of failing layout.
        let mag = usize::try_from(line.unsigned_abs()).unwrap_or(usize::MAX);
        return Ok(line_count.saturating_sub(mag));
    }
    Err(LayoutError::unsupported("grid-line", "0"))
}

fn usize_from_i32(value: i32) -> Result<usize, LayoutError> {
    let value = u32::try_from(value).map_err(|_| LayoutError::unsupported("grid-line", "range"))?;
    usize::try_from(value).map_err(|_| LayoutError::unsupported("grid-line", "range"))
}
