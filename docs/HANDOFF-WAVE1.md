# Aux Engine Wave 1 Handoff — 2026-11-30

Historical. The repository has moved far past this note. Read [STATUS.md](STATUS.md) for local `main`. Section 2 below described 2026-11-30 and is not the current tree.

This is the operational handoff for the next model/integrator. Read it before touching any lane. It reflects the repository state after multiple implementation/remediation rounds and adversarial audits.

## 1. Binding context

Read these first, in order:

1. [`STATUS.md`](STATUS.md) — what local `main` does today. It wins over every later section of this file.
2. [`SPEC.md`](../SPEC.md) — locked architecture/specification contract.
3. [`docs/ROADMAP-EXECUTION-GRAPH.md`](ROADMAP-EXECUTION-GRAPH.md) — dependency graph and acceptance gates. Dated evidence sections are historical.
4. [`AGENTS.md`](../AGENTS.md) — hard repository invariants.

Non-negotiables from the original orchestration brief:

- Clean-room standalone engine; no forked upstream browser code.
- Maximum capability, zero nerfs; never solve security by stripping features.
- Tier 0 default; `unsafe` only in ledgered Tier 1/2 crates with meaningful `// SAFETY:` proofs.
- Zero slop/stubs; no silent fallbacks on web-exposed paths.
- Do not push unless the user explicitly asks.
- Commit locally as `robzilla1738 <135086771+robzilla1738@users.noreply.github.com>`.
- Use the pinned toolchain:

  ```sh
  export PATH="$(dirname "$(rustup which cargo)"):$PATH"
  ```

- Merge gate: `cargo xtask verify` on the exact merge candidate, then again on `main` after every merge.

## 2. Wave 1 snapshot (2026-11-30, historical)

**This section is not the current tree.** On 2026-11-30 nothing from Wave 1
had been merged, and no node was verified or accepted beyond N00. That is
no longer true. See [STATUS.md](STATUS.md).

**Nothing has been merged into `main` from any Wave 1 lane. Nothing has been pushed. No node is verified or accepted beyond N00.**

`main` is clean. Relevant newest-first history is:

```text
<handoff documentation commit(s) adding/updating this file>
c2a0c50 Harden anti-slop audit against unreachable Rust sources
c577f1a Mark N00 accepted and Wave 1 lanes (N01, N02, N03, N04, N06, N07) active
3eed331 Scaffold Aux Engine M0 workspace, sandboxed renderer gate, CI, and roadmap
```

The handoff commit(s) are documentation-only and do not change implementation or verification logic. `c2a0c50` is important: it hardens `xtask/src/ledger.rs` so unreachable `.rs` files fail audit. Worker branches were verified mostly before that hardening, so every merge candidate must be re-verified against the hardened audit after integration.

`main` passed full `cargo xtask verify` after `c2a0c50`, before the documentation-only handoff commit.

## 3. Worktree/branch/head map

All six worktrees are clean at the time of this handoff.

| Node | Worktree | Branch | Exact current HEAD | Current status |
|---|---|---|---|---|
| N01 specgen/oracles | `/private/var/folders/98/j36zgdnd0h507whjl16gxl780000gp/T/opencode/aux-engine-wt/wt-1` | `lane/n01-specgen-oracles` | `5154090c2d03863f05ad2d72c76ac81ad551b666` | remediated after rejection; **not independently re-audited** |
| N07 GC/cage | `/private/var/folders/98/j36zgdnd0h507whjl16gxl780000gp/T/opencode/aux-engine-wt/wt-2` | `lane/n07-gc-cage` | `7722f0b2d86b5d057b89f9b96bbf45bc023a1302` | **broken/incomplete; do not merge** |
| N02 URL/encoding/net | `/private/var/folders/98/j36zgdnd0h507whjl16gxl780000gp/T/opencode/aux-engine-wt/wt-3` | `lane/n02-url-encoding-net` | `6ebc7a36e8db43f93076d901fabb9eb67bdcf603` | remediated after rejection; **not independently re-audited** |
| N06 shader/GPU/raster | `/private/var/folders/98/j36zgdnd0h507whjl16gxl780000gp/T/opencode/aux-engine-wt/wt-4` | `lane/n06-shader-gpu-raster` | `e706978fcc9c6e00ccd4eb81b8e10f757052ccd0` | remediated after rejection; **not independently re-audited** |
| N03 HTML/XML/XSLT | `/private/var/folders/98/j36zgdnd0h507whjl16gxl780000gp/T/opencode/aux-engine-wt/wt-5` | `lane/n03-html-xml-xslt` | `8cb4c10cf073bdd2b73ef7ab8130ba5f4db626ec` | remediated after rejection; **not independently re-audited** |
| N04 CSS/style | `/private/var/folders/98/j36zgdnd0h507whjl16gxl780000gp/T/opencode/aux-engine-wt/wt-6` | `lane/n04-css-style` | `db1ac8d97af603307b53dfa67f69029cb2f4a6aa` | remediated after rejection; **not independently re-audited** |

