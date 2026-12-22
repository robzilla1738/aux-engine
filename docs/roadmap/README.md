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
