#![forbid(unsafe_code)]

//! Deterministic Aux Sans and Aux Mono TrueType faces.
//!
//! Both faces map ASCII U+0020..=U+007E to glyphs 1..=95 on a 1000-unit em,
//! with 800 ascent and -200 descent. Glyph 96 is U+2022 BULLET.
//! Aux Mono uses a fixed one-em advance.
//! Aux Sans uses square cells, trims each letter's empty outside columns and
//! adds half a cell of space on either side. Its word space spans three cells.
//!
//! Printable ASCII is a hand-written 5x8 pixel font. Aux Mono uses 140-unit
//! columns. Both use rows of 100 units: the first seven rows rise from the
//! alphabetic baseline and the eighth row is the descender row. Each horizontal run
//! of set pixels becomes a clockwise rectangle contour, and the non-zero winding
//! rule fills the letterform, so a page of text draws distinct shapes instead of a
//! wall of boxes.
//! Glyph 0 is `.notdef`: a hollow box with a diagonal slash, reserved for scalars
//! the cmap does not cover and deliberately unlike any letter. U+0020 keeps an
//! empty outline.

use crate::error::TextError;

const BULLET: u16 = 0x2022;
const BULLET_GLYPH: u16 = 96;
pub(super) const GLYPH_COUNT: u16 = BULLET_GLYPH + 1;
const UPEM: u16 = 1000;
const ADVANCE: u16 = 1000;
const ADVANCE_I16: i16 = 1000;
const ASCENT: i16 = 800;
const DESCENT: i16 = -200;

/// Columns in one bitmap glyph.
const BITMAP_COLUMNS: usize = 5;

/// Rows in one bitmap glyph: seven above the baseline plus one descender row.
const BITMAP_ROWS: usize = 8;

/// Font units per bitmap column. Five columns span 700 units, the same width as
/// the `.notdef` box.
const CELL_WIDTH: i16 = 140;

/// Font units per bitmap row.
const CELL_HEIGHT: i16 = 100;

/// Rows above the baseline. Row 7 is the descender row, so the last inked row of
/// a capital sits on the baseline and row 7 hangs below it.
const BASELINE_ROW: i16 = 7;

/// Left edge of every glyph's pixel grid in font units. The grid spans 150..850,
/// the same horizontal extent as the `.notdef` box.
const GRID_LEFT: i16 = 150;

/// One point loop in font units, `y` up. Bitmap pixels are emitted clockwise, and
/// the `.notdef` counter travels counter-clockwise so it punches a hole.
type Ring = [(i16, i16); 4];

/// The `.notdef` glyph: a hollow box with a diagonal slash through the counter.
///
/// The outer ring and the slash wind clockwise; the inner ring winds
/// counter-clockwise. The slash overlaps both rings, so the non-zero rule keeps
/// it solid while the counter between the rings stays open.
const NOTDEF_RINGS: [Ring; 3] = [
    [(150, 700), (850, 700), (850, -100), (150, -100)],
    [(300, 550), (300, 50), (700, 50), (700, 550)],
    [(650, 650), (750, 650), (450, -50), (350, -50)],
];

