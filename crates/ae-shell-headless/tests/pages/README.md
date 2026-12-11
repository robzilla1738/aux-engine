# Render fixtures and goldens

Three self-contained pages pin the merged offline render pipeline end to end. Each page
declares its own width (`html, body { width: 240px }`) and all styling in one inline
`<style>`, so it renders identically through `render_html` and through
`ae-shell-headless render <file> <out.png>`.

| Fixture         | Exercises                                              | Canvas  |
| --------------- | ------------------------------------------------------ | ------- |
| `block.html`    | block flow, four-sided margins, padding, solid border, background, stacked blocks | 240x146 |
| `inline.html`   | inline spans, wrapped lines, underline/overline/line-through | 240x200 |
| `flex-grid.html`| flex row containing a 2x2 grid cell with gaps          | 240x104 |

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

## Fixture writing constraints

- Flex and grid containers reject text children at this revision, including whitespace
  between tags (`LayoutError::unsupported("display", "flex-text"/"grid-text")`). The
  flex/grid children in `flex-grid.html` are therefore written adjacent with no
  whitespace.
- Line breaking does not split between adjacent inline siblings at this revision, so each
  decorated run in `inline.html` is the only child of its paragraph and stays inside the
  canvas.
- The builtin face draws printable ASCII as a hand-written 5x8 pixel font: every
  glyph is a distinct outline, `.notdef` is a slashed box, and U+0020 is blank. Text
  ink therefore differs per character while advances stay one em, so `inline.html`
  exercises real letterforms rather than repeated box ink.
