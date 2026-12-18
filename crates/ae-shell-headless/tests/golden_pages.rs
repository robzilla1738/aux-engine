//! Golden regression tests for the three standalone pages in `tests/pages/`.
//!
//! Each fixture is rendered through [`render_html`] twice and through the
//! `ae-shell-headless render` binary once. The two in-process PNG byte streams must be
//! identical, and every stream (including the CLI output) must equal the committed
//! golden file byte for byte.
//!
//! # Determinism
//!
//! The encoder in `src/render.rs` writes a fixed chunk sequence (`IHDR`, `IDAT`, `IEND`),
//! one fixed-Huffman DEFLATE block, and CRC/Adler checksums derived only from the pixels. It
//! writes no timestamp or generator ancillary chunks, so identical pixels always encode to
//! identical bytes. The CPU rasterizer is a scalar reference path; if a future revision
//! changes its rounding, the goldens change with it and must be regenerated:
//!
//! `cargo test -p ae-shell-headless --offline --test golden_pages -- --ignored regenerate_goldens`
//!
//! # Fixtures
//!
//! Every page pins `html, body { width: 240px }` in its own `<style>`, so the canvas width
//! is 240 device pixels independent of the CLI's `--width` (the layout root's border box
//! decides the canvas). Heights are content-driven and asserted against the goldens.

use std::path::PathBuf;
use std::process::Command;

