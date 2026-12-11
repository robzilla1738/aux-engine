# Aux Engine External Red-Team & Bug-Bounty Readiness Pack (N20)

> Status: **ready to send**. No external engagement has run yet — this pack
> is the complete handoff a vendor needs to start. Scope, targets, build,
> rules of engagement, severity rubric, and bounty skeleton are final;
> dates and vendor names are the only blanks.

## 1. What is being tested

Aux Engine (`ae-*`), a clean-room Rust web engine at the commit hash recorded
in `evidence/proofs/` and the evidence bundle (`docs/EVIDENCE-BUNDLE.md`).
Attack surface in scope:

1. **Renderer sandbox escape** (primary): `ae-sandbox` Seatbelt (macOS) /
   namespaces+seccomp+Landlock (Linux), `ae-ipc` capability channel,
   `ae-kernel` spare-pool process topology. Success = renderer-to-OS or
   renderer-to-kernel/broker escape (≥ 2 independent boundary failures
   required by SPEC §5 to reach the embedder/OS).
2. **Web-content memory safety**: Tier 0 parsers (`ae-html`, `ae-css`,
   `ae-url`, `ae-js-vm`, `ae-wasm`, `ae-codec` containers) — safe-Rust
   totality; Tier 2 GC/JIT (`ae-gc` cage + SATB, `ae-codegen` W^X + ISLE).
3. **Side channels**: Spectre bounds-check masking (`ae-codegen` `spectre.rs`),
   JIT constant blinding, cross-site leaks (site-per-process, partitioned
   pools/caches/cookies in `ae-kernel`).
4. **Supply chain**: `deny.toml` + `cargo-vet` posture; vendored/pinned
   dependencies (`Cargo.lock`, `corpus-pins.toml`).

Out of scope: DoS/resource-exhaustion without a safety impact, social
engineering, third-party sites/services, and the legacy-proposal WAST files
listed in the roadmap (`test/legacy/exceptions/*`, proposal-only
`test/custom/*`, `memory64`/`threads` proposal files — not part of the
current-spec conformance claim).

## 2. Targets & build

- Reference shell: `cargo run -p ae-shell-headless -- render <html> <png>`
  and the headed `ae-shell`; embedding SDK: `crates/ae-embed`.
- Fuzz harness (ships in-repo): `cargo +nightly fuzz run <target>
  <corpus> -- -max_total_time=<secs>` with targets `url_parse`,
  `html_parse`, `css_parse`, `js_parse`, `wasm_decode`,
  `ipc_schema_decode`, `jit_diff`. Seed corpora: `fuzz/corpus/*`.
- Sanitizer builds: `RUSTFLAGS="-Zsanitizer=address"
  cargo +nightly test --workspace` (ASan); ThreadSanitizer on the Linux
  fleet (`-Zsanitizer=thread`); Miri strict provenance:
  `cargo +nightly miri test -p ae-base -p ae-ipc-schema -p ae-url`.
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

## 6. Current self-assessment (honest baseline for the vendor)

- `cargo xtask verify` green; unsafe ledger at floor, 0 violations
  (`docs/security/UNSAFE-FLOOR.md`).
- Verus models accepted (pending fleet re-run — build in progress;
  executable bridges green in-tree); z3 ISLE lemmas `unsat, unsat`;
  Loom SATB model green; Miri strict-provenance green on portable core.
- Bounded libFuzzer runs clean (logs in `evidence/fuzz/`); 72h Fuzzilli
  differential farm **not yet run** — recommended as the vendor's first
  continuous task (`fuzz/targets/jit_diff` + Fuzzilli plan below).
- No external findings yet — absence of evidence, not evidence of absence.

## Appendix A — 72h Fuzzilli differential plan (first continuous task)

1. Stand up Fuzzilli (`swift run -c release Fuzzilli --profile v8 …`) on
   the Linux fleet with 8+ workers; mount the `ae-js-vm` differential
   adapter (`tools/oracles/adapters/bin/oracle-aux` vs V8/JSC references).
2. Seed with `fuzz/corpus/*` + Test262 corpus; run 72h wall-clock.
3. Triage: dedupe by stack hash; file anything with a web-reachable
   backtrace as ≥ Medium per §4; re-run `cargo xtask verify` on fixes.
4. Archive the Fuzzilli `corpus/` + logs to `evidence/fuzz/fuzzilli-72h/`.