/// Bitmaps for printable ASCII, indexed by `scalar - 0x20`.
///
/// Each entry is eight `/`-separated rows of five cells, top row first. `#` is
/// ink and `.` is background. Every glyph has its own shape; U+0020 is the only
/// blank entry. Row 7 is below the alphabetic baseline, which is what gives
/// `g`, `j`, `p`, `q`, `y`, and the comma their descenders.
const GLYPHS: [&str; 95] = [
    // U+0020 SPACE
    "...../...../...../...../...../...../...../.....",
    // U+0021 !
    "..#../..#../..#../..#../..#../...../..#../.....",
    // U+0022 "
    ".#.#./.#.#./.#.#./...../...../...../...../.....",
    // U+0023 #
    ".#.#./.#.#./#####/.#.#./#####/.#.#./.#.#./.....",
    // U+0024 $
    "..#../.####/#.#../.###./..#.#/####./..#../.....",
    // U+0025 %
    "##..#/##.#./...#./..#../.#.../.#.##/#..##/.....",
    // U+0026 &
    ".##../#..#./#.#../.#.../#.#.#/#..#./.##.#/.....",
    // U+0027 '
    "..#../..#../.#.../...../...../...../...../.....",
    // U+0028 (
    "...#./..#../.#.../.#.../.#.../..#../...#./.....",
    // U+0029 )
    ".#.../..#../...#./...#./...#./..#../.#.../.....",
    // U+002A *
    "...../..#../#.#.#/.###./#.#.#/..#../...../.....",
    // U+002B +
    "...../..#../..#../#####/..#../..#../...../.....",
    // U+002C ,
    "...../...../...../...../...../..#../..#../.#...",
    // U+002D -
    "...../...../...../#####/...../...../...../.....",
    // U+002E .
    "...../...../...../...../...../.##../.##../.....",
    // U+002F /
    "....#/...#./...#./..#../.#.../.#.../#..../.....",
    // U+0030 0
    ".###./#...#/#..##/#.#.#/##..#/#...#/.###./.....",
    // U+0031 1
    "..#../.##../..#../..#../..#../..#../.###./.....",
    // U+0032 2
    ".###./#...#/....#/...#./..#../.#.../#####/.....",
    // U+0033 3
    "#####/...#./..#../...#./....#/#...#/.###./.....",
    // U+0034 4
    "...#./..##./.#.#./#..#./#####/...#./...#./.....",
    // U+0035 5
    "#####/#..../####./....#/....#/#...#/.###./.....",
    // U+0036 6
    "..##./.#.../#..../####./#...#/#...#/.###./.....",
    // U+0037 7
    "#####/....#/...#./..#../.#.../.#.../.#.../.....",
    // U+0038 8
    ".###./#...#/#...#/.###./#...#/#...#/.###./.....",
    // U+0039 9
    ".###./#...#/#...#/.####/....#/...#./.##../.....",
    // U+003A :
    "...../...../.##../.##../...../.##../.##../.....",
    // U+003B ;
    "...../...../.##../.##../...../.##../..#../.#...",
    // U+003C <
    "...#./..#../.#.../#..../.#.../..#../...#./.....",
    // U+003D =
    "...../...../#####/...../#####/...../...../.....",
    // U+003E >
    ".#.../..#../...#./....#/...#./..#../.#.../.....",
    // U+003F ?
    ".###./#...#/....#/...#./..#../...../..#../.....",
    // U+0040 @
    ".###./#...#/#.###/#.#.#/#.###/#..../.###./.....",
    // U+0041 A
    "..#../.#.#./#...#/#...#/#####/#...#/#...#/.....",
    // U+0042 B
    "####./#...#/#...#/####./#...#/#...#/####./.....",
    // U+0043 C
    ".###./#...#/#..../#..../#..../#...#/.###./.....",
    // U+0044 D
    "####./#...#/#...#/#...#/#...#/#...#/####./.....",
    // U+0045 E
    "#####/#..../#..../####./#..../#..../#####/.....",
    // U+0046 F
    "#####/#..../#..../####./#..../#..../#..../.....",
    // U+0047 G
    ".###./#...#/#..../#.###/#...#/#...#/.####/.....",
    // U+0048 H
    "#...#/#...#/#...#/#####/#...#/#...#/#...#/.....",
    // U+0049 I
    ".###./..#../..#../..#../..#../..#../.###./.....",
    // U+004A J
    "..###/...#./...#./...#./...#./...#./.##../.....",
    // U+004B K
    "#...#/#..#./#.#../##.../#.#../#..#./#...#/.....",
    // U+004C L
    "#..../#..../#..../#..../#..../#..../#####/.....",
    // U+004D M
    "#...#/##.##/#.#.#/#.#.#/#...#/#...#/#...#/.....",
    // U+004E N
    "#...#/##..#/#.#.#/#.#.#/#..##/#...#/#...#/.....",
    // U+004F O
    ".###./#...#/#...#/#...#/#...#/#...#/.###./.....",
    // U+0050 P
    "####./#...#/#...#/####./#..../#..../#..../.....",
    // U+0051 Q
    ".###./#...#/#...#/#...#/#.#.#/#..#./.##.#/.....",
    // U+0052 R
    "####./#...#/#...#/####./#.#../#..#./#...#/.....",
    // U+0053 S
    ".####/#..../#..../.###./....#/....#/####./.....",
    // U+0054 T
    "#####/..#../..#../..#../..#../..#../..#../.....",
    // U+0055 U
    "#...#/#...#/#...#/#...#/#...#/#...#/.###./.....",
    // U+0056 V
    "#...#/#...#/#...#/#...#/#...#/.#.#./..#../.....",
    // U+0057 W
    "#...#/#...#/#...#/#.#.#/#.#.#/##.##/#...#/.....",
    // U+0058 X
    "#...#/#...#/.#.#./..#../.#.#./#...#/#...#/.....",
    // U+0059 Y
    "#...#/#...#/.#.#./..#../..#../..#../..#../.....",
    // U+005A Z
    "#####/....#/...#./..#../.#.../#..../#####/.....",
    // U+005B [
    ".###./.#.../.#.../.#.../.#.../.#.../.###./.....",
    // U+005C \
    "#..../.#.../.#.../..#../...#./...#./....#/.....",
    // U+005D ]
    ".###./...#./...#./...#./...#./...#./.###./.....",
    // U+005E ^
    "..#../.#.#./#...#/...../...../...../...../.....",
    // U+005F _
    "...../...../...../...../...../...../...../#####",
    // U+0060 `
    ".#.../..#../...#./...../...../...../...../.....",
    // U+0061 a
    "...../...../.###./....#/.####/#...#/.####/.....",
    // U+0062 b
    "#..../#..../####./#...#/#...#/#...#/####./.....",
    // U+0063 c
    "...../...../.###./#...#/#..../#...#/.###./.....",
    // U+0064 d
    "....#/....#/.####/#...#/#...#/#...#/.####/.....",
    // U+0065 e
    "...../...../.###./#...#/#####/#..../.###./.....",
    // U+0066 f
    "..##./.#.../.#.../####./.#.../.#.../.#.../.....",
    // U+0067 g
    "...../...../.###./#...#/#...#/.####/....#/.###.",
    // U+0068 h
    "#..../#..../####./#...#/#...#/#...#/#...#/.....",
    // U+0069 i
    "..#../...../..#../..#../..#../..#../..#../.....",
    // U+006A j
    "...#./...../...#./...#./...#./...#./...#./.##..",
    // U+006B k
    "#..../#..../#..#./#.#../##.../#.#../#..#./.....",
    // U+006C l
    ".##../..#../..#../..#../..#../..#../..##./.....",
    // U+006D m
    "...../...../##.#./#.#.#/#.#.#/#.#.#/#.#.#/.....",
    // U+006E n
    "...../...../####./#...#/#...#/#...#/#...#/.....",
    // U+006F o
    "...../...../.###./#...#/#...#/#...#/.###./.....",
    // U+0070 p
    "...../...../####./#...#/#...#/####./#..../#....",
    // U+0071 q
    "...../...../.####/#...#/#...#/.####/....#/....#",
    // U+0072 r
    "...../...../#.##./##..#/#..../#..../#..../.....",
    // U+0073 s
    "...../...../.####/#..../.###./....#/####./.....",
    // U+0074 t
    ".#.../.#.../####./.#.../.#.../.#..#/..##./.....",
    // U+0075 u
    "...../...../#...#/#...#/#...#/#..##/.##.#/.....",
    // U+0076 v
    "...../...../#...#/#...#/#...#/.#.#./..#../.....",
    // U+0077 w
    "...../...../#...#/#...#/#.#.#/#.#.#/.#.#./.....",
    // U+0078 x
    "...../...../#...#/.#.#./..#../.#.#./#...#/.....",
    // U+0079 y
    "...../...../#...#/#...#/#...#/.####/....#/.###.",
    // U+007A z
    "...../...../#####/...#./..#../.#.../#####/.....",
    // U+007B {
    "..##./.#.../.#.../#..../.#.../.#.../..##./.....",
    // U+007C |
    "..#../..#../..#../..#../..#../..#../..#../.....",
    // U+007D }
    ".##../...#./...#./....#/...#./...#./.##../.....",
    // U+007E ~
    "...../...../.#..#/#.##./...../...../...../.....",
];

/// One glyph's parsed ink, top row first.
type Bitmap = [[bool; BITMAP_COLUMNS]; BITMAP_ROWS];

