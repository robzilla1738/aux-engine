#![forbid(unsafe_code)]

//! Built-in monospace TrueType face used by layout tests and as a last-resort face.
//!
//! The face is an SFNT we assemble ourselves: ASCII U+0020..=U+007E maps to glyphs
//! 1..=95, every glyph advances 1000 units on a 1000-unit em, ascent is 800, and
//! descent is -200. At 20px that is 20px per character, 16px ascent, and 4px descent.
//!
//! Every glyph except U+0020 draws the same hollow box (the `.notdef` shape), so a
//! face used as a last resort paints visible text instead of silently rendering
//! blank. The box advances identically to the empty outline it replaces, so layout
//! geometry is unchanged; only the ink differs.

use crate::error::TextError;

const GLYPH_COUNT: u16 = 96;
const UPEM: u16 = 1000;
const ADVANCE: u16 = 1000;
const ADVANCE_I16: i16 = 1000;
const ASCENT: i16 = 800;
const DESCENT: i16 = -200;

/// Outer ring of the `.notdef` box, in font units, `y` up, clockwise.
const BOX_OUTER: [(i16, i16); 4] = [(150, 700), (850, 700), (850, -100), (150, -100)];

/// Counter (hole) of the `.notdef` box, counter-clockwise so the non-zero winding
/// rule punches it out.
const BOX_INNER: [(i16, i16); 4] = [(300, 550), (300, 50), (700, 50), (700, 550)];

/// Byte length of one simple `glyf` record: 10-byte header, two `u16` contour
/// ends, zero instructions, eight on-curve flags, and eight 16-bit deltas per axis.
const BOX_GLYPH_LEN: usize = 56;

/// [`BOX_GLYPH_LEN`] as an SFNT offset arithmetic operand.
const BOX_GLYPH_LEN_U32: u32 = 56;

/// The `.notdef` box as a TrueType simple glyph record.
///
/// Spec: OpenType `glyf` (simple glyph description).
fn box_glyph() -> Vec<u8> {
    let points: Vec<(i16, i16)> = BOX_OUTER.iter().chain(BOX_INNER.iter()).copied().collect();
    let mut glyph = Vec::with_capacity(BOX_GLYPH_LEN);
    push_i16(&mut glyph, 2);
    push_i16(&mut glyph, 150);
    push_i16(&mut glyph, -100);
    push_i16(&mut glyph, 850);
    push_i16(&mut glyph, 700);
    push_u16(&mut glyph, 3);
    push_u16(&mut glyph, 7);
    push_u16(&mut glyph, 0);
    // Every point is on-curve with 16-bit (not short, not same) deltas.
    glyph.extend(std::iter::repeat_n(0x01, points.len()));
    let mut previous = (0i16, 0i16);
    for (x, _) in &points {
        push_i16(&mut glyph, x - previous.0);
        previous.0 = *x;
    }
    previous = (0, 0);
    for (_, y) in &points {
        push_i16(&mut glyph, y - previous.1);
        previous.1 = *y;
    }
    debug_assert_eq!(glyph.len(), BOX_GLYPH_LEN);
    glyph
}