Lane diff sizes versus `main` are large:

```text
N01  48 files changed,  13,421 insertions
N07  19 files changed,  10,482 insertions
N02  42 files changed,  19,890 insertions
N06  30 files changed,  18,983 insertions
N03 120 files changed, 103,986 insertions (mostly vendored corpora)
N04  25 files changed,  17,456 insertions
```

## 4. Most important warning: N07 is currently broken

The N07 remediation subagent was interrupted/died with a connection error after creating commit `7722f0b2d86b5d057b89f9b96bbf45bc023a1302` (`Close GC edge-capability and collector lifecycle holes`) but before reporting completion.

I independently ran:

```sh
cd /private/var/folders/98/j36zgdnd0h507whjl16gxl780000gp/T/opencode/aux-engine-wt/wt-2
export PATH="$(dirname "$(rustup which cargo)"):$PATH"
CARGO_BUILD_JOBS=4 cargo test -p ae-gc --quiet
```

Result: **fails to compile**. Errors include:

- `crates/ae-gc/tests/smoke.rs:597`: use of moved value `weak_middle`
- `crates/ae-gc/tests/smoke.rs:600`: use of moved value `weak_value`
- warnings about private `WeakLease` exposed through `pub(crate)` interfaces and dead code

Therefore `7722f0b2` is an interrupted/incomplete checkpoint. **Do not merge or build downstream work on it.**

Before resuming N07, read the prior verifier findings in section 8 and inspect `/tmp/n07-adversarial-probe/src/main.rs` if it still exists.

## 5. Audit/remediation loop status

The process so far:

1. Initial workers completed green `cargo xtask verify` runs.
2. Independent adversarial verifiers rejected every lane.
3. Workers remediated and claimed fixes.
4. Fresh verifiers rejected N01/N02/N03/N04/N06/N07 again at the then-current heads.
5. Workers remediated N01/N02/N03/N04/N06 again. N07 partially remediated but was interrupted and is compile-broken.
6. **No latest remediated head has had a fresh independent audit.**

Do not treat worker self-reports as proof. The next model must run fresh adversarial verification on exact heads before any merge.

## 6. Immediate next actions

Recommended order:

1. **Fix/resume N07 first** because it is both the #1 critical-path dependency and currently compile-broken. Do not dispatch N08/N13 until N07 is genuinely audited/merged.
2. In parallel, start fresh independent audits of the other five latest heads:
   - N01 `5154090c2d03863f05ad2d72c76ac81ad551b666`
   - N02 `6ebc7a36e8db43f93076d901fabb9eb67bdcf603`
   - N03 `8cb4c10cf073bdd2b73ef7ab8130ba5f4db626ec`
   - N04 `db1ac8d97af603307b53dfa67f69029cb2f4a6aa`
   - N06 `e706978fcc9c6e00ccd4eb81b8e10f757052ccd0`
3. Only integrate lanes that a fresh verifier explicitly calls **mergeable as a checkpoint**. Do not require full node acceptance for the first merge, but do require no known P0 correctness/soundness/capability violations.
4. Merge one lane at a time. Reconcile shared files manually. Regenerate `Cargo.lock`. Run full `cargo xtask verify` on `main` after each merge.
5. Keep node state `active` unless the actual acceptance criteria are met. Do not mark a node `verified`/`accepted` merely because it merged.
6. Once N04 is genuinely merged, dispatch N05. Once N07 is genuinely merged, dispatch N08 and N13 per the original user instruction.

## 7. Independent verification protocol

Use a fresh subagent/auditor for each lane. The auditor should:

- confirm exact HEAD and clean worktree;
- make no edits/commits/pushes;
- run exact:

  ```sh
  export PATH="$(dirname "$(rustup which cargo)"):$PATH"
  CARGO_BUILD_JOBS=4 cargo xtask verify
  ```

- verify nonzero/non-vacuous tests and module reachability;
- inspect all `unsafe` and ledger evidence;
- build external probes under `/tmp` against public APIs;
- re-run the prior failing probes exactly;
- search for new semantic bugs, not just repeat old ones;
- return a compact verdict: `MERGEABLE-AS-CHECKPOINT` or `REJECT`, plus P0/P1 gaps.

A green mechanical gate is necessary but not sufficient. Prior audits repeatedly found severe semantic bugs despite green gates.

## 8. Lane-specific state and audit findings

### 8.1 N01 — specgen/oracles — `5154090c2d03863f05ad2d72c76ac81ad551b666`

Latest worker claims (unverified):

- gate passes;
- upstream Test262 executable files parse `53823/53823` after excluding `_FIXTURE.js` support modules;
- upstream Wasm `.wast` parses `259/259` files, `65413` directives;
- historical html5lib tree corpus parses `59/59`, current WPT parsing resources `62/62`;
- real webref DOM/HTML parse, full webref `301/357`;
- vacuous smoke gates fixed: WPT now requires explicit baseline, Test262 requires explicit expectations, zero html5lib executions fail;
- subprocess pipes drained concurrently; fixture doubles renamed honestly;
- `/fuzz/target/` ignored;
- upstream audits optionally enabled through `AUX_TEST262_CORPUS`, `AUX_HTML5LIB_CORPUS`, `AUX_WAST_CORPUS`, `AUX_WEBIDL_CORPUS`.

