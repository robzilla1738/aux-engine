use super::background::BackgroundIntrinsic;
use super::background::background_layer_position;
use super::background::background_layer_size;
use super::background::gradient_box_supported_inner;
use super::border::BorderShorthand;
use super::border::BorderStyle;
use super::border::ColorSpec;
use super::border::StyleSpec;
use super::border::WidthSpec;
use super::border::border_shorthand;
use super::border::dash_spans;
use super::border::edge_styles;
use super::border::edge_widths;
use super::border::radius_shorthand;
use super::border::width_spec_from_property;
use super::border::width_spec_length;
use super::shadow::BoxRectKey;
use super::shadow::CornersKey;
use super::shadow::ShadowCacheKey;
use super::shadow::ShadowImageCache;
use super::shadow::ShadowKind;
use super::shadow::box_blur_vertical_alpha;
use super::shadow::point_in_rounded_rect;
use super::shadow::rasterize_inset_box_shadow;
use super::shadow::rasterize_outer_box_shadow;
use super::shadow::rounded_rect_pixel_coverage;
use super::*;
use ae_css::parse_component_values_str;
use ae_css::values::{LengthUnit, ValueContext};
use ae_style::computed::compute_value;

fn value(name: &str, text: &str) -> PropertyValue {
    compute_value(name, &parse_component_values_str(text))
}

fn px(value: f64) -> LengthPercentage {
    LengthPercentage::Length(value, LengthUnit::Px)
}

fn corners_of(text: &str) -> [RadiusSpec; 4] {
    let zero = (px(0.0), px(0.0));
    radius_shorthand(&value("border-radius", text))
        .unwrap_or_else(|()| std::array::from_fn(|_| zero.clone()))
}

fn unit_square() -> BoxRect {
    BoxRect {
        x0: 0.0,
        y0: 0.0,
        x1: 10.0,
        y1: 10.0,
    }
}

#[test]
fn shadow_masks_use_kernel_padding_in_document_coordinates() {
    let rect = BoxRect {
        y0: 20_000.0,
        y1: 20_010.0,
        ..unit_square()
    };
    let mut diagnostics = BuildDiagnostics::default();
    for rasterize in [rasterize_inset_box_shadow, rasterize_outer_box_shadow] {
        let item = rasterize(
            rect,
            Corners::default(),
            rect,
            Corners::default(),
            1e30,
            Rgba::BLACK,
            NodeSlot::new(0, 0),
            &mut diagnostics,
        );
        assert!(item.is_some());
    }
    assert_eq!(diagnostics.svg_surface_pixels, 10 * 10 + 202 * 202);
}

#[test]
fn rounded_rect_coverage_and_vertical_blur_match_reference() {
    // Pill geometry: radius equals half-height, so straight middle strip must
    // take the exact rectangular coverage path while rounded ends stay smooth.
    let pill = BoxRect {
        x0: 10.0,
        y0: 10.0,
        x1: 70.0,
        y1: 30.0,
    };
    let corners = Corners::all(Radius { x: 10.0, y: 10.0 });
    assert_eq!(rounded_rect_pixel_coverage(pill, corners, 35.0, 10.0), 1.0);
    assert_eq!(rounded_rect_pixel_coverage(pill, corners, 35.0, 29.0), 1.0);
    assert_eq!(rounded_rect_pixel_coverage(pill, corners, 10.0, 10.0), 0.0);
    assert!(rounded_rect_pixel_coverage(pill, corners, 13.0, 12.0) > 0.0);
    assert!(rounded_rect_pixel_coverage(pill, corners, 13.0, 12.0) < 1.0);

    let (w, h, r) = (7, 9, 2);
    let src: Vec<f32> = (0..(w * h)).map(|i| (i % 5) as f32 * 0.25).collect();
    let mut dst = vec![0.0_f32; w * h];
    box_blur_vertical_alpha(&src, &mut dst, w, h, r);
    let inv = 1.0 / (r * 2 + 1) as f32;
    for y in 0..h {
        for x in 0..w {
            let mut sum = 0.0_f32;
            let y0 = y.saturating_sub(r);
            let y1 = (y + r).min(h - 1);
            for sy in y0..=y1 {
                sum += src[sy * w + x];
            }
            let expected = sum * inv;
            assert!(
                (dst[y * w + x] - expected).abs() < 1e-6,
                "vertical blur mismatch at ({x}, {y}): got {}, expected {expected}",
                dst[y * w + x]
            );
        }
    }
}

#[test]
fn radius_shorthand_expands_one_to_four_values() {
    let corners = corners_of("1px 2px 3px 4px");
    assert_eq!(corners[0], (px(1.0), px(1.0)));
    assert_eq!(corners[1], (px(2.0), px(2.0)));
    assert_eq!(corners[2], (px(3.0), px(3.0)));
    assert_eq!(corners[3], (px(4.0), px(4.0)));

    let corners = corners_of("5px 6px");
    assert_eq!(corners[0].0, px(5.0));
    assert_eq!(corners[1].0, px(6.0));
    assert_eq!(corners[2].0, px(5.0));
    assert_eq!(corners[3].0, px(6.0));
}

