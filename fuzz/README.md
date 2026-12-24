# Aux Engine fuzz farm

This directory is intentionally a standalone Cargo workspace so `cargo-fuzz` instrumentation and
its lockfile never weaken or perturb the main workspace dependency graph.

## Coverage invariant

[`registry.json`](registry.json) classifies every crate under `crates/` as either a parser/decoder
crate mapped to one or more libFuzzer targets or a documented non-parser crate. Run the CI check:

```sh
python3 -B fuzz/check_coverage.py
```

It fails if a crate is unclassified, a parser crate has no registered target, a target does not
reference its declared crate, or any `fuzz_targets/*.rs` file is unregistered or omits
`#![no_main]` / `#![forbid(unsafe_code)]`.

## Targets

There are 62 libFuzzer targets covering every parser and decoder crate on `main`, plus the
standalone [`jit_diff`](targets/jit_diff/README.md) differential binary:

- **Web core:** `html_parse`, `css_parse`, `style_parse`, `svg_parse`, `url_parse`, `js_parse`,
  `js_bytecode_decode`, `regex_parse`, `wasm_decode`, `webidl_parse`, `xml_parse`, `xslt_parse`,
  `encoding_decode`, `data_url_decode`, `pdf_parse`
- **Networking & security headers:** `http1_parse`, `h2_decode`, `h3_decode`, `hpack_decode`,
  `qpack_dyn_decode`, `cookies_parse`, `csp_security_parse`, `http_cache_parse`,
  `net_protocols_parse`, `mime_parse`
- **Images & compression:** `image_decode`, `image_png_decode`, `image_jpeg_decode`,
  `image_webp_decode`, `image_gif_decode`, `image_bmp_decode`, `image_ico_decode`,
  `compression_decode`
- **Fonts:** `font_opentype_parse`, `font_woff_decode`
- **Storage, runtime & IPC:** `storage_durable_decode`, `structured_clone_decode`,
  `extensions_parse`, `shader_parse`, `gc_snapshot_decode`, `agent_replay_decode`,
  `ipc_schema_decode`, `ipc_recv_long`, `kernel_bulk_ledger`

Malformed input is expected. Every target enforces totality: no panic, hang, out-of-bounds read,
or unbounded allocation. `url_parse` additionally asserts Verus structural invariants on accepted
URLs, and `ipc_schema_decode` pairs raw wire bytes with `ae_testing::ipc_fuzz` structured mutations.

## Farm workflow (`farm.py`)

Persistent corpora live at `$AUX_CORPORA_DIR/fuzz/corpus/<target>/` when `AUX_CORPORA_DIR` is set,
otherwise `fuzz/corpus/<target>/` (ignored by Git). Tracked starting inputs live under
`fuzz/seeds/<target>/` and are copied into the persistent corpus without overwriting mutated files.

```sh
python3 -B fuzz/farm.py list
python3 -B fuzz/farm.py sync-seeds
python3 -B fuzz/farm.py run --target html_parse --time 60
python3 -B fuzz/farm.py run --all --time 5 --report target/fuzz-summary.json
python3 -B fuzz/farm.py triage --minimize
python3 -B fuzz/farm.py minimize --target <T> --input <artifact> --out <minimized>
python3 -B fuzz/farm.py cmin --target <T>
python3 -B fuzz/farm.py coverage --target <T> --out target/cov-<T>.json
python3 -B fuzz/farm.py status
```

`farm.py status` tracks corpus sizes, open artifacts, and cumulative CPU-hours against the
72 CPU-hour per-target release goal. `coverage` requires `llvm-tools-preview` on nightly and fails
non-zero when absent.

## Rule 10 (private crash handling)

Do **not** commit, post, or upload unfixed exploitable crashes to public PRs, issues, logs, or CI
artifacts. `farm.py run` and `farm.py triage` emit only redacted summaries (`target`, `kind`,
normalized signature hash, byte length, SHA-256 prefix) on stdout and store full details and
minimized reproducers inside the private triage directory (`$AUX_FUZZ_TRIAGE_DIR` or
`<corpus-dir>/.triage`, mode `0700`/`0600`). After a fix ships, commit the minimized regression test
with the fix.

## Verification

```sh
python3 -B fuzz/check_coverage.py
python3 -B -m unittest -v fuzz/test_farm.py
cargo +nightly fuzz list
cargo +nightly fuzz check
```

`test_farm.py` includes an end-to-end negative control that compiles a temporary libFuzzer target
with a seeded parser bug and proves `farm.py` catches, redacts, triages, and minimizes it to the
exact minimal trigger.
