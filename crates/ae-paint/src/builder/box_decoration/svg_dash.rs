//! Stroke dashing over flattened subpaths.
//!
//! Spec: SVG 2 §13.5.7 (dash positions and cap shapes). Only the part of a
//! subpath whose stroke can reach the viewport is walked; everything before it
//! advances the pattern arithmetically, so the work follows the visible
//! length and not the path length, the offset, or the authored entry sizes.

use std::f64::consts::{FRAC_PI_4, SQRT_2};

use ae_layout::SvgLineCap;

/// Entries closer together than this many device pixels share one dash run.
/// Coverage is area-exact, so moving an edge by less than this inside a run
/// keeps the covered area and is below what one pixel resolves.
const QUANTUM: f64 = 0.125;
/// Period used for a pattern that repeats several times inside one pixel. Two
/// whole periods cover each pixel, which gives the same average coverage.
const SUBPIXEL_PERIOD: f64 = 0.5;
/// Past this many visible dashes the runs are finer than the pixels under
/// them, so the quantum grows until the pattern fits.
const MAX_DASHES: f64 = 1_048_576.0;

/// Stroke parameters the dash walk needs, all in device pixels.
#[derive(Clone, Copy)]
pub(super) struct DashStroke<'a> {
    /// Alternating dash and gap lengths, an even count.
    pub(super) lengths: &'a [f64],
    pub(super) offset: f64,
    pub(super) half_width: f64,
    pub(super) miter_limit: f64,
    pub(super) cap: SvgLineCap,
    /// Viewport `[x0, y0, x1, y1]`.
    pub(super) viewport: [f64; 4],
}

/// A periodic dash pattern ready to walk.
struct Pattern {
    /// Prefix sums of alternating dash and gap lengths, starting at `0`.
    bounds: Vec<f64>,
    phase: f64,
    cap: SvgLineCap,
}

impl Pattern {
    /// Returns `None` when the stroke is solid: the lengths sum to zero, or no
    /// gap is left uncovered.
    fn new(stroke: &DashStroke<'_>, quantum: f64) -> Option<Self> {
        // An entry this long passes the end of any path; capping it keeps the
        // period finite.
        #[allow(clippy::cast_precision_loss)]
        let longest = f64::MAX / (4.0 * stroke.lengths.len().max(1) as f64);
        let mut pairs: Vec<[f64; 2]> = stroke
            .lengths
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| pair.map(|length| length.clamp(0.0, longest)))
            .collect();
        let total: f64 = pairs.iter().flatten().sum();
        if total.is_nan() || total <= 0.0 {
            return None;
        }
        let mut phase = stroke.offset.rem_euclid(total);
        if phase.is_nan() || phase >= total {
            phase = 0.0;
        }
        let width = stroke.half_width * 2.0;
        let mut cap = stroke.cap;
        if cap != SvgLineCap::Butt && width < QUANTUM {
            // Hairline caps only lengthen each dash by the area they cover.
            let reach = if cap == SvgLineCap::Round {
                width * FRAC_PI_4
            } else {
                width
            };
            for [on, off] in &mut pairs {
                let covered = reach.min(*off);
                *on += covered;
                *off -= covered;
            }
            cap = SvgLineCap::Butt;
        }
        if cap == SvgLineCap::Butt {
            let period = SUBPIXEL_PERIOD.max(quantum);
            if total < period {
                let on: f64 = pairs.iter().map(|pair| pair[0]).sum::<f64>() / total * period;
                phase *= period / total;
                pairs = vec![[on, period - on]];
            } else {
                pairs = merge_by_area(&pairs, quantum);
            }
        } else {
            pairs = merge_covered_gaps(&pairs, quantum);
        }
        if pairs.iter().all(|pair| pair[1] <= 0.0) {
            return None;
        }
        let mut bounds = Vec::with_capacity(pairs.len() * 2 + 1);
        let mut end = 0.0;
        bounds.push(end);
        for length in pairs.into_iter().flatten() {
            end += length;
            bounds.push(end);
        }
        if phase >= end {
            phase = 0.0;
        }
        Some(Self { bounds, phase, cap })
    }

    fn total(&self) -> f64 {
        self.bounds.last().copied().unwrap_or(0.0)
    }

    fn entries(&self) -> usize {
        self.bounds.len() - 1
    }

    fn length(&self, index: usize) -> f64 {
        self.bounds[index + 1] - self.bounds[index]
    }

    /// The entry containing `position`, which lies in `[0, total)`.
    fn entry_at(&self, position: f64) -> usize {
        self.bounds[1..]
            .partition_point(|end| *end <= position)
            .min(self.entries() - 1)
    }

    fn start(&self) -> Cursor {
        let index = self.entry_at(self.phase);
        // A zero-length dash at the start position still has caps.
        let index = match index.checked_sub(1) {
            Some(dot)
                if dot.is_multiple_of(2)
                    && self.length(dot) <= 0.0
                    && self.bounds[dot].to_bits() == self.phase.to_bits() =>
            {
                dot
            }
            _ => index,
        };
        Cursor {
            index,
            at: self.phase,
        }
    }
}

