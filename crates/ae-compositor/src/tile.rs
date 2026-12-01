//! Viewport-distance tile grid with scroll-velocity prefetch.
//!
//! Spec: Aux Engine SPEC §13 (tile prioritization and pre-rasterization ahead
//! of scroll). Missing viewport tiles are reported. This is not a claim of
//! zero checkerboarding.

use std::collections::BTreeSet;

use crate::MAX_CONTENT_EXTENT;
use crate::error::{CompositorError, validation};

/// Edge of one tile, in CSS pixels.
pub const TILE_EDGE_PX: u32 = 256;

/// Upper bound on tiles considered by one priority query.
const MAX_PRIORITY_TILES: usize = 512;

/// Axis-aligned rectangle in content pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentRect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width. Zero is rejected by grid queries.
    pub width: u32,
    /// Height. Zero is rejected by grid queries.
    pub height: u32,
}

/// Content-pixel velocity per second. Used only to order prefetch tiles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollVelocity {
    /// Horizontal content pixels per second. Positive moves toward larger x.
    pub x: f32,
    /// Vertical content pixels per second. Positive moves toward larger y.
    pub y: f32,
}

/// Tile coordinate. Column and row increase toward the content's right and bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TileCoord {
    /// Column, starting at 0.
    pub column: u32,
    /// Row, starting at 0.
    pub row: u32,
}

/// Fixed grid over a content size. Ready tiles are recorded explicitly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileGrid {
    content_width: u32,
    content_height: u32,
    ready: BTreeSet<TileCoord>,
}

impl TileGrid {
    /// Grid covering `content_width` by `content_height` pixels.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] when an edge is zero or above
    /// [`MAX_CONTENT_EXTENT`](crate::MAX_CONTENT_EXTENT).
    pub fn new(content_width: u32, content_height: u32) -> Result<Self, CompositorError> {
        if content_width == 0
            || content_height == 0
            || content_width > MAX_CONTENT_EXTENT
            || content_height > MAX_CONTENT_EXTENT
        {
            return Err(validation(format!(
                "content edges must be 1..={MAX_CONTENT_EXTENT}"
            )));
        }
        Ok(Self {
            content_width,
            content_height,
            ready: BTreeSet::new(),
        })
    }

    /// Content size in CSS pixels.
    #[must_use]
    pub const fn content_size(&self) -> (u32, u32) {
        (self.content_width, self.content_height)
    }

    /// Tiles whose area intersects `rect`, in row-major order, clipped to the grid.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] when `rect` is empty, overflows,
    /// or covers more than [`MAX_PRIORITY_TILES`] tiles.
    pub fn tiles_covering(&self, rect: ContentRect) -> Result<Vec<TileCoord>, CompositorError> {
        let (left, top, right, bottom) = rect_edges(rect)?;
        let columns = self.content_width.div_ceil(TILE_EDGE_PX);
        let rows = self.content_height.div_ceil(TILE_EDGE_PX);
        let col_start = (left / TILE_EDGE_PX).min(columns);
        let row_start = (top / TILE_EDGE_PX).min(rows);
        let col_end = tile_end(right).min(columns);
        let row_end = tile_end(bottom).min(rows);
        if col_end <= col_start || row_end <= row_start {
            return Ok(Vec::new());
        }
        let span_cols = usize::try_from(col_end - col_start)
            .map_err(|_| validation("tile span exceeds the address width"))?;
        let span_rows = usize::try_from(row_end - row_start)
            .map_err(|_| validation("tile span exceeds the address width"))?;
        let count = span_cols
            .checked_mul(span_rows)
            .ok_or_else(|| validation("tile count overflow"))?;
        if count > MAX_PRIORITY_TILES {
            return Err(validation(format!(
                "tile query covers {count} tiles, above the {MAX_PRIORITY_TILES} limit"
            )));
        }
        let mut tiles = Vec::with_capacity(count);
        for row in row_start..row_end {
            for column in col_start..col_end {
                tiles.push(TileCoord { column, row });
            }
        }
        Ok(tiles)
    }

