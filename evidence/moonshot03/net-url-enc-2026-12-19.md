# N02 networking lane — URL, Encoding, MIME, and Fetch measurement (2026-12-19)

Lane scope: `crates/ae-url/**`, `crates/ae-encoding/**`, `crates/ae-net/**`, plus
this receipt. Baseline `main` revision: `37cdbae58`. The working tree also holds
uncommitted files from other parallel lanes; they are not part of this receipt.

Host note: the shared `target/` directory was held by a concurrent rustc stuck in
a dyld `fcntl` wait on a proc-macro dylib. Measurements below used the existing
isolated `target-runtime-net` directory with `-j 1` (no doc tests because rustdoc
on this host hits the same loader stall). `--tests` still runs every unit,
integration, and corpus binary for the three crates.

## Commands

```sh
cargo fmt --all

CARGO_TARGET_DIR=target-runtime-net cargo clippy -j 1 --tests \
  -p ae-url -p ae-encoding -p ae-net -- -D warnings

AUX_WPT_REPORT=/tmp/wpt_url_final.json \
AUX_URL_PARAMS_REPORT=/tmp/wpt_url_params_final.json \
AUX_WPT_ENCODING_REPORT=/tmp/wpt_encoding_final.json \
AUX_WPT_FETCH_REPORT=/tmp/wpt_fetch_final.json \
CARGO_TARGET_DIR=target-runtime-net cargo test -j 1 --tests \
  -p ae-url -p ae-encoding -p ae-net
```

Results: `cargo fmt --all` OK; Clippy `EXIT:0` (`-D warnings`); tests `EXIT:0`
with 45 `ae-encoding` unit tests, 4 `html5lib_encoding` tests, 1 `wpt_encoding`
test; 179 `ae-net` unit tests and 4 `mime_types` tests; 43 `ae-url` unit tests,
1 `url_search_params` test, 5 `verus_model_conformance` tests, 3
`whatwg_corpora` tests, and 1 `wpt_rows` test, all passing.

## Per-corpus measurements (before -> after)

### WHATWG URL (`crates/ae-url/tests/wpt_rows.rs`, pinned `.corpora/wpt/url`)

The existing `$AUX_WPT_REPORT` receipt is the authoritative row breakdown.

| Source | Before | After |
| --- | ---: | ---: |
| `IdnaTestV2.json` | 2675/2675 | 2675/2675 |
| `toascii.json` | 87/87 | 87/87 |
| `urltestdata.json` | 976/976 | 976/976 |
| `urltestdata-javascript-only.json` | 0 measured, 3 unclaimed | **3/3** |
| `setters_tests.json` | 284/284 | 284/284 |
| `url-setters-stripping.any.js` | 290/290 (30 unclaimed) | 290/290 (30 unclaimed) |
| `url-statics-parse.any.js` | 16/16 | 16/16 |
| `percent-encoding.json` | 7/7 (9 unclaimed) | 7/7 (9 unclaimed) |
| **Total** | **4335/4335, 42 unclaimed** | **4338/4338, 39 unclaimed** |

`urltestdata-javascript-only.json` is now measured instead of unclaimed: the
three inputs use lone-surrogate escapes, so the runner applies WHATWG Infra's
scalar-value-string conversion (unpaired surrogates -> U+FFFD, valid surrogate
pairs paired) before feeding the parser, matching `url-constructor.any.js`.

### WHATWG URLSearchParams rows (new harness `crates/ae-url/tests/url_search_params.rs`)

Before: no Rust harness for these WPT files. After: **78/78** deterministic
rows measured, 0 failures, across `url-searchparams.any.js` (5),
`urlsearchparams-constructor.any.js` (31), `-append` (5), `-delete` (2), `-get`
(2), `-getall` (2), `-has` (4), `-set` (2), `-sort` (16), and `-stringifier`
(9).