Prior fresh audit rejected parent commit `e31b6d899226111b401e69a4c319176ce07e655b` because:

- WPT compared the generated report to itself; failing adapters exited 0;
- Test262 did not require `passed == total`;
- empty html5lib corpora passed with zero executions;
- real upstream Test262/html5lib/Wasm/WebIDL constructs failed;
- fixture doubles were misleadingly presented as smoke adapters;
- subprocess pipes could deadlock;
- `fuzz/target/` polluted the worktree.

Relevant audit artifacts, if still present:

```text
/tmp/aux-n01-probes
/tmp/aux-n01-test262-upstream
/tmp/aux-n01-wasm-spec
/tmp/aux-n01-webref-idl
/tmp/aux-n01-oracle-probes
/tmp/aux-n01-generated-check
```

Integration-sensitive files outside narrow N01 crate ownership:

- `crates/ae-ipc-schema/src/lib.rs` — canonical decode hardening; review carefully because N00 owns IPC schema.
- `xtask/src/main.rs` — verification orchestration changes; must be merged without losing main's hardened `xtask/src/ledger.rs`.
- `.gitignore` — `/fuzz/target/`.

Do not claim N01 acceptance. Even if mergeable, real reference-engine evidence and complete pinned corpus execution remain open.

### 8.2 N02 — URL/encoding/networking — `6ebc7a36e8db43f93076d901fabb9eb67bdcf603`

Latest worker claims (unverified):

- gate passes;
- `ae-net` 120 tests, `ae-url` 15, `ae-encoding` 21;
- all second-round probe checks pass;
- urltestdata measurement improved to `885/893` href-exact (99.1%);
- remaining 8 mismatches are ACE-label leniency cases where WPT preserves non-round-tripping/empty `xn--` labels but strict UTS #46/ICU4X rejects them.

Prior fresh audit rejected parent `5fe8485ec6105bd87e722f4379be2319c80cae01` for real protocol/security issues:

- cache: `Vary:*` reusable, repeated Vary not combined, bounded `max-stale` treated as unlimited, missing revalidation/age behavior;
- CSP: path case folding, schemeless-source bypass, invalid ports collapsing to absent, wildcard/custom-scheme errors;
- H2: oversized DATA frame, missing TE/status/first-SETTINGS/exact-length validation, RFC9218 malformed-parameter handling wrong;
- QPACK: wrong relative dynamic name indexing, rejection of valid encoded insert count zero;
- H1: bare CR accepted as a header terminator;
- cookies: no secure-overlay protection/capacity/eviction/real PSL;
- proxy: CONNECT CRLF injection, truncated SOCKS5 success accepted;
- SSE: leading empty `data:` line lost;
- site isolation used a tiny hardcoded public-suffix approximation;
- DNS resolver had deterministic IDs/insufficient validation if used;
- H3/QUIC/WebTransport remain incomplete vertical slices.

Probe artifacts, if present:

```text
/tmp/aux-n02-adversarial-probes
/tmp/aux-n02-urltestdata.json
```

Dependency adjudication required before merge:

- `idna = "1"` pulls ICU4X-backed UTS #46 machinery. This may be consistent with the ICU4X reuse decision, but the direct dependency is `idna`, not explicitly listed in SPEC §25.
- `psl = "2"` was added for real public-suffix behavior. It is a narrow leaf but is not explicitly listed in SPEC §25.
- `bytes = "1"` was added. Review whether this is genuinely needed and whether version pinning/feature minimization is acceptable.
- Approved networking dependencies already present include `encoding_rs`, `rustls`, `rustls-pki-types`, `rustls-platform-verifier`, `quinn-proto`, `hickory-proto`, `aws-lc-rs`.

Do not claim N02 completion without live integrated H3-over-QUIC, wired dynamic QPACK, UDP socket operation, WebTransport sessions, official URL/Encoding/WPT evidence, meaningful formal proof linkage, and fuzz evidence.

### 8.3 N03 — HTML/XML/XSLT — `8cb4c10cf073bdd2b73ef7ab8130ba5f4db626ec`

Latest worker claims (unverified):

- gate passes;
- XML 20/20, XSLT 23/23, XPath 8/8, HTML integration 10/10;
- current-WPT probe: 1,967 cases / 3,898 scripting-mode runs / 0 failing runs;
- select/template/form/processing-instruction failure clusters fixed;
- vendored corpus provenance/checksums improved;
- FastPath differential corpus and benchmark added, but measured ratio only about 1.1x release / 1.7x debug—far below the required 5x claim.

Prior fresh audit rejected parent `fda7f7bd2c993e6149a544989a12de07ada75fb7` for:

- incorrect XML entity replacement construction, names, XML declaration grammar;
- broken XSLT result-tree fragments, variables, namespaces, priorities, recursion cap;
- current-WPT select/template/form failures;
- scripting-disabled `<noscript>` serializer/parser round-trip corruption;
- overbroad DSD host validation;
- serializer harness executing only 7/230 tests;
- unspecified tree cases not run in both scripting modes;
- structured parse errors ignored;
- FastPath far below performance requirement.

Probe artifacts, if present:

```text
/tmp/n03-probe-output3.txt
/tmp/n03-probes
/tmp/n03-verify.log
/tmp/n03-wpt-sparse
```

Known subtlety reported by worker: probes involving `<-x>` and `<123-x>` as DSD hosts may be invalid probes because HTML tokenization does not necessarily produce custom-element hosts there. Review rather than blindly forcing those outputs.

Do not claim N03 acceptance without WPT `/quirks`, WPT `/xslt`, OASIS XSLT corpus, exact parse-error enforcement, full serializer coverage, current-WPT provenance completeness, and legitimate FastPath ≥5x evidence.

### 8.4 N04 — CSS/style — `db1ac8d97af603307b53dfa67f69029cb2f4a6aa`

Latest worker claims (unverified):

- gate passes;
- all 51 adversarial probes pass;
- ae-css 48 tests, ae-style 64 tests;
- style sharing now includes specificity/proximity inputs;
- cross-sheet order, scope, shorthand atomicity, `all`, custom properties, `@property`, uppercase HTML indexing/Bloom, namespaces, conditional layers, rollback, pseudo truthfulness, supports validation, media grid, hostile diagnostics, and pseudo-element validation fixed.

Prior fresh audit rejected parent `d5606672a82016837da4d4d56a338df43379b057` for major correctness issues:

- style sharing returned wrong `Arc` depending on resolution order;
- independently linked sheets were not concatenated in cascade order;
- multiple `@scope` semantics wrong;
- invalid shorthand pieces partially applied and `all` missing;
- custom-property CSS-wide keywords/post-`var()` validation wrong;
- uppercase HTML selectors lost through indexing/Bloom false negatives;
- stylesheet-local namespaces, attribute namespaces, conditional layer order, rollback, pseudo truthfulness, `@supports`, and media `grid` issues.

Probe artifacts, if present:

```text
/tmp/n04-adversarial-probes/results.txt
/tmp/n04-adversarial-probes/src/main.rs
```

Dependency adjudication required: N04 adds `sha2 = "0.10"` for content hashing. `sha2` is a narrow pure-Rust leaf, but it is not explicitly approved in SPEC §25. Either treat this as an exception decision or replace with in-repo/specgen hashing before merge.

Do not claim N04 acceptance without WPT `/css/css-syntax`, `/css/selectors`, `/css/css-cascade`, `/css/css-variables`, and Stylo/Chromium differential evidence.

### 8.5 N06 — shader/GPU/raster/paint — `e706978fcc9c6e00ccd4eb81b8e10f757052ccd0`

Latest worker claims (unverified):

- gate passes;
- ae-raster 14 tests, ae-gpu 9 tests, ae-shader 10 tests, ae-paint 5 tests;
- repeated live Metal tests pass;
- Linux compile and strict Clippy pass for `ae-gpu` on `x86_64-unknown-linux-gnu`;
- fractional rect/clip composition fixed;
- nested opacity unsupported cases explicitly rejected;
- shader unsigned negation/missing return/typed modulo/LOD/bool equality/stride/const folding issues fixed;
- Metal resource collisions rejected;
- SPIR-V internal semantic validation strengthened.

Prior fresh audit rejected parent `a7214756e17992adcfc7b64cfd744347119d203a` because:

- live Metal fractional rect/clip CPU/GPU mismatch exceeded 1 LSB;
- nested group opacity silently non-atomic;
- multiple reachable shader miscompilations/silent fallbacks remained;
- flat resource slots collided;
- Linux strict Clippy failed;
- Vulkan runtime evidence and robust naga/equivalent differential evidence absent.

Probe artifacts, if present:

```text
/tmp/ae-n06-probe-final.txt
/tmp/ae-n06-adversarial-probe/src/main.rs
/tmp/n06-cargo-xtask-verify.log
```

Unsafe-ledger issue: `ae-gpu` budget/count increased from `85/85` to `87/87` due to new Vulkan shared-device `Send`/`Sync` proofs. This is an explicit architectural exception requiring integrator/user review under AGENTS/SPEC rules. Do not silently treat it as routine.

Do not claim N06 acceptance without Vulkan runtime pixel equivalence, robust independent shader differential evidence, complete resource-interface design, atomic group opacity or explicitly scoped capability boundary, and broader PaintNG coverage.

### 8.6 N07 — GC/cage — `7722f0b2d86b5d057b89f9b96bbf45bc023a1302`

This is the highest-risk lane and currently compile-broken; see section 4.

The immediately prior audited head `4074dd5637b8ca38bc466c74c04948b306ee3ea5` was rejected for three P0 memory-model failures:

1. **Write-barrier bypass collects reachable objects.** Exact `Mutex<GcField<T>>` or type-erased/atomic edge mutation can bypass the barrier and lose a reachable nursery child.
2. **Snapshot restore loses old-to-young remembered-set information.** Restored Immix owner pointing to nursery child can be collected.
3. **Panicking destructor corrupts lifecycle.** Sweep unwinds before metadata/tombstone/weak cleanup; dead object can be weakly resurrected and destructor can run again at teardown.

Additional major findings:

- forgeable public compressed integers act as strong object capabilities;
- public sparse-offset API can panic on `usize` overflow;
- snapshot codec cannot faithfully round-trip direct `GcField` edges through public API;
- evacuation atomicity, write-before-registration ordering, DOM slot release ordering, weak identity lifecycle, epoch wrap, worker panic policy, and invariant-audit independence remain concerns;
- several `// SAFETY:` proofs are conditional or overstated.

Probe artifacts, if present:

```text
/tmp/n07-adversarial-probe/src/main.rs
/tmp/n07-verify-final.log
/tmp/n07-probe-all-final.log
/tmp/n07-probe-atomic-edge.log
/tmp/n07-probe-forged-compressed.log
/tmp/n07-probe-panic-drop-static.log
/tmp/n07-probe-panic-minor-weak.log
/tmp/n07-probe-forwarding-cycle.log
```

Latest interrupted commit `7722f0b2` appears intended to close edge-capability/lifecycle holes, but there is no completion report and `cargo test -p ae-gc --quiet` does not compile. Inspect the commit before deciding whether to repair or roll forward. Do not delete/reset it without user approval because it may contain useful work.

Unsafe-ledger issue: `ae-gc` budget/count moved from original `15/15` to `20/20` (after briefly being 21/21) because `Trace` became an unsafe proof trait and built-in proof implementations are scanner-visible. The ledger itself says this is an architectural exception requiring explicit review. AGENTS/SPEC say budgets may only decrease unless an approved architectural exception with proof artifacts exists. Do not merge without adjudicating this exception.

N07 acceptance remains far away even after soundness repair: Verus/Kani/Miri/Loom/ASan/TSan evidence, >8 GiB live heap, and acceptance-grade pause stress are absent.

## 9. Integration guidance

When a lane passes fresh audit as a checkpoint:

1. Merge exactly one lane into local `main`.
2. Expect conflicts in:
   - `Cargo.toml`
   - `Cargo.lock`
   - `security/unsafe-ledger.toml` for N06/N07
   - possibly `.gitignore` and `xtask/src/main.rs` for N01
3. Do not choose one side wholesale. Union workspace members/dependencies deliberately.
4. Preserve `main`'s hardened `xtask/src/ledger.rs` reachability audit while integrating N01's `xtask/src/main.rs` verification orchestration.
5. Regenerate `Cargo.lock` using Cargo; do not hand-merge lockfile chunks blindly.
6. Review dependency policy before accepting new dependencies.
7. Run full verification on `main` after each merge:

   ```sh
   export PATH="$(dirname "$(rustup which cargo)"):$PATH"
   cargo xtask verify
   ```

8. Commit locally as `robzilla1738 <robertcourson1738@gmail.com>`.
9. Update `docs/ROADMAP-EXECUTION-GRAPH.md` truthfully. A checkpoint merge is not node acceptance.
10. Do not push.

Suggested integration order is audit-driven rather than fixed. If multiple lanes pass, reasonable order is:

1. N01 first because it strengthens downstream conformance infrastructure, but only if its xtask/IPC changes are clean.
2. N04 next because it unblocks N05.
3. N03/N02/N06 as they pass.
4. N07 whenever it is genuinely sound; it is critical-path but too dangerous to merge early.

This order is advisory, not permission. Any lane with P0 correctness/soundness issues must wait.

## 10. Expected shared `Cargo.toml` union shape

The final Wave 1 workspace union will likely include these members/dependencies in addition to baseline:

Members:

```text
crates/ae-specgen
crates/ae-url
crates/ae-encoding
crates/ae-net
crates/ae-html
crates/ae-xml
crates/ae-xslt
crates/ae-css
crates/ae-style
crates/ae-shader
crates/ae-gpu
crates/ae-raster
crates/ae-paint
crates/ae-gc
```

Path dependencies with the same names. External dependencies currently introduced by lanes include:

```text
encoding_rs = "0.8.44"
rustls = { version = "0.23.46", default-features = false, features = ["aws_lc_rs", "prefer-post-quantum", "std", "tls12"] }
rustls-pki-types = "1.16.0"
rustls-platform-verifier = "0.7.1"
quinn-proto = { version = "0.11.19", default-features = false, features = ["rustls-aws-lc-rs", "aws-lc-rs", "bloom"] }
hickory-proto = { version = "0.26.4", default-features = false, features = ["std"] }
aws-lc-rs = { version = "1.19", default-features = false, features = ["aws-lc-sys", "alloc"] }
bytes = "1"
idna = "1"
psl = "2"
sha2 = "0.10"
```