/// Parses one [`GLYPHS`] entry into its pixel grid.
///
/// # Errors
/// Returns [`TextError::FontData`] when the entry is not exactly eight rows of
/// five `#`/`.` cells, which keeps a typo in the table from producing a
/// silently wrong face.
fn glyph_bitmap(index: usize) -> Result<Bitmap, TextError> {
    let art = GLYPHS.get(index).ok_or(TextError::FontData)?;
    let mut bitmap = [[false; BITMAP_COLUMNS]; BITMAP_ROWS];
    let mut rows = art.split('/');
    for row in &mut bitmap {
        let art_row = rows.next().ok_or(TextError::FontData)?;
        if art_row.len() != BITMAP_COLUMNS {
            return Err(TextError::FontData);
        }
        for (cell, shape) in row.iter_mut().zip(art_row.bytes()) {
            *cell = match shape {
                b'#' => true,
                b'.' => false,
                _ => return Err(TextError::FontData),
            };
        }
    }
    if rows.next().is_some() {
        return Err(TextError::FontData);
    }
    Ok(bitmap)
}

/// A clockwise rectangle ring from its top-left and bottom-right corners.
fn rectangle(left: i16, top: i16, right: i16, bottom: i16) -> Ring {
    [(left, top), (right, top), (right, bottom), (left, bottom)]
}

/// Horizontal outward growth of each stroke rectangle in the bold design.
/// Half a cell keeps letter counters open in both families.
const BOLD_EXPAND_X: i16 = 35;

/// Vertical outward growth of each stroke rectangle in the bold design.
const BOLD_EXPAND_Y: i16 = 25;

