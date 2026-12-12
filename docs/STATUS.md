# Current integration status

This page covers the 2026-12-11 integration of [robzilla1738/aux-engine](https://github.com/robzilla1738/aux-engine)
following `74b25054c`. The [roadmap](ROADMAP-EXECUTION-GRAPH.md#current-work-queue)
lists the next tasks, dependencies and completion checks.
Its dated measurements and the [Wave 1 handoff](HANDOFF-WAVE1.md) describe
earlier builds.

## Checkout and verification

The root of `main` is the engine workspace. The separate `transfer-snapshot`
branch contains a machine-transfer archive. References to a nested
`aux-engine/`, `baseline-data/`, and `README-HANDOFF.md` apply only to
that archive. No parent checkout or Aux browser project is required.
Keep worktrees and Git bundles out of commits. Push only when asked.

See the [local setup](../README.md#run-locally) for tool versions and a
render check.
The [pinned corpora](../corpus-pins.toml) live in `.corpora/` by default.
WPT revision `791182be1d23` matches the test directories from the transfer
archive. The old pin lacked two CSS Syntax fixtures and additional URL rows.

On 2026-12-11 the local changes passed `cargo xtask verify` on macOS
arm64 with Rust 1.99.0. The workspace reported 3,760 passed (including
eight documentation tests), 0 failed and 6 ignored. Dependency and
unsafe-code audits passed. The ignored tests include a known specificity
issue where relative selectors gain `:scope` specificity, a 32 GiB sweep, two timing
runs, golden image regeneration and a documentation example.
Separate checks passed for the evidence tools (104 tests), offline
provisioning (3) and the roadmap (12).
The headless block render matched its golden PNG byte for byte.
A JavaScript smoke case agreed with both V8 and JavaScriptCore.
Linux verification remains open. The executable JIT page publisher
currently targets macOS arm64. Native execution assertions such as
[the return-path tests](../crates/ae-jit/tests/peak_return.rs) require a
publisher on each Linux target. Linux x86-64 also needs an instruction backend.

The workspace gate also passed on `74b25054c`, `7f92181425`, `d918d4b967`, `455c293c29`, `819bf2e46d`,
`ffceabc403`, `8bb6f19df6`, and `6a43654316`.

## Node states

Only **N00** is `accepted`. **N01** is `active`. **N02–N20** are `verified`
checkpoints, not accepted. **N21** is `planned` and waits on N20.

The [N20 evidence](../proofs/README.md) records 4 GC and 13 URL model
checks verified by Verus. These are separate models with Rust conformance
tests. The saved runs also cover three URL model tests under Miri and one
SMT rule family. The instrumented GC latency test failed its timing budget.
None of these historical runs certifies the current engine.

Kani, Lean, CHERI, full SMT coverage, PGO, BOLT, energy measurement, pinned
performance runs, Linux daily use, a 72-hour fuzz run, and an external review
remain open. Do not begin N21 certification or use the 2026-12-09 matrix as
evidence for this revision.

## Measured rendering

The [runner](../crates/ae-testing/src/bin/wpt_reftest_runner.rs) discovers
top-level HTML files with one positive reference or a matching sibling
reference. The counts exclude nested suites, XHTML test discovery,
mismatch comparisons and testharness assertions. Multiple positive
references are reported as skips. The four directories also contain 126
top-level HTML files that load `testharness.js` outside these pairs.
That count measures files, each of which can contain multiple assertions.

The [WPT results](../evidence/reftests/) use an 800×600 viewport
and zero command-line tolerance. The runner honors each pair's WPT fuzzy
metadata. The [CI check](../tools/evidence/reftest_ratchet.py) compares
individual cases and rejects missing results, wider tolerances, and
increases in measured differences even inside an allowed range.

| Suite | Passed | Pixel-identical | Failed / errors / skipped |
| --- | ---: | ---: | ---: |
| [CSS Color](../evidence/reftests/css-color.json) | 267/267 | 266 | 0 / 0 / 0 |
| [CSS Display](../evidence/reftests/css-display.json) | 67/91 | 67 | 15 / 9 / 0 |
| [CSS Nesting](../evidence/reftests/css-nesting.json) | 17/17 | 17 | 0 / 0 / 0 |
| [CSS Shadow](../evidence/reftests/css-shadow.json) | 107/107 | 107 | 0 / 0 / 0 |

Across 482 pairs, 458 pass the pixel check and 457 match exactly.
Of the passing pairs, 457 have visible content. The only blank match,
`display-contents-details-001.html`, compares closed `details` elements.
It cannot establish correct default summary rendering. Three formerly blank
SVG text pairs now have 2,400, 6,000 and 1,600 non-background pixels per side.

All 22 `display-contents-dynamic-` pairs match exactly. CSS Display gained
seven exact matches, including the table waiting for font readiness and the
300×250 image with 75,000 non-background pixels. The 15 mismatches include
a dynamic table-cell replacement that now renders but differs on 16,800
pixels. Nine render errors remain. All rendered sides across the four
suites reported zero script errors and zero unsupported SVG elements.

`clip-opacity-out-of-flow.html` differs by one channel step on 50,000 pixels.
Its upstream metadata allows one step on up to 60,000 pixels. The five
`host-nesting` cases that previously stopped at `shadow-root` now pass.
The runner measures non-background pixels, script errors, executed
scripts and unsupported SVG elements on each side. CI also rejects
a visible pass becoming blank on both sides. The [canvas tests](../crates/ae-shell-headless/tests/canvas_background.rs)
check expected colors directly, including empty pages, translucent
backgrounds and containment. The canvas uses the root background or,
when the HTML root has no image and its color is transparent, the first
eligible body background. The source box does not paint it twice.
The CPU rasterizer [samples repeating images](../crates/ae-raster/src/cpu.rs)
across partial tiles in one command. The [PNG decoder](../crates/ae-codec/src/png.rs)
handles non-interlaced 1-, 2-, 4- and 8-bit indexed images with palette
transparency. GPU image commands remain unsupported.

[Container queries](../crates/ae-style/src/container.rs) select the nearest
eligible ancestor in the flattened tree. Container names preserve case.
Style queries compare computed colors and alpha for single `<color>`
registrations. Unregistered custom properties compare substituted tokens.
The `contrast-color-style-query` and `host-in-document-descendant`
pairs previously matched with empty white images. Both now render
480,000 opaque green pixels per side. The `display-contents-root-background`
pair matches the solid-color reference using a repeating indexed PNG.

The earlier [render report](../evidence/render/RESULTS.md) preserves its
original measurements.

Open and closed shadow roots have separate style scopes. Host rules
participate in the cascade, including the reversed priority for important
declarations. The flattened tree projects named slots and fallback content.
Document hit testing retargets shadow descendants to the host.
Text inherits through boxless slots and `display: contents` ancestors.
The [text tests](../crates/ae-shell-headless/tests/contents_text.rs) cover
assigned, fallback, and adjacent text runs.
[Render tests](../crates/ae-shell-headless/tests/shadow_render.rs) cover
nested scopes, pseudo-elements, and slot assignment.

Nested slot assignment preserves the contributing scopes for `::slotted()`
and the inherited style for text. The checks include the tentative
functional `:has-slotted()` cases. The [selector suite](../crates/ae-style/tests/selectors_wpt.rs)
passes 310 parsing cases including heading and class prefix selectors.
Heading matching covers native HTML heading levels. Quirks mode folds
ASCII case for IDs and ordinary classes. Class prefixes stay case-sensitive.
It also passes 125 static matching checks. The [live DOM test](../crates/ae-testing/tests/selectors_live.rs)
executes the fixture scripts for another 12 assertions on detached trees.

- Template contents are accessible through a stable `DocumentFragment`.
  Cloning it into a closed shadow root leaves the source inert.
- [Stylesheet tests](../crates/ae-shell-headless/tests/shadow_stylesheets.rs)
  cover scoped sheet disabling and slot reassignment.
  [Import tests](../crates/ae-runtime/src/dom/stylesheets/imports.rs)
  cover nested imports relative to the parent sheet. Cycles, unsupported layer and `supports()`
  conditions, and resource limits produce explicit import failures.
- [Form control tests](../crates/ae-shell-headless/tests/control_render.rs)
  check live text values, placeholder visibility, and distinct paint for
  `::placeholder` and `::file-selector-button`. Password display uses
  masked text. File controls render the empty selection state. A native
  file picker, checkboxes, and other control types remain open.
- [Inline SVG tests](../crates/ae-shell-headless/tests/svg_scopes.rs)
  cover rectangle fills and user-space rectangular clips with local ID lookup. A matching
  ID in a different shadow tree cannot supply the clip. Clipping in
  object bounding box coordinates and general paths remain incomplete. Unsupported transforms are reported on the affected
  element. Negative rectangle coordinates and viewport clipping preserve
  the original rounded corners.

[SVG text tests](../crates/ae-shell-headless/tests/svg_text.rs) check
positioned horizontal text, inherited fills, baseline shifts, hidden and
boxless spans, uniform viewBox scaling and local text references. The
checks compare every pixel against expected glyph bounds and paint order.
Nonuniform scaling, text transforms and filters, general `use` references
and text paths remain open.

[Replaced element tests](../crates/ae-shell-headless/tests/replaced_elements.rs)
cover single-image CSS replacement, including dynamic `content: url()`,
widget sizing and fallback suppression under `display: contents`. Paint
looks up images by DOM slot even when fragment order differs. The three
CSS Color tagged and untagged image pairs now each paint the expected
40,000 green pixels. Their earlier images showed just the instructions.
Nested documents, missing-image alternative text, multi-item replacement
and platform button themes remain open.

[Table spacing tests](../crates/ae-shell-headless/tests/table_spacing.rs)
distinguish the zero CSS initial value from the HTML table rule of 2px.
Anonymous tables inherit the parent spacing. The rendering loop resolves
[`document.fonts.ready`](../crates/ae-js-vm/src/exec/dom_fonts.rs) after
the document view finishes font selection and layout. The [runtime test](../crates/ae-runtime/tests/document_fonts.rs)
checks promise identity and callback order. The [paint test](../crates/ae-shell-headless/tests/font_ready.rs)
checks both successful and failed font loads. This covers initial readiness
for stylesheet fonts. Dynamic `FontFace` registration, load cycles and the
rest of the `FontFaceSet` API remain open.

[SVG effect tests](../crates/ae-shell-headless/tests/svg_effects.rs)
compare individual channels with independent expectations for linear
gradients, flood colors and diffuse lighting. The six rectangles in
`color-svg-visited.html` previously painted black on both sides. The
new tests check the two link colors independently and exercise clipping,
tree-scoped references and lighting interpolation. The current path covers
rectangle fills and single-stage flood or point-light diffuse filters.
Radial gradients, gradient transforms, referenced gradients and multi-stage
filter graphs remain open.

The [marker tests](../crates/ae-shell-headless/tests/marker_text.rs) compare
outside text markers to independently positioned glyphs. They cover ordered
list starts, reversed order, explicit item values, and scoped custom counters
in paused keyframes. Two CSS Shadow comparisons originally agreed because
neither side drew a marker. The controls check distinct ink on either side
of the discrete animation boundary. [Counter formatting](../crates/ae-style/src/marker_counter.rs)
supports cyclic, fixed, symbolic, numeric, alphabetic, additive and extends
systems with text symbols. Image symbols and some complex predefined
numbering systems remain open.

`font-kerning` and `font-feature-settings` affect [text shaping](../crates/ae-text/src/shape.rs),
including intrinsic measurements, inline layout and math. Feature tags
preserve case. Explicit feature settings can override the kerning default.

The [boxless text and sizing tests](../crates/ae-shell-headless/tests/contents_text.rs)
cover generated content, inherited color and inline flex sizing. Anonymous
table boxes wrap misparented content in projected order. A fieldset
selects its first in-flow legend after slot and contents projection.
[Geometry and pixel tests](../crates/ae-shell-headless/tests/cssom_view.rs)
check the legend gap and the order of the remaining content.

Inline-block percentage heights use the containing block's definite
height. Whitespace between flex or grid items no longer creates empty
items. The [geometry tests](../crates/ae-layout/tests/geometry.rs) cover
both behaviors.

The [CSS Shadow host subset](../evidence/render/css-shadow-host.json)
(`css/css-shadow` with `--filter host-`) passed 38/38 at zero tolerance.
The [built-in fonts](../crates/ae-text/src/builtin.rs) derive printable
ASCII glyphs from the same 5×8 bitmaps. Both include a U+2022 password
bullet. The default Aux Sans uses proportional advances. Explicit
monospace text keeps the fixed-width Aux Mono metrics. Layout and painting
use the same family selection. See the [fixture guide](../crates/ae-shell-headless/tests/pages/README.md)
for the resulting line breaks and image sizes.

## JavaScript call optimization

The [call planner](../crates/ae-jit/src/inline.rs) can inline numeric leaves
with own integer property reads in arguments and function bodies. It checks
the target identity and property assumptions before using the compiled
region. Changed bindings and getters have [replay tests](../crates/ae-jit/tests/inline.rs).
The VM uses the callee realm's intrinsic array iterator for `arguments`.

Tier 2 preserves Boolean results through comparisons, branches, calls,
property stores, and deoptimization. The [numeric differential test](../crates/ae-jit/tests/tier2_integer.rs)
covered 22,140 cases with 15,951 native executions, 6,189 guard bailouts
and zero differences from the interpreter. These include 1,021 native
remainders. When both inputs fit signed 32-bit integers, the compiler
truncates the quotient to 64 bits and computes the residual in integer
registers. Negative dividends retain the sign of a zero result. A zero
divisor produces NaN. The [floating-point comparison](../crates/ae-jit/tests/f64_differential.rs)
covered 13,434 cases with 11,348 native executions, 2,086 deoptimizations
and zero differences.

[Tier 1 and Tier 3 loops](../crates/ae-jit/src/loop_osr.rs) publish their
numeric outputs together once and reuse the executable mapping. The inner
loop can run natively while its enclosing loop stays interpreted. Tier 3
applies the peak optimizer to every output. Its constant folds cover some
remainders whose division expansion would give the wrong result. Loops with unbounded
binary64 remainders still require the interpreter. The entry guards avoid calling
proxy traps before a bailout.

The [Test262 adapter](../crates/ae-testing/src/test262_vm.rs) requires
native execution in each required strictness variant. It excludes emulation
and loops in previously linked harness functions. A native helper followed
by an expected JavaScript exception retains its execution evidence.

[Return-path tests](../crates/ae-jit/tests/peak_return.rs) exercise guarded
arithmetic and strict equality on values already computed by the VM.
Tier 1 can compile a short return expression. Tier 3 checks that the result
reaches the function's own return, including across branches. A discarded
operation cannot qualify as a returned value. Numeric comparisons account
for NaN and signed zero. String equality compares UTF-16
code units until a mismatch or the end.
The engine reuses the executable mapping across repeated calls.
Tiers 1 and 3 compare objects by their current heap identities and compare
symbols, Booleans, null and undefined by their tagged values. Tests cover
moving collection, proxies and throwing callbacks. BigInt equality falls
back to the interpreter because different table entries can hold equal values.

The [Test262 check](../tools/evidence/test262_ratchet.py) compares each
case by tier on macOS arm64. All 1,328 cases across nine directories at
revision `380d42b73e4b` passed in the interpreter. There were no harness
errors. Each compiler column counts cases with verified native execution
in every required variant. See the [reproduction guide](EVIDENCE-BUNDLE.md#check-native-test262-execution).

| Directory | Tier 0 | Tier 1 | Tier 2 | Tier 3 | Divergent cases |
| --- | ---: | ---: | ---: | ---: | ---: |
| [arguments-object](../evidence/test262-arguments-all.json) | 263/263 | 1 | 6 | 3 | 193 |
| [statements/while](../evidence/test262-while-all.json) | 38/38 | 0 | 3 | 0 | 22 |
| [expressions/less-than](../evidence/test262-less-than-all.json) | 45/45 | 0 | 14 | 0 | 45 |
| [expressions/modulus](../evidence/test262-modulus-all.json) | 40/40 | 0 | 18 | 0 | 40 |
| [Array.prototype.map](../evidence/test262-array-map-all.json) | 216/216 | 86 | 7 | 99 | 74 |
| [Array.from](../evidence/test262-array-from-all.json) | 47/47 | 3 | 4 | 3 | 44 |
| [Array.prototype.every](../evidence/test262-array-every-all.json) | 218/218 | 99 | 8 | 113 | 71 |
| [Array.prototype.some](../evidence/test262-array-some-all.json) | 219/219 | 95 | 9 | 109 | 78 |
| [Array.prototype.filter](../evidence/test262-array-filter-all.json) | 242/242 | 52 | 7 | 68 | 146 |
| **Total** | **1,328/1,328** | **336** | **76** | **395** | **713** |

The tier columns overlap. Across the original five directories, distinct
cases with native execution rose from 129 to 147 of 602. The four added
directories contribute 325 more. Overall, 472 cases executed native code
in at least one compiler tier, six in all three and 856 in none. Every
reported divergence involved an unavailable tier. No native mismatch
was recorded. These counts include compiled helpers or callbacks inside
interpreted scripts. They cannot establish that an entire built-in or
the operation named by the test ran natively.

For the 856 cases without native execution, the Tier 3 diagnostics
break down as follows.

| Tier 3 diagnostic | Cases |
| --- | ---: |
| Call could not be inlined | 658 |
| Deoptimized without identifying a specific guard | 119 |
| Async execution required | 60 |
| Expected parse-time syntax error | 17 |
| Unsupported control flow | 2 |

The 17 negative tests expect rejection before any code runs. The 119
deoptimizations need more detailed diagnostics to identify the cause.

## WebCrypto on `crypto.subtle`

Covered by `ae-js-vm` tests that call the real `ae-storage` primitives, or
that round-trip bytes the primitive produced:

- `digest` for SHA-1, SHA-256, SHA-384, and SHA-512
- `crypto.getRandomValues` and `crypto.randomUUID` (RFC 4122 version 4)
- HMAC `importKey`, `generateKey`, `sign`, and `verify` with SHA-256/384/512
- Symmetric JWK import and export for HMAC and AES-GCM, AES-CBC, AES-CTR,
  and AES-KW. Validation includes the key type, algorithm, key operations,
  use, extractability, and canonical base64url. Export and wrapping consult
  private key permissions even if a script redefines visible properties.
  Import copies key data before algorithm normalization can invoke getters.
  HKDF and PBKDF2 reject non-byte-aligned HMAC derivations.
- AES-GCM `importKey`, `encrypt`, and `decrypt` (raw 128/192/256, NIST vector)
- AES-CBC `importKey`, `encrypt`, and `decrypt` (raw 128/192/256, NIST SP
  800-38A F.2.1)
- AES-CTR `importKey`, `encrypt`, and `decrypt` (16-byte counter, `length`
  1 through 128, NIST SP 800-38A F.5.1 partial-width vector)
- `generateKey` for AES-GCM, AES-CBC, and AES-CTR (128, 192, or 256 bits)
- `exportKey('raw')` for extractable HMAC, AES, HKDF, and PBKDF2 keys.
  RSA-OAEP public keys export `spki` and
  private keys export `pkcs8`. A non-extractable key rejects with
  `InvalidAccessError`. Unsupported formats produce `NotSupportedError` or
  `InvalidAccessError`, and any other format string is a `TypeError`.
- AES-KW `importKey`, `wrapKey`, and `unwrapKey`. Wrapping uses RFC 3394.
  The key being wrapped must be extractable. Integrity failure on unwrap is
  `OperationError`. `generateKey` also accepts AES-KW at 128, 192, or 256
  bits with `wrapKey` and `unwrapKey`.
- HKDF and PBKDF2 `importKey` and `deriveBits` for SHA-256, SHA-384, and
  SHA-512. The HKDF test is RFC 5869 A.1. The PBKDF2 test is one iteration
  of SHA-256 with password `password` and salt `salt`. `length` must be a
  multiple of 8. SHA-1 derivation is `NotSupportedError`.
- `deriveKey` for HKDF, PBKDF2, and X25519. The derived key is HMAC
  (SHA-256/384/512) or AES-GCM, AES-CBC, AES-CTR, or AES-KW. The base key
  must include `deriveKey`. The HKDF test signs with the first 32 bytes of
  the RFC 5869 A.1 output. The PBKDF2 test encrypts with AES-CBC using the
  first 16 bytes of the one-iteration vector.
- [Curve key formats](../crates/ae-js-vm/src/exec/subtle_crypto/curves.rs)
  for Ed25519, X25519 and ECDSA P-256. All three support `generateKey`,
  public import/export as raw or SPKI, private import/export as PKCS#8,
  and [JWK](../crates/ae-js-vm/src/exec/subtle_crypto/jwk/curve.rs) for
  either key type. A private JWK must match its public coordinates.
  Generating a key pair requires a permitted private-key usage.
- **Migrating Ed25519 and X25519 keys**. The `raw` format is now
  public-only. If you previously imported or exported a raw private
  seed, use `pkcs8` or a private `jwk` for both operations. Private
  exports require an extractable key. The [RFC 8410 tests](../crates/ae-js-vm/src/exec/subtle_crypto/curves/tests.rs)
  include complete DER examples. PKCS#8 uses RFC 5208 version 0.
- **Importing ECDSA P-256 keys**. PKCS#8 and SPKI imports now require
  canonical DER with the correct algorithm and named-curve identifiers.
  Mismatched identifiers and trailing bytes cause the import to fail.
- Ed25519 signing and verification cover the RFC 8032 empty-message
  vector. The Rust dependency `ed25519-compact` validates public points.
  AWS-LC performs the signing and signature verification.
- X25519 `deriveBits` validates the shared secret before returning a
  prefix from 0 through 256 bits. A partial last byte contains the
  leading requested bits followed by zeros. A null or omitted length
  returns the full 32 bytes. The [prefix tests](../crates/ae-js-vm/src/exec/subtle_crypto/curves/tests.rs)
  cover 230, 237 and 245 bits, oversize requests, and an all-zero
  peer with a zero-bit request. The [key derivation tests](../crates/ae-js-vm/src/exec/subtle_crypto/jwk/curve/tests.rs)
  check AES-GCM and HMAC-SHA256 output, length limits and permissions. An all-zero shared secret rejects with `OperationError`.
- ECDSA P-256 signing and verification use fixed-width signatures.
  The only hash is SHA-256. Verification of the RFC 6979 Appendix A.2.5
  signature over `sample` is byte-exact. `sign` draws a fresh nonce, so
  the test signs and then verifies. Other named curves and hashes are
  `NotSupportedError`.
- RSA-OAEP SHA-256 `importKey`, `encrypt`, and `decrypt`. A public key is
  SPKI. A private key is PKCS#8. The decrypt test is Wycheproof
  `rsa_oaep_2048_sha256_mgf1sha256` tcId 1, an empty message. tcId 12 is
  invalid padding and rejects with `OperationError`. Encryption is not
  deterministic; the test encrypts and then decrypts. `wrapKey` is
  `NotSupportedError`.

The remaining gaps include RSASSA-PKCS1, RSA key generation, RSA JWK,
and JWK wrapping and unwrapping.

## JavaScript heap and native callbacks

The shells, Rust embedder and DevTools use the VM defaults. Each realm
reserves 32 GiB of virtual address space, commits pages on demand and
uses 8 MiB per nursery semi-space. `Embed::with_gc_config` and
`Session::with_gc_config` accept explicit per-session sizes. The
`heap_stats()` snapshots report committed bytes separately from the
reservation and include completed minor and major collection counts.

The [embedder test](../crates/ae-embed/src/lib.rs) runs the following
case on the default heap and on the previous 2 MiB heap with 32 KiB
semi-spaces. Both return 512. The small heap collects during evaluation.
The next evaluation verifies every string in the retained result.

```js
Array.from({ length: 512 }, () => "".padStart(2, "0")).length
```

[`Array.from`](../crates/ae-js-vm/src/exec/exec_eval/exec_ops/array_from.rs)
and [`Array.prototype.map`](../crates/ae-js-vm/src/exec/exec_eval/exec_ops/array_map.rs)
poll for collection between iterations. They keep live objects rooted
across callbacks, accessors, proxy traps and constructors, then reload
the moved handles. Tests exercise nested calls, species constructors,
iterator cleanup and throwing callbacks. Other native methods still
need independent stress coverage.

## Offline and network rendering

The [offline resource loader](../crates/ae-runtime/src/dom/stylesheets.rs)
resolves relative URLs from the document directory. A document under
an explicit server root can reference sibling directories inside it.
Without a matching server root, relative assets stay under the document
directory. The loader checks the resolved filesystem path before reading.
A leading slash uses the configured server root.

`ae-shell-headless render <http-or-https-url> <out.png>` fetches the main
resource through `HttpClient`. Redirects are followed. The status must be
200–299 and the content type must be HTML. The body is decoded with
`ae-encoding` (BOM, transport charset, then the HTML prescan). Subresource
URLs resolve against that final URL.

Classic scripts run once before `load`. The renderer resolves stylesheets,
images, and `@font-face` files before `load` and again after the animation
frames, reusing cached resources. A bad scheme, a
non-success status, a rejected content type, or a transport error is stored
on the page. The missing bytes are not replaced with a blank image, an empty
sheet, or another font. Filesystem renders are unchanged.

[The network test](../crates/ae-shell-headless/tests/network_page.rs) serves
a local page with external CSS, a script, an image, and a webfont. Two `render_url` runs and the CLI PNG match
[the network golden](../crates/ae-shell-headless/tests/golden/network-page.png).
An earlier run rendered `https://example.com/` to a non-empty PNG. A non-HTTP URL, a non-HTML type, and a 404 document
fail the render. This does not accept a roadmap node.

## CSSOM and hit testing

[CSSOM View reads](../crates/ae-runtime/src/dom/hit_test.rs) use the
headless renderer's viewport, linked sheets, fonts and intrinsic image
sizes. The standalone runtime defaults to 1024×768. Computed `display`
is live and can be read without laying out the document. Geometry reads
rebuild layout from the current tree. [Tests](../crates/ae-runtime/tests/hit_test.rs)
check padding-edge offsets, style changes and closed shadow boundaries.
[`getClientRects()` tests](../crates/ae-runtime/tests/client_rects.rs)
cover indexing, iteration, snapshot lifetime and anonymous boxes.
`elementFromPoint` skips `pointer-events: none` and retargets shadow hits.
Ordinary inline elements and table row groups still return empty rectangle
lists. Scroll offsets, transforms and fragmentation also need coverage.

`goal/batch-hittest` (`415c55ef00`) is the older branch those methods were
taken from. Do not merge that commit again.

## Other landed slices

These changes are in the local checkout. Node acceptance remains separate.

- Positioned boxes paint in DOM tree order. `z-index` other than `auto` is
  not reordered. Floats are not reordered.
- Inline boxes paint their own `background-color`. Selected text uses
  `Highlight` and `HighlightText`.
- [Animation and list-image tests](../crates/ae-shell-headless/tests/list_image.rs)
  cover two-keyframe `element.animate` effects, including `backgroundColor`
  and discrete `listStyleImage`. The latter supports sequence and property-indexed
  keyframes, pause, explicit seeks, cancellation, fill, linear easing and
  computed-style reads. Outside markers support horizontal text, discs,
  squares, color-only `image()` and single-stop linear gradients. Timeline
  playback, stacked effects, URL markers, inside placement and vertical
  writing modes remain open.
- Canvas 2D `getContext("2d")` and `fillRect`, including a canvas reached by
  its id on `window`.
- Element ids are copied onto `window` before classic scripts.
- Classic scripts run, then `load`, before the first paint.
- Decorator `addInitializer` order is covered by
  `decorator_add_initializer_timing`.
- `Object.groupBy` uses `ToPropertyKey` and closes the iterator when the key
  conversion is abrupt.
- `Iterator.zip` longest-mode padding stays reachable across a minor GC.
  `test/built-ins/Iterator` tier 0 was 684/684 on `4d6e60eed0`. The full
  52,341-file Test262 corpus has not been re-run on this commit. Tier 2
  still deoptimizes most calls (`call at pc N is not inlinable`). Tier 3 is
  not a substitute for tier 0.

## Leave alone

- `goal/batch-color` (`95fb736c20`) resolves color in a way that disagrees
  with the WPT literals.
- `goal/batch-transition` is not on `main`.
- Do not lower reftest thresholds or widen `wpt-exclusions.toml` to make a
  suite green.
- Do not mark N20 or N21 accepted from a green `cargo xtask verify`.
