# Current integration status

This file is the status of local `aux-engine` `main`. Read it before the
roadmap, [HANDOFF-WAVE1.md](HANDOFF-WAVE1.md),
`baseline-data/continuation-state.md`, or `README-HANDOFF.md`. Those files
keep older measurements. When they disagree with this file, this file is
later.

## Where the code is

| Checkout | Branch | Behavior HEAD | Remote |
| --- | --- | --- | --- |
| `aux-engine/` | `main` | `7f92181425`, plus this status note | `origin/main` |
| transfer snapshot | `transfer-snapshot` | copies `aux-engine` | `origin/transfer-snapshot` |

The nested `aux-engine` repo is the source of truth. The parent
`transfer-snapshot` commit copies that tree so the workspace root matches.
Commit as `robzilla1738 <135086771+robzilla1738@users.noreply.github.com>`.
Both branches are published at `github.com/robzilla1738/aux-engine`. Do not
push unless asked. Do not commit `goal-worktrees/`, `worktrees/`, or
`*.bundle`.

`cargo xtask verify` exited 0 on `7f92181425` (2026-12-11, Darwin arm64,
Rust 1.99.0). The log ends with `All Aux Engine verification gates passed.`
The same gate also passed on `d918d4b967`, `455c293c29`, `819bf2e46d`,
`ffceabc403`, `8bb6f19df6`, and `6a43654316`.

## Node states

Only **N00** is `accepted`. **N01** is `active`. **N02–N20** are `verified`
checkpoints, not accepted. **N21** is `planned` and waits on N20.

N20 is Verus models (GC 4 verified, URL 8 verified). Those models are not
proofs extracted from `ae-gc` or `ae-url`. Kani, Lean, Miri, CHERI, SMT,
PGO, BOLT, an energy run, a pinned perf lab, a Linux daily-driver, a 72-hour
fuzz run, and an external red team have not been run. Do not start N21
certification. Do not treat a certification matrix dated 2026-12-09 or
earlier as evidence for this commit.

## Measured rendering

Reftests use `target/debug/wpt_reftest_runner` at 800×600 with a zero channel
threshold and a zero pixel budget. The runner exits 0 even when pixels
differ. Read the summary line.

| Suite | Result | Measured |
| --- | --- | --- |
| `css/css-color` | 267 pass, 0 fail, 0 error, of 267 | `6a43654316` |
| `css/css-nesting` | 12 pass, 0 fail, 5 error, of 17 | `6a43654316` |

Commits after `6a43654316` do not change the CSS parser, cascade, or paint
of those two suites. The five nesting errors are `host-nesting-001.html`
through `host-nesting-005.html`: layout refuses `shadow-root`.
`nesting-basic.html` and `has-nesting.html` pass. A string `content` on
`::before` and `::after`, including `""`, generates a child box, and paint
uses that pseudo's style. Nesting substitution that places `:has()` inside
`:has()` drops the rule.

`evidence/wpt-reftest-css-color.json` and the 174/267 table in
`evidence/render/RESULTS.md` are the older committed receipt. They are not
the live result. Notes that say css-color is 258/267 are also older.

## WebCrypto on `crypto.subtle`

Covered by `ae-js-vm` tests that call the real `ae-storage` primitives, or
that round-trip bytes the primitive produced:

- `digest` for SHA-1, SHA-256, SHA-384, and SHA-512
- `crypto.getRandomValues` and `crypto.randomUUID` (RFC 4122 version 4)
- HMAC `importKey`, `sign`, and `verify` (raw key, SHA-256/384/512)
- AES-GCM `importKey`, `encrypt`, and `decrypt` (raw 128/192/256, NIST vector)
- AES-CBC `importKey`, `encrypt`, and `decrypt` (raw 128/192/256, NIST SP
  800-38A F.2.1)
- AES-CTR `importKey`, `encrypt`, and `decrypt` (16-byte counter, `length`
  1 through 128, NIST SP 800-38A F.5.1 partial-width vector)
- `generateKey` for AES-GCM, AES-CBC, and AES-CTR (128, 192, or 256 bits)
- `exportKey('raw')` for extractable HMAC, AES, HKDF, PBKDF2, Ed25519, and
  X25519 keys. ECDSA public keys also export `raw` and `spki`; ECDSA
  private keys export `pkcs8`. RSA-OAEP public keys export `spki` and
  private keys export `pkcs8`. A non-extractable key rejects with
  `InvalidAccessError`. `jwk` rejects with `NotSupportedError`. A format
  the algorithm does not define is `NotSupportedError` or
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
- Ed25519 `importKey('raw')`, `sign`, and `verify`. A 32-byte seed with
  `sign` is the private key. A 32-byte public key with `verify` is the
  public key. The empty-message test is RFC 8032. A bad signature resolves
  to `false`.
- X25519 `importKey('raw')`, `generateKey`, and `deriveBits`. A 32-byte key
  with `deriveBits` or `deriveKey` is private. Empty usages are the public
  key. `deriveBits` of 256 bits, or a null length, is the RFC 7748 shared
  secret. An all-zero public key is `OperationError`. `generateKey` returns
  `{ publicKey, privateKey }`.
- ECDSA P-256 `importKey`, `generateKey`, `sign`, and `verify`. A public key
  is a raw 65-byte uncompressed point or SPKI. A private key is PKCS#8.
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

Not on the JS surface: RSASSA-PKCS1, RSA `generateKey`, X25519 `pkcs8` and
`spki`, and JWK for every algorithm. A 2026-12-02 roadmap sentence that
says there is no WebCrypto JS surface describes that date, not this commit.

## Network render

`ae-shell-headless render <http-or-https-url> <out.png>` fetches the main
resource through `HttpClient`. Redirects are followed. The status must be
200–299 and the content type must be HTML. The body is decoded with
`ae-encoding` (BOM, transport charset, then the HTML prescan). Subresource
URLs resolve against that final URL.

Stylesheets, classic scripts, images, and `@font-face` files are fetched
before `load`, and again after the animation-frame pump. A bad scheme, a
non-success status, a rejected content type, or a transport error is stored
on the page. The missing bytes are not replaced with a blank image, an empty
sheet, or another font. Filesystem renders are unchanged.

`tests/network_page.rs` serves a local page with external CSS, a script, an
image, and a webfont. Two `render_url` runs and the CLI PNG match
`tests/golden/network-page.png`. `https://example.com/` produced a non-empty
PNG on this machine. A non-HTTP URL, a non-HTML type, and a 404 document
fail the render. This does not accept a roadmap node.

## Hit testing

`Document.elementFromPoint` and `Element.getBoundingClientRect` are on
`main` (`8bb6f19df6`). They use the laid-out border box. The topmost box
wins. A point outside the 1024×768 viewport is `null`.
`pointer-events: none` is not a hit. There is no scroll offset in this
tier. The classic-script test expects `(30, 30)` to hit the later absolute
box and the first box to be `40×40` at the origin.

`goal/batch-hittest` (`415c55ef00`) is the older branch those methods were
taken from. Do not merge that commit again.

## Other landed slices

These are on `main`. They do not accept a roadmap node:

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