/// Thickens every stroke rectangle outward for the weight-700 faces. The
/// rings stay clockwise, so overlaps merge under the non-zero winding rule.
fn embolden(rings: &mut [Ring]) {
    for ring in rings {
        ring[0] = (ring[0].0 - BOLD_EXPAND_X, ring[0].1 + BOLD_EXPAND_Y);
        ring[1] = (ring[1].0 + BOLD_EXPAND_X, ring[1].1 + BOLD_EXPAND_Y);
        ring[2] = (ring[2].0 + BOLD_EXPAND_X, ring[2].1 - BOLD_EXPAND_Y);
        ring[3] = (ring[3].0 - BOLD_EXPAND_X, ring[3].1 - BOLD_EXPAND_Y);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Mono,
    Sans,
}

/// The same horizontal geometry drives both TrueType outlines and advances.
/// Spec: OpenType §Horizontal Metrics Table (`hmtx`), long horizontal metric.
struct GlyphGrid {
    origin: i16,
    column_width: i16,
    advance: u16,
}

impl GlyphGrid {
    fn new(family: Family, bitmap: &Bitmap) -> Result<Self, TextError> {
        if family == Family::Mono {
            return Ok(Self {
                origin: GRID_LEFT,
                column_width: CELL_WIDTH,
                advance: ADVANCE,
            });
        }
        let mut ink = (0..BITMAP_COLUMNS).filter(|&column| bitmap.iter().any(|row| row[column]));
        let first = ink.next().ok_or(TextError::FontData)?;
        let last = ink.next_back().unwrap_or(first);
        // Two half-cell bearings separate adjacent outlines by one cell.
        let first = i16::try_from(first).map_err(|_| TextError::FontData)?;
        let last = i16::try_from(last).map_err(|_| TextError::FontData)?;
        Ok(Self {
            origin: CELL_HEIGHT / 2 - first * CELL_HEIGHT,
            column_width: CELL_HEIGHT,
            advance: u16::try_from((last - first + 2) * CELL_HEIGHT)
                .map_err(|_| TextError::FontData)?,
        })
    }
}

/// Joins each row's adjacent ink cells into one rectangle.
///
/// Horizontal runs keep the contour count low and every ring winds the same way,
/// so touching and overlapping rectangles fill as one shape under the non-zero
/// winding rule.
///
/// # Errors
/// Returns [`TextError::FontData`] when a bitmap index or coordinate does not fit
/// the font-unit encoding.
fn bitmap_rings(bitmap: &Bitmap, grid: &GlyphGrid) -> Result<Vec<Ring>, TextError> {
    let mut rings = Vec::new();
    for (row, cells) in bitmap.iter().enumerate() {
        let row = i16::try_from(row).map_err(|_| TextError::FontData)?;
        let top = (BASELINE_ROW - row)
            .checked_mul(CELL_HEIGHT)
            .ok_or(TextError::FontData)?;
        let bottom = top.checked_sub(CELL_HEIGHT).ok_or(TextError::FontData)?;
        let mut column = 0;
        while column < BITMAP_COLUMNS {
            if !cells[column] {
                column = column.saturating_add(1);
                continue;
            }
            let start = column;
            while column < BITMAP_COLUMNS && cells[column] {
                column = column.saturating_add(1);
            }
            let left = grid
                .origin
                .checked_add(
                    i16::try_from(start)
                        .map_err(|_| TextError::FontData)?
                        .checked_mul(grid.column_width)
                        .ok_or(TextError::FontData)?,
                )
                .ok_or(TextError::FontData)?;
            let right = left
                .checked_add(
                    i16::try_from(column - start)
                        .map_err(|_| TextError::FontData)?
                        .checked_mul(grid.column_width)
                        .ok_or(TextError::FontData)?,
                )
                .ok_or(TextError::FontData)?;
            rings.push(rectangle(left, top, right, bottom));
        }
    }
    Ok(rings)
}

/// One encoded glyph and the horizontal origin its outline implies.
struct EncodedGlyph {
    advance: u16,
    /// The simple `glyf` record, or empty for a glyph with no ink.
    record: Vec<u8>,
    /// Minimum `x` of the outline in font units, or zero for an empty glyph.
    ///
    /// Skrifa normalizes a scaled outline so this point lands at the `hmtx` left
    /// side bearing (`FreeType`'s phantom-point shift), so `hmtx` must record the
    /// same value. A stale `150` would slide every glyph whose ink does not start
    /// in column 0 to the left by the difference.
    x_min: i16,
}

/// Encodes one simple `glyf` record: 10-byte header, contour end points, no
/// instructions, one on-curve flag per point, then the 16-bit x and y deltas.
///
/// An empty ring list yields a zero-length record, which `loca` maps to an empty
/// glyph.
///
/// # Errors
/// Returns [`TextError::FontData`] when a contour or delta does not fit its
/// 16-bit field.
fn encode_glyph<const N: usize>(
    rings: &[[(i16, i16); N]],
    advance: u16,
) -> Result<EncodedGlyph, TextError> {
    if rings.is_empty() {
        return Ok(EncodedGlyph {
            advance,
            record: Vec::new(),
            x_min: 0,
        });
    }
    let contours = i16::try_from(rings.len()).map_err(|_| TextError::FontData)?;
    let points = rings.len().checked_mul(N).ok_or(TextError::FontData)?;
    let &(mut x_min, mut y_min) = rings
        .first()
        .and_then(|ring| ring.first())
        .ok_or(TextError::FontData)?;
    let mut x_max = x_min;
    let mut y_max = y_min;
    for ring in rings {
        for &(x, y) in ring {
            x_min = x_min.min(x);
            x_max = x_max.max(x);
            y_min = y_min.min(y);
            y_max = y_max.max(y);
        }
    }

    let mut glyph = Vec::with_capacity(10 + rings.len() * 2 + points * 5);
    push_i16(&mut glyph, contours);
    push_i16(&mut glyph, x_min);
    push_i16(&mut glyph, y_min);
    push_i16(&mut glyph, x_max);
    push_i16(&mut glyph, y_max);
    for index in 1..=rings.len() {
        let end = index.checked_mul(N).and_then(|at| at.checked_sub(1));
        push_u16(
            &mut glyph,
            u16::try_from(end.ok_or(TextError::FontData)?).map_err(|_| TextError::FontData)?,
        );
    }
    push_u16(&mut glyph, 0);
    glyph.extend(std::iter::repeat_n(0x01, points));

    let mut previous = 0i16;
    for ring in rings {
        for &(x, _) in ring {
            push_i16(
                &mut glyph,
                x.checked_sub(previous).ok_or(TextError::FontData)?,
            );
            previous = x;
        }
    }
    previous = 0;
    for ring in rings {
        for &(_, y) in ring {
            push_i16(
                &mut glyph,
                y.checked_sub(previous).ok_or(TextError::FontData)?,
            );
            previous = y;
        }
    }
    Ok(EncodedGlyph {
        advance,
        record: glyph,
        x_min,
    })
}

/// A single clockwise contour centered at half cap height. Both faces use
/// the same ink diameter, even though their advances differ.
const BULLET_RING: [(i16, i16); 16] = [
    (0, 200),
    (77, 185),
    (141, 141),
    (185, 77),
    (200, 0),
    (185, -77),
    (141, -141),
    (77, -185),
    (0, -200),
    (-77, -185),
    (-141, -141),
    (-185, -77),
    (-200, 0),
    (-185, 77),
    (-141, 141),
    (-77, 185),
];

fn bullet_glyph(family: Family) -> Result<EncodedGlyph, TextError> {
    // A half-em plus a quarter cell on each side preserves the rounded
    // OS/2 average width of Aux Sans as well as all ASCII metrics.
    let advance = if family == Family::Mono { ADVANCE } else { 550 };
    let center = i16::try_from(advance / 2).map_err(|_| TextError::FontData)?;
    let ring = BULLET_RING.map(|(x, y)| (center + x, 350 + y));
    encode_glyph(&[ring], advance)
}

/// The assembled glyphs in glyph order, plus the `maxp` limits they need.
struct GlyphTable {
    glyphs: Vec<EncodedGlyph>,
    max_points: u16,
    max_contours: u16,
}

impl GlyphTable {
    /// Builds `.notdef`, the blank space, and one record per printable scalar.
    ///
    /// # Errors
    /// Returns [`TextError::FontData`] when a bitmap is malformed or a glyph does
    /// not fit the TrueType encoding.
    fn build(family: Family, bold: bool) -> Result<Self, TextError> {
        let mut glyphs = Vec::with_capacity(usize::from(GLYPH_COUNT));
        glyphs.push(encode_glyph(&NOTDEF_RINGS, ADVANCE)?);
        let space = if family == Family::Mono { ADVANCE } else { 300 };
        glyphs.push(encode_glyph::<4>(&[], space)?);
        let mut max_points =
            u16::try_from(NOTDEF_RINGS.len() * 4).map_err(|_| TextError::FontData)?;
        let mut max_contours =
            u16::try_from(NOTDEF_RINGS.len()).map_err(|_| TextError::FontData)?;
        for index in 1..GLYPHS.len() {
            let bitmap = glyph_bitmap(index)?;
            let grid = GlyphGrid::new(family, &bitmap)?;
            let mut rings = bitmap_rings(&bitmap, &grid)?;
            if bold {
                embolden(&mut rings);
            }
            let points =
                u16::try_from(rings.len().saturating_mul(4)).map_err(|_| TextError::FontData)?;
            let contours = u16::try_from(rings.len()).map_err(|_| TextError::FontData)?;
            max_points = max_points.max(points);
            max_contours = max_contours.max(contours);
            glyphs.push(encode_glyph(&rings, grid.advance)?);
        }
        glyphs.push(bullet_glyph(family)?);
        max_points =
            max_points.max(u16::try_from(BULLET_RING.len()).map_err(|_| TextError::FontData)?);
        if glyphs.len() != usize::from(GLYPH_COUNT) {
            return Err(TextError::FontData);
        }
        Ok(Self {
            glyphs,
            max_points,
            max_contours,
        })
    }
}

/// The `glyf` table: every glyph record back to back in glyph order.
fn glyf_table(glyphs: &[EncodedGlyph]) -> Vec<u8> {
    let mut table = Vec::new();
    for glyph in glyphs {
        table.extend_from_slice(&glyph.record);
    }
    table
}

/// Builds the Aux Mono test face.
///
/// # Errors
/// Returns [`TextError::FontData`] if a table offset does not fit in the SFNT directory.
pub fn builtin_mono_font() -> Result<Vec<u8>, TextError> {
    build_face(Family::Mono, false)
}

pub(crate) fn builtin_sans_font() -> Result<Vec<u8>, TextError> {
    build_face(Family::Sans, false)
}

/// Builds the weight-700 member of a builtin family, so `font-weight: bold`
/// selects a real bold face instead of synthesizing one (CSS Fonts 4 §2.2).
pub(crate) fn builtin_bold_font(mono: bool) -> Result<Vec<u8>, TextError> {
    build_face(if mono { Family::Mono } else { Family::Sans }, true)
}

fn build_face(family: Family, bold: bool) -> Result<Vec<u8>, TextError> {
    let glyphs = GlyphTable::build(family, bold)?;
    let total: u32 = glyphs
        .glyphs
        .iter()
        .map(|glyph| u32::from(glyph.advance))
        .sum();
    let count = u32::from(GLYPH_COUNT);
    let average = i16::try_from((total + count / 2) / count).map_err(|_| TextError::FontData)?;
    let weight = if bold { 700 } else { 400 };
    let tables = [
        (*b"OS/2", os2_table(average, weight)),
        (*b"cmap", cmap_table()),
        (*b"glyf", glyf_table(&glyphs.glyphs)),
        (*b"head", head_table(bold)),
        (*b"hhea", hhea_table()),
        (*b"hmtx", hmtx_table(&glyphs.glyphs)),
        (*b"loca", loca_table(&glyphs.glyphs)),
        (*b"maxp", maxp_table(glyphs.max_points, glyphs.max_contours)),
        (*b"name", name_table(family, bold)?),
        (*b"post", post_table(family)),
    ];
    assemble(&tables)
}

fn push_u16(buf: &mut Vec<u8>, value: u16) {
    buf.extend(value.to_be_bytes());
}

fn push_i16(buf: &mut Vec<u8>, value: i16) {
    buf.extend(value.to_be_bytes());
}

fn push_u32(buf: &mut Vec<u8>, value: u32) {
    buf.extend(value.to_be_bytes());
}

fn checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut offset = 0;
    while offset < data.len() {
        let mut word = [0u8; 4];
        let end = (offset + 4).min(data.len());
        let len = end - offset;
        word[..len].copy_from_slice(&data[offset..end]);
        sum = sum.wrapping_add(u32::from_be_bytes(word));
        offset += 4;
    }
    sum
}

