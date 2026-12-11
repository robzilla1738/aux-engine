# Lane E2 — render slice, measured

The css-color table in section 2 is the committed 174/267 receipt, not the
live suite. [docs/STATUS.md](../../docs/STATUS.md) is the current record:
267 pass, 0 fail, 0 error, of 267, measured on `6a43654316`. Later commits
through `ffceabc403` do not change that suite.



Base commit `dba91a590` (`main` after `A11` `de2a5b0a9`, `A12b` `72b257ce9`, `E4`
`f476ac61e`). Every number below is read from a committed artifact, decoded from a
committed PNG, or timed from a real process. Nothing is estimated. The machine is
shared with the other wave-3 lanes: 10 CPUs, load average 30.63 at the CLI
measurement (recorded in `render-metrics.json`).

Machine-readable source: `evidence/render/render-metrics.json`. Regenerate with
`evidence/render/measure_render.py` (section 6).

## 1. A12 fixtures and goldens

| Fixture | Canvas | PNG bytes | SHA-256 | text-ink px | decoration px | Proves |
| --- | --- | --- | --- | ---: | ---: | --- |
| `block` | 240 × 146 | 140,384 | `25bd34fc9bdbf42f25098c1f3808b5749da4cd5d1fff2a758ea32702b60adfda` | 460 | 0 | Block flow, four-sided margins, padding, a 3 px solid border ring, background boxes, and a stacked tail block. |
| `inline` | 240 × 200 | 192,278 | `ae478d74b2e0d6910548dc9e17c1ada733a7c2cb8316ae9276cabf37ed4d35df` | 668 | 149 | Inline spans, a wrapped 180 px paragraph, and underline/overline/line-through decoration ink. |
| `flex-grid` | 240 × 104 | 100,017 | `a9ccacadb9182cc86f956da74f59e5e37e87f92ecf4ccdf20a7abf3059e133f0` | 167 | 0 | A flex row with two 60 px cells and a nested 2 × 2 grid with 4 px gaps. |

Definition of the ink columns: **text ink** is the number of pixels with R, G, B all
≤ 96 inside the fixture's own `text_ink` bands declared in
`crates/ae-shell-headless/tests/golden_pages.rs` (the same predicate and bands the
golden test asserts on). **Decoration** is the number of non-white pixels inside the
`line_ink` bands, which only `inline` declares (3 bands: underline, overline,
line-through).

Measured structural facts, identical for all three PNGs:

- chunks are exactly `IHDR`, `IDAT`, `IEND` — no timestamp, generator, or text chunk;
- 8-bit RGBA (color type 6), non-interlaced;
- decoded dimensions equal the heights asserted in `golden_pages.rs`
  (`146` / `200` / `104`), 3/3.

The A12b font change is baked into these hashes: they are the post-5x8 goldens
(`A12b` regenerated all three, byte length unchanged at 140,384 / 192,278 /
100,017, pixels changed).

## 2. A11 reftest baseline (committed receipt, not re-rendered as the primary number)

`evidence/wpt-reftest-css-color.json`, 125,819 bytes, SHA-256
`3f766426ae6d35ac0d14d248fbd2737409d9e452050ba23042679b839b22f579`.
Schema `aux-engine-wpt-reftest/1`, harness `aux-engine/wpt-reftest-runner`,
suite `css-color`.

| total | executed | pass | fail | error | skip | pass rate |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 267 | 267 | 174 | 79 | 14 | 0 | 65.17 % |

- **Directory**: `corpora/wpt/css/css-color` (sibling checkout at
  `/Users/robert/Code/aux-engine-transfer/corpora/wpt/css/css-color`). Selection was
  re-measured from the corpus: 289 candidate documents, **267 selected** by
  `rel=match` or a sibling `-ref.html`, 22 not reftests, 152 reference documents. The
  267 matches the receipt `total` exactly.
- **Threshold**: `channel_threshold: 0`, `pixel_budget: 0`, background `#ffffff`,
  viewport 800 × 600. Every row carries `threshold: 0`.