#[test]
fn radius_shorthand_splits_horizontal_and_vertical_axes() {
    let corners = corners_of("10px 20px / 2px");
    assert_eq!(corners[0], (px(10.0), px(2.0)));
    assert_eq!(corners[1], (px(20.0), px(2.0)));
    assert_eq!(corners[2], (px(10.0), px(2.0)));
    assert_eq!(corners[3], (px(20.0), px(2.0)));

    let corners = corners_of("10px/20px 30px");
    assert_eq!(corners[0], (px(10.0), px(20.0)));
    assert_eq!(corners[1], (px(10.0), px(30.0)));
}

#[test]
fn overlapping_corner_radii_are_scaled_to_the_box() {
    // CSS Backgrounds 3 §5.5: adjacent radii may not overlap the side.
    let wide = Corners {
        top_left: Radius { x: 10.0, y: 10.0 },
        top_right: Radius { x: 10.0, y: 10.0 },
        bottom_right: Radius::default(),
        bottom_left: Radius::default(),
    };
    let normalized = wide.normalize(10.0, 40.0);
    assert_eq!(normalized.top_left.x, 5.0);
    assert_eq!(normalized.top_right.x, 5.0);
    assert_eq!(normalized.top_left.y, 5.0);
}

#[test]
fn line_width_resolves_absolute_relative_and_math_lengths_and_rejects_percentages() {
    let ctx = ValueContext {
        font_size: 20.0,
        root_font_size: 16.0,
        ..ValueContext::default()
    };
    assert_eq!(width_spec_length(&px(4.0), &ctx), WidthSpec::Px(4.0));
    assert_eq!(
        width_spec_length(&LengthPercentage::Length(1.0, LengthUnit::In), &ctx),
        WidthSpec::Px(96.0)
    );
    assert_eq!(
        width_spec_length(&LengthPercentage::Length(0.25, LengthUnit::Em), &ctx),
        WidthSpec::Px(5.0)
    );
    assert_eq!(
        width_spec_length(&LengthPercentage::Length(0.0625, LengthUnit::Rem), &ctx),
        WidthSpec::Px(1.0)
    );
    assert_eq!(
        width_spec_from_property(&value("border-top-width", "max(1px, 0.125rem)"), &ctx),
        WidthSpec::Px(2.0)
    );
    assert_eq!(
        width_spec_length(&LengthPercentage::Percentage(10.0), &ctx),
        WidthSpec::Unresolved
    );
    assert_eq!(
        width_spec_from_property(&value("border-top-width", "calc(10% + 1px)"), &ctx),
        WidthSpec::Unresolved
    );
}

#[test]
fn border_shorthand_reads_width_style_and_color_in_any_order() {
    let ctx = ValueContext::default();
    let parsed = border_shorthand(&value("border", "red solid 2px"), Rgba::BLACK, &ctx).ok();
    assert_eq!(
        parsed,
        Some(BorderShorthand {
            width: WidthSpec::Px(2.0),
            style: StyleSpec::Style(BorderStyle::Solid),
            color: ColorSpec::Color(Rgba::from_u8(255, 0, 0, 255)),
        })
    );
    let math_parsed = border_shorthand(
        &value("border", "max(1px, .0625rem) solid red"),
        Rgba::BLACK,
        &ctx,
    )
    .ok();
    assert_eq!(
        math_parsed,
        Some(BorderShorthand {
            width: WidthSpec::Px(1.0),
            style: StyleSpec::Style(BorderStyle::Solid),
            color: ColorSpec::Color(Rgba::from_u8(255, 0, 0, 255)),
        })
    );
    assert!(border_shorthand(&value("border", "2px 3px"), Rgba::BLACK, &ctx).is_err());
    assert!(border_shorthand(&value("border", "nonsense"), Rgba::BLACK, &ctx).is_err());
    assert!(border_shorthand(&value("border", "solid dashed"), Rgba::BLACK, &ctx).is_err());
}

#[test]
fn edge_shorthands_expand_clockwise_from_the_top() {
    let ctx = ValueContext::default();
    let widths = edge_widths(&value("border-width", "1px 2px 3px"), &ctx);
    assert_eq!(
        widths,
        Some([
            WidthSpec::Px(1.0),
            WidthSpec::Px(2.0),
            WidthSpec::Px(3.0),
            WidthSpec::Px(2.0),
        ])
    );

    let styles = edge_styles(&value("border-style", "solid"));
    assert_eq!(styles, Some([StyleSpec::Style(BorderStyle::Solid); 4]));
}

