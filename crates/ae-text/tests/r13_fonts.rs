//! Integration tests for R13 font capabilities: `COLR`/`CPAL` palettes,
//! foreground color `0xFFFF`, `SVG ` table lookup/gzip/malformed handling,
//! `sbix`/`CBDT` bitmaps, all variable-font axes matching shaped advances,
//! synthetic styles, and `font-display` state transitions.

use std::path::PathBuf;

use ae_text::{
    BasePalette, ColorGlyphCommand, Face, FontDisplay, FontDisplayState, FontPaletteSelection,
    FontQuery, FontSet, PaletteInfo, TextError, builtin_face, resolve_palette_colors, shape_text,
};

fn corpora_font(rel: &str) -> Option<Vec<u8>> {
    let base = std::env::var_os("AUX_CORPORA_DIR").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.corpora"),
        PathBuf::from,
    );
    std::fs::read(base.join("wpt").join(rel)).ok()
}

/// Builds a minimal valid SFNT containing the supplied `(tag, data)` tables.
fn build_sfnt(mut tables: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    tables.sort_by_key(|(tag, _)| *tag);
    let num = u16::try_from(tables.len()).unwrap_or(0);
    let mut entry_selector = 0u16;
    let mut p = 1u16;
    while p.saturating_mul(2) <= num {
        p *= 2;
        entry_selector += 1;
    }
    let search_range = p * 16;
    let range_shift = num * 16 - search_range;
    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000_u32.to_be_bytes());
    out.extend_from_slice(&num.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut offset = 12 + tables.len() * 16;
    let mut body = Vec::new();
    for (tag, data) in &tables {
        let len = u32::try_from(data.len()).unwrap_or(0);
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes()); // checksum unused by table lookup
        out.extend_from_slice(&u32::try_from(offset).unwrap_or(0).to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
        body.extend_from_slice(data);
        while !body.len().is_multiple_of(4) {
            body.push(0);
        }
        offset = 12 + tables.len() * 16 + body.len();
    }
    out.extend_from_slice(&body);
    out
}

/// Appends an `SVG ` table to an existing standalone SFNT buffer.
fn append_svg_table(base_sfnt: &[u8], svg_table: Vec<u8>) -> Vec<u8> {
    let num_tables = u16::from_be_bytes([base_sfnt[4], base_sfnt[5]]);
    let mut tables = Vec::new();
    for i in 0..usize::from(num_tables) {
        let rec = 12 + i * 16;
        let tag = [
            base_sfnt[rec],
            base_sfnt[rec + 1],
            base_sfnt[rec + 2],
            base_sfnt[rec + 3],
        ];
        let off = u32::from_be_bytes([
            base_sfnt[rec + 8],
            base_sfnt[rec + 9],
            base_sfnt[rec + 10],
            base_sfnt[rec + 11],
        ]) as usize;
        let len = u32::from_be_bytes([
            base_sfnt[rec + 12],
            base_sfnt[rec + 13],
            base_sfnt[rec + 14],
            base_sfnt[rec + 15],
        ]) as usize;
        tables.push((tag, base_sfnt[off..off + len].to_vec()));
    }
    tables.push((*b"SVG ", svg_table));
    build_sfnt(tables)
}

fn svg_table_for(start_gid: u16, end_gid: u16, doc: &[u8]) -> Vec<u8> {
    let mut table = Vec::new();
    table.extend_from_slice(&0u16.to_be_bytes()); // version
    table.extend_from_slice(&10u32.to_be_bytes()); // svgDocumentListOffset
    table.extend_from_slice(&0u32.to_be_bytes()); // reserved
    // Document list (starts at offset 10): numEntries (2) + 1 record (12) = 14 bytes before doc
    table.extend_from_slice(&1u16.to_be_bytes());
    table.extend_from_slice(&start_gid.to_be_bytes());
    table.extend_from_slice(&end_gid.to_be_bytes());
    table.extend_from_slice(&14u32.to_be_bytes());
    table.extend_from_slice(&u32::try_from(doc.len()).unwrap_or(0).to_be_bytes());
    table.extend_from_slice(doc);
    table
}

