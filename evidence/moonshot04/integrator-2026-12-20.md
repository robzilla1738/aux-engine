# Moonshot 04 integrator — baseline remediation and Linux VM gate (2026-12-20)

Integrator: DeepSeek V4.1 Flash 1214 main session. Baseline
`c9ea729c5095e3a9e58a805a8b34b57212eaaa94`. Full per-lane evidence lives in
`evidence/moonshot04/{idl,css,net,host,a11y}-2026-12-20.md` and their receipt
subdirectories.

## Baseline verify finding

Baseline `cargo xtask verify` on macOS arm64:
`/tmp/aux-verify-baseline.log` (sha256
`5114eeb17a97339e25c00d7de3d594913edc0aac7e32b064b65c40e4eac7b536`).
`cargo build --workspace --all-targets` completed (49m19s under host load),
then workspace Clippy failed on the resumed-wave `ae-runtime` helper:

```
error: this function has too many arguments (8/7)
  --> crates/ae-runtime/src/dom/hit_test.rs:1075:1
```

It exited 101 before running workspace tests. Baseline tests were therefore
not green; this wave fixes the root causes rather than leaving tests red.

## Integrator fixes (pre-existing resumed-wave regressions / portability)

1. **Hit-test walk argument grouping** (`crates/ae-runtime/src/dom/hit_test.rs`):
   grouped the immutable point/styles viewport inputs into `HitWalk` so `visit`
   has four parameters. Existing hit-test unit/integration suites guard the
   behavior; workspace Clippy is clean.
2. **Linux `ae-appkit` test build** (`crates/ae-appkit/src/platform.rs`):
   the native `SurfaceKey` alias existed only in the macOS module while a
   platform-independent unit test imported it. Added the cfg-gated non-macOS
   alias and gated the parent `SurfaceView` import to macOS/tests, removing
   the Linux unused-import warning. Verified on Linux x86-64:
   `cargo check -p ae-appkit --all-targets --offline` finishes clean.
3. **Runtime selection source-of-truth sync** (`crates/ae-runtime/src/dom.rs`):
   the resumed wave moved the JS `Selection` onto a live range
   (`selection_live`) but left `select_all_children`, `collapse_selection`,
   `delete_selection_contents` and `selection_string` on the legacy
   `Document::selection` range, while `release_selection` invalidated the
   range object on `removeAllRanges` (Selection API §5 only disassociates the
   selection). Fixed:
   - selection operations now mutate the live range via
     `range_select_node_contents` / `range_collapse` /
     `range_delete_contents`, and read strings from the live range;
   - the primary document's legacy `Selection` snapshot stays mirrored while
     points live in that document (shell and host tests read it);
   - clearing/replacing a selection detaches it without releasing the `Range`
     registry entry, so a saved `getRangeAt(0)` object survives
     `removeAllRanges()` and can be re-added with `addRange`.
4. **`MessageEvent.data` delivery** (`crates/ae-js-vm/src/exec/{messaging,web_platform}.rs`):
   switching `MessagePort`/`window.postMessage` delivery to the Web IDL
   `MessageEvent` prototype made `vm.set_str(event, "data", ...)` assign
   through the prototype's getter-only Web IDL accessor, throwing
   `TypeError: Cannot assign to property` inside the task and dropping the
   message. Delivery now writes the existing hidden detail slot with
   `dom_event_set_detail` (WHATWG HTML §7.3.2), matching the constructor.
5. **Linux shared-memory and `SCM_RIGHTS` ABI** (`crates/ae-ipc/src/shm.rs`):
   the module hard-coded Darwin `msghdr` field widths, `O_*`/`SOL_SOCKET`
   values and `cmsghdr` layout. On Linux x86-64, `msg_iovlen`/`msg_controllen`
   are `size_t` (shifting later fields), `O_CREAT`/`O_EXCL` differ, and
   `cmsghdr` is 16-byte header + aligned 24-byte space. That made every
   `recvmsg` fail `EMSGSIZE` and `shm_open` fail `ENOENT`. Added
   platform-exact `MsgHdr` field types, `cmsghdr` offsets/space, socket/shm
   flag constants, and recv cmsg length/level/type validation. The
   non-Linux `msg_controllen` conversion uses `usize::try_from` because
   `usize::from(u32)` does not exist (Linux-only checks missed it; the macOS
   build caught it). New test
   `ae-ipc::tests::passes_a_descriptor_with_a_frame` exercises the full
   SCM_RIGHTS round trip on both platforms; existing shm publish/reject tests
   and the five socket framing tests pass on Linux x86-64 (6/6) and macOS.