#[test]
fn dash_spans_fit_whole_dashes_and_guard_the_item_count() {
    let spans = dash_spans(40.0, 2.0, false);
    assert_eq!(spans.len(), 5);
    assert_eq!(spans[0], (0.0, 6.0));
    assert_eq!(spans[1], (8.0, 6.0));

    let dotted = dash_spans(40.0, 2.0, true);
    assert_eq!(dotted.len(), 10);
    assert_eq!(dotted[0].1, 2.0);

    let guarded = dash_spans(1.0e9, 0.001, true);
    assert_eq!(
        guarded.len(),
        usize::try_from(MAX_DASHES as u32).unwrap_or(0)
    );
    assert_eq!(dash_spans(0.0, 2.0, false).len(), 0);
}

#[test]
fn elliptical_corner_uses_both_radius_axes() {
    let rect = BoxRect {
        x0: 0.0,
        y0: 0.0,
        x1: 20.0,
        y1: 20.0,
    };
    let corners = Corners {
        top_left: Radius { x: 10.0, y: 5.0 },
        top_right: Radius::default(),
        bottom_right: Radius::default(),
        bottom_left: Radius::default(),
    };
    let mut builder = Path::builder();
    assert!(rounded_rect_path(&mut builder, rect, corners, true).is_ok());
    let path = builder.finish();
    assert_eq!(path.control_bounds(), Rect::new(0.0, 0.0, 20.0, 20.0).ok());
    let flattened = path.flatten(0.125);
    assert!(flattened.is_ok(), "the elliptical path must flatten");
    let segments = flattened.unwrap_or_default();
    // The top-left corner is the quarter ellipse centered at (10, 5) with
    // radii 10 by 5: (1, 1) is outside it and (2, 8) is inside the box.
    assert!(!ae_raster::cpu::sample_is_filled(
        1.0,
        1.0,
        &segments,
        FillRule::NonZero
    ));
    assert!(ae_raster::cpu::sample_is_filled(
        2.0,
        8.0,
        &segments,
        FillRule::NonZero
    ));
}

#[test]
fn rounded_ring_reverses_the_inner_subpath() {
    let outer = unit_square();
    let inner = outer.inset(Edges::all(2.0));
    let corners = Corners::all(Radius { x: 2.0, y: 2.0 });
    let mut builder = Path::builder();
    assert!(rect_path(&mut builder, outer, true).is_ok());
    assert!(rounded_rect_path(&mut builder, inner, corners, false).is_ok());
    let path = builder.finish();
    let flattened = path.flatten(0.25);
    assert!(flattened.is_ok(), "the ring path must flatten");
    let segments = flattened.unwrap_or_default();
    // Non-zero winding keeps the band and removes the inner box.
    assert!(ae_raster::cpu::sample_is_filled(
        1.0,
        5.0,
        &segments,
        FillRule::NonZero
    ));
    assert!(!ae_raster::cpu::sample_is_filled(
        5.0,
        5.0,
        &segments,
        FillRule::NonZero
    ));
    assert_eq!(path.control_bounds(), Rect::new(0.0, 0.0, 10.0, 10.0).ok());
}