#[test]
fn font_display_state_machine_follows_css_fonts_4_periods() {
    assert_eq!(FontDisplay::parse("OPTIONAL"), Some(FontDisplay::Optional));
    assert_eq!(FontDisplay::parse("bogus"), None);

    assert_eq!(
        FontDisplay::Block.state_at(2_999, false, false),
        FontDisplayState::Invisible
    );
    assert_eq!(
        FontDisplay::Block.state_at(3_000, false, false),
        FontDisplayState::Fallback
    );
    assert_eq!(
        FontDisplay::Block.state_at(99_999, true, false),
        FontDisplayState::Loaded
    );

    assert_eq!(
        FontDisplay::Swap.state_at(0, false, false),
        FontDisplayState::Fallback
    );
    assert_eq!(
        FontDisplay::Swap.state_at(99_999, true, false),
        FontDisplayState::Loaded
    );

    assert_eq!(
        FontDisplay::Fallback.state_at(50, false, false),
        FontDisplayState::Invisible
    );
    assert_eq!(
        FontDisplay::Fallback.state_at(100, false, false),
        FontDisplayState::Fallback
    );
    assert_eq!(
        FontDisplay::Fallback.state_at(3_100, true, false),
        FontDisplayState::Loaded
    );
    assert_eq!(
        FontDisplay::Fallback.state_at(3_101, true, false),
        FontDisplayState::Fallback
    );

    assert_eq!(
        FontDisplay::Optional.state_at(99, false, false),
        FontDisplayState::Invisible
    );
    assert_eq!(
        FontDisplay::Optional.state_at(100, true, false),
        FontDisplayState::Loaded
    );
    assert_eq!(
        FontDisplay::Optional.state_at(101, true, false),
        FontDisplayState::Fallback
    );
    assert_eq!(
        FontDisplay::Optional.state_at(10, true, true),
        FontDisplayState::Failed
    );
}

#[test]
fn palette_selection_and_overrides_resolve_deterministically() {
    let palettes = vec![
        PaletteInfo {
            index: 0,
            usable_light: false,
            usable_dark: false,
            colors: vec![[10, 20, 30, 255], [40, 50, 60, 255]],
        },
        PaletteInfo {
            index: 1,
            usable_light: true,
            usable_dark: false,
            colors: vec![[250, 250, 250, 255], [1, 2, 3, 255]],
        },
        PaletteInfo {
            index: 2,
            usable_light: false,
            usable_dark: true,
            colors: vec![[5, 5, 5, 255], [200, 100, 50, 255]],
        },
    ];
    assert_eq!(
        resolve_palette_colors(&palettes, &FontPaletteSelection::Normal)[0],
        [10, 20, 30, 255]
    );
    assert_eq!(
        resolve_palette_colors(&palettes, &FontPaletteSelection::Light)[0],
        [250, 250, 250, 255]
    );
    assert_eq!(
        resolve_palette_colors(&palettes, &FontPaletteSelection::Dark)[1],
        [200, 100, 50, 255]
    );
    assert_eq!(
        resolve_palette_colors(
            &palettes,
            &FontPaletteSelection::Custom {
                base: BasePalette::Dark,
                overrides: vec![(0, [255, 0, 128, 255])],
            }
        ),
        vec![[255, 0, 128, 255], [200, 100, 50, 255]]
    );
}

#[test]
fn svg_in_ot_plain_gzip_and_truncated_tables_behave_safely() -> Result<(), TextError> {
    let base = ae_text::builtin_mono_font()?;
    let svg_xml = b"<svg xmlns='http://www.w3.org/2000/svg'><rect width='10' height='10'/></svg>";
    let with_plain = append_svg_table(&base, svg_table_for(34, 34, svg_xml));
    let face = Face::from_bytes(&with_plain, 0)?;
    let doc = face.svg_glyph(34).ok_or(TextError::InvalidFont)?;
    assert!(!doc.is_gzipped);
    assert_eq!(doc.bytes, svg_xml);
    assert!(face.svg_glyph(35).is_none());

    let fake_gz = [0x1F_u8, 0x8B, 0x08, 0x00, 0x01, 0x02];
    let with_gz = append_svg_table(&base, svg_table_for(34, 34, &fake_gz));
    let gz_face = Face::from_bytes(&with_gz, 0)?;
    let inflated = gz_face.resolve_svg_glyph_with(34, |bytes| {
        assert!(bytes.starts_with(&[0x1F, 0x8B]));
        Ok(svg_xml.to_vec())
    })?;
    assert_eq!(
        inflated.as_deref(),
        Some(std::str::from_utf8(svg_xml).unwrap_or(""))
    );

    // Truncated SVG table must return None without panicking.
    let truncated = append_svg_table(&base, vec![0, 0, 0, 0, 0, 10]);
    let bad_face = Face::from_bytes(&truncated, 0)?;
    assert!(bad_face.svg_glyph(34).is_none());
    Ok(())
}