6. **Concurrent SATB pause regression** (`crates/ae-gc/src/trusted_space.rs`):
   the workspace test `concurrent_satb_p99_stw_pause_is_below_half_millisecond`
   measured 515.67µs p99 on Linux (threshold 500µs untouched). Profiling split
   Initial Mark vs Final Remark showed 106µs median / 572µs max in
   `begin_major_collection`, caused by clearing and rebuilding the 64-shard
   concurrent cell directory for every live cell inside the STW pause.
   Directory entries now persist across SATB cycles with an `in_directory`
   flag on the dense live list; activation publishes only cells not already
   mapped, while removals and relocations retire/move published mappings even
   while inactive. No threshold or budget changed. Measured on the same VM:
   Initial Mark p50 10.59µs / p99 183.25µs (was 106.7µs / 572.4µs), Final
   Remark p50 16.58µs / p99 32.2µs, heap STW p99 **31.8µs** (was 525µs);
   `satb_latency` passed 5/5 runs.
7. **Leftover scratch probes** (`crates/ae-jit/tests/tmp_probe.rs`,
   `tmp_probe2.rs`): removed two tracked diagnostic probes that asserted
   nothing; `tmp_probe2` hardcoded `.corpora/test262` and failed the
   workspace gate on a fresh Linux checkout provisioned only with
   `--workspace-tests`. They were not conformance tests (test count removes
   two no-assertion prints; no gate or denominator changed).
8. **Renderer child synchronous network fetch during script layout queries**
   (`crates/ae-renderer/src/page.rs`): the child's `LiveView` was built with
   `RenderOptions.document_url = Some(url)` for HTTP(S) documents, which made
   `layout_live_document` open a `NetLoader`. A synchronous
   `getBoundingClientRect()` / `focusables()` call on a page with a pending
   slow image therefore blocked the child on real network I/O (380 ms in the
   progressive shell test on Linux, where loopback was reachable; macOS
   Seatbelt masked it by failing fast). This contradicts the renderer's
   no-network-loader isolation contract and made child timing host-dependent.
   Removed the `NetLoader` path for the child while keeping the realm/document
   base URL intact. New unit test
   `ae_renderer::page::tests::http_document_layout_never_opens_network_connections`
   opens an HTTP document with an external image and asserts layout/
   `focusables()` opens zero TCP connections; `cargo test -p ae-shell
   --test progressive_shell` now passes 9/9 on Linux in ~1.0 s.
9. **Tier 0 `ae-audio` crate root** (`crates/ae-audio/src/lib.rs`): the
   resumed-wave rewrite dropped `#![forbid(unsafe_code)]`, which the full
   verify unsafe-ledger stage caught (all prior stages through workspace tests
   had passed). Restored the attribute at the crate root; `cargo xtask ledger`
   passes with 0 violations and no ledger budget changed (Tier 0 0/0).
10. **WPT prelude JS lint** (`crates/ae-testing/src/wpt_dom_prelude.js`,
    `oxlint.config.ts`): the baseline full verify stopped at Clippy before
    reaching Oxlint, which had 11 latent errors in the resumed-wave prelude:
    `EventWatcher`'s parameter and two loop variables shadowed outer
    declarations, six `catch (error)` bindings were unused, and the protocol
    property names `__wptFrame`/`__wptNavigated` tripped
    `no-underscore-dangle`. Renamed the shadowed bindings, dropped the unused
    catch bindings (same control flow), and added the two protocol names to
    the existing cross-engine `no-underscore-dangle` allow list (`__wptFrame`
    is asserted by the Rust frame test). `pnpm lint` now exits 0;
    `pnpm check:wpt-exclusions` and `python3 bindings/check.py` pass.
11. **Golden pages for intentional glyph snapping**
    (`crates/ae-shell-headless/tests/golden/{block,inline,flex-grid}.png`):
    the CSS lane's per-glyph horizontal pixel snapping changes anti-aliased
    text ink only; regenerated with the guarded `regenerate_goldens` test and
    verified only glyph regions changed (pixel diff bboxes in
    `evidence/moonshot04/css-2026-12-20.md`), with `golden_pages` 6 pass / 1
    ignored, deterministic and CLI-parity checks green on Linux x86-64.