#[test]
fn replaced_image_border_radius_and_object_fit_clip_to_content_box() -> Result<(), String> {
    // Spec: CSS Backgrounds 3 §5.3 & CSS Images 3 §4.5 — replaced `<img>`
    // trims to its `border-radius` curve even when `overflow: visible`,
    // and `object-fit: cover` / `contain` + `object-position` size and
    // position the concrete image within the content box.
    let slot = NodeSlot::new(7, 0);
    let img = std::sync::Arc::new(
        ae_raster::scene::Image::new(200, 100, vec![255; 200 * 100 * 4])
            .map_err(|err| err.to_string())?,
    );
    let mut store = crate::display::ImagePaintStore::default();
    store.by_slot.insert(slot, "img://avatar".to_owned());
    store.by_url.insert("img://avatar".to_owned(), img);

    let mut box_style = ComputedStyle::default();
    box_style
        .properties
        .insert("display".to_owned(), value("display", "block"));
    box_style
        .properties
        .insert("width".to_owned(), value("width", "80px"));
    box_style
        .properties
        .insert("height".to_owned(), value("height", "80px"));
    let el = ae_layout::ElementNode {
        node: Some(slot),
        first_line: None,
        marker: None,
        name: "img",
        style: &box_style,
        children: Vec::new(),
    };
    let laid = ae_layout::layout(
        &el,
        &ae_text::FontSet::new(Vec::new()),
        &ae_layout::ConstraintSpace::horizontal(80.0),
    )
    .map_err(|err| err.to_string())?;
    let fragment = &laid.fragment_tree.root;

    // 1. `border-radius: 50%` + `object-fit: cover` on a 200x100 image in an 80x80 box:
    //    scale = max(80/200, 80/100) = 0.8 -> 160x80 centered at (-40, 0)..(120, 80),
    //    clipped to a circle of radius 40 on (0, 0, 80, 80).
    let mut cover_style = ComputedStyle::default();
    cover_style.properties.insert(
        "border-top-left-radius".to_owned(),
        value("border-top-left-radius", "50%"),
    );
    cover_style.properties.insert(
        "border-top-right-radius".to_owned(),
        value("border-top-right-radius", "50%"),
    );
    cover_style.properties.insert(
        "border-bottom-right-radius".to_owned(),
        value("border-bottom-right-radius", "50%"),
    );
    cover_style.properties.insert(
        "border-bottom-left-radius".to_owned(),
        value("border-bottom-left-radius", "50%"),
    );
    cover_style
        .properties
        .insert("object-fit".to_owned(), value("object-fit", "cover"));
    let mut text = super::super::text::TextDiagnostics::default();
    let mut paint = BoxPaint {
        images: Some(&store),
        text: &mut text,
        canvas_source: None,
        group_masked: false,
    };
    let mut diagnostics = BuildDiagnostics::default();
    let mut items = Vec::new();
    let (clips, _, _) = emit_box(
        fragment,
        None,
        slot,
        &cover_style,
        &mut paint,
        &mut diagnostics,
        &mut items,
    );
    assert_eq!(items.len(), 1);
    let DisplayItemKind::Image(tile) = &items[0].kind else {
        return Err("expected image display item".to_owned());
    };
    assert!((tile.rect.x0 - (-40.0)).abs() < 1e-3);
    assert!((tile.rect.x1 - 120.0).abs() < 1e-3);
    assert!((tile.rect.y0 - 0.0).abs() < 1e-3);
    assert!((tile.rect.y1 - 80.0).abs() < 1e-3);
    assert_eq!(clips.len(), 1);
    assert_eq!(
        clips[0].shape,
        ClipShape::RoundedRect {
            rect: Rect::new(0.0, 0.0, 80.0, 80.0).map_err(|err| err.to_string())?,
            radius: 40.0,
        }
    );

    // 2. `object-fit: contain; object-position: left top` on 200x100 in 80x80:
    //    scale = min(80/200, 80/100) = 0.4 -> 80x40 at (0, 0)..(80, 40), no clip needed.
    let mut contain_style = ComputedStyle::default();
    contain_style
        .properties
        .insert("object-fit".to_owned(), value("object-fit", "contain"));
    contain_style.properties.insert(
        "object-position".to_owned(),
        value("object-position", "left top"),
    );
    let mut items = Vec::new();
    let (clips, _, _) = emit_box(
        fragment,
        None,
        slot,
        &contain_style,
        &mut paint,
        &mut diagnostics,
        &mut items,
    );
    assert_eq!(items.len(), 1);
    let DisplayItemKind::Image(tile) = &items[0].kind else {
        return Err("expected image display item".to_owned());
    };
    assert!((tile.rect.x0 - 0.0).abs() < 1e-3);
    assert!((tile.rect.x1 - 80.0).abs() < 1e-3);
    assert!((tile.rect.y0 - 0.0).abs() < 1e-3);
    assert!((tile.rect.y1 - 40.0).abs() < 1e-3);
    assert!(clips.is_empty());
    Ok(())
}