#[test]
fn synthetic_style_applies_only_when_face_lacks_weight_or_italic() -> Result<(), TextError> {
    let face = builtin_face()?;
    let normal = face.synthetic_style_for(400, false, 20.0, true, true);
    assert!(normal.is_none());
    let synth = face.synthetic_style_for(700, true, 20.0, true, true);
    assert!(synth.bold_offset_px > 0.0);
    assert!(synth.oblique_tan > 0.2 && synth.oblique_tan < 0.3);
    let suppressed = face.synthetic_style_for(700, true, 20.0, false, false);
    assert!(suppressed.is_none());
    Ok(())
}

#[test]
fn wpt_colr_palettes_and_foreground_color_paint_distinct_colors() -> Result<(), TextError> {
    let Some(bytes) = corpora_font("css/css-fonts/resources/COLR-palettes-test-font.ttf") else {
        return Ok(());
    };
    let face = Face::from_bytes(&bytes, 0)?;
    assert!(
        face.color_palettes().len() >= 2,
        "expected multiple CPAL palettes"
    );
    let set = FontSet::new(vec![face.clone()]);
    let shaped = shape_text("A", &FontQuery::default(), &set)?;
    let gid = shaped
        .clusters
        .first()
        .and_then(|c| c.glyphs.first())
        .map(|g| g.glyph_id)
        .ok_or(TextError::InvalidFont)?;
    if face.has_color_glyph(gid) {
        let mut normal_cmds = Vec::new();
        let mut dark_cmds = Vec::new();
        assert!(face.paint_color_glyph(
            gid,
            32.0,
            &[],
            [12, 34, 56, 255],
            &FontPaletteSelection::Normal,
            &mut normal_cmds,
        ));
        assert!(face.paint_color_glyph(
            gid,
            32.0,
            &[],
            [12, 34, 56, 255],
            &FontPaletteSelection::Dark,
            &mut dark_cmds,
        ));
        assert_ne!(normal_cmds.len(), 0);
        assert_ne!(
            normal_cmds, dark_cmds,
            "light/dark palette must change painted colors"
        );
    }

    if let Some(fg_bytes) =
        corpora_font("css/css-fonts/resources/COLR-foreground-color-single-layer-test-font.ttf")
    {
        let fg_face = Face::from_bytes(&fg_bytes, 0)?;
        let fg_set = FontSet::new(vec![fg_face.clone()]);
        let s = shape_text("A", &FontQuery::default(), &fg_set)?;
        if let Some(fg_gid) = s
            .clusters
            .first()
            .and_then(|c| c.glyphs.first())
            .map(|g| g.glyph_id)
            && fg_face.has_color_glyph(fg_gid)
        {
            let mut cmds = Vec::new();
            assert!(fg_face.paint_color_glyph(
                fg_gid,
                24.0,
                &[],
                [200, 10, 20, 255],
                &FontPaletteSelection::Normal,
                &mut cmds,
            ));
            let has_red = cmds
                .iter()
                .any(|cmd| matches!(cmd, ColorGlyphCommand::FillSolid([200, 10, 20, _])));
            assert!(
                has_red,
                "0xFFFF palette index must resolve to foreground color"
            );
        }
    }
    Ok(())
}