use ae_shell_headless::render::{RenderOptions, RenderedPage, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Width pinned by every fixture's own stylesheet.
const FIXTURE_WIDTH: u32 = 240;

/// Per-channel slack for the semantic color probes below.
///
/// The golden comparison itself is byte-exact. Probes only assert that the golden's
/// content is still what the fixture means (border, background, text, decoration); the
/// reference rasterizer rounds linear-light coverage to 8-bit sRGB, and a two-level
/// rounding difference must not hide a semantic regression.
const PROBE_TOLERANCE: u8 = 2;

/// A pixel that must keep a known color.
struct ColorProbe {
    x: u32,
    y: u32,
    rgb: [u8; 3],
}

/// A half-open pixel region `[x0, x1) x [y0, y1)`.
struct Band {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

/// One fixture and the semantic facts its golden must preserve.
struct Fixture {
    /// File stem under `tests/pages/` and `tests/golden/`.
    stem: &'static str,
    /// Expected canvas height in device pixels.
    height: u32,
    /// Minimum painted background boxes the fixture must produce.
    min_backgrounds: usize,
    /// Minimum painted border rings the fixture must produce.
    min_borders: usize,
    /// Exact-color probes.
    probes: &'static [ColorProbe],
    /// Regions that must contain dark glyph ink.
    text_ink: &'static [Band],
    /// Regions that must contain non-white ink from a text decoration line.
    line_ink: &'static [Band],
    /// Regions that must stay entirely white.
    blank: &'static [Band],
}

const FIXTURES: [Fixture; 3] = [
    Fixture {
        stem: "block",
        height: 128,
        min_backgrounds: 2,
        min_borders: 1,
        probes: &[
            // 3 px solid border at the card's top and bottom edges.
            ColorProbe {
                x: 120,
                y: 32,
                rgb: [0x1f, 0x29, 0x37],
            },
            ColorProbe {
                x: 120,
                y: 101,
                rgb: [0x1f, 0x29, 0x37],
            },
            // Left border ring and the background inside it.
            ColorProbe {
                x: 5,
                y: 40,
                rgb: [0x1f, 0x29, 0x37],
            },
            ColorProbe {
                x: 10,
                y: 40,
                rgb: [0xdb, 0xea, 0xfe],
            },
            // The tail block paints its own background.
            ColorProbe {
                x: 120,
                y: 123,
                rgb: [0xf5, 0x9e, 0x0b],
            },
        ],
        text_ink: &[
            Band {
                x0: 0,
                y0: 0,
                x1: 240,
                y1: 24,
            },
            Band {
                x0: 20,
                y0: 47,
                x1: 220,
                y1: 71,
            },
            Band {
                x0: 20,
                y0: 71,
                x1: 220,
                y1: 95,
            },
        ],
        line_ink: &[],
        blank: &[
            // The card's 4 px left and 12 px right margins stay unpainted.
            Band {
                x0: 0,
                y0: 32,
                x1: 4,
                y1: 102,
            },
            Band {
                x0: 228,
                y0: 32,
                x1: 240,
                y1: 102,
            },
            // The card's 16 px bottom margin is empty before the tail block.
            Band {
                x0: 0,
                y0: 102,
                x1: 240,
                y1: 118,
            },
        ],
    },
    Fixture {
        stem: "inline",
        // Title 24 + margin 4 + three 22 px lines + three decoration blocks of
        // margin 6 + line 22. Aux Sans wraps after "fox" and "lazy".
        height: 178,
        min_backgrounds: 0,
        min_borders: 0,
        probes: &[ColorProbe {
            // Auto overline of "overline", at the top of its line box.
            x: 0,
            y: 131,
            rgb: [0x00, 0x00, 0x00],
        }],
        text_ink: &[
            // Title and the 180 px-wide paragraph.
            Band {
                x0: 0,
                y0: 0,
                x1: 240,
                y1: 24,
            },
            Band {
                x0: 0,
                y0: 28,
                x1: 180,
                y1: 50,
            },
            Band {
                x0: 0,
                y0: 50,
                x1: 180,
                y1: 72,
            },
            Band {
                x0: 0,
                y0: 72,
                x1: 180,
                y1: 94,
            },
        ],
        line_ink: &[
            // Auto underline of the 9-character run: 76.8 px wide at line bottom.
            Band {
                x0: 0,
                y0: 117,
                x1: 77,
                y1: 119,
            },
            // Auto overline of the 8-character run: 67.2 px wide at line top,
            // snapped down to the 67 whole device pixels it covers.
            Band {
                x0: 0,
                y0: 131,
                x1: 67,
                y1: 132,
            },
            // Auto line-through of the 6-character run: 49.6 px wide through the glyphs.
            Band {
                x0: 0,
                y0: 165,
                x1: 50,
                y1: 167,
            },
        ],
        blank: &[
            // The wrapped paragraph is 180 px wide; the rest of the line box is empty.
            Band {
                x0: 180,
                y0: 24,
                x1: 240,
                y1: 94,
            },
            // The underline ends at 76.8 px.
            Band {
                x0: 77,
                y0: 100,
                x1: 240,
                y1: 122,
            },
            // The line-through run ends at 49.6 px.
            Band {
                x0: 50,
                y0: 150,
                x1: 240,
                y1: 178,
            },
        ],
    },
    Fixture {
        stem: "flex-grid",
        height: 104,
        min_backgrounds: 6,
        min_borders: 0,
        probes: &[
            // Two 60 px flex cells: one flush left, one with a 10 px margin.
            ColorProbe {
                x: 30,
                y: 60,
                rgb: [0xdc, 0x26, 0x26],
            },
            ColorProbe {
                x: 100,
                y: 60,
                rgb: [0x25, 0x63, 0xeb],
            },
            // Nested 2x2 grid with a 4 px gap, offset 10 px inside the flex row.
            ColorProbe {
                x: 160,
                y: 40,
                rgb: [0x16, 0xa3, 0x4a],
            },
            ColorProbe {
                x: 200,
                y: 40,
                rgb: [0x65, 0xa3, 0x0d],
            },
            ColorProbe {
                x: 160,
                y: 70,
                rgb: [0xca, 0x8a, 0x04],
            },
            ColorProbe {
                x: 200,
                y: 70,
                rgb: [0x93, 0x33, 0xea],
            },
        ],
        text_ink: &[Band {
            x0: 0,
            y0: 0,
            x1: 240,
            y1: 24,
        }],
        line_ink: &[],
        blank: &[
            // The gap between the second flex cell and the grid.
            Band {
                x0: 130,
                y0: 24,
                x1: 140,
                y1: 104,
            },
            // The grid ends at 224 px; the flex row's remaining width is transparent.
            Band {
                x0: 224,
                y0: 24,
                x1: 240,
                y1: 104,
            },
        ],
    },
];

/// Decoded golden pixels.
struct Image {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Image {
    fn decode(png: &[u8]) -> Result<Self, Box<dyn std::error::Error>> {
        let image = ae_codec::decode_png(png)?;
        Ok(Self {
            width: image.width(),
            height: image.height(),
            rgba: image.rgba().to_vec(),
        })
    }

    fn pixel(&self, x: u32, y: u32) -> Option<[u8; 3]> {
        let width = usize::try_from(self.width).ok()?;
        let height = usize::try_from(self.height).ok()?;
        let column = usize::try_from(x).ok()?;
        let row = usize::try_from(y).ok()?;
        if column >= width || row >= height {
            return None;
        }
        let offset = row
            .checked_mul(width)?
            .checked_add(column)?
            .checked_mul(4)?;
        let pixel = self.rgba.get(offset..offset + 3)?;
        Some([pixel[0], pixel[1], pixel[2]])
    }

    /// Whether any pixel inside `band` satisfies `predicate`. Pixels outside the image are
    /// skipped, so a stale band clamp cannot index past the buffer.
    fn band_has(&self, band: &Band, predicate: fn([u8; 3]) -> bool) -> bool {
        for y in band.y0..band.y1.min(self.height) {
            for x in band.x0..band.x1.min(self.width) {
                if self.pixel(x, y).is_some_and(predicate) {
                    return true;
                }
            }
        }
        false
    }
}

fn is_non_white([red, green, blue]: [u8; 3]) -> bool {
    red < 250 || green < 250 || blue < 250
}

fn is_dark_glyph_ink([red, green, blue]: [u8; 3]) -> bool {
    red <= 96 && green <= 96 && blue <= 96
}

fn pages_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/pages")
}

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn fixture_path(stem: &str) -> PathBuf {
    pages_dir().join(format!("{stem}.html"))
}

fn golden_path(stem: &str) -> PathBuf {
    golden_dir().join(format!("{stem}.png"))
}

fn read_golden(stem: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let path = golden_path(stem);
    std::fs::read(&path).map_err(|error| {
        format!(
            "cannot read golden {}: {error}; regenerate with \
             `cargo test -p ae-shell-headless --offline --test golden_pages -- \
             --ignored regenerate_goldens`",
            path.display()
        )
        .into()
    })
}

/// Renders one fixture with the library entry point at the fixture width.
fn render_fixture(fixture: &Fixture) -> Result<RenderedPage, Box<dyn std::error::Error>> {
    let path = fixture_path(fixture.stem);
    let html = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let options = RenderOptions::new(f64::from(FIXTURE_WIDTH));
    let page = render_html(&html, &options)?;
    Ok(page)
}

/// Panics with a compact diff instead of printing two 100 KiB byte arrays.
fn assert_same_png(actual: &[u8], expected: &[u8], label: &str) {
    let first_difference = actual.iter().zip(expected).position(|(a, b)| a != b);
    assert!(
        actual == expected,
        "{label}: PNG bytes differ (actual {} bytes, golden {} bytes, first differing \
         offset {first_difference:?}); regenerate the goldens only for an intended \
         rendering change",
        actual.len(),
        expected.len()
    );
}

/// Counters that must stay zero for a fully supported page.
fn assert_no_unsupported(page: &RenderedPage, fixture: &Fixture) {
    let stem = fixture.stem;
    let min_backgrounds = fixture.min_backgrounds;
    let min_borders = fixture.min_borders;
    let diagnostics = &page.diagnostics;
    let paint = &diagnostics.paint;
    assert_eq!(
        diagnostics.style_traversal_errors, 0,
        "{stem}: style traversal errors"
    );
    assert_eq!(
        diagnostics.shadow_roots_skipped, 0,
        "{stem}: shadow roots skipped"
    );
    assert_eq!(
        diagnostics.missing_element_styles, 0,
        "{stem}: element fragments without a computed style"
    );
    assert_eq!(
        diagnostics.text_fragments_without_style, 0,
        "{stem}: text fragments without an ancestor style"
    );
    assert_eq!(
        diagnostics.inert_stylesheets, 0,
        "{stem}: inert stylesheet elements"
    );
    assert_eq!(
        paint.unresolved_backgrounds, 0,
        "{stem}: unresolved background colors"
    );
    assert_eq!(paint.unresolved_borders, 0, "{stem}: unresolved borders");
    assert_eq!(
        paint.unsupported_border_styles, 0,
        "{stem}: unsupported border styles"
    );
    assert_eq!(paint.invalid_rects, 0, "{stem}: invalid paint rectangles");
    assert!(
        diagnostics.glyph_runs >= 1,
        "{stem}: fixture must contain at least one text run"
    );
    assert!(
        diagnostics.glyph_masks >= 1,
        "{stem}: text must rasterize at least one glyph mask"
    );
    assert!(
        paint.background_items >= min_backgrounds,
        "{stem}: painted {} background boxes, expected at least {min_backgrounds}",
        paint.background_items
    );
    assert!(
        paint.border_items >= min_borders,
        "{stem}: painted {} border rings, expected at least {min_borders}",
        paint.border_items
    );
}

/// Renders every fixture, checks dimensions, byte equality with the committed golden,
/// and the semantic probes.
#[test]
fn fixtures_match_their_goldens() -> TestResult {
    for fixture in &FIXTURES {
        let stem = fixture.stem;
        let page = render_fixture(fixture)?;
        assert_no_unsupported(&page, fixture);
        assert_eq!(
            (page.width, page.height),
            (FIXTURE_WIDTH, fixture.height),
            "{stem}: canvas size"
        );
        assert_eq!(
            page.layout_root.width,
            f64::from(FIXTURE_WIDTH),
            "{stem}: layout root width"
        );
        assert_eq!(
            page.layout_root.height,
            f64::from(fixture.height),
            "{stem}: layout root height"
        );
        assert_eq!(
            page.png.get(..8),
            Some(b"\x89PNG\r\n\x1a\n".as_slice()),
            "{stem}: PNG signature"
        );

        let golden = read_golden(stem)?;
        assert_same_png(&page.png, &golden, stem);

        let image = Image::decode(&golden)?;
        assert_eq!(
            (image.width, image.height),
            (FIXTURE_WIDTH, fixture.height),
            "{stem}: decoded golden size"
        );

        for probe in fixture.probes {
            let pixel = image.pixel(probe.x, probe.y).ok_or_else(|| {
                format!(
                    "{stem}: probe ({}, {}) is outside the golden",
                    probe.x, probe.y
                )
            })?;
            let close = pixel
                .iter()
                .zip(&probe.rgb)
                .all(|(actual, expected)| actual.abs_diff(*expected) <= PROBE_TOLERANCE);
            assert!(
                close,
                "{stem}: pixel ({}, {}) is {pixel:?}, expected {:?} +/- {PROBE_TOLERANCE}",
                probe.x, probe.y, probe.rgb
            );
        }
        for band in fixture.text_ink {
            assert!(
                image.band_has(band, is_dark_glyph_ink),
                "{stem}: no glyph ink in x {}..{} y {}..{}",
                band.x0,
                band.x1,
                band.y0,
                band.y1
            );
        }
        for band in fixture.line_ink {
            assert!(
                (band.x0..band.x1).all(
                    |x| (band.y0..band.y1).any(|y| image.pixel(x, y).is_some_and(is_non_white))
                ),
                "{stem}: missing decoration ink in x {}..{} y {}..{}",
                band.x0,
                band.x1,
                band.y0,
                band.y1
            );
        }
        for band in fixture.blank {
            assert!(
                !image.band_has(band, is_non_white),
                "{stem}: unexpected ink in x {}..{} y {}..{}",
                band.x0,
                band.x1,
                band.y0,
                band.y1
            );
        }
    }
    Ok(())
}

/// At 20px Aux Sans has 2px square cells and two half-cell bearings.
/// H, e and o use five columns, while l uses only three.
#[test]
fn hello_letters_render_distinct_ink_columns() -> TestResult {
    check_hello("", [12, 12, 8, 8, 12])
}

/// Explicit monospace preserves the original one-em cells.
#[test]
fn monospace_keeps_fixed_advances_and_outlines() -> TestResult {
    check_hello("font-family: monospace", [20; 5])
}

fn check_hello(family: &str, advances: [u32; 5]) -> TestResult {
    let html = format!(
        "<!doctype html><html><head><style>\
                html, body {{ margin: 0; width: 100px }}\
                p {{ margin: 0; font-size: 20px; line-height: 24px; {family} }}\
                </style></head><body><p>Hello</p></body></html>"
    );
    let options = RenderOptions::new(100.0);
    let page = render_html(&html, &options)?;
    assert_eq!(
        page.diagnostics.glyph_masks, 4,
        "'Hello' has four distinct glyphs"
    );
    assert_eq!(
        page.diagnostics.glyph_atlas_hits, 1,
        "the second 'l' must reuse the cached mask"
    );

    let image = Image::decode(&page.png)?;
    assert_eq!((image.width, image.height), (100, 24));

    let mut pen = 0;
    let signatures: Vec<Vec<usize>> = advances
        .into_iter()
        .map(|advance| {
            let start = pen;
            pen += advance;
            (start..pen)
                .map(|x| {
                    (0..image.height)
                        .filter(|&y| image.pixel(x, y).is_some_and(is_non_white))
                        .count()
                })
                .collect()
        })
        .collect();

    assert!(!image.band_has(
        &Band {
            x0: pen,
            x1: image.width,
            y0: 0,
            y1: image.height
        },
        is_non_white
    ));
    for (cell, signature) in signatures.iter().enumerate() {
        assert!(
            signature.iter().any(|&ink| ink > 0),
            "cell {cell} of 'Hello' has no ink"
        );
    }
    assert_eq!(
        signatures[2], signatures[3],
        "the repeated 'l' must share one mask"
    );
    for (left, right) in [(0, 1), (0, 2), (0, 4), (1, 2), (1, 4), (2, 4)] {
        assert_ne!(
            signatures[left], signatures[right],
            "cells {left} and {right} of 'Hello' must draw different letters"
        );
    }
    Ok(())
}

/// Rendering the same fixture twice in one process must produce identical PNG bytes.
#[test]
fn rendering_is_deterministic() -> TestResult {
    for fixture in &FIXTURES {
        let stem = fixture.stem;
        let first = render_fixture(fixture)?;
        let second = render_fixture(fixture)?;
        assert_eq!(
            (first.width, first.height),
            (second.width, second.height),
            "{stem}: two renders disagree on dimensions"
        );
        assert_same_png(&first.png, &second.png, stem);
    }
    Ok(())
}

/// The CLI `render` command writes the same bytes as the library entry point.
#[test]
fn cli_renders_every_fixture() -> TestResult {
    let binary = env!("CARGO_BIN_EXE_ae-shell-headless");
    for fixture in &FIXTURES {
        let stem = fixture.stem;
        let output =
            std::env::temp_dir().join(format!("ae-golden-pages-{}-{stem}.png", std::process::id()));
        let result = Command::new(binary)
            .args(["render", "--builtin-fonts"])
            .arg(fixture_path(stem))
            .arg(&output)
            .arg("--width")
            .arg(FIXTURE_WIDTH.to_string())
            .output()?;
        let written = std::fs::read(&output);
        let _ = std::fs::remove_file(&output);

        assert!(
            result.status.success(),
            "{stem}: CLI render failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(
            stdout.contains(&format!("({}x{},", FIXTURE_WIDTH, fixture.height)),
            "{stem}: CLI stdout {stdout:?} does not report {}x{}",
            FIXTURE_WIDTH,
            fixture.height
        );

        let png = written.map_err(|error| format!("{stem}: CLI wrote no PNG: {error}"))?;
        let golden = read_golden(stem)?;
        assert_same_png(&png, &golden, stem);

        // Each fixture pins its own width, so the CLI's default 1024 px viewport must
        // produce the same canvas and the same bytes as the explicit 240 px run.
        let default_output = std::env::temp_dir().join(format!(
            "ae-golden-pages-{}-{stem}-default.png",
            std::process::id()
        ));
        let default_result = Command::new(binary)
            .args(["render", "--builtin-fonts"])
            .arg(fixture_path(stem))
            .arg(&default_output)
            .output()?;
        let default_written = std::fs::read(&default_output);
        let _ = std::fs::remove_file(&default_output);
        assert!(
            default_result.status.success(),
            "{stem}: CLI default-width render failed: {}",
            String::from_utf8_lossy(&default_result.stderr)
        );
        let default_png = default_written
            .map_err(|error| format!("{stem}: CLI default width wrote no PNG: {error}"))?;
        assert_same_png(&default_png, &golden, stem);
    }
    Ok(())
}

/// Writes the committed goldens from the current renderer.
///
/// Ignored by default so ordinary test runs never rewrite the repository. Run it after an
/// intended rendering change and review the PNG diff before committing.
#[test]
#[ignore = "writes tests/golden; run manually to regenerate"]
fn regenerate_goldens() -> TestResult {
    std::fs::create_dir_all(golden_dir())?;
    for fixture in &FIXTURES {
        let stem = fixture.stem;
        let page = render_fixture(fixture)?;
        assert_eq!(
            (page.width, page.height),
            (FIXTURE_WIDTH, fixture.height),
            "{stem}: refusing to write a golden with unexpected dimensions"
        );
        std::fs::write(golden_path(stem), &page.png)?;
    }
    Ok(())
}

#[test]
fn layout_and_paint_share_family_list_order_and_literal_names() -> TestResult {
    let render = |family: &str| {
        render_html(
            &format!("<!doctype html><body style='margin:0;font-size:20px;{family}'>iWiW</body>"),
            &RenderOptions::new(100.0),
        )
    };
    let sans = render("")?;
    let mono = render("font-family:monospace")?;
    assert_ne!(sans.png, mono.png);
    for family in [
        "sans-serif",
        "serif",
        "Missing, Aux Sans",
        "\"monospace\", sans-serif",
    ] {
        assert!(
            render(&format!("font-family:{family}"))?.png == sans.png,
            "{family}"
        );
    }
    for family in [
        "missing, monospace",
        "ui-monospace",
        "\"Aux Mono\", sans-serif",
    ] {
        assert!(
            render(&format!("font-family:{family}"))?.png == mono.png,
            "{family}"
        );
    }
    Ok(())
}