    /// Viewport tiles first, then tiles ahead of `velocity`, then the remaining margin.
    ///
    /// The prefetch window is one tile plus 100 ms of velocity, capped at 4096
    /// content pixels. On-screen tiles are ordered by distance to the viewport
    /// center. Ahead tiles are the nearest ones in the velocity direction.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] when the velocity is non-finite
    /// or the window exceeds the tile cap.
    pub fn prioritize(
        &self,
        viewport: ContentRect,
        velocity: ScrollVelocity,
    ) -> Result<Vec<TileCoord>, CompositorError> {
        if !velocity.x.is_finite() || !velocity.y.is_finite() {
            return Err(validation("scroll velocity must be finite"));
        }
        let expanded = expand(viewport, velocity)?;
        let mut tiles = self.tiles_covering(expanded)?;
        let center_x = i64::from(viewport.x) + i64::from(viewport.width) / 2;
        let center_y = i64::from(viewport.y) + i64::from(viewport.height) / 2;
        tiles.sort_by_key(|tile| rank(*tile, viewport, velocity, center_x, center_y));
        Ok(tiles)
    }

    /// Records that `coord` has raster content.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] when `coord` is outside the grid.
    pub fn mark_ready(&mut self, coord: TileCoord) -> Result<(), CompositorError> {
        if !self.contains(coord) {
            return Err(validation("tile is outside the content grid"));
        }
        self.ready.insert(coord);
        Ok(())
    }

    /// Whether `coord` was marked ready. Coordinates outside the grid are not ready.
    #[must_use]
    pub fn is_ready(&self, coord: TileCoord) -> bool {
        self.ready.contains(&coord)
    }

    /// Members of `tiles` that are not ready, preserving order.
    #[must_use]
    pub fn missing<'a>(&self, tiles: &'a [TileCoord]) -> Vec<&'a TileCoord> {
        tiles
            .iter()
            .filter(|tile| !self.ready.contains(tile))
            .collect()
    }

    fn contains(&self, coord: TileCoord) -> bool {
        let columns = self.content_width.div_ceil(TILE_EDGE_PX);
        let rows = self.content_height.div_ceil(TILE_EDGE_PX);
        coord.column < columns && coord.row < rows
    }
}

fn rect_edges(rect: ContentRect) -> Result<(u32, u32, u32, u32), CompositorError> {
    if rect.width == 0 || rect.height == 0 {
        return Err(validation("content rectangle is empty"));
    }
    let right = rect
        .x
        .checked_add(rect.width)
        .ok_or_else(|| validation("content rectangle overflows"))?;
    let bottom = rect
        .y
        .checked_add(rect.height)
        .ok_or_else(|| validation("content rectangle overflows"))?;
    Ok((rect.x, rect.y, right, bottom))
}

fn tile_end(edge: u32) -> u32 {
    if edge == 0 {
        0
    } else {
        (edge - 1) / TILE_EDGE_PX + 1
    }
}

fn expand(viewport: ContentRect, velocity: ScrollVelocity) -> Result<ContentRect, CompositorError> {
    let _ = rect_edges(viewport)?;
    let travel_x = travel_px(velocity.x)?;
    let travel_y = travel_px(velocity.y)?;
    let x = viewport
        .x
        .saturating_sub(TILE_EDGE_PX.saturating_add(backward_px(travel_x)));
    let y = viewport
        .y
        .saturating_sub(TILE_EDGE_PX.saturating_add(backward_px(travel_y)));
    let right = viewport
        .x
        .saturating_add(viewport.width)
        .saturating_add(TILE_EDGE_PX)
        .saturating_add(forward_px(travel_x));
    let bottom = viewport
        .y
        .saturating_add(viewport.height)
        .saturating_add(TILE_EDGE_PX)
        .saturating_add(forward_px(travel_y));
    Ok(ContentRect {
        x,
        y,
        width: right.saturating_sub(x).max(1),
        height: bottom.saturating_sub(y).max(1),
    })
}

fn travel_px(velocity: f32) -> Result<i32, CompositorError> {
    if !velocity.is_finite() {
        return Err(validation("scroll velocity must be finite"));
    }
    let pixels = velocity * 0.1;
    if !pixels.is_finite() {
        return Err(validation("scroll prefetch distance is non-finite"));
    }
    if pixels >= 4096.0 {
        return Ok(4096);
    }
    if pixels <= -4096.0 {
        return Ok(-4096);
    }
    Ok(trunc_i32(pixels))
}

