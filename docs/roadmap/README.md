# Program State

This directory tracks execution state for the 216 Aux Engine work packets. The
external roadmap plan is kept outside the repository; only its SHA-256 digest
(`roadmap_sha256`) and operational metadata are committed here. Scope text is
never stored in this directory.

## Files

- [packets.json](packets.json) — Machine-readable packet registry (`id`,
  `title`, `needs`, `files`, `wave`, `product_gate`, `status`, `owner`,
  `branch`, `base_commit`, `receipt`, `blocker`, `old_nodes`), plus
  `roadmap_sha256`, `old_node_mapping`, and `old_ids`.
- [wpt-owners.json](wpt-owners.json) — Single-packet ownership for every
  included top-level WPT directory (matching
  [wpt-denominator.json](../../evidence/moonshot05/conformance/wpt-denominator.json)
  and [wpt-exclusions.toml](../../wpt-exclusions.toml)) and every `css/*`
  directory. Unnamed directories default to `CONF-LOOP` until reassigned.
- [CORRECTIONS.md](CORRECTIONS.md) — Factual corrections against the pinned
  roadmap edition and WPT revision.

The older `N00`–`N21` execution graph remains in
[ROADMAP-EXECUTION-GRAPH.md](../ROADMAP-EXECUTION-GRAPH.md) and continues to be
checked by `tools/ci/check_roadmap.py`.

## Status Lifecycle

Valid `status` values in `packets.json`:

- `planned` — At least one `needs` prerequisite is not yet `verified`.
- `ready` — All `needs` prerequisites are `verified` (or empty); unclaimed.
- `active` — Claimed on a `packet/<id>` branch. Requires non-empty `owner` and
  `branch`; overlapping `files` patterns across open packets fail CI.
- `blocked` — Claimed work waiting on an external blocker. Requires non-empty
  `blocker` (and still holds its `files` ownership).
- `done` — Implemented and awaiting independent verification. Requires non-empty
  `receipt` (and still holds its `files` ownership).
- `verified` — Independently verified and landed. Requires non-empty `receipt`,
  and every prerequisite in `needs` must also be `verified`.
- `dropped` — Experiment or approach retired with evidence. Requires non-empty
  `receipt`.

File ownership uses POSIX glob patterns (`*` stays within one path segment,
`**` spans segments, and a leading `!` excludes a path, used by `HOST-00` for
`crates/ae-renderer/src/page.rs`). The literal placeholder
`"as named in Annex S"` is exempted from conflict checks.

## Verification and Regeneration

`tools/ci/check_packets.py` reads only repository files (never the external
roadmap) and runs in CI on every push and pull request:

```sh
python3 -B tools/ci/check_packets.py
python3 -B tools/ci/check_packets.py --require-wpt-css   # when .corpora/wpt is provisioned
python3 -B -m unittest tools/ci/test_packets.py
```

To regenerate `packets.json` from a new external roadmap edition (and copy
claims from local `packet/*` branches unless `--no-claims` is passed):

```sh
python3 -B tools/ci/parse_roadmap_packets.py --roadmap "$AUX_ROADMAP"
```

## Unlanded work, December 23, 2026

Work stopped on this date with several branches unfinished. They are local to
the maintainer's checkout and are not pushed. Each has passed its own tests at
the commit named in its handover, but none has passed every check, so nothing
below counts as done. `packets.json` carries the matching status.

| Branch | Packets | What it adds | What is missing |
| --- | --- | --- | --- |
| `fix/ci-green` up to `c1f86f776` | cross-cutting | Fixes for the red GitHub checks: sandbox start on macOS 15, signed zeros in `Math.min` and `Math.max`, Aux Rune on Linux and Windows, certificate and timing tests, and a hosted Perf Lab that is a smoke test. Each fix passed on GitHub | Its own full `verify`; the later commits need `fix/css-color` first |
| `fix/css-color` | cross-cutting | Underlines that reach child elements, first-line colors in filters, `box-decoration-break: clone` in layout; `css-text-decor` 162 to 185 passing reftests | Independent re-check of the last eight commits |
| `lane/limits2` | cross-cutting | Large documents and answers over shared memory, hundreds of tabs per site, bounded message queues | Memory bound for streamed documents, a few counts, re-check |
| `lane/host` | HOST-11b, HOST-12, RUNE-02 | Embedding runtime, browser-side loader with CORS and opaque-response blocking, page images in the sandboxed decoder, real pages in the Rune app | SDK callbacks, session history and animations in the runtime, re-check |
| `lane/loading` | NET-05, NET-19 | Both shells load images, fonts, styles and scripts one by one through the browser-side loader | Decoded-image memory, streamed `fetch`, first check |
| `land/net-11`, `land/net-06` | NET-05, NET-06, NET-08, NET-09, NET-11, NET-15, NET-18 | HTTP/3, streaming decoders, document types, downloads, partitioned network state, one cookie store | Address and protocol racing, MIME extraction, downloads, 21 WPT regressions |
| `lane/truth2` | TRUTH-07, TRUTH-24, JS-03 | wptrunner product, fuzzers in `verify`, error reporting, no time limit on page tasks | Needs `lane/loading` first; stronger fuzzer controls |
| `lane/dom` | DOM-01, DOM-06, INPUT-01 | Generated WebIDL tables, ranges, trusted input | Input regressions against `main` |
| `lane/dev` | DEV-01 | DevTools protocol over WebSocket and pipe; Playwright and Puppeteer matrix 24 of 24 | Move onto the browser runtime, isolated worlds |
| `lane/sto` | STO-03 | IndexedDB in the storage process, also from the headed shell | Interrupted transactions, eviction, disk reclaiming |
| `lane/svg` | R17 | One SVG implementation, `svg/` reftests 100 to 175 of 362 | Hit testing of filtered content, SMIL, re-check |
| `lane/r16` | R16 | 3D transforms in one implementation, `css-transforms` 369 to 439 of 796 | Nested filters, three layout-dependent tests |
| `lane/render` | R13 | Fonts at Chrome's `css-fonts` count, browser line heights | Hyphenation, `font-variant` parsing, three CSS2 tests |
| `lane/js10` | JS-10 | Slots for function and module scopes | Script scope, 68 Test262 cases under repair |
| `land/batch-4` | JS-05 | Shorter remark pauses in the concurrent mode | Live pages do not use that mode |

Suggested order: `fix/ci-green`, `fix/css-color`, `lane/limits2`, `lane/host`,
`lane/loading`, then `land/net-11` and `lane/truth2`; `lane/r16` before
`lane/render`; the others are independent of each other.
