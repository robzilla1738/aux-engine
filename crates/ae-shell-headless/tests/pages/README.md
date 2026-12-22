# Render fixtures and goldens

Three golden pages pin the merged offline render pipeline end to end. Each page
declares its own width (`html, body { width: 240px }`) and all styling in one inline
`<style>`, so it renders identically through `render_html` and through
`ae-shell-headless render <file> <out.png>`.

| Fixture         | Exercises                                              | Canvas  |
| --------------- | ------------------------------------------------------ | ------- |
| `block.html`    | block flow, four-sided margins, padding, solid border, background, stacked blocks | 240x128 |
| `inline.html`   | inline spans, wrapped lines, underline/overline/line-through | 240x178 |
| `flex-grid.html`| flex row containing a 2x2 grid cell with gaps          | 240x104 |

The other files here are inputs for other tests, not golden pages:
`full-page-viewport-overflow.html` for `../full_page_capture.rs`,
`hydration-custom-elements.html` for `../bounded_hydration.rs`, and `view.css`
and the scripts for the resource loading tests.

`../golden/<stem>.png` holds the expected PNG for each fixture. The test in
`../golden_pages.rs` renders every fixture twice and through the CLI, asserts the three
streams are identical, compares them byte for byte with the goldens, and re-checks
dimensions, text ink, decoration ink, blank margins, and probe colors.

## Determinism

The encoder emits only `IHDR`, `IDAT`, and `IEND`, with one fixed-Huffman DEFLATE block and checksums
derived from the pixels. No timestamp, generator, or other ancillary chunk carries host or
run state, so equal pixels always produce equal bytes. The renderer is a scalar reference
path; if its rounding ever changes intentionally, regenerate the goldens:

```
cargo test -p ae-shell-headless --offline --test golden_pages -- --ignored regenerate_goldens
```

Review the PNG diff before committing a regenerated golden.

## Text and spacing

The fixtures use the default proportional Aux Sans face. Its printable
ASCII glyphs use a 5×8 grid with 100-unit square cells on a 1,000-unit em.
Each glyph has half a cell of space on both sides. The word space is 300
units wide. Explicit `monospace` selects Aux Mono with a fixed one-em
advance. The password bullet (U+2022) has its own round outline in each
face. Both fonts use a slashed box for missing characters.

In `block.html` the card wraps to two lines. In `inline.html` the paragraph
wraps to three lines and the decoration probes check every column. The
flex and grid containers ignore whitespace-only runs between items.
