//! Clean-room W3C WOFF File Format 2.0 decoder.
//!
//! Spec: W3C WOFF File Format 2.0 (§4 File Structure, §5 Compressed Data Format,
//! §5.1 Transformed `glyf`/`loca` tables, §5.2 Triplet Encoding, §5.4 Transformed
//! `hmtx` table).
//!
//! Like [`crate::decode_woff1_with`], the caller supplies the Brotli decompression
//! routine so `ae-text` stays free of compression crate dependencies and remains
//! pure safe Rust (`#![forbid(unsafe_code)]`).

use crate::error::TextError;

const WOFF2_SIGNATURE: u32 = 0x774F_4632; // 'wOF2'
const TTCF_FLAVOR: u32 = 0x7474_6366; // 'ttcf'
const WOFF2_HEADER_LEN: usize = 48;
const SFNT_HEADER_LEN: usize = 12;
const SFNT_RECORD_LEN: usize = 16;
const MAX_DECOMPRESSED_SFNT_BYTES: usize = 64 * 1024 * 1024;
const MAX_GLYPHS: usize = 65_535;
const MAX_CONTOURS: usize = 32_767;
const MAX_POINTS_PER_GLYPH: usize = 65_535;
const MAX_COMPOSITE_COMPONENTS: usize = 4096;