/// Merges consecutive butt-capped dashes until each pair spans `quantum`.
fn merge_by_area(pairs: &[[f64; 2]], quantum: f64) -> Vec<[f64; 2]> {
    let mut merged: Vec<[f64; 2]> = Vec::new();
    let mut open = [0.0, 0.0];
    for [on, off] in pairs {
        open[0] += on;
        open[1] += off;
        if open[0] + open[1] >= quantum {
            merged.push(std::mem::take(&mut open));
        }
    }
    match merged.last_mut() {
        Some(last) => {
            last[0] += open[0];
            last[1] += open[1];
        }
        None => merged.push(open),
    }
    merged
}

/// Joins capped dashes whose gap is under `quantum`: caps at least that wide
/// already cover the gap.
fn merge_covered_gaps(pairs: &[[f64; 2]], quantum: f64) -> Vec<[f64; 2]> {
    let mut merged = Vec::new();
    let mut open = None;
    for [on, off] in pairs {
        let start = open.take().unwrap_or(0.0) + on;
        if *off < quantum {
            open = Some(start + off);
        } else {
            merged.push([start, *off]);
        }
    }
    if let Some(on) = open {
        // The run continues into the first dash of the next period.
        merged.push([on, 0.0]);
    }
    merged
}

/// A position inside the pattern.
struct Cursor {
    index: usize,
    at: f64,
}

impl Cursor {
    fn is_on(&self) -> bool {
        self.index.is_multiple_of(2)
    }

    /// Moves `distance` along the path without producing dashes.
    fn skip(&mut self, distance: f64, pattern: &Pattern) {
        self.at += distance;
        if self.at < pattern.bounds[self.index + 1] {
            return;
        }
        self.at = self.at.rem_euclid(pattern.total());
        if self.at.is_nan() || self.at >= pattern.total() {
            self.at = 0.0;
        }
        self.index = pattern.entry_at(self.at);
    }

    /// Enters the next entry at its start.
    fn advance(&mut self, pattern: &Pattern) {
        self.index += 1;
        if self.index == pattern.entries() {
            self.index = 0;
        }
        self.at = pattern.bounds[self.index];
    }
}

/// Receives one dash and the cap to draw it with; `None` stops the walk.
type EmitDash<'a> = dyn FnMut(&[[f64; 2]], SvgLineCap) -> Option<()> + 'a;

/// How [`for_each_dash`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dashing {
    /// There is no visible gap: the caller strokes the subpaths whole.
    Solid,
    /// Every visible dash was emitted.
    Done,
    /// The receiver stopped the walk.
    Stopped,
}