fn sfnt_search(count: u16) -> (u16, u16, u16) {
    let mut pow = 1u16;
    let mut log = 0u16;
    while pow.saturating_mul(2) <= count {
        pow = pow.saturating_mul(2);
        log = log.saturating_add(1);
    }
    let search = pow.saturating_mul(16);
    let shift = count.saturating_mul(16).saturating_sub(search);
    (search, log, shift)
}

fn assemble(tables: &[([u8; 4], Vec<u8>)]) -> Result<Vec<u8>, TextError> {
    let count = u16::try_from(tables.len()).map_err(|_| TextError::FontData)?;
    let (search, entry, shift) = sfnt_search(count);
    let directory = 12usize
        .checked_add(tables.len().checked_mul(16).ok_or(TextError::FontData)?)
        .ok_or(TextError::FontData)?;
    let mut cursor = directory;
    let mut offsets = Vec::with_capacity(tables.len());
    for (_, data) in tables {
        let pad = (4 - (cursor % 4)) % 4;
        cursor = cursor.checked_add(pad).ok_or(TextError::FontData)?;
        offsets.push(cursor);
        cursor = cursor.checked_add(data.len()).ok_or(TextError::FontData)?;
    }

    let mut font = Vec::with_capacity(cursor);
    push_u32(&mut font, 0x0001_0000);
    push_u16(&mut font, count);
    push_u16(&mut font, search);
    push_u16(&mut font, entry);
    push_u16(&mut font, shift);
    for (index, (tag, data)) in tables.iter().enumerate() {
        font.extend_from_slice(tag);
        push_u32(&mut font, checksum(data));
        let offset = u32::try_from(offsets[index]).map_err(|_| TextError::FontData)?;
        let length = u32::try_from(data.len()).map_err(|_| TextError::FontData)?;
        push_u32(&mut font, offset);
        push_u32(&mut font, length);
    }
    for (index, (_, data)) in tables.iter().enumerate() {
        while font.len() < offsets[index] {
            font.push(0);
        }
        if font.len() != offsets[index] {
            return Err(TextError::FontData);
        }
        font.extend_from_slice(data);
    }

    let head_index = tables
        .iter()
        .position(|(tag, _)| tag == b"head")
        .ok_or(TextError::FontData)?;
    let adjust_at = offsets[head_index]
        .checked_add(8)
        .ok_or(TextError::FontData)?;
    let adjust_end = adjust_at.checked_add(4).ok_or(TextError::FontData)?;
    if adjust_end > font.len() {
        return Err(TextError::FontData);
    }
    let sum = checksum(&font);
    let adjust = 0xB1B0_AFBAu32.wrapping_sub(sum);
    font[adjust_at..adjust_end].copy_from_slice(&adjust.to_be_bytes());
    Ok(font)
}

fn head_table(bold: bool) -> Vec<u8> {
    let mut table = Vec::with_capacity(54);
    push_u32(&mut table, 0x0001_0000);
    push_u32(&mut table, 0x0001_0000);
    push_u32(&mut table, 0);
    push_u32(&mut table, 0x5F0F_3CF5);
    push_u16(&mut table, 0);
    push_u16(&mut table, UPEM);
    table.extend_from_slice(&[0u8; 16]);
    push_i16(&mut table, 0);
    push_i16(&mut table, DESCENT);
    push_i16(&mut table, ADVANCE_I16);
    push_i16(&mut table, ASCENT);
    // macStyle: bit 0 marks the bold member.
    push_u16(&mut table, u16::from(bold));
    push_u16(&mut table, 8);
    push_i16(&mut table, 2);
    push_i16(&mut table, 1);
    push_i16(&mut table, 0);
    table
}

fn hhea_table() -> Vec<u8> {
    let mut table = Vec::with_capacity(36);
    push_u32(&mut table, 0x0001_0000);
    push_i16(&mut table, ASCENT);
    push_i16(&mut table, DESCENT);
    push_i16(&mut table, 0);
    push_u16(&mut table, ADVANCE);
    push_i16(&mut table, 0);
    push_i16(&mut table, 0);
    push_i16(&mut table, ADVANCE_I16);
    push_i16(&mut table, 1);
    push_i16(&mut table, 0);
    push_i16(&mut table, 0);
    table.extend_from_slice(&[0u8; 8]);
    push_i16(&mut table, 0);
    push_u16(&mut table, GLYPH_COUNT);
    table
}