Regression guards: existing `ae-runtime/tests/dom_bridge.rs` selection and
MessageChannel/window.postMessage tests (previously 7 failed) now pass
**61/61**; the Linux appkit test compiles; hit tests pass.

## Integrated lane summaries (cherry-picked with `-n`)

- **IDL (`m04/idl`)**: `da7a11b24`, `c58eef7a8`.
  `evidence/moonshot04/idl-2026-12-20.md`: 14-file idlharness selection
  **1,895/221/39** of 2,155 (stale baseline receipt 1,496/620/39);
  `html/dom/idlharness` **1,501/1,386/1** of 2,888 (stale 1,102/1,785/1);
  URL 77/0, uievents 146/0, geometry 158/0/39, selection-api 65/14.
  `ae-js-vm` 500 lib, `ae-runtime` 137 lib, `ae-dom` 180 lib; integrator
  selection/message fixes take `dom_bridge` from 54/7 to **61/61**.
- **CSS shapes (`m04/css`)**: `edacdaa19`, `da2d713f3`.
  `evidence/moonshot04/css-2026-12-20.md`: WPT `css-shapes` **30/245 →
  145/245 → 164/245** (+134 net; zero regressions among all 30
  baseline-passing pairs). Added real `path()`/`shape()` parsing and polygon
  flattening, `half-border-box`, atomic-inline `clear` line clearance, and
  per-glyph horizontal pixel snapping. New parser tests in `ae-css` and
  geometry tests in `ae-layout/tests/geometry.rs`. Remaining: 43 shape-image
  cases (+3 upstream `reftest-wait` errors), 33 vertical/sideways
  writing-mode paint/layout cases, 5 spec-example/retry cases; 78 fails + 3
  errors of 245 recorded honestly.
- **Host (`m04/host`)**: `28a334836`, `7ea179919`, `afaec8a12`, `d5d65d320`.
  Protocol v4 accessibility IPC, child-authoritative accessibility/focus
  answers with a real-renderer proof, renderer-death request settlement, and
  shadow call sites in `interactive/mod.rs` **40 → 32**. New tests
  `a11y_child_authority` and `renderer_loss_pending` pass.
- **A11y (`m04/a11y`)**: `fcf67bd0f`, `fdbdb49ee`, `568780592`.
  `evidence/moonshot04/a11y-2026-12-20.md`: static WPT a11y runnable
  assertions **1,088/1,088 → 1,188/1,188** (+100), 7 skipped / 18 unsupported
  documented; style/shadow projection and AccName/display/visibility/
  generated-content rules plus `style_projection` tests.
- **Networking (`m04/net`)**: `fb0b8a48f`, `45d53f26d`, `e25b9f747`,
  `37c4ca72a`, `867c53dc6`, `914adc7fc`.
  `evidence/moonshot04/net-2026-12-20.md`: `ae-net` lib **179 → 206** tests;
  fresh URL 4,338/4,338, URLSearchParams 78/78, Encoding 3,889/3,889, Fetch
  64/64 receipts. RFC 9111/5861 cache validation/stale extensions, CSP/CORS/
  HSTS/secure-context fixes, RFC 6265bis cookies/CHIPS, H2 framing/H3 SETTINGS.

## Linux x86-64 large VM (Boat)

Created a Boat large sandbox for the Linux gate:
`bx_uuv9a5qv` (`large`, Ubuntu 24.04, 8 vCPU, 15 GiB RAM, x86-64), toolchain
`rustc 1.99.0 (b940084d7 2026-09-28)`, cargo-deny 0.21.0, Node 26.15.1,
pnpm 11.28.12, pinned corpora provisioned (`provision-corpora --workspace-tests`
exit 0, 1.2 GiB `.corpora`). The host Mac's Directory Services/resolver was
unavailable; Boat API access and sandbox SSH used the local resolver proxy
and a paramiko ssh shim for the CLI, with host-key blob verification against
the CLI-provided known_hosts file.

Final integrated `cargo xtask verify` results for the final candidate:

- **Linux x86-64 (`bx_uuv9a5qv`, Ubuntu 24.04, 8 vCPU, 15 GiB, rustc/cargo
  1.99.0, Node 26.15.1 via nvm, cargo-deny 0.21.0, pnpm 11.28.12):** **EXIT 0**
  on 2026-12-21 05:29 UTC. Every stage passed: provision-corpora `--verify-only`,
  `cargo fmt --check`, `cargo build --workspace --all-targets`, workspace
  Clippy `-D warnings`, `cargo test --workspace`, specgen emit+check, four
  corpus smokes, three parse audits, oracle pixel smoke, fuzz compile,
  `cargo-deny`, unsafe ledger (0 violations, all budgets unchanged), `pnpm
  lint` (0 warnings / 0 errors on 56 files), `pnpm check:wpt-exclusions`, and
  `python3 bindings/check.py`. Workspace tests: **4,902 passed, 0 failed, 13
  ignored** across 188 test binaries and 53 doc-test groups (241 result
  groups). Log stored as
  `evidence/moonshot04/verify-linux-x86_64-2026-12-20.log` (405,787 bytes,
  6,508 lines, sha256
  `da3f270ec499b50b0639d639b323eb2aec1438953dc04568b076dd814cebbcbc`).
  The run reached the end of every gate; earlier candidate runs exposed and
  fixed the `ae-audio` Tier 0 attribute, golden-page text changes, and the
  11 WPT-prelude Oxlint errors recorded above.
- **Linux x86-64 fresh reftest ratchets on the integrated candidate** (VM
  `target/debug/wpt_reftest_runner`, with the five declared local corpus
  patches from `corpus-local-patches.toml` applied):
  `css-color` **320/321** (0 fail, 1 upstream skip; 319 exact),
  `css-display` **226/226** (226 exact), `css-nesting` **17/17** (17 exact),
  `css-shadow` **114/114** (114 exact), aggregate **677/678 pass, 676
  pixel-identical, 0 fail, 1 skip**; `css-shapes` **164/245 pass, 78 fail, 3
  error, 0 skip** (baseline 30/245, +134 net). Receipts are the updated
  `evidence/moonshot04/ratchet-css-*.json` and `css-shapes-after.json`.
- **macOS arm64 local `cargo xtask verify`:** **FAILED (exit 101) at
  `cargo test --workspace` in this host environment, not at a code/compile
  gate.** `cargo build --workspace --all-targets` finished in 13m48s and
  workspace Clippy `-D warnings` completed; `ae-compositor` unit test
  `present::tests::metal_offscreen_frame_matches_the_gpu_hal_triangle` then
  failed with `GPU pipeline creation failed: Metal shader library compilation
  failed: Unable to reach MTLCompilerService … Latest invalidation reason:
  Connection init failed at lookup with error 141 - Reentrancy avoided`
  (after 92–123 s). The same host cannot reach its user launchd domain:
  `launchctl print gui/501` / `user/501` return `141: Reentrancy avoided`,
  `dscl . -read /Users/501` fails with `eServerError`, and `id -un` returns
  `501`; the CSS lane's `ae-paint` GPU test hit the same pre-existing host
  MTLCompilerService failure. The rest of the workspace test run and later
  verify stages were therefore not completed by `cargo xtask verify` locally;
  `pnpm lint` (0 warnings / 0 errors), `pnpm check:wpt-exclusions`, bindings
  parity, and provision-corpora `--verify-only` were run individually on the
  same local tree and pass. Full `cargo xtask verify` is **not claimed green
  on macOS arm64** for this environment; Linux x86-64 full verify is green.
  Local failure log:
  `evidence/moonshot04/verify-macos-arm64-host-blocked-2026-12-20.log`
  (31,451 bytes, sha256
  `8072c72459324c5e8bbf8caed2c349cf624377b16c8d8e29f3615ce3d04474e2`).
- **macOS arm64 targeted platform tests:** `cargo test -p ae-ipc -p
  ae-renderer --offline` passed **7/7 + 3/3** (`ae-ipc` includes Linux/Darwin
  SCM_RIGHTS descriptor round-trip; `ae-renderer` includes the new no-network
  layout guard); log
  `evidence/moonshot04/mac-targeted-ipc-renderer-tests-2026-12-20.log`.
- **Linux arm64:** unmeasured — no arm64 machine/VM available; the CI workflow
  defines the gate but it was not run here.