/// Builds the Aux Mono test face.
///
/// # Errors
/// Returns [`TextError::FontData`] if a table offset does not fit in the SFNT directory.
pub fn builtin_mono_font() -> Result<Vec<u8>, TextError> {
    let tables = [
        (*b"OS/2", os2_table()),
        (*b"cmap", cmap_table()),
        (*b"glyf", glyf_table()),
        (*b"head", head_table()),
        (*b"hhea", hhea_table()),
        (*b"hmtx", hmtx_table()),
        (*b"loca", loca_table()),
        (*b"maxp", maxp_table()),
        (*b"name", name_table()?),
        (*b"post", post_table()),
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

fn head_table() -> Vec<u8> {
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
    push_u16(&mut table, 0);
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

fn maxp_table() -> Vec<u8> {
    let mut table = Vec::with_capacity(32);
    push_u32(&mut table, 0x0001_0000);
    push_u16(&mut table, GLYPH_COUNT);
    push_u16(&mut table, 8);
    push_u16(&mut table, 2);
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

/// Left side bearing in font units. It matches the box's `xMin`, so the scaler's
/// left-side-bearing adjustment is zero and the outline draws where the glyph data
/// places it.
const LSB: i16 = 150;

fn hmtx_table() -> Vec<u8> {
    let mut table = Vec::with_capacity(usize::from(GLYPH_COUNT) * 4);
    for _ in 0..GLYPH_COUNT {
        push_u16(&mut table, ADVANCE);
        push_i16(&mut table, LSB);
    }
    table
}

fn loca_table() -> Vec<u8> {
    // `head.indexToLocFormat` is 1 (long offsets). Glyph 0 draws the box; glyph 1
    // is U+0020 and stays empty, so glyphs 1 and 2 share their start offset.
    let mut table = Vec::with_capacity((usize::from(GLYPH_COUNT) + 1) * 4);
    for glyph in 0..=GLYPH_COUNT {
        let offset = if glyph == 0 {
            0
        } else {
            let records = u32::from(glyph).saturating_sub(1).max(1);
            BOX_GLYPH_LEN_U32.saturating_mul(records)
        };
        push_u32(&mut table, offset);
    }
    table
}

/// The `glyf` table: one box for `.notdef` and one for every mapped scalar except
/// the space, in glyph order.
fn glyf_table() -> Vec<u8> {
    let drawn = 1 + (usize::from(GLYPH_COUNT) - 2);
    let mut table = Vec::with_capacity(drawn * BOX_GLYPH_LEN);
    for _ in 0..drawn {
        table.extend_from_slice(&box_glyph());
    }
    table
}

fn os2_table() -> Vec<u8> {
    let mut table = Vec::with_capacity(96);
    push_u16(&mut table, 4);
    push_i16(&mut table, ADVANCE_I16);
    push_u16(&mut table, 400);
    push_u16(&mut table, 5);
    push_u16(&mut table, 0);
    for _ in 0..10 {
        push_i16(&mut table, 0);
    }
    push_i16(&mut table, 0);
    table.extend_from_slice(&[0u8; 10]);
    push_u32(&mut table, 1);
    push_u32(&mut table, 0);
    push_u32(&mut table, 0);
    push_u32(&mut table, 0);
    table.extend_from_slice(b"AUX ");
    push_u16(&mut table, 0x0040);
    push_u16(&mut table, 32);
    push_u16(&mut table, 126);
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

fn cmap_table() -> Vec<u8> {
    let mut sub = Vec::with_capacity(32);
    push_u16(&mut sub, 4);
    push_u16(&mut sub, 32);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, 4);
    push_u16(&mut sub, 4);
    push_u16(&mut sub, 1);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, 126);
    push_u16(&mut sub, 0xFFFF);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, 32);
    push_u16(&mut sub, 0xFFFF);
    push_i16(&mut sub, -31);
    push_i16(&mut sub, 1);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, 0);

    let mut table = Vec::with_capacity(12 + sub.len());
    push_u16(&mut table, 0);
    push_u16(&mut table, 1);
    push_u16(&mut table, 3);
    push_u16(&mut table, 1);
    push_u32(&mut table, 12);
    table.extend(sub);
    table
}

fn post_table() -> Vec<u8> {
    let mut table = Vec::with_capacity(32);
    push_u32(&mut table, 0x0003_0000);
    push_u32(&mut table, 0);
    push_i16(&mut table, -100);
    push_i16(&mut table, 50);
    push_u32(&mut table, 1);
    push_u32(&mut table, 0);
    push_u32(&mut table, 0);
    push_u32(&mut table, 0);
    push_u32(&mut table, 0);
    table
}

fn name_table() -> Result<Vec<u8>, TextError> {
    let strings = [
        (1u16, "Aux Mono"),
        (2, "Regular"),
        (3, "Aux Mono Regular"),
        (4, "Aux Mono Regular"),
        (6, "AuxMono"),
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