fn maxp_table(max_points: u16, max_contours: u16) -> Vec<u8> {
    let mut table = Vec::with_capacity(32);
    push_u32(&mut table, 0x0001_0000);
    push_u16(&mut table, GLYPH_COUNT);
    push_u16(&mut table, max_points);
    push_u16(&mut table, max_contours);
    push_u16(&mut table, 0);
    push_u16(&mut table, 0);
    push_u16(&mut table, 2);
    push_u16(&mut table, 0);
    push_u16(&mut table, 0);
    push_u16(&mut table, 0);
    push_u16(&mut table, 0);
    push_u16(&mut table, 0);
    push_u16(&mut table, 0);
    push_u16(&mut table, 0);
    push_u16(&mut table, 0);
    table
}

fn hmtx_table(glyphs: &[EncodedGlyph]) -> Vec<u8> {
    let mut table = Vec::with_capacity(glyphs.len() * 4);
    for glyph in glyphs {
        push_u16(&mut table, glyph.advance);
        push_i16(&mut table, glyph.x_min);
    }
    table
}

fn loca_table(glyphs: &[EncodedGlyph]) -> Vec<u8> {
    // `head.indexToLocFormat` is 1 (long offsets). Glyph 0 draws `.notdef`; glyph
    // 1 is U+0020 and stays empty, so its start offset equals glyph 2's start.
    let mut table = Vec::with_capacity(glyphs.len().saturating_add(1) * 4);
    let mut offset = 0u32;
    push_u32(&mut table, offset);
    for glyph in glyphs {
        let length = u32::try_from(glyph.record.len()).unwrap_or(u32::MAX);
        offset = offset.saturating_add(length);
        push_u32(&mut table, offset);
    }
    table
}

fn os2_table(average: i16, weight: u16) -> Vec<u8> {
    let mut table = Vec::with_capacity(96);
    push_u16(&mut table, 4);
    push_i16(&mut table, average);
    push_u16(&mut table, weight);
    push_u16(&mut table, 5);
    push_u16(&mut table, 0);
    for _ in 0..10 {
        push_i16(&mut table, 0);
    }
    push_i16(&mut table, 0);
    table.extend_from_slice(&[0u8; 10]);
    // OpenType OS/2 ulUnicodeRange1: Basic Latin and General Punctuation.
    push_u32(&mut table, 1 | (1 << 31));
    push_u32(&mut table, 0);
    push_u32(&mut table, 0);
    push_u32(&mut table, 0);
    table.extend_from_slice(b"AUX ");
    push_u16(&mut table, 0x0040);
    push_u16(&mut table, 32);
    push_u16(&mut table, BULLET);
    push_i16(&mut table, ASCENT);
    push_i16(&mut table, DESCENT);
    push_i16(&mut table, 0);
    push_u16(&mut table, u16::try_from(ASCENT).unwrap_or(0));
    push_u16(&mut table, u16::try_from(-i32::from(DESCENT)).unwrap_or(0));
    push_u32(&mut table, 1);
    push_u32(&mut table, 0);
    push_i16(&mut table, 0);
    push_i16(&mut table, 0);
    push_u16(&mut table, 0);
    push_u16(&mut table, 32);
    push_u16(&mut table, 0);
    table
}

/// Spec: OpenType `cmap`, format 4 (segment mapping to delta values).
/// Keep ASCII at glyphs 1 through 95, followed by a singleton and the sentinel.
fn cmap_table() -> Vec<u8> {
    let mut sub = Vec::with_capacity(40);
    push_u16(&mut sub, 4);
    push_u16(&mut sub, 40);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, 6); // segCountX2
    push_u16(&mut sub, 4); // searchRange
    push_u16(&mut sub, 1); // entrySelector
    push_u16(&mut sub, 2); // rangeShift
    for end in [0x7E, BULLET, 0xFFFF] {
        push_u16(&mut sub, end);
    }
    push_u16(&mut sub, 0); // reservedPad
    for start in [0x20, BULLET, 0xFFFF] {
        push_u16(&mut sub, start);
    }
    push_i16(&mut sub, -31);
    push_u16(&mut sub, BULLET_GLYPH.wrapping_sub(BULLET));
    push_i16(&mut sub, 1);
    sub.extend_from_slice(&[0; 6]); // idRangeOffset: direct deltas for all segments

    let mut table = Vec::with_capacity(12 + sub.len());
    push_u16(&mut table, 0);
    push_u16(&mut table, 1);
    push_u16(&mut table, 3);
    push_u16(&mut table, 1);
    push_u32(&mut table, 12);
    table.extend(sub);
    table
}

fn post_table(family: Family) -> Vec<u8> {
    let mut table = Vec::with_capacity(32);
    push_u32(&mut table, 0x0003_0000);
    push_u32(&mut table, 0);
    push_i16(&mut table, -100);
    push_i16(&mut table, 50);
    push_u32(&mut table, u32::from(family == Family::Mono));
    push_u32(&mut table, 0);
    push_u32(&mut table, 0);
    push_u32(&mut table, 0);
    push_u32(&mut table, 0);
    table
}

