# Aux Engine External Red-Team & Bug-Bounty Readiness Pack (N20)

> Draft for N20. No external engagement has run. Confirm the revision,
> scope, contacts, and terms before onboarding a vendor.

## 1. What is being tested

Aux Engine (`ae-*`), a clean-room Rust web engine at the revision selected
for review. Record that hash in the [evidence bundle](../EVIDENCE-BUNDLE.md).
Attack surface in scope:

1. **Renderer sandbox escape** (primary): `ae-sandbox` Seatbelt (macOS) /
   `PR_SET_NO_NEW_PRIVS` (Linux, with namespaces, seccomp and Landlock modeled only), `ae-ipc` capability channel,
   `ae-kernel` spare-pool process topology. Success = renderer-to-OS or
   renderer-to-kernel/broker escape (≥ 2 independent boundary failures
   required by SPEC §5 to reach the embedder/OS).
2. **Web-content memory safety**: Tier 0 parsers (`ae-html`, `ae-css`,
   `ae-url`, `ae-codec` containers) and Tier 2 runtimes (`ae-js-vm`,
   `ae-wasm`, `ae-gc`, and `ae-codegen`). See the [ledger](../../security/unsafe-ledger.toml).
3. **Side channels**: Spectre bounds-check masking (`ae-codegen` `spectre.rs`),
   JIT constant blinding, cross-site leaks (site-per-process, partitioned
   pools/caches/cookies in `ae-kernel`).
4. **Supply chain**: `deny.toml`, enforced by `cargo-deny` in CI, and pinned
   dependencies (`Cargo.lock`, `corpus-pins.toml`). `cargo-vet` is not set up.

Out of scope: DoS/resource-exhaustion without a safety impact, social
engineering, third-party sites/services, and the legacy-proposal WAST files
listed in the roadmap (`test/legacy/exceptions/*`, proposal-only
`test/custom/*`, `memory64`/`threads` proposal files — not part of the
current-spec conformance claim).

## 2. Targets & build

- [Headless rendering](../../README.md#run-locally), the `ae-shell` reference
  CLI and its native macOS arm64 window (Linux has no native window), and
  the `ae-embed` SDK.
- [Fuzz workspace](../../fuzz/README.md) with six libFuzzer targets and a
  separate `jit_diff` runner. Small seed sets for the HTML, CSS, JavaScript
  and Wasm targets are in `fuzz/seeds/`. Larger corpora are local inputs.
- Sanitizers run through `tools/proofs/run-sanitizers.sh`: `asan` covers the
  `ae-url` model tests, and `tsan` covers `ae-base` and the `ae-gc`
  concurrency tests. Both target macOS arm64. Nothing sanitizes the whole
  workspace yet.
- Miri strict provenance runs in CI on `ae-base`, `ae-ipc-schema`,
  `ae-testing` and `xtask`. `run-sanitizers.sh miri-strict` covers the
  `ae-url` model tests.
- Proof models under test: `proofs/verus/*`, `proofs/smt-isle/*`,
  `crates/ae-{gc,url}/tests/verus_model_conformance.rs`,
  `crates/ae-codegen/src/arm64.rs::imm_model_tests`.

## 3. Rules of engagement

- Testing against local builds and the pinned perf-lab hosts only; no
  third-party infrastructure.
- Full disclosure to the Aux Engine security contact within the program;
  90-day coordinated disclosure for critical/high findings, then public
  advisory.
- No data exfiltration beyond proof-of-concept markers
  (`/tmp/aux-redteam-*`); no persistence mechanisms.
- Findings must include: affected commit hash, reproducer (HTML/JS/WASM +
  shell command or fuzz input), sanitizer/Miri log, and a CVSS 4.0 vector.

## 4. Severity rubric (bounty skeleton)

| Severity | Example | Indicative range (USD, draft) |
| --- | --- | --- |
| Critical | Renderer sandbox escape to host OS; remote code execution | 25,000–50,000 |
| High | Cross-site data leak across partitions; GC/JIT memory-safety violation reachable from web content | 10,000–25,000 |
| Medium | Decoder panic/DoS with crafted input; sandbox policy gap without escape | 2,500–10,000 |
| Low | Hardening gaps, fuzzer-only crashes in non-shipped harnesses | 500–2,500 |

Safe-harbor: good-faith research within this scope is authorized; bounty
terms finalize at program launch on the chosen platform (see §5).

## 5. Vendor onboarding checklist

- [ ] Sign NDA + rules of engagement; confirm commit hash under test.
- [ ] Provision: macOS arm64 perf host + Linux x86-64/arm64 runners
      (exclusive benchmarking queue per roadmap §5).
- [ ] 2-week time-boxed assessment → findings report against the rubric.
- [ ] Remediation window → retest → sign-off letter (required for N21).
- [ ] Launch public bounty with the table in §4; publish hall of fame.

## 6. Known open defects

- A document with extremely deep nesting can exhaust the native stack in the
  HTML, CSS, SVG and XSLT code, in layout and in the paint walk, and so can a
  very deep module graph. The process aborts. Runaway script recursion is
  guarded and throws a catchable `RangeError`.
- Script recursion that keeps a lot of data at each level can use 1.5 to 3 GB
  before the guard stops it, and strings have no maximum length.

## 7. Evidence available for review

- [Integration status](../STATUS.md) tracks verification and open milestones.
- [Proof and sanitizer records](../../proofs/README.md) include model checks
  and a failed GC latency assertion under ThreadSanitizer.
- [Bounded fuzz runs](../../evidence/fuzz/) cover URL and IPC inputs.
  The 72-hour campaign remains open.

## Appendix A — 72h Fuzzilli differential plan (first continuous task)

1. Stand up Fuzzilli (`swift run -c release Fuzzilli --profile v8 …`) on
   the Linux fleet with 8+ workers; mount the `ae-js-vm` differential
   adapter (`tools/oracles/adapters/bin/oracle-aux` vs V8/JSC references).
2. Seed with `fuzz/seeds/js_parse/` + Test262 corpus; run 72h wall-clock.
3. Triage: dedupe by stack hash; file anything with a web-reachable
   backtrace as ≥ Medium per §4; re-run `cargo xtask verify` on fixes.
4. Archive the Fuzzilli `corpus/` + logs to `evidence/fuzz/fuzzilli-72h/`.