fn forward_px(travel: i32) -> u32 {
    if travel <= 0 {
        0
    } else {
        u32::try_from(travel).unwrap_or(0)
    }
}

fn backward_px(travel: i32) -> u32 {
    if travel >= 0 {
        0
    } else {
        u32::try_from(-travel).unwrap_or(0)
    }
}

fn rank(
    tile: TileCoord,
    viewport: ContentRect,
    velocity: ScrollVelocity,
    center_x: i64,
    center_y: i64,
) -> (u8, u8, u64, u32, u32) {
    let off_screen = u8::from(!intersects(tile, viewport));
    let not_ahead = u8::from(off_screen == 1 && !is_ahead(tile, viewport, velocity));
    let dx = i64::from(tile_center(tile.column)) - center_x;
    let dy = i64::from(tile_center(tile.row)) - center_y;
    let dist = dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy));
    let dist = u64::try_from(dist).unwrap_or(u64::MAX);
    (off_screen, not_ahead, dist, tile.column, tile.row)
}

fn tile_center(index: u32) -> u32 {
    index
        .saturating_mul(TILE_EDGE_PX)
        .saturating_add(TILE_EDGE_PX / 2)
}

struct TileBox {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

fn tile_box(tile: TileCoord) -> TileBox {
    let left = tile.column.saturating_mul(TILE_EDGE_PX);
    let top = tile.row.saturating_mul(TILE_EDGE_PX);
    TileBox {
        left,
        top,
        right: left.saturating_add(TILE_EDGE_PX),
        bottom: top.saturating_add(TILE_EDGE_PX),
    }
}

fn intersects(tile: TileCoord, rect: ContentRect) -> bool {
    let area = tile_box(tile);
    let Ok((left, top, right, bottom)) = rect_edges(rect) else {
        return false;
    };
    area.left < right && area.right > left && area.top < bottom && area.bottom > top
}

fn is_ahead(tile: TileCoord, viewport: ContentRect, velocity: ScrollVelocity) -> bool {
    let area = tile_box(tile);
    let right = viewport.x.saturating_add(viewport.width);
    let bottom = viewport.y.saturating_add(viewport.height);
    (velocity.x > 0.0 && area.left >= right)
        || (velocity.x < 0.0 && area.right <= viewport.x)
        || (velocity.y > 0.0 && area.top >= bottom)
        || (velocity.y < 0.0 && area.bottom <= viewport.y)
}

/// `value` is inside `-4096..4096`, so the truncated integer fits in `i32`.
#[allow(clippy::cast_possible_truncation)]
fn trunc_i32(value: f32) -> i32 {
    value as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_paints_the_viewport_then_the_scroll_direction() -> Result<(), CompositorError> {
        let mut grid = TileGrid::new(1024, 256)?;
        let viewport = ContentRect {
            x: 512,
            y: 0,
            width: 256,
            height: 256,
        };
        let velocity = ScrollVelocity {
            x: -10_000.0,
            y: 0.0,
        };
        let order = grid.prioritize(viewport, velocity)?;
        let columns: Vec<u32> = order.iter().map(|tile| tile.column).collect();
        assert_eq!(columns.first().copied(), Some(2));
        let ahead: Vec<u32> = columns.iter().copied().skip(1).take(2).collect();
        assert_eq!(ahead, vec![1, 0]);
        assert!(columns.contains(&3));
        let visible = grid.tiles_covering(viewport)?;
        let Some(visible_tile) = visible.first().copied() else {
            return Err(validation("viewport tile"));
        };
        grid.mark_ready(visible_tile)?;
        assert_eq!(grid.missing(&visible), Vec::<&TileCoord>::new());
        assert!(grid.mark_ready(TileCoord { column: 9, row: 0 }).is_err());
        let uncovered = grid.prioritize(viewport, velocity)?;
        assert_ne!(grid.missing(&uncovered), Vec::<&TileCoord>::new());
        Ok(())
    }
}