Do not copy this blindly. Re-check each crate's actual `Cargo.toml`, narrow features/versions, and SPEC §25 policy.

## 11. Unsafe-ledger adjudication items

Baseline `main` before lanes:

```text
ae-ipc     tier 1, 1/1
ae-sandbox tier 1, 10/10
all other crates tier 0
```

Lane-specific additions:

- N06 adds `ae-gpu` tier 1 at `87/87` (increased from first-pass 85/85).
- N07 adds `ae-gc` tier 2 at `20/20` (increased from first-pass 15/15).

Both increases are exact-fit budgets and architectural exceptions requiring explicit review. Read the actual `// SAFETY:` proofs; do not treat lexical counts as safety evidence. Prefer reducing abstraction/FFI surface where possible, but never hide unsafe or weaken scanner semantics to force the budget down.

## 12. Roadmap/dispatch gates

From the original user instruction:

- When N07 merges genuinely: dispatch N08 (`ae-js-syntax`, `ae-js-bytecode`, `ae-jit-masm`, `ae-js-vm`, `ae-regex`) and N13 (`ae-codegen` core).
- When N04 merges genuinely: dispatch N05 (`ae-text` + initial `ae-layout`).
- Continue rolling toward N21 only through verified merges.
- Do not stop early or relax gates.

Do not dispatch downstream nodes based on unmerged local branches.

## 13. Suggested first prompt for the next model

Use a prompt like this after reading the binding docs:

```text
You are the Integrator for Aux Engine. Read SPEC.md, docs/ROADMAP-EXECUTION-GRAPH.md, AGENTS.md, and docs/HANDOFF-WAVE1.md. Nothing from Wave 1 is merged. First repair/complete N07 at worktree wt-2 HEAD 7722f0b2 enough to compile, then finish the verifier-identified memory-model remediation. In parallel, dispatch fresh independent audits of latest N01/N02/N03/N04/N06 heads listed in the handoff. Merge only lanes explicitly judged mergeable-as-checkpoint, one at a time, reconciling shared files and running cargo xtask verify on main after each merge. Do not push. Do not mark nodes verified/accepted unless actual acceptance gates are met.
```

For N07 specifically:

```text
Inspect commit 7722f0b2 and the compile failure first. Fix moved WeakRef test compile errors and private-interface/dead-code warnings properly, then continue the memory-model work: interior/type-erased edge barrier enforcement, snapshot remembered-set restoration, exactly-once/panic-safe destruction, compressed capability redesign, sparse overflow, evacuation transactionality, weak/finalization lifecycle. Do not merely patch tests. Run full cargo xtask verify before any handoff.
```

## 14. Do not forget

- Worker reports are evidence leads, not truth. Verify independently.
- Green `cargo xtask verify` has repeatedly coexisted with severe semantic bugs.
- WPT/html5lib/Test262 fixture parsing is not execution/conformance proof.
- Live Metal passing is not Vulkan evidence.
- Compile-time Linux Clippy is not Vulkan runtime evidence.
- A checkpoint merge is not node completion.
- Do not weaken lints, scanner semantics, CSP/cache/cookie/security behavior, or feature capability to make tests pass.
- Do not delete/reset `7722f0b2` or any other local commit without user approval.

## 15. N21 perfection swarm — handoff pause (2026-12-10)

Swarm `aux-engine N21 perfection` is paused for host remediation. No merges.
All dynamic gates (full `cargo xtask verify` reruns, Test262/WPT/perf
reruns) are blocked on the macOS `syspolicyd` evaluation backlog wedging
fresh build outputs host-wide (bt-7 inner xtask wedged 4.5 min in
`_dyld_start`, SIGKILLed at 15 min; second stuck copy at
`/tmp/tier2work/bins/xtask-verify`). Coordinator order #129: PAUSE all
builds, code/docs only. Static reviews are the only unblocked lane.

Base: `transfer-snapshot` `333a4f967`. `gc-tuner` `73e5a9392` is the
rebase base for all lanes that touch the tree after the SATB fix.

