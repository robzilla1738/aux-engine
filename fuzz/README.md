# Aux Engine fuzz targets

This directory is intentionally a standalone Cargo workspace so `cargo-fuzz` instrumentation and
its lockfile never weaken or perturb the main workspace dependency graph.

## Targets

| Target | Crate entry point | Input model |
| --- | --- | --- |
| `html_parse` | `ae_html::parse_document`, `parse_fragment`, `scan_preloads`, `Tokenizer::from_units` | lossy UTF-8 text and raw UTF-16 code units |
| `css_parse` | `ae_css::tokenize`, `parser::*`, `selector::parse_selector_list_str`, `Stylesheet::parse` | lossy UTF-8 text |
| `wasm_decode` | `ae_wasm::Module::parse` | raw bytes, unmodified |
| `js_parse` | `ae_js_syntax::parse_script`, `parse_module`, `parse_script_units` | lossy UTF-8 text and raw UTF-16 code units |
| `ipc_schema_decode` | `ae_ipc_schema::decode_kernel_message`, `decode_renderer_message` | raw bytes plus a structure-aware mutation layer |

None of the targets assert a rejection contract. Malformed input is expected. A valid outcome is
simply that decoding is total: no panic, hang, out-of-bounds access, or unbounded allocation.

The parser targets model the byte-to-text boundary explicitly instead of hiding it: HTML and CSS
decode with `String::from_utf8_lossy` (the decoder never fails), and the HTML and JS targets also
feed the raw bytes through the UTF-16 entry points, which is the only way an unpaired surrogate can
reach the lexer and is the input model used by html5lib-tests and ECMA-262.

## Running

Install `cargo-fuzz` once, then run from the repository root (not from `fuzz/`):

```fish
cargo install cargo-fuzz --locked
cargo fuzz build html_parse
cargo fuzz run html_parse -- -max_total_time=3600 -timeout=5 -max_len=262144
```

Each target has a seeded corpus under `fuzz/corpus/<target>/`. The seed is small and curated; grow
it from a campaign with `-merge=1`, or point a run at an external corpus directory.

`fuzz/` is a standalone workspace, so `cargo fuzz` from the repository root resolves
`fuzz/Cargo.toml` and never touches the main workspace lockfile.

For merge-gate smoke coverage, `ae_testing::ipc_fuzz::run_ipc_totality_suite` already performs a
deterministic bit-flip, truncation, and seeded-PRNG totality corpus in the main workspace. This
`cargo-fuzz` target is the continuous 24/7 structure-unaware baseline; schema-aware generated
fuzzers should be added beside it as `ae-ipc-schema` codegen lands.

Crash artifacts must be minimized and added to regression tests with their input bytes, decoder
direction, `ae-ipc-schema` revision, and sanitizer/backtrace evidence. Do not delete or edit corpus
inputs to make failures disappear.


## IPC schema decode target

`ipc_schema_decode` fuzzes both kernel-to-renderer and renderer-to-kernel decode directions. In addition to raw byte coverage, it routes input through `ae_testing::ipc_fuzz::mutate_valid_frame_structured`, a deterministic structure-aware mutation layer seeded from valid wire frames and targeting header, length, string, scalar, and trailing-frame fields. This layer is explicit and schema-model based; it is not yet generated from a future Vest schema. The decoder contract is canonical byte-exact round-trip: normalization of uppercase or otherwise noncanonical wire domain text is a hard decode error.