/// Known table tags indexed by `flags & 0x3F` (W3C WOFF 2.0 §4.3, Table 1).
const KNOWN_TAGS: [[u8; 4]; 63] = [
    *b"cmap", *b"head", *b"hhea", *b"hmtx", *b"maxp", *b"name", *b"OS/2", *b"post", *b"cvt ",
    *b"fpgm", *b"glyf", *b"loca", *b"prep", *b"CFF ", *b"VORG", *b"EBDT", *b"EBLC", *b"gasp",
    *b"hdmx", *b"kern", *b"LTSH", *b"PCLT", *b"VDMX", *b"vhea", *b"vmtx", *b"BASE", *b"GDEF",
    *b"GPOS", *b"GSUB", *b"EBSC", *b"JSTF", *b"MATH", *b"CBDT", *b"CBLC", *b"COLR", *b"CPAL",
    *b"SVG ", *b"sbix", *b"acnt", *b"avar", *b"bdat", *b"bloc", *b"bsln", *b"cvar", *b"fdsc",
    *b"feat", *b"fmtx", *b"fvar", *b"gvar", *b"hsty", *b"just", *b"lcar", *b"mort", *b"morx",
    *b"opbd", *b"prop", *b"trak", *b"Zapf", *b"Silf", *b"Glat", *b"Gloc", *b"Feat", *b"Sill",
];

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], TextError> {
        let end = self.pos.checked_add(len).ok_or(TextError::FontData)?;
        let slice = self.data.get(self.pos..end).ok_or(TextError::FontData)?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, TextError> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, TextError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn read_i16(&mut self) -> Result<i16, TextError> {
        let b = self.read_bytes(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, TextError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Reads a WOFF 2.0 `UIntBase128` value (W3C WOFF 2.0 §4.1).
    fn read_uint_base128(&mut self) -> Result<u32, TextError> {
        let mut accum = 0_u32;
        for i in 0..5 {
            let byte = self.read_u8()?;
            // Leading zero byte is non-canonical and rejected by spec.
            if i == 0 && byte == 0x80 {
                return Err(TextError::InvalidFont);
            }
            if (accum & 0xFE00_0000) != 0 {
                return Err(TextError::FontData);
            }
            accum = (accum << 7) | u32::from(byte & 0x7F);
            if (byte & 0x80) == 0 {
                return Ok(accum);
            }
        }
        Err(TextError::InvalidFont)
    }

    /// Reads a WOFF 2.0 `255UInt16` value (W3C WOFF 2.0 §4.1).
    fn read_255_uint16(&mut self) -> Result<u16, TextError> {
        const ONE_MORE_BYTE_CODE1: u8 = 255;
        const ONE_MORE_BYTE_CODE2: u8 = 254;
        const WORD_CODE: u8 = 253;
        const LOWEST_UCODE: u16 = 253;

        let code = self.read_u8()?;
        match code {
            WORD_CODE => self.read_u16(),
            ONE_MORE_BYTE_CODE1 => Ok(u16::from(self.read_u8()?) + LOWEST_UCODE),
            ONE_MORE_BYTE_CODE2 => Ok(u16::from(self.read_u8()?) + LOWEST_UCODE * 2),
            value => Ok(u16::from(value)),
        }
    }
}

#[derive(Clone, Copy)]
struct Woff2TableEntry {
    tag: [u8; 4],
    transform_version: u8,
    is_transformed: bool,
    stream_len: usize,
}

struct ReconstructedGlyf {
    glyf: Vec<u8>,
    loca: Vec<u8>,
    xmins: Vec<i16>,
}

fn parse_table_directory(
    cur: &mut Cursor<'_>,
    table_count: usize,
) -> Result<(Vec<Woff2TableEntry>, usize), TextError> {
    let mut entries = Vec::with_capacity(table_count);
    let mut total_stream_len = 0_usize;

    for _ in 0..table_count {
        let flags = cur.read_u8()?;
        let tag_idx = usize::from(flags & 0x3F);
        let tag = if tag_idx < KNOWN_TAGS.len() {
            KNOWN_TAGS[tag_idx]
        } else {
            let raw = cur.read_bytes(4)?;
            [raw[0], raw[1], raw[2], raw[3]]
        };
        let transform_version = (flags >> 6) & 0x03;
        // Spec: WOFF 2.0 §4.3 — `glyf` and `loca` use transform version 0 for
        // transformed and version 3 for null transform; all other tables use
        // version 0 for null transform.
        let is_glyf_or_loca = tag == *b"glyf" || tag == *b"loca";
        let is_transformed = if is_glyf_or_loca {
            transform_version == 0
        } else {
            transform_version != 0
        };
        if is_glyf_or_loca && transform_version != 0 && transform_version != 3 {
            return Err(TextError::InvalidFont);
        }
        let orig_len =
            usize::try_from(cur.read_uint_base128()?).map_err(|_| TextError::FontData)?;
        let stream_len = if is_transformed {
            let len = usize::try_from(cur.read_uint_base128()?).map_err(|_| TextError::FontData)?;
            if tag == *b"loca" && len != 0 {
                return Err(TextError::InvalidFont);
            }
            len
        } else {
            orig_len
        };
        total_stream_len = total_stream_len
            .checked_add(stream_len)
            .ok_or(TextError::FontData)?;
        if total_stream_len > MAX_DECOMPRESSED_SFNT_BYTES {
            return Err(TextError::FontData);
        }
        entries.push(Woff2TableEntry {
            tag,
            transform_version,
            is_transformed,
            stream_len,
        });
    }

    Ok((entries, total_stream_len))
}

/// Decodes a single-font WOFF 2.0 (`wOF2`) payload into an OpenType/TrueType SFNT byte vector.
///
/// Spec: W3C WOFF File Format 2.0 §§4–5. `brotli_decompress` receives the raw
/// Brotli-compressed table data block and must return the uncompressed stream bytes.
///
/// # Errors
/// Returns [`TextError::InvalidFont`] for malformed headers, unsupported font
/// collections (`ttcf`), or invalid transform flags, and [`TextError::FontData`]
/// for truncated inputs, overflow, decompression failure, or sizes exceeding the
/// 64 MiB safety cap.
pub fn decode_woff2_with<F, E>(bytes: &[u8], mut brotli_decompress: F) -> Result<Vec<u8>, TextError>
where
    F: FnMut(&[u8]) -> Result<Vec<u8>, E>,
{
    if bytes.len() < WOFF2_HEADER_LEN {
        return Err(TextError::InvalidFont);
    }
    let mut cur = Cursor::new(bytes);
    if cur.read_u32()? != WOFF2_SIGNATURE {
        return Err(TextError::InvalidFont);
    }
    let flavor = cur.read_u32()?;
    if flavor == TTCF_FLAVOR {
        return Err(TextError::InvalidFont);
    }
    let total_len = usize::try_from(cur.read_u32()?).map_err(|_| TextError::FontData)?;
    if total_len != bytes.len() {
        return Err(TextError::FontData);
    }
    let num_tables = cur.read_u16()?;
    if num_tables == 0 || cur.read_u16()? != 0 {
        return Err(TextError::InvalidFont);
    }
    let total_sfnt_size = usize::try_from(cur.read_u32()?).map_err(|_| TextError::FontData)?;
    if total_sfnt_size > MAX_DECOMPRESSED_SFNT_BYTES {
        return Err(TextError::FontData);
    }
    let total_compressed_size =
        usize::try_from(cur.read_u32()?).map_err(|_| TextError::FontData)?;
    // Skip majorVersion (2), minorVersion (2), metaOffset (4), metaLength (4),
    // metaOrigLength (4), privOffset (4), privLength (4) = 24 bytes.
    let _rest_header = cur.read_bytes(24)?;

    let table_count = usize::from(num_tables);
    let (entries, total_stream_len) = parse_table_directory(&mut cur, table_count)?;

    let compressed = cur.read_bytes(total_compressed_size)?;
    let decompressed = brotli_decompress(compressed).map_err(|_| TextError::FontData)?;
    if decompressed.len() < total_stream_len || decompressed.len() > MAX_DECOMPRESSED_SFNT_BYTES {
        return Err(TextError::FontData);
    }

    // Slice the decompressed stream into per-table raw payloads.
    let mut raw_tables: Vec<(Woff2TableEntry, &[u8])> = Vec::with_capacity(table_count);
    let mut offset = 0_usize;
    for entry in entries {
        let end = offset
            .checked_add(entry.stream_len)
            .ok_or(TextError::FontData)?;
        let slice = decompressed.get(offset..end).ok_or(TextError::FontData)?;
        raw_tables.push((entry, slice));
        offset = end;
    }

    // Reconstruct transformed `glyf` + `loca` first so glyph xMins are available for `hmtx`.
    let mut glyf_state = if let Some((_, slice)) = raw_tables
        .iter()
        .find(|(e, _)| e.tag == *b"glyf" && e.is_transformed)
    {
        Some(reconstruct_glyf_and_loca(slice)?)
    } else {
        None
    };

    let mut reconstructed_glyf = glyf_state.as_mut().map(|s| std::mem::take(&mut s.glyf));
    let mut reconstructed_loca = glyf_state.as_mut().map(|s| std::mem::take(&mut s.loca));
    let glyph_xmins = glyf_state.as_ref().map(|s| s.xmins.as_slice());

    // Read `numGlyphs` (`maxp`) and `numHMetrics` (`hhea`) for transformed `hmtx` if needed.
    let mut assembled: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(table_count);
    for &(entry, slice) in &raw_tables {
        let data = if entry.tag == *b"glyf" && entry.is_transformed {
            reconstructed_glyf.take().ok_or(TextError::FontData)?
        } else if entry.tag == *b"loca" && entry.is_transformed {
            reconstructed_loca.take().ok_or(TextError::FontData)?
        } else if entry.tag == *b"hmtx" && entry.is_transformed {
            if entry.transform_version != 1 {
                return Err(TextError::InvalidFont);
            }
            let num_glyphs = read_maxp_num_glyphs(&raw_tables)?;
            let num_hmetrics = read_hhea_num_hmetrics(&raw_tables)?;
            let xmins = glyph_xmins.ok_or(TextError::InvalidFont)?;
            reconstruct_hmtx(slice, num_glyphs, num_hmetrics, xmins)?
        } else if entry.is_transformed {
            return Err(TextError::InvalidFont);
        } else {
            let mut copy = slice.to_vec();
            if entry.tag == *b"head" && copy.len() >= 12 {
                // Spec: WOFF 2.0 §5 — `head.checkSumAdjustment` is recomputed after assembly.
                copy[8..12].copy_from_slice(&[0, 0, 0, 0]);
            }
            copy
        };
        if data.len() > MAX_DECOMPRESSED_SFNT_BYTES {
            return Err(TextError::FontData);
        }
        assembled.push((entry.tag, data));
    }

    assemble_sfnt(flavor, assembled)
}

fn read_maxp_num_glyphs(tables: &[(Woff2TableEntry, &[u8])]) -> Result<usize, TextError> {
    let (_, data) = tables
        .iter()
        .find(|(e, _)| e.tag == *b"maxp")
        .ok_or(TextError::InvalidFont)?;
    let bytes = data.get(4..6).ok_or(TextError::FontData)?;
    Ok(usize::from(u16::from_be_bytes([bytes[0], bytes[1]])))
}

fn read_hhea_num_hmetrics(tables: &[(Woff2TableEntry, &[u8])]) -> Result<usize, TextError> {
    let (_, data) = tables
        .iter()
        .find(|(e, _)| e.tag == *b"hhea")
        .ok_or(TextError::InvalidFont)?;
    let bytes = data.get(34..36).ok_or(TextError::FontData)?;
    Ok(usize::from(u16::from_be_bytes([bytes[0], bytes[1]])))
}

/// Reconstructs TrueType `glyf` and `loca` tables from a WOFF 2.0 transformed `glyf` stream.
///
/// Spec: W3C WOFF File Format 2.0 §5.1–§5.2.
fn reconstruct_glyf_and_loca(data: &[u8]) -> Result<ReconstructedGlyf, TextError> {
    let mut cur = Cursor::new(data);
    let _version = cur.read_u16()?;
    let option_flags = cur.read_u16()?;
    let num_glyphs = usize::from(cur.read_u16()?);
    let index_format = cur.read_u16()?;
    if num_glyphs > MAX_GLYPHS || index_format > 1 {
        return Err(TextError::InvalidFont);
    }

    let n_contour_size = usize::try_from(cur.read_u32()?).map_err(|_| TextError::FontData)?;
    let n_points_size = usize::try_from(cur.read_u32()?).map_err(|_| TextError::FontData)?;
    let flag_size = usize::try_from(cur.read_u32()?).map_err(|_| TextError::FontData)?;
    let glyph_size = usize::try_from(cur.read_u32()?).map_err(|_| TextError::FontData)?;
    let composite_size = usize::try_from(cur.read_u32()?).map_err(|_| TextError::FontData)?;
    let bbox_size = usize::try_from(cur.read_u32()?).map_err(|_| TextError::FontData)?;
    let instruction_size = usize::try_from(cur.read_u32()?).map_err(|_| TextError::FontData)?;

    let mut n_contour_cur = Cursor::new(cur.read_bytes(n_contour_size)?);
    let mut n_points_cur = Cursor::new(cur.read_bytes(n_points_size)?);
    let mut flag_cur = Cursor::new(cur.read_bytes(flag_size)?);
    let mut glyph_cur = Cursor::new(cur.read_bytes(glyph_size)?);
    let mut composite_cur = Cursor::new(cur.read_bytes(composite_size)?);
    let bbox_bytes = cur.read_bytes(bbox_size)?;
    let mut instruction_cur = Cursor::new(cur.read_bytes(instruction_size)?);

    let overlap_bitmap = if (option_flags & 1) != 0 {
        Some(cur.read_bytes(num_glyphs.div_ceil(8))?)
    } else {
        None
    };

    let bbox_bitmap_len = num_glyphs.div_ceil(32).saturating_mul(4);
    let bbox_bitmap = bbox_bytes
        .get(..bbox_bitmap_len)
        .ok_or(TextError::FontData)?;
    let mut bbox_cur = Cursor::new(
        bbox_bytes
            .get(bbox_bitmap_len..)
            .ok_or(TextError::FontData)?,
    );

    let mut glyf_out = Vec::new();
    let mut loca_offsets: Vec<u32> = Vec::with_capacity(num_glyphs + 1);
    let mut xmins: Vec<i16> = Vec::with_capacity(num_glyphs);

    for glyph_idx in 0..num_glyphs {
        loca_offsets.push(u32::try_from(glyf_out.len()).map_err(|_| TextError::FontData)?);
        let n_contours = n_contour_cur.read_i16()?;
        let has_bbox = bitmap_bit(bbox_bitmap, glyph_idx);
        let xmin = if n_contours == 0 {
            if has_bbox {
                return Err(TextError::InvalidFont);
            }
            0
        } else if n_contours > 0 {
            let overlap = overlap_bitmap.is_some_and(|bm| bitmap_bit(bm, glyph_idx));
            let explicit_bbox = if has_bbox {
                Some(read_bbox(&mut bbox_cur)?)
            } else {
                None
            };
            write_simple_glyph(
                n_contours,
                explicit_bbox,
                overlap,
                &mut n_points_cur,
                &mut flag_cur,
                &mut glyph_cur,
                &mut instruction_cur,
                &mut glyf_out,
            )?
        } else if n_contours == -1 {
            if !has_bbox {
                return Err(TextError::InvalidFont);
            }
            let bbox = read_bbox(&mut bbox_cur)?;
            write_composite_glyph(
                bbox,
                &mut composite_cur,
                &mut glyph_cur,
                &mut instruction_cur,
                &mut glyf_out,
            )?;
            bbox[0]
        } else {
            return Err(TextError::InvalidFont);
        };
        xmins.push(xmin);
        if glyf_out.len() > MAX_DECOMPRESSED_SFNT_BYTES {
            return Err(TextError::FontData);
        }
    }

    loca_offsets.push(u32::try_from(glyf_out.len()).map_err(|_| TextError::FontData)?);
    let loca = encode_loca(&loca_offsets, index_format)?;
    Ok(ReconstructedGlyf {
        glyf: glyf_out,
        loca,
        xmins,
    })
}

fn encode_loca(offsets: &[u32], index_format: u16) -> Result<Vec<u8>, TextError> {
    let mut loca_out = Vec::with_capacity(offsets.len() * if index_format == 0 { 2 } else { 4 });
    if index_format == 0 {
        for &off in offsets {
            if (off & 1) != 0 {
                return Err(TextError::FontData);
            }
            let half = u16::try_from(off / 2).map_err(|_| TextError::FontData)?;
            loca_out.extend_from_slice(&half.to_be_bytes());
        }
    } else {
        for &off in offsets {
            loca_out.extend_from_slice(&off.to_be_bytes());
        }
    }
    Ok(loca_out)
}

fn bitmap_bit(bitmap: &[u8], index: usize) -> bool {
    bitmap
        .get(index >> 3)
        .is_some_and(|byte| (byte & (0x80 >> (index & 7))) != 0)
}

fn read_bbox(cur: &mut Cursor<'_>) -> Result<[i16; 4], TextError> {
    Ok([
        cur.read_i16()?,
        cur.read_i16()?,
        cur.read_i16()?,
        cur.read_i16()?,
    ])
}

#[allow(clippy::too_many_arguments)]
fn write_simple_glyph(
    n_contours: i16,
    explicit_bbox: Option<[i16; 4]>,
    overlap_simple: bool,
    n_points_cur: &mut Cursor<'_>,
    flag_cur: &mut Cursor<'_>,
    glyph_cur: &mut Cursor<'_>,
    instruction_cur: &mut Cursor<'_>,
    out: &mut Vec<u8>,
) -> Result<i16, TextError> {
    let contour_count = usize::try_from(n_contours).map_err(|_| TextError::InvalidFont)?;
    if contour_count > MAX_CONTOURS {
        return Err(TextError::InvalidFont);
    }

    let mut end_pts = Vec::with_capacity(contour_count);
    let mut total_points = 0_usize;
    for _ in 0..contour_count {
        let count = usize::from(n_points_cur.read_255_uint16()?);
        if count == 0 {
            return Err(TextError::InvalidFont);
        }
        total_points = total_points.checked_add(count).ok_or(TextError::FontData)?;
        if total_points > MAX_POINTS_PER_GLYPH {
            return Err(TextError::FontData);
        }
        let end_pt = u16::try_from(total_points - 1).map_err(|_| TextError::FontData)?;
        end_pts.push(end_pt);
    }

    let mut deltas: Vec<(i32, i32, bool)> = Vec::with_capacity(total_points);
    let mut x = 0_i32;
    let mut y = 0_i32;
    let mut x_min = i32::MAX;
    let mut y_min = i32::MAX;
    let mut x_max = i32::MIN;
    let mut y_max = i32::MIN;

    for _ in 0..total_points {
        let flag = flag_cur.read_u8()?;
        let on_curve = (flag & 0x80) == 0;
        let (dx, dy) = decode_triplet(flag & 0x7F, glyph_cur)?;
        x = x.checked_add(dx).ok_or(TextError::FontData)?;
        y = y.checked_add(dy).ok_or(TextError::FontData)?;
        x_min = x_min.min(x);
        y_min = y_min.min(y);
        x_max = x_max.max(x);
        y_max = y_max.max(y);
        deltas.push((dx, dy, on_curve));
    }

    let bbox = if let Some(explicit) = explicit_bbox {
        explicit
    } else {
        [
            clamp_i16(x_min),
            clamp_i16(y_min),
            clamp_i16(x_max),
            clamp_i16(y_max),
        ]
    };

    let instruction_len = usize::from(glyph_cur.read_255_uint16()?);
    let instructions = instruction_cur.read_bytes(instruction_len)?;
    let instruction_len_u16 = u16::try_from(instruction_len).map_err(|_| TextError::FontData)?;

    // Header: numberOfContours + bbox
    out.extend_from_slice(&n_contours.to_be_bytes());
    for coord in bbox {
        out.extend_from_slice(&coord.to_be_bytes());
    }
    for end_pt in end_pts {
        out.extend_from_slice(&end_pt.to_be_bytes());
    }
    out.extend_from_slice(&instruction_len_u16.to_be_bytes());
    out.extend_from_slice(instructions);

    // Encode TrueType flags, xCoordinates, yCoordinates.
    let mut tt_flags = Vec::with_capacity(total_points);
    let mut x_bytes = Vec::with_capacity(total_points * 2);
    let mut y_bytes = Vec::with_capacity(total_points * 2);

    for (idx, &(dx, dy, on_curve)) in deltas.iter().enumerate() {
        let mut f = u8::from(on_curve);
        if idx == 0 && overlap_simple {
            f |= 0x40;
        }
        encode_tt_delta(dx, 0x02, 0x10, &mut f, &mut x_bytes)?;
        encode_tt_delta(dy, 0x04, 0x20, &mut f, &mut y_bytes)?;
        tt_flags.push(f);
    }

    out.extend_from_slice(&tt_flags);
    out.extend_from_slice(&x_bytes);
    out.extend_from_slice(&y_bytes);
    pad_to_4(out);
    Ok(bbox[0])
}

fn encode_tt_delta(
    delta: i32,
    short_bit: u8,
    same_or_pos_bit: u8,
    flag: &mut u8,
    buf: &mut Vec<u8>,
) -> Result<(), TextError> {
    if delta == 0 {
        *flag |= same_or_pos_bit;
    } else if (-255..=255).contains(&delta) {
        *flag |= short_bit;
        if delta > 0 {
            *flag |= same_or_pos_bit;
        }
        let mag = u8::try_from(delta.unsigned_abs()).map_err(|_| TextError::FontData)?;
        buf.push(mag);
    } else {
        let val = i16::try_from(delta).map_err(|_| TextError::FontData)?;
        buf.extend_from_slice(&val.to_be_bytes());
    }
    Ok(())
}

fn clamp_i16(v: i32) -> i16 {
    i16::try_from(v.clamp(i32::from(i16::MIN), i32::from(i16::MAX))).unwrap_or(0)
}

/// Decodes one `(dx, dy)` delta pair using the WOFF 2.0 §5.2 Triplet Encoding table.
fn decode_triplet(index: u8, cur: &mut Cursor<'_>) -> Result<(i32, i32), TextError> {
    let apply_sign = |val: i32, positive: bool| if positive { val } else { -val };

    if index < 10 {
        // dx = 0, dy = 1 byte + offset (0, 256, 512, 768, 1024)
        let b0 = i32::from(cur.read_u8()?);
        let dy = b0 + i32::from(index / 2) * 256;
        Ok((0, apply_sign(dy, (index & 1) != 0)))
    } else if index < 20 {
        // dx = 1 byte + offset, dy = 0
        let b0 = i32::from(cur.read_u8()?);
        let dx = b0 + i32::from((index - 10) / 2) * 256;
        Ok((apply_sign(dx, (index & 1) != 0), 0))
    } else if index < 84 {
        // 1 byte split into two 4-bit nibbles + base offsets (1, 17, 33, 49)
        let b0 = i32::from(cur.read_u8()?);
        let k = index - 20;
        let x_bits = i32::from((k >> 4) & 0x03);
        let y_bits = i32::from((k >> 2) & 0x03);
        let dx = 1 + x_bits * 16 + (b0 >> 4);
        let dy = 1 + y_bits * 16 + (b0 & 0x0F);
        Ok((
            apply_sign(dx, (k & 0x01) != 0),
            apply_sign(dy, (k & 0x02) != 0),
        ))
    } else if index < 120 {
        // 2 bytes: 1 byte for dx, 1 byte for dy, base offsets (1, 257, 513)
        let b0 = i32::from(cur.read_u8()?);
        let b1 = i32::from(cur.read_u8()?);
        let k = index - 84;
        let group = k / 4;
        let x_off = i32::from(group / 3) * 256 + 1;
        let y_off = i32::from(group % 3) * 256 + 1;
        let dx = x_off + b0;
        let dy = y_off + b1;
        Ok((
            apply_sign(dx, (k & 0x01) != 0),
            apply_sign(dy, (k & 0x02) != 0),
        ))
    } else if index < 124 {
        // 3 bytes: 12 bits dx, 12 bits dy
        let b0 = i32::from(cur.read_u8()?);
        let b1 = i32::from(cur.read_u8()?);
        let b2 = i32::from(cur.read_u8()?);
        let k = index - 120;
        let dx = (b0 << 4) | (b1 >> 4);
        let dy = ((b1 & 0x0F) << 8) | b2;
        Ok((
            apply_sign(dx, (k & 0x01) != 0),
            apply_sign(dy, (k & 0x02) != 0),
        ))
    } else {
        // 124..=127: 4 bytes: 16 bits dx, 16 bits dy
        let dx = i32::from(cur.read_u16()?);
        let dy = i32::from(cur.read_u16()?);
        let k = index - 124;
        Ok((
            apply_sign(dx, (k & 0x01) != 0),
            apply_sign(dy, (k & 0x02) != 0),
        ))
    }
}

fn write_composite_glyph(
    bbox: [i16; 4],
    composite_cur: &mut Cursor<'_>,
    glyph_cur: &mut Cursor<'_>,
    instruction_cur: &mut Cursor<'_>,
    out: &mut Vec<u8>,
) -> Result<(), TextError> {
    const ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
    const WE_HAVE_A_SCALE: u16 = 0x0008;
    const MORE_COMPONENTS: u16 = 0x0020;
    const WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
    const WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;
    const WE_HAVE_INSTRUCTIONS: u16 = 0x0100;

    out.extend_from_slice(&(-1_i16).to_be_bytes());
    for coord in bbox {
        out.extend_from_slice(&coord.to_be_bytes());
    }

    let mut have_instructions = false;
    let mut components = 0_usize;
    loop {
        if components >= MAX_COMPOSITE_COMPONENTS {
            return Err(TextError::InvalidFont);
        }
        components += 1;
        let flags = composite_cur.read_u16()?;
        let glyph_index = composite_cur.read_u16()?;
        out.extend_from_slice(&flags.to_be_bytes());
        out.extend_from_slice(&glyph_index.to_be_bytes());

        let mut extra_len = if (flags & ARG_1_AND_2_ARE_WORDS) != 0 {
            4
        } else {
            2
        };
        if (flags & WE_HAVE_A_SCALE) != 0 {
            extra_len += 2;
        } else if (flags & WE_HAVE_AN_X_AND_Y_SCALE) != 0 {
            extra_len += 4;
        } else if (flags & WE_HAVE_A_TWO_BY_TWO) != 0 {
            extra_len += 8;
        }
        let extra = composite_cur.read_bytes(extra_len)?;
        out.extend_from_slice(extra);

        if (flags & WE_HAVE_INSTRUCTIONS) != 0 {
            have_instructions = true;
        }
        if (flags & MORE_COMPONENTS) == 0 {
            break;
        }
    }

    if have_instructions {
        let instruction_len = usize::from(glyph_cur.read_255_uint16()?);
        let instructions = instruction_cur.read_bytes(instruction_len)?;
        let instruction_len_u16 =
            u16::try_from(instruction_len).map_err(|_| TextError::FontData)?;
        out.extend_from_slice(&instruction_len_u16.to_be_bytes());
        out.extend_from_slice(instructions);
    }
    pad_to_4(out);
    Ok(())
}

/// Reconstructs an OpenType `hmtx` table from a WOFF 2.0 transformed `hmtx` stream.
///
/// Spec: W3C WOFF File Format 2.0 §5.4.
fn reconstruct_hmtx(
    data: &[u8],
    num_glyphs: usize,
    num_hmetrics: usize,
    xmins: &[i16],
) -> Result<Vec<u8>, TextError> {
    if num_hmetrics == 0 || num_hmetrics > num_glyphs || xmins.len() < num_glyphs {
        return Err(TextError::InvalidFont);
    }
    let mut cur = Cursor::new(data);
    let flags = cur.read_u8()?;
    let has_proportional_lsbs = (flags & 0x01) == 0;
    let has_monospaced_lsbs = (flags & 0x02) == 0;
    // Spec: WOFF 2.0 §5.4 — bits 2..7 must be 0, and at least one LSB array must be omitted.
    if (flags & !0x03) != 0 || (has_proportional_lsbs && has_monospaced_lsbs) {
        return Err(TextError::InvalidFont);
    }

    let mut advances = Vec::with_capacity(num_hmetrics);
    for _ in 0..num_hmetrics {
        advances.push(cur.read_u16()?);
    }

    let mut lsbs = Vec::with_capacity(num_glyphs);
    if has_proportional_lsbs {
        for _ in 0..num_hmetrics {
            lsbs.push(cur.read_i16()?);
        }
    } else {
        lsbs.extend_from_slice(&xmins[..num_hmetrics]);
    }
    if has_monospaced_lsbs {
        for _ in num_hmetrics..num_glyphs {
            lsbs.push(cur.read_i16()?);
        }
    } else {
        lsbs.extend_from_slice(&xmins[num_hmetrics..num_glyphs]);
    }
    if cur.remaining() != 0 {
        return Err(TextError::FontData);
    }

    let out_len = num_hmetrics
        .checked_mul(4)
        .and_then(|v| v.checked_add((num_glyphs - num_hmetrics).checked_mul(2)?))
        .ok_or(TextError::FontData)?;
    let mut out = Vec::with_capacity(out_len);
    for idx in 0..num_hmetrics {
        out.extend_from_slice(&advances[idx].to_be_bytes());
        out.extend_from_slice(&lsbs[idx].to_be_bytes());
    }
    for &lsb in &lsbs[num_hmetrics..num_glyphs] {
        out.extend_from_slice(&lsb.to_be_bytes());
    }
    Ok(out)
}

fn pad_to_4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn sfnt_checksum(data: &[u8]) -> u32 {
    let mut sum = 0_u32;
    let (chunks, rem) = data.as_chunks::<4>();
    for chunk in chunks {
        sum = sum.wrapping_add(u32::from_be_bytes(*chunk));
    }
    if !rem.is_empty() {
        let mut padded = [0_u8; 4];
        padded[..rem.len()].copy_from_slice(rem);
        sum = sum.wrapping_add(u32::from_be_bytes(padded));
    }
    sum
}

fn sfnt_search_params(num_tables: u16) -> (u16, u16, u16) {
    let mut max_pow2 = 1_u16;
    let mut entry_selector = 0_u16;
    while let Some(next) = max_pow2.checked_mul(2)
        && next <= num_tables
    {
        max_pow2 = next;
        entry_selector += 1;
    }
    let search_range = max_pow2.saturating_mul(16);
    let range_shift = num_tables.saturating_mul(16).saturating_sub(search_range);
    (search_range, entry_selector, range_shift)
}

/// Assembles sorted OpenType tables into an SFNT container with valid checksums.
///
/// Spec: OpenType 1.9 Table Directory & W3C WOFF 2.0 §5.5.
fn assemble_sfnt(flavor: u32, mut tables: Vec<([u8; 4], Vec<u8>)>) -> Result<Vec<u8>, TextError> {
    tables.sort_by_key(|(tag, _)| *tag);
    let num_tables = u16::try_from(tables.len()).map_err(|_| TextError::FontData)?;
    let table_count = usize::from(num_tables);
    let header_end = SFNT_HEADER_LEN
        .checked_add(
            table_count
                .checked_mul(SFNT_RECORD_LEN)
                .ok_or(TextError::FontData)?,
        )
        .ok_or(TextError::FontData)?;

    let mut total_size = header_end;
    for (_, data) in &tables {
        let padded = (data.len() + 3) & !3;
        total_size = total_size.checked_add(padded).ok_or(TextError::FontData)?;
        if total_size > MAX_DECOMPRESSED_SFNT_BYTES {
            return Err(TextError::FontData);
        }
    }

    let (search_range, entry_selector, range_shift) = sfnt_search_params(num_tables);

    let mut out = Vec::with_capacity(total_size);
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut head_offset = None;
    let mut cur_offset = header_end;
    for (tag, data) in &tables {
        if *tag == *b"head" && data.len() >= 12 {
            head_offset = Some(cur_offset);
        }
        let checksum = sfnt_checksum(data);
        let offset_u32 = u32::try_from(cur_offset).map_err(|_| TextError::FontData)?;
        let len_u32 = u32::try_from(data.len()).map_err(|_| TextError::FontData)?;
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum.to_be_bytes());
        out.extend_from_slice(&offset_u32.to_be_bytes());
        out.extend_from_slice(&len_u32.to_be_bytes());
        cur_offset += (data.len() + 3) & !3;
    }

    for (_, data) in &tables {
        out.extend_from_slice(data);
        pad_to_4(&mut out);
    }

    if let Some(off) = head_offset
        && let Some(slot) = out.get_mut(off + 8..off + 12)
    {
        slot.copy_from_slice(&[0, 0, 0, 0]);
        let adjustment = 0xB1B0_AFBA_u32.wrapping_sub(sfnt_checksum(&out));
        if let Some(slot) = out.get_mut(off + 8..off + 12) {
            slot.copy_from_slice(&adjustment.to_be_bytes());
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Face, builtin_mono_font};

    fn write_uint_base128(mut value: u32, out: &mut Vec<u8>) {
        let mut buf = [0_u8; 5];
        let mut len = 0_usize;
        loop {
            buf[len] = (value & 0x7F) as u8;
            value >>= 7;
            len += 1;
            if value == 0 {
                break;
            }
        }
        for i in (0..len).rev() {
            let mut b = buf[i];
            if i != 0 {
                b |= 0x80;
            }
            out.push(b);
        }
    }

    /// Packages an uncompressed SFNT using WOFF 2.0 null-transformed tables
    /// (with identity Brotli callback) to exercise header, directory, and SFNT assembly.
    fn pack_untransformed_woff2(sfnt: &[u8]) -> Result<Vec<u8>, String> {
        let flavor = u32::from_be_bytes([sfnt[0], sfnt[1], sfnt[2], sfnt[3]]);
        let num_tables = u16::from_be_bytes([sfnt[4], sfnt[5]]);
        let mut dir = Vec::new();
        let mut payload = Vec::new();
        for i in 0..usize::from(num_tables) {
            let rec = 12 + i * 16;
            let tag = [sfnt[rec], sfnt[rec + 1], sfnt[rec + 2], sfnt[rec + 3]];
            let off =
                u32::from_be_bytes([sfnt[rec + 8], sfnt[rec + 9], sfnt[rec + 10], sfnt[rec + 11]])
                    as usize;
            let len = u32::from_be_bytes([
                sfnt[rec + 12],
                sfnt[rec + 13],
                sfnt[rec + 14],
                sfnt[rec + 15],
            ]);
            let known = KNOWN_TAGS.iter().position(|t| *t == tag);
            let is_glyf_loca = tag == *b"glyf" || tag == *b"loca";
            let tv: u8 = if is_glyf_loca { 3 } else { 0 };
            let flags = (tv << 6) | u8::try_from(known.unwrap_or(63)).map_err(|e| e.to_string())?;
            dir.push(flags);
            if known.is_none() {
                dir.extend_from_slice(&tag);
            }
            write_uint_base128(len, &mut dir);
            payload.extend_from_slice(&sfnt[off..off + len as usize]);
        }
        let total_len = u32::try_from(WOFF2_HEADER_LEN + dir.len() + payload.len())
            .map_err(|e| e.to_string())?;
        let mut woff2 = Vec::with_capacity(total_len as usize);
        woff2.extend_from_slice(&WOFF2_SIGNATURE.to_be_bytes());
        woff2.extend_from_slice(&flavor.to_be_bytes());
        woff2.extend_from_slice(&total_len.to_be_bytes());
        woff2.extend_from_slice(&num_tables.to_be_bytes());
        woff2.extend_from_slice(&0_u16.to_be_bytes());
        woff2.extend_from_slice(
            &u32::try_from(sfnt.len())
                .map_err(|e| e.to_string())?
                .to_be_bytes(),
        );
        woff2.extend_from_slice(
            &u32::try_from(payload.len())
                .map_err(|e| e.to_string())?
                .to_be_bytes(),
        );
        woff2.extend_from_slice(&[0_u8; 24]);
        woff2.extend_from_slice(&dir);
        woff2.extend_from_slice(&payload);
        Ok(woff2)
    }

    #[test]
    fn decodes_untransformed_woff2_into_usable_face() -> Result<(), String> {
        let sfnt = builtin_mono_font().map_err(|err| format!("{err:?}"))?;
        let woff2 = pack_untransformed_woff2(&sfnt)?;
        let decoded = decode_woff2_with(&woff2, |raw| Ok::<_, ()>(raw.to_vec()))
            .map_err(|err| format!("{err:?}"))?;
        let face = Face::from_bytes(&decoded, 0).map_err(|err| format!("{err:?}"))?;
        assert!(face.covers("A"));
        assert!(face.covers("z"));
        Ok(())
    }

    #[test]
    fn reconstructs_transformed_glyf_loca_and_hmtx() -> Result<(), String> {
        // Build a minimal 2-glyph transformed `glyf` stream:
        // glyph 0: empty (nContours = 0)
        // glyph 1: simple 1-contour 3-point triangle at (10, 0) -> (110, 0) -> (60, 100)
        // Using WOFF2 triplet encoding:
        //   pt0: (+10, 0) on-curve -> flag 11 (dx = b0 + 0, positive), glyph byte 10
        //   pt1: (+100, 0) on-curve -> flag 11, glyph byte 100
        //   pt2: (-50, +100) on-curve -> index 84 + 2 (dx negative, dy positive, group 0: off=1):
        //        dx = 1 + 49 = 50 (neg -> -50), dy = 1 + 99 = 100 (pos -> +100)
        let n_contour_stream = [0_i16.to_be_bytes(), 1_i16.to_be_bytes()].concat();
        let n_points_stream = vec![3_u8]; // 255UInt16(3)
        let flag_stream = vec![11_u8, 11_u8, 86_u8];
        let glyph_stream = vec![10_u8, 100_u8, 49_u8, 99_u8, 0_u8]; // last byte = instructionLen(0)
        let composite_stream: Vec<u8> = Vec::new();
        let bbox_stream = vec![0_u8; 4]; // 4-byte bitmap, no explicit bboxes
        let instruction_stream: Vec<u8> = Vec::new();

        let mut glyf_transformed = Vec::new();
        glyf_transformed.extend_from_slice(&0_u16.to_be_bytes()); // version
        glyf_transformed.extend_from_slice(&0_u16.to_be_bytes()); // optionFlags
        glyf_transformed.extend_from_slice(&2_u16.to_be_bytes()); // numGlyphs
        glyf_transformed.extend_from_slice(&0_u16.to_be_bytes()); // indexFormat = short
        for stream in [
            &n_contour_stream,
            &n_points_stream,
            &flag_stream,
            &glyph_stream,
            &composite_stream,
            &bbox_stream,
            &instruction_stream,
        ] {
            glyf_transformed.extend_from_slice(
                &u32::try_from(stream.len())
                    .map_err(|e| e.to_string())?
                    .to_be_bytes(),
            );
        }
        glyf_transformed.extend_from_slice(&n_contour_stream);
        glyf_transformed.extend_from_slice(&n_points_stream);
        glyf_transformed.extend_from_slice(&flag_stream);
        glyf_transformed.extend_from_slice(&glyph_stream);
        glyf_transformed.extend_from_slice(&composite_stream);
        glyf_transformed.extend_from_slice(&bbox_stream);
        glyf_transformed.extend_from_slice(&instruction_stream);

        let reconstructed =
            reconstruct_glyf_and_loca(&glyf_transformed).map_err(|e| format!("{e:?}"))?;
        let (glyf, loca, xmins) = (reconstructed.glyf, reconstructed.loca, reconstructed.xmins);
        assert_eq!(xmins, vec![0, 10]);
        assert_eq!(loca.len(), 6); // 3 * u16
        assert_eq!(u16::from_be_bytes([loca[0], loca[1]]), 0);
        assert_eq!(u16::from_be_bytes([loca[2], loca[3]]), 0);
        assert_eq!(
            usize::from(u16::from_be_bytes([loca[4], loca[5]])) * 2,
            glyf.len()
        );
        // Verify reconstructed glyph 1 bbox: xMin=10, yMin=0, xMax=110, yMax=100
        assert_eq!(i16::from_be_bytes([glyf[0], glyf[1]]), 1);
        assert_eq!(i16::from_be_bytes([glyf[2], glyf[3]]), 10);
        assert_eq!(i16::from_be_bytes([glyf[4], glyf[5]]), 0);
        assert_eq!(i16::from_be_bytes([glyf[6], glyf[7]]), 110);
        assert_eq!(i16::from_be_bytes([glyf[8], glyf[9]]), 100);

        // Verify transformed `hmtx` with proportional LSBs omitted (flags = 0x01).
        let mut hmtx_transformed = vec![0x01_u8];
        hmtx_transformed.extend_from_slice(&500_u16.to_be_bytes());
        hmtx_transformed.extend_from_slice(&600_u16.to_be_bytes());
        let hmtx =
            reconstruct_hmtx(&hmtx_transformed, 2, 2, &xmins).map_err(|e| format!("{e:?}"))?;
        assert_eq!(hmtx.len(), 8);
        assert_eq!(u16::from_be_bytes([hmtx[0], hmtx[1]]), 500);
        assert_eq!(i16::from_be_bytes([hmtx[2], hmtx[3]]), 0);
        assert_eq!(u16::from_be_bytes([hmtx[4], hmtx[5]]), 600);
        assert_eq!(i16::from_be_bytes([hmtx[6], hmtx[7]]), 10);
        Ok(())
    }

    #[test]
    fn rejects_truncated_and_noncanonical_uint_base128() {
        let mut bad = Cursor::new(&[0x80, 0x01]);
        assert!(bad.read_uint_base128().is_err());

        let mut too_long = Cursor::new(&[0x81, 0x81, 0x81, 0x81, 0x81]);
        assert!(too_long.read_uint_base128().is_err());

        assert!(decode_woff2_with(b"not-woff2", |raw| Ok::<_, ()>(raw.to_vec())).is_err());
    }

    #[test]
    fn reconstructs_composite_glyph_with_instructions_and_long_loca() -> Result<(), String> {
        // 1 composite glyph (nContours = -1) with explicit bbox + WE_HAVE_INSTRUCTIONS + long loca.
        let n_contour_stream = (-1_i16).to_be_bytes().to_vec();
        let n_points_stream: Vec<u8> = Vec::new();
        let flag_stream: Vec<u8> = Vec::new();
        // instructionLength = 2 (read from glyphStream for composite glyphs per WOFF2 §5.1)
        let glyph_stream = vec![2_u8];
        // flags = WE_HAVE_INSTRUCTIONS (0x0100), glyphIndex = 0, arg1/arg2 = (5, 10)
        let mut composite_stream = Vec::new();
        composite_stream.extend_from_slice(&0x0100_u16.to_be_bytes());
        composite_stream.extend_from_slice(&0_u16.to_be_bytes());
        composite_stream.extend_from_slice(&[5_u8, 10_u8]);
        // bboxBitmap (4 bytes, bit 0 set = 0x80) + bbox [1, 2, 50, 60]
        let mut bbox_stream = vec![0x80_u8, 0, 0, 0];
        for c in [1_i16, 2, 50, 60] {
            bbox_stream.extend_from_slice(&c.to_be_bytes());
        }
        let instruction_stream = vec![0xAA_u8, 0xBB_u8];

        let mut glyf_transformed = Vec::new();
        glyf_transformed.extend_from_slice(&0_u16.to_be_bytes()); // version
        glyf_transformed.extend_from_slice(&0_u16.to_be_bytes()); // optionFlags
        glyf_transformed.extend_from_slice(&1_u16.to_be_bytes()); // numGlyphs
        glyf_transformed.extend_from_slice(&1_u16.to_be_bytes()); // indexFormat = long (u32)
        for stream in [
            &n_contour_stream,
            &n_points_stream,
            &flag_stream,
            &glyph_stream,
            &composite_stream,
            &bbox_stream,
            &instruction_stream,
        ] {
            glyf_transformed.extend_from_slice(
                &u32::try_from(stream.len())
                    .map_err(|e| e.to_string())?
                    .to_be_bytes(),
            );
        }
        glyf_transformed.extend_from_slice(&n_contour_stream);
        glyf_transformed.extend_from_slice(&n_points_stream);
        glyf_transformed.extend_from_slice(&flag_stream);
        glyf_transformed.extend_from_slice(&glyph_stream);
        glyf_transformed.extend_from_slice(&composite_stream);
        glyf_transformed.extend_from_slice(&bbox_stream);
        glyf_transformed.extend_from_slice(&instruction_stream);

        let reconstructed =
            reconstruct_glyf_and_loca(&glyf_transformed).map_err(|e| format!("{e:?}"))?;
        assert_eq!(reconstructed.xmins, vec![1]);
        assert_eq!(reconstructed.loca.len(), 8); // 2 * u32
        assert_eq!(
            u32::from_be_bytes([
                reconstructed.loca[4],
                reconstructed.loca[5],
                reconstructed.loca[6],
                reconstructed.loca[7]
            ]) as usize,
            reconstructed.glyf.len()
        );
        // Header (-1, 1, 2, 50, 60) + composite (6 bytes) + instrLen (2) + instr (2) = 20 bytes
        assert_eq!(reconstructed.glyf.len(), 20);
        assert_eq!(&reconstructed.glyf[18..20], &[0xAA, 0xBB]);
        Ok(())
    }

    #[test]
    fn assemble_sfnt_guards_u16_max_tables_and_short_head() -> Result<(), String> {
        // Must terminate without overflow or infinite loop at u16::MAX tables.
        let (_search_range, entry_selector, _range_shift) = sfnt_search_params(u16::MAX);
        assert_eq!(entry_selector, 15);

        // A malformed short (< 12-byte) `head` table must not clobber the next table's bytes.
        let sfnt = assemble_sfnt(
            0x0001_0000,
            vec![
                (*b"head", vec![0x11, 0x22, 0x33, 0x44]),
                (*b"zzzz", vec![0xDE, 0xAD, 0xBE, 0xEF]),
            ],
        )
        .map_err(|e| format!("{e:?}"))?;
        let header_end = SFNT_HEADER_LEN + 2 * SFNT_RECORD_LEN;
        assert_eq!(&sfnt[header_end..header_end + 4], &[0x11, 0x22, 0x33, 0x44]);
        assert_eq!(
            &sfnt[header_end + 4..header_end + 8],
            &[0xDE, 0xAD, 0xBE, 0xEF]
        );
        Ok(())
    }
}