#[test]
fn outer_and_inset_box_shadows_reuse_cached_image_across_translations() -> Result<(), String> {
    let mut diag = BuildDiagnostics::default();
    let corners = Corners {
        top_left: Radius { x: 8.0, y: 8.0 },
        top_right: Radius { x: 8.0, y: 8.0 },
        bottom_right: Radius { x: 8.0, y: 8.0 },
        bottom_left: Radius { x: 8.0, y: 8.0 },
    };
    let color = Rgba::from_u8(12, 24, 48, 128);
    let slot = NodeSlot::new(1, 0);

    let outer_a = rasterize_outer_box_shadow(
        BoxRect {
            x0: 10.0,
            y0: 20.0,
            x1: 70.0,
            y1: 50.0,
        },
        corners,
        BoxRect {
            x0: 12.0,
            y0: 24.0,
            x1: 72.0,
            y1: 54.0,
        },
        corners,
        6.0,
        color,
        slot,
        &mut diag,
    )
    .ok_or_else(|| "missing outer_a".to_owned())?;
    let outer_b = rasterize_outer_box_shadow(
        BoxRect {
            x0: 110.0,
            y0: 220.0,
            x1: 170.0,
            y1: 250.0,
        },
        corners,
        BoxRect {
            x0: 112.0,
            y0: 224.0,
            x1: 172.0,
            y1: 254.0,
        },
        corners,
        6.0,
        color,
        slot,
        &mut diag,
    )
    .ok_or_else(|| "missing outer_b".to_owned())?;
    let (DisplayItemKind::Image(tile_a), DisplayItemKind::Image(tile_b)) =
        (&outer_a.kind, &outer_b.kind)
    else {
        return Err("expected outer shadow images".to_owned());
    };
    assert!(std::sync::Arc::ptr_eq(&tile_a.image, &tile_b.image));
    assert!((tile_b.rect.x0 - tile_a.rect.x0 - 100.0).abs() < 1e-3);
    assert!((tile_b.rect.y0 - tile_a.rect.y0 - 200.0).abs() < 1e-3);

    let inset_a = rasterize_inset_box_shadow(
        BoxRect {
            x0: 10.0,
            y0: 20.0,
            x1: 70.0,
            y1: 50.0,
        },
        corners,
        BoxRect {
            x0: 14.0,
            y0: 24.0,
            x1: 66.0,
            y1: 46.0,
        },
        corners,
        4.0,
        color,
        slot,
        &mut diag,
    )
    .ok_or_else(|| "missing inset_a".to_owned())?;
    let inset_b = rasterize_inset_box_shadow(
        BoxRect {
            x0: 310.0,
            y0: 420.0,
            x1: 370.0,
            y1: 450.0,
        },
        corners,
        BoxRect {
            x0: 314.0,
            y0: 424.0,
            x1: 366.0,
            y1: 446.0,
        },
        corners,
        4.0,
        color,
        slot,
        &mut diag,
    )
    .ok_or_else(|| "missing inset_b".to_owned())?;
    let (DisplayItemKind::Image(in_a), DisplayItemKind::Image(in_b)) =
        (&inset_a.kind, &inset_b.kind)
    else {
        return Err("expected inset shadow images".to_owned());
    };
    assert!(std::sync::Arc::ptr_eq(&in_a.image, &in_b.image));
    Ok(())
}

#[test]
fn shadow_image_cache_enforces_lru_entry_and_byte_bounds() -> Result<(), String> {
    let mut cache = ShadowImageCache::new(2, 64);
    let mk_img = |val: u8| -> Result<std::sync::Arc<ae_raster::scene::Image>, String> {
        Ok(std::sync::Arc::new(
            ae_raster::scene::Image::new(2, 2, vec![val; 16]).map_err(|e| e.to_string())?,
        ))
    };
    let mk_key = |id: u32| ShadowCacheKey {
        kind: ShadowKind::Outer,
        width: 2,
        height: 2,
        primary_rect: BoxRectKey::ZERO,
        primary_corners: CornersKey::ZERO,
        secondary_rect: BoxRectKey::ZERO,
        secondary_corners: CornersKey::ZERO,
        blur_bits: u64::from(id),
        rgb: [0, 0, 0],
        alpha_bits: 0,
    };
    let k1 = mk_key(1);
    let k2 = mk_key(2);
    let k3 = mk_key(3);
    cache.insert(k1, mk_img(1)?);
    cache.insert(k2, mk_img(2)?);
    assert!(cache.get(&k1).is_some()); // k1 is now MRU; k2 is LRU
    cache.insert(k3, mk_img(3)?);
    assert!(cache.entries.len() <= 2);
    assert!(cache.total_bytes <= 64);
    assert!(cache.get(&k1).is_some());
    assert!(cache.get(&k2).is_none());
    assert!(cache.get(&k3).is_some());
    Ok(())
}