#[test]
fn wpt_variable_font_shaped_and_painted_geometry_track_every_axis() -> Result<(), TextError> {
    let Some(bytes) = corpora_font("css/css-fonts/variations/resources/variabletest_box.ttf")
    else {
        return Ok(());
    };
    let face = Face::from_bytes(&bytes, 0)?;
    assert!(face.is_variable());
    let set = FontSet::new(vec![face.clone()]);

    // Real `fvar` axes of `variabletest_box.ttf`: UPWD (0..350), FVTT (0..10),
    // VM2B (0..1000), opsz (6..128).
    let query_a = FontQuery {
        size_px: 40.0,
        variations: vec![
            ("UPWD".to_owned(), 0.0),
            ("FVTT".to_owned(), 0.0),
            ("VM2B".to_owned(), 0.0),
            ("opsz".to_owned(), 12.0),
        ],
        ..FontQuery::default()
    };
    let query_b = FontQuery {
        size_px: 40.0,
        variations: vec![
            ("UPWD".to_owned(), 350.0),
            ("FVTT".to_owned(), 10.0),
            ("VM2B".to_owned(), 1000.0),
            ("opsz".to_owned(), 128.0),
        ],
        ..FontQuery::default()
    };
    let mut changed_outline = false;
    for ch in ["A", "M", "O"] {
        let shaped_a = shape_text(ch, &query_a, &set)?;
        let shaped_b = shape_text(ch, &query_b, &set)?;
        let gid = shaped_a
            .clusters
            .first()
            .and_then(|c| c.glyphs.first())
            .map(|g| g.glyph_id)
            .ok_or(TextError::InvalidFont)?;
        let vars_a = query_a.resolved_variations();
        let vars_b = query_b.resolved_variations();
        let adv_a = face
            .glyph_advance_px(gid, 40.0, &vars_a)
            .ok_or(TextError::InvalidFont)?;
        let adv_b = face
            .glyph_advance_px(gid, 40.0, &vars_b)
            .ok_or(TextError::InvalidFont)?;
        assert!(
            (shaped_a.clusters[0].advance - adv_a).abs() < 1.0e-3,
            "shaped advance {} != instance advance {} for {ch} at query_a",
            shaped_a.clusters[0].advance,
            adv_a
        );
        assert!(
            (shaped_b.clusters[0].advance - adv_b).abs() < 1.0e-3,
            "shaped advance {} != instance advance {} for {ch} at query_b",
            shaped_b.clusters[0].advance,
            adv_b
        );
        let mut out_a = ae_text::GlyphOutline::default();
        let mut out_b = ae_text::GlyphOutline::default();
        assert!(face.write_glyph_outline(gid, 40.0, &vars_a, &mut out_a));
        assert!(face.write_glyph_outline(gid, 40.0, &vars_b, &mut out_b));
        if out_a != out_b {
            changed_outline = true;
        }
    }
    assert!(
        changed_outline,
        "changing UPWD/FVTT/VM2B/opsz axes must change painted outline"
    );
    Ok(())
}

#[test]
fn shaped_advances_keep_fractional_variation_deltas() -> Result<(), TextError> {
    // Fonts whose advances vary through `HVAR`, with and without `avar` 2, at
    // axis values that fall between masters.
    for path in [
        "css/css-fonts/resources/avar/DesignSpaceWarpTestAvar2[opsz,wdth,wght].ttf",
        "css/css-fonts/resources/avar/rvrnTestAvar1[opsz,wdth,wght].ttf",
        "css/css-fonts/support/fonts/RobotoExtremo-VF.subset.ttf",
        "css/css-fonts/variations/resources/Inter.var.subset.ttf",
    ] {
        let Some(bytes) = corpora_font(path) else {
            continue;
        };
        let face = Face::from_bytes(&bytes, 0)?;
        let set = FontSet::new(vec![face.clone()]);
        for (tag, value) in [
            ("wght", 451.7),
            ("wght", 733.3),
            ("wdth", 87.3),
            ("opsz", 21.9),
        ] {
            let query = FontQuery {
                size_px: 100.0,
                variations: vec![(tag.to_owned(), value)],
                optical_sizing: false,
                ..FontQuery::default()
            };
            for ch in ["a", "H", "o"] {
                let shaped = shape_text(ch, &query, &set)?;
                let Some(cluster) = shaped.clusters.first().filter(|cluster| !cluster.missing)
                else {
                    continue;
                };
                let gid = cluster
                    .glyphs
                    .first()
                    .ok_or(TextError::InvalidFont)?
                    .glyph_id;
                let instance = face
                    .glyph_advance_px(gid, 100.0, &face.resolve_variations(&query))
                    .ok_or(TextError::InvalidFont)?;
                assert!(
                    (cluster.advance - instance).abs() < 2.0e-3,
                    "{path} {tag}={value} {ch}: shaped {} != instance {instance}",
                    cluster.advance
                );
            }
        }
    }
    Ok(())
}

#[test]
fn macos_apple_color_emoji_exposes_sbix_bitmap_glyph() -> Result<(), TextError> {
    let Ok(bytes) = std::fs::read("/System/Library/Fonts/Apple Color Emoji.ttc") else {
        return Ok(());
    };
    let face = Face::from_bytes(&bytes, 0)?;
    let set = FontSet::new(vec![face.clone()]);
    let shaped = shape_text(
        "😀",
        &FontQuery {
            size_px: 32.0,
            ..FontQuery::default()
        },
        &set,
    )?;
    if let Some(gid) = shaped
        .clusters
        .first()
        .and_then(|c| c.glyphs.first())
        .filter(|g| !g.missing)
        .map(|g| g.glyph_id)
    {
        let bmp = face.bitmap_glyph(gid, 32.0).ok_or(TextError::InvalidFont)?;
        assert!(bmp.width_px > 0.0 && bmp.height_px > 0.0);
        assert!(matches!(bmp.data, ae_text::BitmapGlyphData::Png(_)));
    }
    Ok(())
}