Spec fix found by these rows: WHATWG URL §6.2 (`URL.searchParams` getter) parses
the URL's raw query with §5.1; it must not strip a leading `?` from the query
itself. A URL `http://example.org/file??a=b&c=d` has query `?a=b&c=d` and
`searchParams.toString()` must be `%3Fa=b&c=d`. The pre-change
`Url::search_params()` delegated to the constructor helper that strips one `?`,
producing `a=b&c=d` (wrong for the `?`-leading query row). Fixed by adding
`UrlSearchParams::parse_query` (no leading-`?` removal) and using it from
`Url::search_params()`; the constructor helper `UrlSearchParams::parse` keeps its
one-`?` constructor behavior. Unit test added in `ae-url/src/lib.rs`.

Unclaimed URLSearchParams rows: live `url.searchParams` identity/iteration
mutation and Web IDL/USVString coercion belong to the JS binding
(`ae-js-vm`), not this Rust snapshot API. `url-setters-stripping.any.js` keeps
30 unclaimed previously-obtained live `searchParams` variants;
`percent-encoding.json` keeps 9 non-UTF-8 document-encoding columns (iframe HTML
pipeline).

### WHATWG Encoding — html5lib encoding corpus (`crates/ae-encoding/tests/html5lib_encoding.rs`)

Before and after: **83 fixtures** in the pinned `html5lib-tests/encoding` corpus
(59 `tests1.dat`, 22 `tests2.dat`, 1 `test-yahoo-jp.dat`, 1
`scripted/tests1.dat`). The pipeline classifies **75 first-pass**, **7
parser-level change**, and **1 script-pinned** fixture; the script-pinned
fixture synthesizes its `<meta>` via `document.write` and remains pinned to the
windows-1252 default. No failures, no production-code change required.

### WHATWG Encoding — WPT `/encoding` data rows (new harness `crates/ae-encoding/tests/wpt_encoding.rs`)

Before: no runner for the vendored WPT `/encoding` data. After: **3889/3889**
rows measured, 0 failures, 0 production-code failures:

- `textdecoder-labels.any.js`: 222/222 labels (case, leading/trailing/all five
  ASCII-whitespace variants; Table from `resources/encodings.js`).
- `api-invalid-label.any.js`: 3420/3420 rejected invalid labels (NUL, U+000B,
  U+00A0, U+2028, U+2029 wraps).
- `api-replacement-encodings.any.js`: 6/6 replacement labels rejected.
- `single-byte-decoder.any.js`: 168/168 label rows against the 26
  `single-byte-decoder.js` index tables (26 encodings plus the
  `ISO-8859-8-I` alias, 0x00-0xFE each).
- `api-basics.any.js` 4/4; `textdecoder-fatal.any.js` 37/37;
  `textdecoder-byte-order-marks.any.js` 3/3;
  `textdecoder-ignorebom.any.js` 3/3; `textdecoder-streaming.any.js` 15/15
  (UTF-8/UTF-16LE/UTF-16BE x 1-5 byte windows);
  `textdecoder-eof.any.js` 1/1; `textdecoder-utf16-surrogates.any.js` 10/10.

Not claimed: WPT encoding files requiring a JS runtime or browser streams/HTML
pipeline (`streams/*`, `encodeInto*`, `textencoder-*`, `big5-encoder.html`,
`legacy-mb-*.html`, iframe/sniffing fixtures); those belong to `ae-js-vm` /
shell integration, not this crate.

### MIME Sniffing (`crates/ae-net/tests/mime_types.rs`, pinned `.corpora/wpt/mimesniff`)

| Corpus | Before | After |
| --- | ---: | ---: |
| `mime-types.json` parse/serialize/minimize/charset | 77/77 | 77/77 |
| `generated-mime-types.json` parse/serialize/minimize/charset | 881/881 | 881/881 |
| `mime-types-minimized.json` minimization | no harness | **37/37** |
| `mime-groups.json` group membership | no harness (API absent) | **146/146** |