/// Splits `subpaths` into the dashes that can touch the viewport and passes
/// each one to `emit`.
pub(super) fn for_each_dash(
    subpaths: &[Vec<[f64; 2]>],
    stroke: &DashStroke<'_>,
    emit: &mut EmitDash<'_>,
) -> Dashing {
    let reach = stroke.half_width * stroke.miter_limit.max(SQRT_2) + 2.0;
    let [x0, y0, x1, y1] = stroke.viewport;
    let clip = [x0 - reach, y0 - reach, x1 + reach, y1 + reach];
    let visible: f64 = subpaths
        .iter()
        .flat_map(|points| points.windows(2))
        .filter_map(|pair| visible_range(pair[0], pair[1], &clip))
        .map(|(start, end, _)| end - start)
        .sum();
    let mut quantum = QUANTUM;
    let Some(mut pattern) = Pattern::new(stroke, quantum) else {
        return Dashing::Solid;
    };
    #[allow(clippy::cast_precision_loss)]
    while visible / pattern.total() * (pattern.entries() as f64 / 2.0) > MAX_DASHES {
        quantum *= 2.0;
        let Some(coarser) = Pattern::new(stroke, quantum) else {
            return Dashing::Solid;
        };
        pattern = coarser;
    }
    let mut walk = Walk {
        pattern: &pattern,
        run: Vec::new(),
        emit,
    };
    for points in subpaths {
        if walk.subpath(points, &clip).is_none() {
            return Dashing::Stopped;
        }
    }
    Dashing::Done
}

/// Distances `[start, end]` along the segment `a`–`b` that lie in `clip`, and
/// the segment length.
fn visible_range(a: [f64; 2], b: [f64; 2], clip: &[f64; 4]) -> Option<(f64, f64, f64)> {
    let delta = [b[0] - a[0], b[1] - a[1]];
    let length = delta[0].hypot(delta[1]);
    if !(length > 0.0 && length.is_finite()) {
        return None;
    }
    let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
    for axis in 0..2 {
        let (low, high) = (clip[axis] - a[axis], clip[axis + 2] - a[axis]);
        if delta[axis] == 0.0 {
            if low > 0.0 || high < 0.0 {
                return None;
            }
            continue;
        }
        let (near, far) = (low / delta[axis], high / delta[axis]);
        t0 = t0.max(near.min(far));
        t1 = t1.min(near.max(far));
    }
    (t0 <= t1).then_some((t0 * length, t1 * length, length))
}

struct Walk<'a, 'e> {
    pattern: &'a Pattern,
    /// Points of the dash being built.
    run: Vec<[f64; 2]>,
    emit: &'a mut EmitDash<'e>,
}