- **Artifact hashes source**: SHA-256 of each side's rendered PNG bytes
  (`record_artifact` in the runner hashes the `page.png` buffer). Shape across the 267
  rows: 253 carry both `actual` and `expected`, 3 `expected` only, 1 `actual` only,
  10 neither (those 10 error before a side renders). All 174 pass rows have
  `actual == expected`. No row carries an `artifacts` path map — 0 path entries — which
  is the hash-only shape the runner documents for a committed baseline
  (`--artifact-paths none`).
- **Failures**: 78 channel-delta rows and 1 size-mismatch row. Differing pixels: min
  257, median 18,432, max 153,600. Observed `max_channel_delta` values are 1…255.
- **Errors** (14): typed, never approximated. 13 fail on the rendered page, 1 on the
  reference (`system-color-hightlights-vs-getSelection-001.html`).

| Reason | Count | Rows |
| --- | ---: | --- |
| `unsupported layout value left: auto` | 4 | `body-opacity-0-to-1-stacking-context`, `clip-opacity-out-of-flow`, `composited-filters-under-opacity`, `filters-under-will-change-opacity` |
| `unsupported layout input element: img` | 3 | `tagged-images-001`, `tagged-images-002`, `untagged-images-001` |
| `unsupported layout input element: br` | 3 | `currentcolor-003`, `currentcolor-005`, `system-color-hightlights-vs-getSelection-001` (reference side) |
| `unsupported layout value display: list-item` | 2 | `light-dark-image-none`, `light-dark-image-none-interpolation` |
| `unsupported layout input element: canvas` | 1 | `canvas-change-opacity` |
| `unsupported layout value display: block` | 1 | `currentcolor-004` |

### Receipt validation through the D2 bundle tool

No committed bundle exists in this tree (`evidence/` holds only the receipt), so the
documented invocation was run to generate one and then `--check` it:

```
$ python3 tools/evidence/bundle.py \
    --input reftest=evidence/wpt-reftest-css-color.json \
    --out /tmp/wave3-E2-bundle/reftest-bundle.json
evidence-bundle: 1 inputs, commit dba91a5903b8, bundle_sha256
bef5bb4efa7f7e8700ea8f1999d718ce57e9195f0a9561894f30d75f0ea62e33, file_sha256
ea29ee901056b147bcf59f7c82d5fe48e5912c01b05667e90fb55524b7109b86, artifacts 510
-> /tmp/wave3-E2-bundle/reftest-bundle.json, manifest
/tmp/wave3-E2-bundle/reftest-bundle.manifest.json            # exit 0
```

```
$ python3 tools/evidence/bundle.py \
    --input reftest=evidence/wpt-reftest-css-color.json \
    --check /tmp/wave3-E2-bundle/reftest-bundle.json
evidence-bundle: /tmp/wave3-E2-bundle/reftest-bundle.json is up to date   # exit 0
```

```
$ python3 tools/evidence/bundle.py \
    --input reftest=evidence/wpt-reftest-css-color.json \
    --check evidence/roadmap-bundle.json
evidence-bundle: /private/tmp/wave3-E2/evidence/roadmap-bundle.json:
cannot read bundle: No such file or directory                            # exit 1
```

The generated bundle normalizes the receipt to one `reftest` roadmap row:
`passed 174 / total 267`, `remaining 93`, `coverage_permille 651`, `status partial`,
`harness_errors 14`, `detail.threshold_violations 79`, `detail.artifacts 510`,
`inputs_sha256 293c5e52…`, `artifacts_sha256 b9fedb0c…`. The green `--check`
attests the input bytes, the receipt schema, the artifact-receipt table (510 hashes),
and the deterministic rendering at commit `dba91a590`.

### Re-run at the integrated HEAD (counts, not the committed baseline)

The committed baseline was produced on the A11 lane base, not at the integrated HEAD.
A full re-run of the same 267 pairs was cheap (25 s), so it was measured with the
documented invocation:

```
wpt_reftest_runner --tests ../corpora/wpt/css/css-color \
    --corpus-root ../corpora/wpt --suite css-color --artifact-paths none
wpt reftest css-color: 267 tests: 174 pass, 79 fail, 14 error, 0 skip   # exit 0
```