#[test]
fn fast_rounded_rect_coverage_is_bit_exact_and_ulp_noise_hits_shadow_cache() -> Result<(), String> {
    let cases = [
        (
            BoxRect {
                x0: 0.25,
                y0: 0.75,
                x1: 40.25,
                y1: 20.75,
            },
            Corners {
                top_left: Radius { x: 10.0, y: 10.0 },
                top_right: Radius { x: 10.0, y: 10.0 },
                bottom_right: Radius { x: 10.0, y: 10.0 },
                bottom_left: Radius { x: 10.0, y: 10.0 },
            },
        ),
        (
            BoxRect {
                x0: 1.0,
                y0: 2.0,
                x1: 31.0,
                y1: 32.0,
            },
            Corners {
                top_left: Radius { x: 15.0, y: 15.0 },
                top_right: Radius { x: 8.0, y: 12.0 },
                bottom_right: Radius { x: 0.0, y: 0.0 },
                bottom_left: Radius { x: 12.0, y: 6.0 },
            },
        ),
    ];
    for (rect, corners) in cases {
        for py in 0..35 {
            for px in 0..45 {
                let got = rounded_rect_pixel_coverage(rect, corners, f64::from(px), f64::from(py));
                let mut hits = 0u32;
                for sy in 0..4 {
                    let y = f64::from(py) + (f64::from(sy) + 0.5) * 0.25;
                    for sx in 0..4 {
                        let x = f64::from(px) + (f64::from(sx) + 0.5) * 0.25;
                        if point_in_rounded_rect(rect, corners, x, y) {
                            hits += 1;
                        }
                    }
                }
                let brute = hits as f32 / 16.0;
                // On straight edges outside corners, analytical coverage matches exact area;
                // inside corner quadrants both paths must agree bit-for-bit.
                let in_corner = (f64::from(px) < rect.x0 + corners.top_left.x
                    && f64::from(py) < rect.y0 + corners.top_left.y)
                    || (f64::from(px) + 1.0 > rect.x1 - corners.top_right.x
                        && f64::from(py) < rect.y0 + corners.top_right.y)
                    || (f64::from(px) + 1.0 > rect.x1 - corners.bottom_right.x
                        && f64::from(py) + 1.0 > rect.y1 - corners.bottom_right.y)
                    || (f64::from(px) < rect.x0 + corners.bottom_left.x
                        && f64::from(py) + 1.0 > rect.y1 - corners.bottom_left.y);
                if in_corner {
                    assert_eq!(got.to_bits(), brute.to_bits(), "mismatch at ({px},{py})");
                }
            }
        }
    }
    // Identical boxes separated by fractional-safe integer offsets with IEEE-754
    // subtraction ULP noise must share the same cached shadow image.
    let mut diag = BuildDiagnostics::default();
    let corners = Corners {
        top_left: Radius { x: 12.0, y: 12.0 },
        top_right: Radius { x: 12.0, y: 12.0 },
        bottom_right: Radius { x: 12.0, y: 12.0 },
        bottom_left: Radius { x: 12.0, y: 12.0 },
    };
    let color = Rgba::from_u8(0, 0, 0, 96);
    let slot = NodeSlot::new(9, 0);
    let a_box = BoxRect {
        x0: 100.3,
        y0: 200.3,
        x1: 180.3,
        y1: 240.3,
    };
    let b_box = BoxRect {
        x0: 1100.3,
        y0: 2200.3,
        x1: 1180.3,
        y1: 2240.3,
    };
    let a =
        rasterize_outer_box_shadow(a_box, corners, a_box, corners, 12.0, color, slot, &mut diag)
            .ok_or_else(|| "missing a".to_owned())?;
    let b =
        rasterize_outer_box_shadow(b_box, corners, b_box, corners, 12.0, color, slot, &mut diag)
            .ok_or_else(|| "missing b".to_owned())?;
    let (DisplayItemKind::Image(ta), DisplayItemKind::Image(tb)) = (&a.kind, &b.kind) else {
        return Err("expected image tiles".to_owned());
    };
    assert!(std::sync::Arc::ptr_eq(&ta.image, &tb.image));
    Ok(())
}

#[test]
fn single_percentage_and_zero_background_size_and_position_resolve() -> Result<(), String> {
    // Spec: CSS Backgrounds 3 §3.6 & §3.9, CSS Values 4 §4.2 — single-value
    // percentages and bare `0` stored as `PropertyValue::Percentage`/`Number`
    // by `compute_property` must resolve rather than dropping the layer.
    let ctx = ValueContext::default();

    let mut pct_size = ComputedStyle::default();
    pct_size.properties.insert(
        "background-size".to_owned(),
        value("background-size", "100%"),
    );
    pct_size.properties.insert(
        "background-position".to_owned(),
        value("background-position", "50%"),
    );
    let natural = BackgroundIntrinsic {
        width: Some(176.0),
        height: Some(880.0),
        ratio: None,
    };
    let (w, h) = background_layer_size(&pct_size, 0, 150.0, 25.0, natural, &ctx)
        .ok_or_else(|| "expected background-size: 100% to resolve".to_owned())?;
    assert!((w - 150.0).abs() < 1e-6);
    assert!((h - 750.0).abs() < 1e-6);
    let (px, py) = background_layer_position(&pct_size, 0, 150.0, 25.0, 50.0, 15.0, &ctx)
        .ok_or_else(|| "expected background-position: 50% to resolve".to_owned())?;
    assert!((px - 50.0).abs() < 1e-6);
    assert!((py - 5.0).abs() < 1e-6);
    assert!(gradient_box_supported_inner(&pct_size, false));

    let mut zero_style = ComputedStyle::default();
    zero_style
        .properties
        .insert("background-size".to_owned(), value("background-size", "0"));
    zero_style.properties.insert(
        "background-position".to_owned(),
        value("background-position", "0"),
    );
    assert_eq!(
        background_layer_size(
            &zero_style,
            0,
            100.0,
            50.0,
            BackgroundIntrinsic {
                width: Some(200.0),
                height: Some(100.0),
                ratio: None,
            },
            &ctx,
        ),
        Some((0.0, 0.0))
    );
    assert_eq!(
        background_layer_position(&zero_style, 0, 100.0, 50.0, 20.0, 10.0, &ctx),
        Some((0.0, 20.0))
    );
    Ok(())
}