impl Walk<'_, '_> {
    fn subpath(&mut self, points: &[[f64; 2]], clip: &[f64; 4]) -> Option<()> {
        let mut cursor = self.pattern.start();
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let Some((start, end, length)) = visible_range(a, b, clip) else {
                self.finish(None)?;
                let length = (b[0] - a[0]).hypot(b[1] - a[1]);
                if length.is_finite() {
                    cursor.skip(length, self.pattern);
                }
                continue;
            };
            if start > 0.0 {
                self.finish(None)?;
                cursor.skip(start, self.pattern);
            }
            self.segment(a, b, [start, end, length], &mut cursor)?;
            if end < length {
                self.finish(None)?;
                cursor.skip(length - end, self.pattern);
            }
        }
        self.finish(None)
    }

    /// Walks the visible part of one segment entry by entry.
    fn segment(
        &mut self,
        a: [f64; 2],
        b: [f64; 2],
        [start, end, length]: [f64; 3],
        cursor: &mut Cursor,
    ) -> Option<()> {
        let along = [(b[0] - a[0]) / length, (b[1] - a[1]) / length];
        let point = |distance: f64| {
            if distance >= length {
                b
            } else {
                [a[0] + along[0] * distance, a[1] + along[1] * distance]
            }
        };
        let mut left = end - start;
        if cursor.is_on() && self.run.is_empty() {
            self.run.push(point(start));
        }
        loop {
            let room = self.pattern.bounds[cursor.index + 1] - cursor.at;
            if room >= left && !(room <= 0.0 && cursor.is_on()) {
                cursor.at += left;
                if cursor.is_on() {
                    self.extend(point(end));
                }
                return Some(());
            }
            left -= room;
            let here = point(end - left);
            if cursor.is_on() {
                self.extend(here);
                cursor.advance(self.pattern);
                if self.pattern.length(cursor.index) > 0.0 {
                    self.finish(Some((here, along)))?;
                }
            } else {
                cursor.advance(self.pattern);
                if left > 0.0 && self.run.is_empty() {
                    self.run.push(here);
                }
            }
            if left <= 0.0 {
                return Some(());
            }
        }
    }

    fn extend(&mut self, point: [f64; 2]) {
        if self
            .run
            .last()
            .is_none_or(|last| (last[0] - point[0]).hypot(last[1] - point[1]) > 1e-9)
        {
            self.run.push(point);
        }
    }

    /// Emits the current dash. `dot` is the end point and direction of a dash
    /// that may have no length, which still draws round and square caps.
    fn finish(&mut self, dot: Option<([f64; 2], [f64; 2])>) -> Option<()> {
        /// Half length giving a cap its direction without a visible extent.
        const DIRECTION: f64 = 1e-4;
        if self.run.len() > 1 {
            (self.emit)(&self.run, self.pattern.cap)?;
        } else if let Some((point, along)) = dot
            && self.pattern.cap != SvgLineCap::Butt
        {
            let step = [along[0] * DIRECTION, along[1] * DIRECTION];
            (self.emit)(
                &[
                    [point[0] - step[0], point[1] - step[1]],
                    [point[0] + step[0], point[1] + step[1]],
                ],
                self.pattern.cap,
            )?;
        }
        self.run.clear();
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: [f64; 4] = [0.0, 0.0, 800.0, 100.0];

    fn stroke(lengths: &[f64], offset: f64, cap: SvgLineCap) -> DashStroke<'_> {
        DashStroke {
            lengths,
            offset,
            half_width: 2.0,
            miter_limit: 4.0,
            cap,
            viewport: VIEW,
        }
    }

    /// `[start, end]` x-extents of the dashes on a horizontal line.
    fn spans(line: [f64; 2], stroke: &DashStroke<'_>) -> Option<Vec<[f64; 2]>> {
        let mut out = Vec::new();
        let outcome = for_each_dash(
            &[vec![[line[0], 50.0], [line[1], 50.0]]],
            stroke,
            &mut |run, _| {
                out.push([run[0][0], run[run.len() - 1][0]]);
                Some(())
            },
        );
        (outcome == Dashing::Done).then_some(out)
    }

    fn assert_spans(actual: Option<&Vec<[f64; 2]>>, expected: &[[f64; 2]]) {
        let matches = actual.is_some_and(|actual| {
            actual.len() == expected.len()
                && actual
                    .iter()
                    .flatten()
                    .zip(expected.iter().flatten())
                    .all(|(a, e)| (a - e).abs() < 1e-3)
        });
        assert!(matches, "{actual:?} is not {expected:?}");
    }

    /// The dash positions algorithm exactly as SVG 2 §13.5.7 writes it.
    fn spec_positions(dashes: &[f64], offset: f64, length: f64) -> Vec<[f64; 2]> {
        let sum: f64 = dashes.iter().sum();
        let offset = offset.rem_euclid(sum);
        let mut index = 0;
        let mut end = dashes[0];
        while end < offset {
            index += 1;
            end += dashes[index];
        }
        let mut position = (end - offset).min(length);
        let mut positions = Vec::new();
        if index % 2 == 0 {
            positions.push([0.0, position]);
        }
        while position < length {
            index = (index + 1) % dashes.len();
            let dash = dashes[index].min(length - position);
            if index % 2 == 0 {
                positions.push([position, position + dash]);
            }
            position += dash;
        }
        positions
    }

    #[test]
    fn positions_follow_the_specified_algorithm() {
        for (dashes, offset) in [
            (vec![10.0, 5.0], 0.0),
            (vec![10.0, 5.0], 3.0),
            (vec![10.0, 5.0], -3.0),
            (vec![10.0, 5.0], 12.0),
            (vec![7.0, 3.0, 2.0, 11.0], 9.5),
            (vec![7.0, 3.0, 2.0, 11.0], -1e6),
            (vec![1000.0, 5.0], 0.0),
        ] {
            assert_spans(
                spans([0.0, 100.0], &stroke(&dashes, offset, SvgLineCap::Butt)).as_ref(),
                &spec_positions(&dashes, offset, 100.0),
            );
        }
    }

    #[test]
    fn zero_length_dashes_draw_caps_only_when_the_cap_has_an_extent() {
        let dots = [[0.0, 0.0], [10.0, 10.0], [20.0, 20.0]];
        for cap in [SvgLineCap::Round, SvgLineCap::Square] {
            assert_spans(
                spans([0.0, 25.0], &stroke(&[0.0, 10.0], 0.0, cap)).as_ref(),
                &dots,
            );
        }
        assert_spans(
            spans([0.0, 25.0], &stroke(&[0.0, 10.0], 0.0, SvgLineCap::Butt)).as_ref(),
            &[],
        );
    }

    #[test]
    fn a_zero_length_gap_does_not_split_a_dash() {
        assert_spans(
            spans(
                [0.0, 40.0],
                &stroke(&[5.0, 0.0, 5.0, 10.0], 0.0, SvgLineCap::Butt),
            )
            .as_ref(),
            &[[0.0, 10.0], [20.0, 30.0]],
        );
    }

    #[test]
    fn a_path_far_outside_the_viewport_costs_only_its_visible_part() {
        // Dash boundaries stay at multiples of 20 from the path start.
        let found = spans([-2e9, 2e9], &stroke(&[10.0, 10.0], 0.0, SvgLineCap::Butt));
        let count = found.as_ref().map_or(0, Vec::len);
        assert!((40..=43).contains(&count), "{count}");
        let inside = found.iter().flatten().find(|span| span[0] > 100.0).copied();
        assert_eq!(inside.map(|span| span[0].round() % 20.0), Some(0.0));
    }

    #[test]
    fn extreme_patterns_finish_and_keep_their_coverage() {
        for (dashes, offset, coverage) in [
            (vec![1e-300, 1e-300], 0.0, 0.5),
            (vec![1e-5, 1e-5], 0.0, 0.5),
            (vec![1e-5, 3e-5], 1e300, 0.25),
            (vec![0.0, 1e-308, 0.0, 5e-324], -1e300, 0.0),
            (vec![f64::MAX, f64::MAX], 0.0, 1.0),
            (vec![1e-7; 200_000], 0.0, 0.5),
            (vec![1e-9; 4], f64::NAN, 0.5),
        ] {
            let covered: f64 = spans([0.0, 800.0], &stroke(&dashes, offset, SvgLineCap::Butt))
                .iter()
                .flatten()
                .map(|span| span[1] - span[0])
                .sum();
            assert!(
                (covered / 800.0 - coverage).abs() < 2e-3,
                "{:?} covers {covered}",
                &dashes[..2]
            );
        }
    }

    #[test]
    fn wide_caps_over_tiny_gaps_leave_a_solid_stroke() {
        let dashes = [0.0, 1e-9];
        assert_eq!(
            spans([0.0, 800.0], &stroke(&dashes, 0.0, SvgLineCap::Round)),
            None
        );
    }

    #[test]
    fn dashes_turn_corners_and_resume_after_leaving_the_viewport() {
        let path = vec![
            [0.0, 10.0],
            [20.0, 10.0],
            [20.0, 900.0],
            [40.0, 900.0],
            [40.0, 10.0],
        ];
        let mut runs = Vec::new();
        let done = for_each_dash(
            &[path],
            &stroke(&[30.0, 30.0], 0.0, SvgLineCap::Butt),
            &mut |run, _| {
                runs.push(run.to_vec());
                Some(())
            },
        );
        assert_eq!(done, Dashing::Done);
        assert_eq!(runs[0], [[0.0, 10.0], [20.0, 10.0], [20.0, 20.0]]);
        // 20 + 890 + 20 + 890 = 1820 is 20 past the start of dash 30.
        assert_eq!(runs.last().and_then(|run| run.last()), Some(&[40.0, 10.0]));
        assert_eq!(runs.last().and_then(|run| run.first()), Some(&[40.0, 30.0]));
    }
}