Verifier state at pause (board #50–#133):

- `gc-tuner` `73e5a9392` — PASS #50. Full `cargo xtask verify` EXIT 0
  (p50 ~12 us, p99 166 us, max 376 us vs 500 us budget). Diff is exactly
  `aux-engine/crates/ae-gc/src/{heap,satb,trusted_space}.rs` (+246/−46).
  Frozen, no further edits.
- `tier0-closer` `e6af67e` — static PASS #77, full verify QUEUED. 6 files,
  clean tree, no markers. Contents: in-eval minor-GC safepoint
  (`heap.rs` +127 on gc-tuner opts, new `safepoint.rs` +527 + exec wiring),
  `collator.rs` German-search→phonebk (CLDR-cited, narrowly scoped), and
  `test262_vm.rs` fuel 100M→1B×3 (legitimate: A2.5_T1 needs ~100M+ insns;
  exhaustion still counts as failure). A2.5_T1 5/5 + usage-de reruns are
  the queued proof.
- `decor-init` `374df4122` — UNPROVEN (bt-5/bt-6). Static (a)(b) PASS #73:
  diff vs `73e5a93` is exactly the 4 claimed files (+1406/−112), no
  test/budget/API/Cargo/ledger edits, zero added unsafe/todo/unwrap/expect/
  ignore, no Tier2/3/JIT/WPT paths. Dynamic (c) UNPROVEN: bt-1 void
  (tail-masked exit, inner never printed), bt-3 SIGKILLed, bt-5 Jetsam 137
  (host 64 MB free, concurrent jobs), bt-6 alive past kill window then
  blocked by syspolicyd. Staging 7/7 + decorator 20/20 + elements 1585/1585
  reruns queued behind it.
- `tier3-builder` `3c39fef14` — UNPROVEN. Worker corrected tail-pipe EXIT 0
  to void; narrowed claim is fmt/clippy/affected-tests green + Tier3
  Test262 cell 4337/52341 in committed evidence. Full verify + count rerun
  queued after shell-linux.
- `proof-secure` `57abbe29f` (on `e42081f22`) — static PASS #86, final
  withheld. Scope exactly 31 claimed files (gc/url conformance, kani,
  arm64 test-only, manifests/locks, proofs, tools/proofs, docs/security,
  evidence). No added unsafe/todo/unwrap/expect; kani `#![cfg(kani)]`,
  arm64 `#[cfg(test)]`; one ignored 32 GiB sweep documented. Final PASS
  requires real verify EXIT 0 + re-exec of 2 rebuilt binaries
  (`ae-codegen` imm, loom); equivalence notes are reasoning, not execution
  evidence.
- `shell-linux` `ff52a79cd` — published, queued after proof-secure.
  Checks when reached: Linux/sandbox/embed/bindings/shell scope only, no
  JS/WPT, ledger 0, smokes + full verify rerun.
- `perf-lab` `3b6d1eefc` (rebased on `73e5a93`) — published, queued after
  Tier3. `cargo xtask perf --enforce` EXIT 0 on rebased tree (evidence
  refreshed in-commit). Spare gate measures pre-warmed acquire
  (107.8 us vs 5 ms); spawn+verify 40.7 ms in same file, ungated
  (pre-warm makes spawn off-critical-path). RSS/energy stay `pending_lab`.
  Full verify + (a)–(e) rerun queued.
- `css-render` `85d7ef790` (rebased on `73e5a93`, was `1294927fa`) —
  static PASS #124/#127, dynamic QUEUED after perf-lab. 39 files,
  render-pipeline only (css/style/layout/paint/raster/render-tree/
  runtime-dom/shell-headless/codec + tests + 3 goldens + runner
  resource-dir capability, no threshold/policy edits); ban scan PASS.
  Evidence `evidence/render/reftest-css-color-a02d72f.json` committed
  (255/267, 4 fail + 8 error = 12 documented out-of-scope: JS execution,
  canvas-2D, filter effects, webfonts, XML parsing, 1 upstream WPT
  inconsistency). Receipt is worker-generated; independent reproduction
  queued.
- `tier2-expand` `720d27c87` (was `333a4f967` at pause start; worker
  landed mid-function value regions for inline-computed call arguments
  during sync) — queued per serialize order, no verifier static yet.
- `wpt-dom` `2133fb8ef`, `html5lib-final` `0bb3fdb52` — published heads,
  queued (wpt-dom successor `f1b3577` line still expected per #113).

Queue order for verifier reruns once host clears:
`decor-init` → `tier0-closer` (#41) → `proof-secure` → `shell-linux` →
`Tier3` → `perf-lab` → `css-render`.

Host remediation (needs human): reboot or `syspolicyd` recycle to drain
the policy-evaluation backlog. Every new binary deepens it. Workers hold
zero builds until verifier confirms drain.

GH sync (docs-sync 2026-12-10): all 11 `aux/*` branches pushed to
`origin` (verified via `ls-remote`, local == remote). `worktrees/*.bundle`
NOT committed: `perf-lab.bundle` (179 MB) and `tier3-builder.bundle`
(179 MB) exceed GitHub's 100 MB hard file limit; `worktrees/*/` linked
checkout dirs are verifier-published read paths, not committable content.
Published verifier paths (transfer repo):
`worktrees/{gc-tuner,decor-init,tier0-closer,tier3-builder,perf-lab,
proof-secure,css-render}` + bundles `gc-tuner-p99.bundle` (8 KB),
`decor-init.bundle` (16 KB), `proof-secure.bundle` (36 KB),
`shell-linux-n21.bundle` (48 KB), `css-render.bundle` (120 KB);
large bundles retained on disk + via pushed branches.

No implementation changes in this commit. Docs + pushes only.

## 16. Harness-switch pause (2026-12-10 night)

Local trees for the work that was in flight are committed and clean.
Nothing from this pause was pushed. `cargo xtask verify` was not run.

- Decorator `addInitializer` is on aux-engine `main` at `d6b4b8fd9e`
  (parent `859810d415`). `cargo fmt -p ae-js-bytecode -p ae-js-vm -- --check`
  exit 0. `cargo clippy -p ae-js-bytecode -p ae-js-vm --all-targets -- -D warnings`
  exit 0. `tests::decorator_add_initializer_timing` passed.
  Test262 was not re-run.
- Layout text children: `aux/flex-and-grid-text-children-PjUydN` at
  `8d5fc1648`, worktree
  `.git/aux-worktrees/PjUydNWDKfEbfk71`, clean. `cargo fmt`, clippy
  `-D warnings`, and `cargo test` for `ae-layout` and `ae-text` passed
  (ae-layout lib 71, geometry 390, identity 5, ae-text lib 114, shaping 7,
  ae-text doctest 1). Not merged.
- WebCrypto: `aux/webcrypto-primitive-algorithms-2Xv0sC` at `688eaf249`,
  worktree `.git/aux-worktrees/2Xv0sCyjnQZV7SNZ`, clean. AES-CBC, AES-CTR,
  AES-KW, ECDSA P-256, and RSA-OAEP are in `ae-storage`. Not merged.
- Integration: `aux/integrate-frozen-n21-lanes-piO4kq` at `15e17d117`
  (note on `b3ac25f23`), worktree
  `.git/aux-worktrees/piO4kqxS81skMH5C`, clean. Eleven frozen lanes are
  merged there. Focused tests stopped on three unfixed `ae-jit` failures:
  `monomorphic_load_hits_after_the_first_access`,
  `monomorphic_store_hits_and_commits_the_write`,
  `refuses_a_harness_call_without_a_fake_pass`.

`worktrees/` and the `*.bundle` files stay untracked. The campaign ledger
for the transfer checkout is `baseline-data/continuation-state.md`.

## 17. Wrap-up for a fresh agent (2026-12-11)

Superseded. This section describes `013eccd78` and a css-color result of
258/267, and it says `crypto.subtle` does not exist. Local `main` is
`ffceabc403`. css-color is 267/267. `crypto.subtle` has digest, HMAC,
AES-GCM, AES-CBC, AES-CTR, `generateKey`, and raw `exportKey`. Read
[STATUS.md](STATUS.md). The paragraphs below are the note as it was written.

Sections 15 and 16 are history. Where they say a lane is unmerged, that
the integration head is `15e17d117`, or that the three `ae-jit` tests are
still failing, use STATUS.md instead.

Aux chat `SUd33uo4WEqkDiOo` died while pausing. The code it had already
committed is on `aux/integrate-frozen-n21-lanes-piO4kq` at `013eccd78`
("Keep absolute and fixed boxes in the ancestor opacity group."). This
transfer snapshot and aux-engine `main` both carry that engine tree.
Worktrees under `.git/aux-worktrees/` are clean. Nothing here was pushed.

`013eccd78` is 60 commits ahead of the previous snapshot `777293fd8`.
After the `15e17d117` pause note it includes the WebCrypto primitive
commit `4623e167f` (AES-CBC, AES-CTR, AES-KW, ECDSA P-256, RSA-OAEP in
`ae-storage`; no JS or WebIDL surface), the flex/grid text-child layout
commit `c03b4da68`, the JIT cache commit `8ab19e1f1`, and the css-color
layout and paint commits through `013eccd78`.

`8ab19e1f1` reports `cargo test -p ae-jit --lib` 93 passed and
`cargo test -p ae-js-vm --lib property_cache` 7 passed. That is the
commit's own report. This wrap-up did not re-run those tests. The three
names in section 16 were the failures that commit claims to close.

Latest css-color measurement, from the worker, receipt not committed
(`/tmp/css-color-after-abs-opacity.json`): **258 pass, 9 fail, 0 error
of 267**. The nine misses are `clip-opacity-out-of-flow.html` (channel
delta 1; the runner ignores the test's fuzzy meta), `xyz-d50-004.html`
(channel delta 1), `color-mix-non-srgb-001.html` (lab/lch gamut map),
`canvas-change-opacity.html` (no canvas bitmap), `color-mix-basic-001.html`
(no Web Animations), `body-opacity-0-to-1-stacking-context.html` and
`filters-under-will-change-opacity.html` (external scripts are not
fetched), and both selection Highlight pages (`onload` does not run).
`composited-filters-under-opacity.html` passes. The same entry is the
bottom of `baseline-data/continuation-state.md` before the wrap-up note.

Not done, and not claimed:

- `cargo xtask verify` on this head.
- N21 acceptance.
- A JS `crypto.subtle` surface. WebCrypto here is the primitive layer only.
- The methods-before-fields `addInitializer` order from aux-engine
  `d6b4b8fd9e`. That commit and `tests::decorator_add_initializer_timing`
  stay in aux-engine history. This tree decorates class elements in
  source order. Re-apply that commit's two-pass if that order is still
  required. Do not expect the test on this tree.

`worktrees/` and `*.bundle` at the transfer root stay untracked. Two
bundles are over GitHub's file limit. Do not push, merge to `origin`,
or start another swarm until `cargo xtask verify` has been run on this
head on purpose.