#[test]
fn auto_background_size_falls_back_to_the_area_without_intrinsic_axes() {
    // Spec: CSS Backgrounds 3 §3.9 — `auto` uses the intrinsic dimension,
    // and a missing intrinsic dimension (or a missing intrinsic ratio)
    // resolves to the background positioning area instead of the decoded
    // fallback bitmap. An SVG with only a percentage width therefore fills
    // the area height.
    let ctx = ValueContext::default();
    let no_intrinsic = BackgroundIntrinsic::default();
    let assert_size = |style: &ComputedStyle, expected: (f64, f64)| {
        let got = background_layer_size(style, 0, 128.0, 384.0, no_intrinsic, &ctx)
            .unwrap_or((f64::NAN, f64::NAN));
        assert!(
            (got.0 - expected.0).abs() < 1e-6 && (got.1 - expected.1).abs() < 1e-6,
            "got {got:?}, expected {expected:?}"
        );
    };
    let style = |text: &str| {
        let mut style = ComputedStyle::default();
        style
            .properties
            .insert("background-size".to_owned(), value("background-size", text));
        style
    };

    assert_size(&style("auto"), (128.0, 384.0));
    assert_size(&style("16px auto"), (16.0, 384.0));
    assert_size(&style("auto 40px"), (128.0, 40.0));
    assert_size(&style("cover"), (128.0, 384.0));
    assert_size(&style("contain"), (128.0, 384.0));

    // A known ratio still wins over the area fallback.
    let ratio = BackgroundIntrinsic {
        width: Some(1.0),
        height: Some(2.0),
        ratio: None,
    };
    let got = background_layer_size(&style("16px auto"), 0, 128.0, 384.0, ratio, &ctx)
        .unwrap_or((f64::NAN, f64::NAN));
    assert!(
        (got.0 - 16.0).abs() < 1e-6 && (got.1 - 32.0).abs() < 1e-6,
        "{got:?}"
    );
    let got = background_layer_size(&style("auto"), 0, 128.0, 384.0, ratio, &ctx)
        .unwrap_or((f64::NAN, f64::NAN));
    assert!(
        (got.0 - 1.0).abs() < 1e-6 && (got.1 - 2.0).abs() < 1e-6,
        "{got:?}"
    );
}