Spec fixes:
- Implemented `MimeType::groups()` per MIME Sniffing §4.6, returning canonical
  group membership (`image`, `audio or video`, `font`, `ZIP-based`, `archive`,
  `XML`, `HTML`, `scriptable`, `JavaScript`, `JSON`) ignoring parameters. The
  pinned corpus's `application/font-off` row is included in the font essence
  list alongside the §4.6 entries.
- Fixed `MimeType::minimized()` per MIME Sniffing §4.2 step 5: the engine's
  supported-type predicate now includes `image/png` (rendered by the raster
  pipeline) as well as `text/html`, so `image/png;...` minimizes to `image/png`
  instead of the empty string.

Not claimed: browser-only sniffing/media WPT files (`mimesniff/sniffing/*.html/js`,
`media-sniff.window.js`, `charset-parameter.window.js`) need an iframe/media
harness; `ae-net` currently owns MIME record parsing/minimization/groups, not a
resource-header sniffing pipeline API.

### WPT Fetch rows (`crates/ae-net/src/wpt_fetch_rows.rs`)

Before: 64/64 measured, 0 failures (7 unclaimed: 6 manual/error redirect-mode
rows and 1 raw 0xFF `Location` row). After: **64/64**, unchanged; no network
behavior was altered in this lane.

## Live network check

`./target/debug/ae-shell-headless render --builtin-fonts https://example.com/
/tmp/example-com.png --report /tmp/example-com-report.json` exited `0`:

```text
rendered /tmp/example-com.png (1024x925, 73381 bytes)
```

The file starts with the PNG signature (`89 50 4E 47 0D 0A 1A 0A`), and the
report records `scripts_executed: 1`, `script_errors: 0`, width `1024`, height
`925`.

The shared working tree has another lane's in-progress `crates/ae-devtools`
changes that do not currently compile (`Json::Array` type mismatches in
`crates/ae-devtools/src/lib.rs`), so a fresh `cargo build -p ae-shell-headless`
in this tree fails in that unrelated crate before linking
`ae-shell-headless`. To still verify the changed crates over live HTTPS after
`ae-url`/`ae-encoding`/`ae-net` edits, a temporary `ae-net` integration probe
compiled against the changed crates in `target-runtime-net` fetched
`https://example.com/` through `HttpClient`:

```text
running 1 test
test live_example_com_after_changes ... ok
test result: ok. 1 passed; finished in 0.29s
```

It asserted HTTP `200` and body containing `Example Domain`; the temporary
test file was removed afterward.

## Code changes in this lane

- `crates/ae-url/src/search_params.rs`: added `UrlSearchParams::parse_query`
  (WHATWG URL §6.2 / §5.1 raw query parser without leading-`?` stripping);
  constructor-style `parse` keeps its one-`?` removal.
- `crates/ae-url/src/parser.rs`: `Url::search_params` uses `parse_query`.
- `crates/ae-url/src/lib.rs`: unit regression for `??a=b&c=d` /
  `UrlSearchParams::parse("??a=b")`.
- `crates/ae-url/tests/wpt_rows.rs`: claims the three
  `urltestdata-javascript-only.json` rows via Infra scalar-value-string
  handling; `searchParams` rows use `Url::search_params`.
- `crates/ae-url/tests/url_search_params.rs`: new deterministic URLSearchParams
  WPT row runner (78 rows).
- `crates/ae-encoding/tests/wpt_encoding.rs`: new deterministic WPT `/encoding`
  data-row runner (3889 rows).
- `crates/ae-net/src/mime.rs`: implemented `MimeType::groups()` (MIME Sniffing
  §4.6); `MimeType::minimized()` now treats `image/png` as user-agent-supported
  (MIME Sniffing §4.2 step 5).
- `crates/ae-net/tests/mime_types.rs`: new minimized and groups corpus checks.

`crates/ae-url` remains Tier 0 with `#![forbid(unsafe_code)]`; no new `unsafe`
was added in this lane. Existing `AE_NET_TRACE` stderr tracing in
`crates/ae-net/src/client.rs` was left unchanged; no new raw `eprintln!` was
added.