- **Counters reproduce exactly**: 267 / 174 / 79 / 14 / 0, counters equal to the
  baseline. Status changes: **0 of 267**.
- Two consecutive runs are **byte-identical**: 125,819 bytes, SHA-256
  `b81c2968a1b234de83b13664370fb5af0027364e2d22baf0735289d519c31ba8`.
- **Artifact hashes do not reproduce for text pages**: 24 of the 253 pass+fail rows
  keep both hashes; 229 change (168/174 pass, 61/79 fail). All 229 changed rows have
  rendered body text; all 24 identical rows have none. The 14 error rows keep their
  (absent or reference-only) hash shape except 4 whose reference hashes change, again
  text pages.
- 5 fail rows report different differing-pixel counts (same `fail` status), e.g.
  `contrast-color-001.html` 30,240 → 17,595; one row's `max_channel_delta` changes
  255 → 177 (`opacity-overlapping-letters.html`).
- Cause, measured from git: the A11 evidence commit `de2a5b0a9` has parent
  `65eaca1fd`; the 5x8 font commit `72b257ce9` is **not** an ancestor of `de2a5b0a9`
  but **is** an ancestor of `dba91a590`. The only render-path commits between the A11
  base and HEAD are `72b257ce9` (font) and `1f40c3178` (golden tests). Counters are
  font-invariant because both sides of each pair render with the same font; hash
  receipts are not.

Consequence: the reftest **statuses** are current at HEAD, the **PNG hash receipts**
are stale for every text row. Refreshing the committed receipt is a single 25 s run
of the command above; it was not done here because `evidence/wpt-reftest-css-color.json`
is outside this lane's `evidence/render/**` allowlist.

## 3. Real CLI timing, `inline.html`

Command (release binary, default viewport — the fixture pins its own 240 px width):

```
/tmp/wave3-target-E2/release/ae-shell-headless render \
    crates/ae-shell-headless/tests/pages/inline.html <out.png>
stdout: rendered <out.png> (240x200, 192278 bytes)
```

Binary: 26,051,168 bytes, SHA-256
`eb760d73ca2933a432ff85d0146ee49eb200a9e26e34191246128ff28fb1e675`.

| Series | Run 1 | Run 2 | Run 3 | min | median | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| required 3 runs (cold) | 66.870 ms | 20.319 ms | 19.198 ms | **19.198 ms** | **20.319 ms** | 66.870 ms |
| 3 warm runs (1 discarded warm-up) | 23.868 ms | 37.473 ms | 23.340 ms | 23.340 ms | 23.868 ms | 37.473 ms |

- Output is 192,278 bytes on all 6 runs; one distinct SHA-256
  `ae478d74…ed4d35df`, byte-identical to the committed `tests/golden/inline.png`.
- The required 3-run series is the headline: **min 19.198 ms, median 20.319 ms**.
  Run 1 pays the cold first-touch of a 26 MB binary. On the loaded host
  (load average 30.6, 10 CPUs) the warm series is not faster than runs 2–3; the
  spread is scheduler noise, so treat 19–24 ms as the warm point estimate and 67 ms
  as a cold first run.

## 4. E3 resolve-cost table (cited, not re-measured)

Source: commit `fefb2cbacb03d751280b8b3bc8e2c70ed3fb85e7`, commit-message table —
release profile, `/usr/bin/time -p` user CPU time, one build subtracted from K
builds, median of 5. The `ns/elem` columns are rounded integers and the citation's
`ratio` column is computed from unrounded samples, so recomputing a ratio from the
rounded ns can differ in the second decimal; the cited ratio is reported.

| elements | depth | baseline ns/elem | memo ns/elem | cited ratio | speedup |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 100 | 20 | 57,249 | 50,558 | 1.12× | 12 % |
| 1,000 | 20 | 61,154 | 51,923 | 1.16× | 16 % |
| 10,000 | 20 | 60,333 | 51,667 | 1.16× | 16 % |
| 100 | 50 | 171,560 | 130,275 | 1.31× | 31 % |
| 1,000 | 50 | 228,750 | 170,000 | 1.35× | 35 % |
| 10,000 | 50 | 235,000 | 175,000 | 1.34× | 34 % |
| 100 / 1,000 / 10,000 | 5 | 12,442 / 10,294 / 10,077 | 12,721 / 10,441 / 10,462 | 0.99× / 0.99× / 0.98× | −1 % / −1 % / −2 % |

