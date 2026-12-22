# Aux Engine fuzz targets

This directory is intentionally a standalone Cargo workspace so `cargo-fuzz` instrumentation and
its lockfile never weaken or perturb the main workspace dependency graph.

## libFuzzer targets

| Target | Crate entry point | Input model |
| --- | --- | --- |
| `html_parse` | `ae_html::parse_document`, `parse_fragment`, `scan_preloads`, `Tokenizer::from_units` | lossy UTF-8 text and raw UTF-16 code units |
| `css_parse` | `ae_css::tokenize`, `parser::*`, `selector::parse_selector_list_str`, `Stylesheet::parse` | lossy UTF-8 text |
| `url_parse` | `ae_url::Url::parse`, `parse_with_base`, URL setters | lossy UTF-8, absolute and relative URLs, structural checks on accepted URLs |
| `wasm_decode` | `ae_wasm::Module::parse` | raw bytes, unmodified |
| `js_parse` | `ae_js_syntax::parse_script`, `parse_module`, `parse_script_units` | lossy UTF-8 text and raw UTF-16 code units |
| `ipc_schema_decode` | `ae_ipc_schema::decode_kernel_message`, `decode_renderer_message` | raw bytes plus a structure-aware mutation layer |

Malformed input is expected. Decoding must terminate without a panic, hang,
out-of-bounds access, or unbounded allocation. The URL target also checks
host, port, and credential invariants on successful parses.

The seventh binary, [`jit_diff`](targets/jit_diff/README.md), runs separately
through Cargo. It compares generated expressions in the interpreter and
baseline JIT.

The parser targets model the byte-to-text boundary explicitly instead of hiding it: HTML and CSS
decode with `String::from_utf8_lossy` (the decoder never fails), and the HTML and JS targets also
feed the raw bytes through the UTF-16 entry points, which is the only way an unpaired surrogate can
reach the lexer and is the input model used by html5lib-tests and ECMA-262.

## Running

Use a nightly Rust toolchain for libFuzzer. Install `cargo-fuzz` once and run from the repository root.

```fish
cargo install cargo-fuzz --locked
cargo +nightly fuzz build html_parse
cargo +nightly fuzz run html_parse -- -max_total_time=3600 -timeout=5 -max_len=262144
```

The local corpus directories under `fuzz/corpus/<target>/` are ignored by
Git. A few tracked starting inputs live in `fuzz/seeds/<target>/` for
`html_parse`, `css_parse`, `js_parse` and `wasm_decode`. Pass that directory
after the corpus directory to use them. `url_parse` and `ipc_schema_decode`
have none, so supply an external corpus if needed.
The separate [fuzz manifest](Cargo.toml) and lockfile keep instrumentation
dependencies out of the engine workspace.

For merge-gate smoke coverage, `ae_testing::ipc_fuzz::run_ipc_totality_suite` already performs a
deterministic bit-flip, truncation, and seeded-PRNG totality corpus in the main workspace. The continuous IPC target also exercises structured mutations.

Crash artifacts must be minimized and added to regression tests with their input bytes, decoder
direction, `ae-ipc-schema` revision, and sanitizer/backtrace evidence. Do not delete or edit corpus
inputs to make failures disappear.


## IPC schema decode target

`ipc_schema_decode` fuzzes both kernel-to-renderer and renderer-to-kernel decode directions. In addition to raw byte coverage, it routes input through `ae_testing::ipc_fuzz::mutate_valid_frame_structured`, a deterministic structure-aware mutation layer seeded from valid wire frames and targeting header, length, string, scalar, and trailing-frame fields. This layer is explicit and schema-model based; it is not yet generated from a future Vest schema. The decoder contract is canonical byte-exact round-trip: normalization of uppercase or otherwise noncanonical wire domain text is a hard decode error.