#[test]
fn inline_box_emits_padded_rounded_background_and_border() -> Result<(), String> {
    // Spec: CSS 2.2 §§8.4, 9.4.2, 10.6.1 & CSS Backgrounds 3 §§3.2, 4 —
    // non-replaced inline elements (`<code>`, `<kbd>`, including nested
    // `<code><span>...</span></code>`) paint background and border expanded
    // outward by padding + border width.
    let mut root_style = ComputedStyle::default();
    root_style
        .properties
        .insert("display".to_owned(), value("display", "block"));
    root_style
        .properties
        .insert("width".to_owned(), value("width", "200px"));

    let mut code_style = ComputedStyle::default();
    for (prop, raw) in [
        ("background-color", "rgb(248, 249, 250)"),
        ("border", "1px solid rgb(234, 236, 240)"),
        ("border-radius", "2px"),
        ("padding-top", "1px"),
        ("padding-bottom", "1px"),
        ("padding-left", "4px"),
        ("padding-right", "4px"),
    ] {
        code_style
            .properties
            .insert(prop.to_owned(), value(prop, raw));
    }
    let span_style = ComputedStyle::default();

    let code_slot = NodeSlot::new(2, 0);
    let span_slot = NodeSlot::new(3, 0);
    let root_slot = NodeSlot::new(1, 0);

    let span_el = ae_layout::ElementNode {
        node: Some(span_slot),
        first_line: None,
        marker: None,
        name: "span",
        style: &span_style,
        children: vec![ae_layout::Node::Text("http:")],
    };
    let code_el = ae_layout::ElementNode {
        node: Some(code_slot),
        first_line: None,
        marker: None,
        name: "code",
        style: &code_style,
        children: vec![ae_layout::Node::Element(span_el)],
    };
    let root_el = ae_layout::ElementNode {
        node: Some(root_slot),
        first_line: None,
        marker: None,
        name: "div",
        style: &root_style,
        children: vec![ae_layout::Node::Element(code_el)],
    };
    let fonts = ae_text::FontSet::builtin().map_err(|err| err.to_string())?;
    let laid = ae_layout::layout(
        &root_el,
        &fonts,
        &ae_layout::ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    drop(root_el);
    let mut map = crate::StyleMap::default();
    map.insert(root_slot, std::sync::Arc::new(root_style));
    map.insert(code_slot, std::sync::Arc::new(code_style));
    map.insert(span_slot, std::sync::Arc::new(span_style));

    let mut builder = crate::DisplayListBuilder::new(&laid.fragment_tree, &map);
    let list = builder.build();
    let code_items: Vec<_> = list
        .items
        .iter()
        .filter(|item| item.node == code_slot)
        .collect();
    assert!(
        code_items.len() >= 2,
        "expected nested inline <code><span> to emit both background and border items, got {}",
        code_items.len()
    );
    Ok(())
}

#[test]
fn inline_box_slices_horizontal_edges_across_line_breaks() -> Result<(), String> {
    fn fill_style_map(
        fragment: &Fragment,
        idx: &mut u32,
        by_node: &std::collections::HashMap<NodeSlot, std::sync::Arc<ComputedStyle>>,
        out: &mut crate::StyleMap,
    ) {
        let slot = crate::fragment_slot(*idx);
        *idx += 1;
        if let Some(node) = fragment.node
            && let Some(style) = by_node.get(&node)
        {
            out.insert(slot, std::sync::Arc::clone(style));
        }
        for child in &fragment.children {
            fill_style_map(child, idx, by_node, out);
        }
    }
    // Spec: CSS Fragmentation 3 §5 (`box-decoration-break: slice`) —
    // a line-broken RTL inline element omits its left border on the first
    // line and omits its right border on the last line.
    let mut root_style = ComputedStyle::default();
    root_style
        .properties
        .insert("display".to_owned(), value("display", "block"));
    root_style
        .properties
        .insert("width".to_owned(), value("width", "200px"));
    root_style
        .properties
        .insert("direction".to_owned(), value("direction", "rtl"));

    let mut span_style = ComputedStyle::default();
    span_style
        .properties
        .insert("border".to_owned(), value("border", "5px solid blue"));
    span_style
        .properties
        .insert("direction".to_owned(), value("direction", "rtl"));

    let br_style = ComputedStyle::default();

    let root_slot = NodeSlot::new(1, 0);
    let span_slot = NodeSlot::new(2, 0);
    let br_slot = NodeSlot::new(3, 0);

    let br_el = ae_layout::ElementNode {
        node: Some(br_slot),
        first_line: None,
        marker: None,
        name: "br",
        style: &br_style,
        children: Vec::new(),
    };
    let span_el = ae_layout::ElementNode {
        node: Some(span_slot),
        first_line: None,
        marker: None,
        name: "span",
        style: &span_style,
        children: vec![
            ae_layout::Node::Text("Run-in"),
            ae_layout::Node::Element(br_el),
            ae_layout::Node::Text("header"),
        ],
    };
    let root_el = ae_layout::ElementNode {
        node: Some(root_slot),
        first_line: None,
        marker: None,
        name: "div",
        style: &root_style,
        children: vec![ae_layout::Node::Element(span_el)],
    };
    let fonts = ae_text::FontSet::builtin().map_err(|err| err.to_string())?;
    let laid = ae_layout::layout(
        &root_el,
        &fonts,
        &ae_layout::ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    drop(root_el);
    let mut by_node = std::collections::HashMap::new();
    by_node.insert(root_slot, std::sync::Arc::new(root_style));
    by_node.insert(span_slot, std::sync::Arc::new(span_style));
    by_node.insert(br_slot, std::sync::Arc::new(br_style));
    let mut map = crate::StyleMap::default();
    let mut idx = 0_u32;
    fill_style_map(&laid.fragment_tree.root, &mut idx, &by_node, &mut map);

    let mut builder = crate::DisplayListBuilder::new(&laid.fragment_tree, &map);
    let list = builder.build();
    let border_paths: Vec<_> = list
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            DisplayItemKind::FillPath { path, .. } => path.control_bounds(),
            _ => None,
        })
        .collect();
    let text_rects: Vec<_> = laid
        .fragment_tree
        .root
        .children
        .iter()
        .flat_map(|line| &line.children)
        .filter(|frag| matches!(frag.kind, FragmentKind::Text))
        .map(|frag| frag.rect)
        .collect();
    assert_eq!(border_paths.len(), 2, "expected 2 sliced line border paths");
    assert_eq!(text_rects.len(), 2, "expected 2 line text fragments");
    // Line 1 (RTL start): no left border expansion, +5px right border expansion.
    assert!((f64::from(border_paths[0].x0) - text_rects[0].x).abs() < 1e-2);
    assert!(
        (f64::from(border_paths[0].x1) - (text_rects[0].x + text_rects[0].width + 5.0)).abs()
            < 1e-2
    );
    // Line 2 (RTL end): +5px left border expansion, no right border expansion.
    assert!((f64::from(border_paths[1].x0) - (text_rects[1].x - 5.0)).abs() < 1e-2);
    assert!((f64::from(border_paths[1].x1) - (text_rects[1].x + text_rects[1].width)).abs() < 1e-2);
    Ok(())
}