fn name_table(family: Family, bold: bool) -> Result<Vec<u8>, TextError> {
    let (name, full, postscript) = match (family, bold) {
        (Family::Mono, false) => ("Aux Mono", "Aux Mono Regular", "AuxMono"),
        (Family::Mono, true) => ("Aux Mono", "Aux Mono Bold", "AuxMono-Bold"),
        (Family::Sans, false) => ("Aux Sans", "Aux Sans Regular", "AuxSans"),
        (Family::Sans, true) => ("Aux Sans", "Aux Sans Bold", "AuxSans-Bold"),
    };
    let strings = [
        (1u16, name),
        (2, if bold { "Bold" } else { "Regular" }),
        (3, full),
        (4, full),
        (6, postscript),
    ];
    let encoded: Vec<(u16, Vec<u8>)> = strings
        .into_iter()
        .map(|(id, text)| {
            let bytes = text
                .encode_utf16()
                .flat_map(u16::to_be_bytes)
                .collect::<Vec<_>>();
            (id, bytes)
        })
        .collect();
    let records = encoded.len();
    let storage = 6usize
        .checked_add(records.checked_mul(12).ok_or(TextError::FontData)?)
        .ok_or(TextError::FontData)?;
    let mut table = Vec::new();
    push_u16(&mut table, 0);
    let count = u16::try_from(records).map_err(|_| TextError::FontData)?;
    push_u16(&mut table, count);
    let storage_u16 = u16::try_from(storage).map_err(|_| TextError::FontData)?;
    push_u16(&mut table, storage_u16);
    let mut string_offset = 0usize;
    for (id, bytes) in &encoded {
        push_u16(&mut table, 3);
        push_u16(&mut table, 1);
        push_u16(&mut table, 0x0409);
        push_u16(&mut table, *id);
        let len = u16::try_from(bytes.len()).map_err(|_| TextError::FontData)?;
        let off = u16::try_from(string_offset).map_err(|_| TextError::FontData)?;
        push_u16(&mut table, len);
        push_u16(&mut table, off);
        string_offset = string_offset
            .checked_add(bytes.len())
            .ok_or(TextError::FontData)?;
    }
    for (_, bytes) in &encoded {
        table.extend_from_slice(bytes);
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::{
        ADVANCE, ASCENT, BITMAP_ROWS, Bitmap, DESCENT, GLYPH_COUNT, GLYPHS, TextError,
        builtin_mono_font, builtin_sans_font, encode_glyph, glyph_bitmap,
    };

    /// Finds one table in the assembled SFNT by tag.
    fn table(font: &[u8], tag: [u8; 4]) -> Option<&[u8]> {
        let count = u16::from_be_bytes([*font.get(4)?, *font.get(5)?]);
        for index in 0..usize::from(count) {
            let record = 12usize.checked_add(index.checked_mul(16)?)?;
            if font.get(record..record.checked_add(4)?)? != tag {
                continue;
            }
            let offset = read_u32(font, record.checked_add(8)?)?;
            let length = read_u32(font, record.checked_add(12)?)?;
            let start = usize::try_from(offset).ok()?;
            let end = start.checked_add(usize::try_from(length).ok()?)?;
            return font.get(start..end);
        }
        None
    }

    fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
        Some(u16::from_be_bytes([
            *bytes.get(at)?,
            *bytes.get(at.checked_add(1)?)?,
        ]))
    }

    fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_be_bytes([
            *bytes.get(at)?,
            *bytes.get(at.checked_add(1)?)?,
            *bytes.get(at.checked_add(2)?)?,
            *bytes.get(at.checked_add(3)?)?,
        ]))
    }

    fn read_i16(bytes: &[u8], at: usize) -> Option<i16> {
        read_u16(bytes, at).map(|value| i16::from_be_bytes(value.to_be_bytes()))
    }

    /// The `glyf` bytes of one glyph id, using the face's long `loca` offsets.
    fn glyph_bytes(font: &[u8], glyph: usize) -> Option<&[u8]> {
        let loca = table(font, *b"loca")?;
        let glyf = table(font, *b"glyf")?;
        let start = usize::try_from(read_u32(loca, glyph.checked_mul(4)?)?).ok()?;
        let end = usize::try_from(read_u32(loca, glyph.checked_add(1)?.checked_mul(4)?)?).ok()?;
        glyf.get(start..end)
    }

    /// The builtin face maps U+0020..=U+007E to glyphs 1..=95 (`scalar - 0x1F`).
    fn glyph_index(ch: char) -> Result<usize, TextError> {
        let glyph = u32::from(ch).checked_sub(0x1F).ok_or(TextError::FontData)?;
        usize::try_from(glyph).map_err(|_| TextError::FontData)
    }

    #[test]
    fn printable_ascii_bitmaps_are_inked_and_distinct() -> Result<(), TextError> {
        let mut seen: Vec<Bitmap> = Vec::with_capacity(GLYPHS.len());
        for index in 0..GLYPHS.len() {
            let bitmap = glyph_bitmap(index)?;
            let inked = bitmap.iter().flatten().any(|cell| *cell);
            // Index 0 is U+0020 SPACE; every other printable scalar has ink.
            assert_eq!(inked, index != 0, "U+{:04X} ink", 0x20 + index);
            assert!(
                !seen.contains(&bitmap),
                "U+{:04X} repeats an earlier bitmap",
                0x20 + index
            );
            seen.push(bitmap);
        }
        assert_eq!(seen.len(), 95, "printable ASCII is U+0020..=U+007E");
        Ok(())
    }

    #[test]
    fn glyph_table_covers_every_glyph_and_letters_differ() -> Result<(), TextError> {
        let font = builtin_mono_font()?;
        let notdef = glyph_bytes(&font, 0).ok_or(TextError::FontData)?;
        let space = glyph_bytes(&font, 1).ok_or(TextError::FontData)?;
        assert!(!notdef.is_empty(), ".notdef draws a visible box");
        assert!(space.is_empty(), "U+0020 has no outline");

        let a = glyph_bytes(&font, 34).ok_or(TextError::FontData)?;
        let b = glyph_bytes(&font, 35).ok_or(TextError::FontData)?;
        assert!(!a.is_empty() && !b.is_empty());
        assert_ne!(a, b, "A and B must not share an outline");
        assert_ne!(a, notdef, "'A' must not be the .notdef box");

        for scalar in 0x21u32..=0x7E {
            let glyph = usize::try_from(scalar - 0x1F).map_err(|_| TextError::FontData)?;
            assert!(
                !glyph_bytes(&font, glyph)
                    .ok_or(TextError::FontData)?
                    .is_empty(),
                "U+{scalar:04X} has no outline"
            );
        }
        Ok(())
    }

    #[test]
    fn hello_letter_masks_differ_and_repeat_letter_matches() -> Result<(), TextError> {
        let font = builtin_mono_font()?;
        let signatures = ['H', 'e', 'l', 'l', 'o'].map(|ch| {
            glyph_index(ch)
                .and_then(|glyph| glyph_bytes(&font, glyph).ok_or(TextError::FontData))
                .map(<[u8]>::to_vec)
        });
        let [h, e, l_one, l_two, o] = signatures;
        let h = h?;
        let e = e?;
        let l_one = l_one?;
        let l_two = l_two?;
        let o = o?;
        assert_eq!(l_one, l_two, "the same letter must encode identically");
        for (left, right, label) in [
            (&h, &e, "H/e"),
            (&h, &l_one, "H/l"),
            (&h, &o, "H/o"),
            (&e, &l_one, "e/l"),
            (&e, &o, "e/o"),
            (&l_one, &o, "l/o"),
        ] {
            assert_ne!(left, right, "{label} outlines must differ");
        }
        Ok(())
    }

    #[test]
    fn mono_metrics_and_ascii_mapping_are_preserved() -> Result<(), TextError> {
        let font = builtin_mono_font()?;
        let hhea = table(&font, *b"hhea").ok_or(TextError::FontData)?;
        assert_eq!(read_i16(hhea, 4), Some(ASCENT), "ascent");
        assert_eq!(read_i16(hhea, 6), Some(DESCENT), "descent");
        assert_eq!(read_u16(hhea, 10), Some(ADVANCE), "hhea advance");

        let hmtx = table(&font, *b"hmtx").ok_or(TextError::FontData)?;
        for glyph in 0..usize::from(GLYPH_COUNT) {
            let at = glyph.checked_mul(4).ok_or(TextError::FontData)?;
            assert_eq!(
                read_u16(hmtx, at),
                Some(ADVANCE),
                "advance of glyph {glyph}"
            );
            // Skrifa shifts a glyph so its bounding-box xMin lands on the hmtx
            // left side bearing, so the two must agree for every glyph.
            let expected = glyph_bytes(&font, glyph)
                .filter(|record| !record.is_empty())
                .and_then(|record| read_i16(record, 2))
                .unwrap_or(0);
            assert_eq!(
                read_i16(hmtx, at.checked_add(2).ok_or(TextError::FontData)?),
                Some(expected),
                "lsb of glyph {glyph}"
            );
        }

        let maxp = table(&font, *b"maxp").ok_or(TextError::FontData)?;
        assert_eq!(read_u16(maxp, 4), Some(GLYPH_COUNT), "numGlyphs");

        let cmap = table(&font, *b"cmap").ok_or(TextError::FontData)?;
        let subtable = 12usize;
        assert_eq!(read_u16(cmap, subtable), Some(4), "format 4 subtable");
        assert_eq!(read_u16(cmap, subtable + 6), Some(6), "three segments");
        assert_eq!(read_u16(cmap, subtable + 14), Some(0x7E), "ASCII end");
        assert_eq!(read_u16(cmap, subtable + 18), Some(0xFFFF), "sentinel end");
        assert_eq!(read_u16(cmap, subtable + 22), Some(0x20), "ASCII start");
        assert_eq!(read_i16(cmap, subtable + 28), Some(-31), "ASCII id delta");
        Ok(())
    }

    #[test]
    fn both_faces_append_a_single_bullet_after_ascii() -> Result<(), TextError> {
        for (bytes, average) in [(builtin_mono_font()?, 1000), (builtin_sans_font()?, 545)] {
            let face = crate::Face::from_bytes(&bytes, 0)?;
            let font = face.instantiate(&[]);
            let cmap = font.charmap();
            for code in 0x20..=0x7E {
                assert_eq!(
                    cmap.map_unicode(code),
                    Some(skrifa::GlyphId::new(code - 31))
                );
            }
            assert_eq!(cmap.map_unicode('•'), Some(skrifa::GlyphId::new(96)));
            for gap in [0x1F_u32, 0x7F, 0x2021, 0x2023, 0xFFFF] {
                assert_eq!(cmap.map_unicode(gap), None, "unexpected U+{gap:04X}");
            }
            let os2 = table(&bytes, *b"OS/2").ok_or(TextError::FontData)?;
            assert_eq!(read_i16(os2, 2), Some(average));
            assert_eq!(read_u16(os2, 66), Some(0x2022));
        }
        Ok(())
    }

    #[test]
    fn password_bullets_shape_and_draw_one_centered_round_contour() -> Result<(), TextError> {
        use crate::{FontQuery, FontSet, GlyphOutline, OutlineCommand, shape_text};
        let fonts = FontSet::builtin()?;
        for (family, advance) in [("Aux Mono", 20.0), ("Aux Sans", 11.0)] {
            let query = FontQuery {
                families: vec![family.to_owned()],
                size_px: 20.0,
                ..FontQuery::default()
            };
            let shaped = shape_text("••", &query, &fonts)?;
            assert_eq!(shaped.clusters.len(), 2);
            for cluster in &shaped.clusters {
                assert_eq!(cluster.glyphs.len(), 1);
                let glyph = &cluster.glyphs[0];
                assert!(!glyph.missing);
                assert_eq!(glyph.glyph_id, 96);
                assert!((glyph.advance - advance).abs() < 0.01);
            }
            let index = fonts.match_family(&query).ok_or(TextError::FontData)?;
            let face = fonts.get(index).ok_or(TextError::FontData)?;
            let mut outline = GlyphOutline::default();
            assert!(face.write_glyph_outline(96, 20.0, &[], &mut outline));
            let commands = outline.commands();
            assert_eq!(commands.len(), 17);
            assert!(matches!(commands.last(), Some(OutlineCommand::Close)));
            for command in &commands[..16] {
                let (OutlineCommand::MoveTo { x, y } | OutlineCommand::LineTo { x, y }) = *command
                else {
                    return Err(TextError::FontData);
                };
                let radius = (x - advance / 2.0).hypot(y + 7.0);
                assert!((radius - 4.0).abs() < 0.04, "{family}: radius {radius}");
            }
        }
        Ok(())
    }

    #[test]
    fn bitmap_rows_match_the_declared_grid() {
        for (index, art) in GLYPHS.iter().enumerate() {
            let rows: Vec<&str> = art.split('/').collect();
            assert_eq!(rows.len(), BITMAP_ROWS, "U+{:04X} rows", 0x20 + index);
            for row in rows {
                assert_eq!(
                    row.len(),
                    super::BITMAP_COLUMNS,
                    "U+{:04X} row width",
                    0x20 + index
                );
                assert!(
                    row.bytes().all(|shape| shape == b'#' || shape == b'.'),
                    "U+{:04X} uses only '#' and '.'",
                    0x20 + index
                );
            }
        }
    }

    #[test]
    fn empty_ring_list_encodes_as_an_empty_record() -> Result<(), TextError> {
        let glyph = encode_glyph::<4>(&[], ADVANCE)?;
        assert_eq!(glyph.record, Vec::new());
        assert_eq!(glyph.x_min, 0);
        Ok(())
    }
}