Depth summary: depth 20 mean 1.1467× (14.67 %), range 0.04 across 100→10,000
elements; depth 50 mean 1.3333× (33.33 %), range 0.04. Shallow trees (depth 5) are
1–2 % slower — the snapshot is not free and only pays off when every fringe element
repeats ancestor work. "Flat in N" holds at both depths (range ≤ 0.05).

## 5. Gaps

- **Text is a 5x8 builtin bitmap face, not a full typeface.** Every printable ASCII
  glyph is a hand-written pixel outline; `.notdef` is a slashed box, U+0020 is blank,
  advances are one em (20 px at 20 px). No vector outlines, hinting, kerning tables,
  or shaper; the glyph-atlas key has no variation coordinates, so a variable face
  reports a typed paint error instead of drawing a wrong instance.
- **External stylesheets are inert.** `<link rel=stylesheet>` has no network loader in
  the offline render path; the collection stage counts each one in
  `RenderDiagnostics::inert_stylesheets`. The A12 fixtures assert that counter is 0
  because all of their CSS is inline.
- **Typed `Unsupported` list from A11** (14 rows, 6 reasons): `left: auto` ×4,
  `<img>` ×3, `<br>` ×3, `display: list-item` ×2, `<canvas>` ×1, `display: block` ×1.
  One of the 14 is the reference document failing (`<br>` in
  `system-color-hightlights-vs-getSelection-001`). These are refusals, never
  approximations.
- **Flex/grid reject text children** at this revision (`LayoutError::unsupported`
  `display: flex-text` / `grid-text`), including whitespace between tags; the
  `flex-grid` fixture writes its children adjacent for that reason.
- **Line breaking does not split between adjacent inline siblings** at this revision,
  so each decorated run in `inline.html` is the only child of its paragraph.
- **Decoration lines are solid rectangles only**; `double`, `dotted`, `dashed`, and
  `wavy` report a typed paint error.
- **PNG output is stored-DEFLATE**, not compressed: 100,017 / 140,384 / 192,278 bytes
  for 240 px-wide canvases (≈ 4 bytes per pixel plus headers). Correct, larger than a
  compressed encoder.
- **A11 hash receipts are stale for text rows** at HEAD (24/253 pass+fail rows
  reproduce; statuses 267/267 reproduce). Details and the one-command fix are in
  section 2; the fix was out of this lane's allowlist.
- **Corpus scope**: 22 of the 289 documents in `corpora/wpt/css/css-color` declare no
  match link and have no sibling reference, so they are not reftests. A too-narrow
  `--corpus-root` silently turns 4 real pairs into skips (measured: 172/77/14/4 with
  the default root vs 174/79/14/0 with `--corpus-root ../corpora/wpt`).

## 6. Reproduce

```
cd /tmp/wave3-E2
export CARGO_TARGET_DIR=/tmp/wave3-target-E2
cargo build -p ae-shell-headless --release --offline
cargo build -p ae-testing --bin wpt_reftest_runner --release --offline
$CARGO_TARGET_DIR/release/wpt_reftest_runner \
    --tests ../corpora/wpt/css/css-color --corpus-root ../corpora/wpt \
    --suite css-color --artifact-paths none \
    --out evidence/render/reftest-css-color-dba91a590.json
python3 evidence/render/measure_render.py \
    --binary $CARGO_TARGET_DIR/release/ae-shell-headless \
    --reftest-runner $CARGO_TARGET_DIR/release/wpt_reftest_runner \
    --reftest-rerun evidence/render/reftest-css-color-dba91a590.json \
    --out evidence/render/render-metrics.json
```

The rerun receipt in `evidence/render/` is the 125,819-byte, SHA-256 `b81c2968…`
receipt compared in section 2; a second run is byte-identical to it.
