# Current integration status

This file is the status of local `main`. Older notes in
[ROADMAP-EXECUTION-GRAPH.md](ROADMAP-EXECUTION-GRAPH.md),
[HANDOFF-WAVE1.md](HANDOFF-WAVE1.md), and `evidence/render/RESULTS.md` keep
their original dates. When they disagree with this file, this file is the
later measurement.

Local `main` is ahead of `origin/main` and has not been pushed. Commit as
`robzilla1738 <135086771+robzilla1738@users.noreply.github.com>`. Do not push
unless asked.

## Verification

`cargo xtask verify` exited 0 on `6a43654316` (2026-12-11, Darwin arm64,
Rust 1.99.0). The log ends with `All Aux Engine verification gates passed.`

## Node states

Only **N00** is `accepted`. **N01** is `active`. **N02–N20** are `verified`
checkpoints, not accepted. **N21** is `planned` and waits on N20.

N20 is Verus models (GC 4 verified, URL 8 verified). Those models are not
proofs extracted from `ae-gc` or `ae-url`. Kani, Lean, Miri, CHERI, SMT,
PGO, BOLT, an energy run, a pinned perf lab, a Linux daily-driver, a 72-hour
fuzz run, and an external red team have not been run. Do not start N21
certification, and do not treat an old certification matrix in the roadmap
as evidence for this commit.

## Measured on this tree

Reftests use `target/debug/wpt_reftest_runner` at 800×600 with a zero channel
threshold and a zero pixel budget. The runner exits 0 even when pixels
differ; the summary line is the result.

| Suite | Result | Commit measured |
| --- | --- | --- |
| `css/css-color` | 267 pass, 0 fail, 0 error, of 267 | `6a43654316` |
| `css/css-nesting` | 12 pass, 0 fail, 5 error, of 17 | `6a43654316` |

The five nesting errors are `host-nesting-001.html` through
`host-nesting-005.html`: layout refuses `shadow-root`. `nesting-basic.html`
and `has-nesting.html` pass. A string `content` on `::before` and `::after`,
including `""`, generates a child box, and paint uses that pseudo's style.
Nesting substitution that places `:has()` inside `:has()` drops the rule.

The committed receipt `evidence/wpt-reftest-css-color.json` is an older
174/267 baseline. It is not the live result.

## WebCrypto on `crypto.subtle`

Landed and covered by `ae-js-vm` tests that call `ae-storage`:

- `digest` for SHA-1, SHA-256, SHA-384, and SHA-512
- `crypto.getRandomValues` and `crypto.randomUUID` (RFC 4122 version 4)
- HMAC `importKey`, `sign`, and `verify` (raw key, SHA-256/384/512)
- AES-GCM `importKey`, `encrypt`, and `decrypt` (raw 128/192/256, NIST vector)
- AES-CBC `importKey`, `encrypt`, and `decrypt` (raw 128/192/256, NIST SP
  800-38A F.2.1)
- AES-CTR `importKey`, `encrypt`, and `decrypt` (16-byte counter, `length`
  1 through 128, NIST SP 800-38A F.5.1 partial-width vector)
- `generateKey` for AES-GCM, AES-CBC, and AES-CTR (128, 192, or 256 bits)
- `exportKey('raw')` for extractable HMAC and AES secret keys. A
  non-extractable key rejects with `InvalidAccessError`. `pkcs8`, `spki`,
  and `jwk` reject with `NotSupportedError`.

Not on the JS surface: AES-KW, `wrapKey`, `unwrapKey`, HKDF,
PBKDF2, Ed25519, X25519, RSA, and ECDSA. The matching primitives for several
of those already exist in `ae-storage`.

`Document.elementFromPoint` and `Element.getBoundingClientRect` use the
laid-out border box. The topmost box wins. A point outside the 1024×768
viewport is `null`. `pointer-events: none` is not a hit. There is no scroll
offset in this tier.

## Other landed slices

These are on `main` and are not a reason to mark a roadmap node accepted:

- Positioned boxes paint in DOM tree order. `z-index` other than `auto` is
  not reordered. Floats are not reordered.
- Inline boxes paint their own `background-color`. Selected text uses
  `Highlight` and `HighlightText`.
- `element.animate` covers `backgroundColor` with `pause()` and `currentTime`.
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
  52,341-file Test262 corpus has not been re-run on this commit. Tier 2 still
  deoptimizes most calls (`call at pc N is not inlinable`). Tier 3 is not a
  substitute for tier 0.

## Do not merge

`goal/batch-color` (`95fb736c20`) switches color resolution in a way that
disagrees with the WPT literals. Leave it. `goal/batch-transition` and
`goal/batch-hittest` are not on `main`.
