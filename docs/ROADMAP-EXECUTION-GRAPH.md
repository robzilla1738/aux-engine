# Aux Engine: End-to-End Execution Graph & Build Plan

> Master dependency graph, ownership map, shared-resource schedule, and completion gates for building **Aux Engine** (`ae-*`) from M0 Foundations through M13 North-Star Graduation.
> Canonical architectural contract: [SPEC.md](../SPEC.md).

---

## 1. Outcome and Baseline

### Desired Terminal Outcome

Deliver **Aux Engine** (`ae-*`), a standalone, clean-room Rust web engine meeting every North-Star Target in [SPEC.md §1](../SPEC.md#1-mission-philosophy-and-north-star-targets) simultaneously on **macOS (Apple Silicon arm64, priority 1)** and **Linux (x86-64 & arm64, priority 2)**:

- **Standards**: WPT strictly above the best shipping engine (**>= 98.5%** floor across all standard directories; audited `wpt-exclusions.toml`), 100% Interop & Baseline, Test262 **>= 99.8%** across all 4 JS tiers + 100% Stage 4 & Annex B, 100% `html5lib-tests`, WHATWG URL, Encoding, Quirks, and Wasm spec suites.
- **Performance & Efficiency**: Strictly beat the fastest shipping engine on Speedometer 3.x, JetStream 3, and MotionMark 1.3; zero dropped frames at 120–240 Hz; cold start < 150 ms; pre-warmed spare renderer launch < 5 ms; RSS <= 70% of Chromium with full site isolation; energy <= Safari on Apple Silicon.
- **Security & Verification**: Zero C/C++ on the default web-content attack surface; `#![forbid(unsafe_code)]` workspace default with ratcheted `security/unsafe-ledger.toml`; formal proofs (Vest, Verus, Kani, Lean 4, SMT ISLE, Miri/CHERI provenance); >= 2 independent boundary failures for renderer-to-OS escape; external red team & bug bounty clean.
- **Clean-Room Ownership & Zero Nerfs**: Zero forked codebases (`ae-raster`, `ae-gpu` + `ae-shader`, `ae-h2`/`ae-h3`, `ae-a11y` native `NSAccessibility`/`AT-SPI`, and `devtools-ui/` all written from scratch), full device APIs behind permission prompts, pure-safe-Rust XSLT 1.0, un-nerfed MV3 + MV2 blocking `webRequest` + Native Messaging WebExtensions, pure-Rust MVCC storage engine, built-in PDF viewer/print, WebNN, and native `ae-agent` superpowers.
- **Standalone Delivery**: Multi-language `ae-embed` SDK (Rust, C ABI, Swift, Kotlin, Python, TypeScript), standalone headed reference browser `ae-shell`, and high-density `ae-shell-headless` CLI/server.

### Locked Product & Scope Decisions (2026-11-29)

- **Name & prefix**: Aux Engine (`ae-*`), standalone and embedder-agnostic.
- **Platforms**: **1. macOS (arm64 primary)**, **2. Linux (x86-64/arm64)**. Cross-platform traits keep Windows/iOS/Android extensible without architectural rework.
- **Ownership**: Clean-Room Engine (reuse only narrow pure-Rust leaf standards: `rustls`/`aws-lc-rs`, `ICU4X`, `encoding_rs`, `temporal_rs`, `HarfRust`, `Skrifa`/`read-fonts`, `quinn`, `hickory-dns`, `moxcms`, pure-Rust media/image decoders).
- **License**: Dual `MIT OR Apache-2.0`.
- **DRM**: ClearKey built in; full sandboxed CDM process architecture ready for commercial licenses.
- **User-Agent**: Chromium-compatible `User-Agent` + `"AuxEngine"` Client Hints brand (`Sec-CH-UA`), with global/per-site overrides.
- **Telemetry**: Off by default; opt-in privacy-safe only.
- **Safe Browsing**: Optional `UrlReputationDelegate` + OHTTP hash-prefix client, off by default in core, never hard-blocks user override.

### Audited Starting Baseline (2026-11-29)

| Layer | Current State | Evidence / Notes |
| --- | --- | --- |
| Specification | **Accepted** | [SPEC.md](../SPEC.md) locked with zero open placeholders |
| Local toolchain | **Verified** | `rustc 1.99.0`, `cargo 1.99.0` (Edition 2024), `cargo-deny 0.21.0`, `node v26.13.1`, `pnpm 11.28.12`, `python3 3.15.2`, `git 2.56.1` |
| External tools to provision on CI/runners | **Pending** | `cargo-vet`, `cargo-nextest`, `cargo-fuzz`, `cargo-kani`, `verus`, `lean4`, `miri`, pinned WPT/Test262/webref mirrors, pinned macOS & Linux perf lab hardware |
| M0 Workspace Scaffold | **Verified (`N00`)** | Full `cargo xtask verify` passed (`fmt`, `build`, `clippy -D warnings`, 11/11 tests including live macOS Seatbelt-sandboxed `ae-renderer` child via `ae-kernel` spare pool, `cargo-deny`, `unsafe-ledger` 0 violations, `oxlint@1.95.0` + `anti-slop` 0 warnings/errors, `wpt-exclusions` validated) |
| Engine feature crates (M1–M13) | **Planned** | Zero stub crates created; every crate enters `Cargo.toml` only when its owning outcome node begins real implementation |

### Integrated Implementation Evidence (2026-12-02)

These are narrow integrated checkpoints, not final node acceptance:

- **N01 Test262 runner**: merged at `f5e9ecb`; the real async completion protocol merged at `aa69822`. The runner loads upstream Test262 harness files into fresh `ae-js-vm` realms, honors strict/raw/include metadata, executes cases deterministically in parallel, observes async completion through the exact `doneprintHandle`/`print` protocol, and reports unavailable tiers/capabilities as harness errors. Initial upstream Tier 0 baselines were `test/built-ins/Number` **138/340 passed (40.6%)** and `test/built-ins/Promise` **59/732 passed (8.1%)**. Current integrated measurements are Number **247/340 passed (72.6%)**, 16 harness errors; Promise **614/732 passed (83.9%)**, 118 harness errors; and Object **2466/3411 passed (72.3%)**, 266 harness errors. `test/language/statements/try` is **142/201 passed (70.6%)**, 39 harness errors. Tiers 1–3 are correctly reported unavailable for every case; no Tier 0 substitution is used. Progress since: full-corpus chunked measurement infrastructure (300-test chunks, resumable, incremental JSON) established a directional tier0 baseline near 38% with capability gaps dominating failures. Array.prototype completed (`c6714db`): reverse scans (reduceRight/lastIndexOf/findLast/findLastIndex), reverse/fill/copyWithin, keys/values/entries iterators, splice/sort, immutable variants toReversed/toSorted/toSpliced/with. Sparse-array O(1) hole-jumping with event-exact position shifting and full u64 index-domain scans (`e25b709`, `a9e2a00`, `f603395`) — eliminated multi-minute stalls on arrays with length near 2^53. ECMA-262 §21.4 Date implemented (`75b3333`, `f6b4f27`, `f4b316d`): full time model, TZif local-time layer, constructor, 40+ methods — built-ins/Date at 555/610 (91.0%). Object integrity levels implemented (`0e7abad`): freeze/seal/isFrozen/isSealed — Object/freeze 48/53, seal 84/94, isFrozen 58/59, isSealed 32/33; Object/defineProperty at 1125/1131 (99.5%). ES2025 Set methods implemented (`26c9675`): union/intersection/difference/symmetricDifference/isSubsetOf/isSupersetOf/isDisjointFrom with spec-exact GetSetRecord validation and iterator-protocol consumption — measured 132/186 across the seven directories, remaining failures dominated by generator/class syntax dependencies in test harnesses rather than Set logic. Map upsert implemented (`ca7f52f`): getOrInsert 14/14, getOrInsertComputed 19/19 — complete. Directional full-corpus tier0 baseline: ~38% (20289/53223) with harness errors (capability gates) at 25773 — the dominant failure mode is missing capabilities, not semantic bugs. Frontmatter analysis ranks remaining unlocks: destructuring-binding (6637 tests), async-iteration (4969), class (4912), generators (4126), TypedArray (2498); generators and classes additionally gate hundreds of tests across other features because test262 harnesses use that syntax pervasively. Synchronous generators implemented end-to-end (`d65ec5c`, `e32c7e2`, `7bd0736`, `9d69214`): parser (function* declarations/expressions, object/class generator methods, yield/yield*), bytecode (Op::Yield, GeneratorStart boundary, is_generator metadata through image serialization), VM (lazy creation, continuation capture/restore reusing the async serialization, next/return/throw protocol, yield* delegation with full forwarding, spec-exact eager parameter initialization). Generator corpus (language statements/expressions + built-ins GeneratorFunction/GeneratorPrototype) tier0: **484/640 passed (75.6%)**, up from zero; destructuring-of-generator fixed (`9d69214` — exhaustion flag clobbered the running guard). Core try-record lifecycle fixed (`1d176d8`): catch completion pops its record and exception unwinding discards uncapturing records — nested try/catch corruption ("LeaveEnv below the frame entry environment") affected the whole corpus. Cross-unlock confirmed: Set union+intersection 43/57 → 51/57 with generators available. %GeneratorFunction% intrinsic chain implemented (`951329c`): %IteratorPrototype% root, generator function constructor/prototype chain, dynamic construction through the generator Function constructor — built-ins GeneratorFunction+GeneratorPrototype at 79/84, generator corpus to **581/640 (90.8%)**. Supporting semantics landed: const immutability enforced end-to-end (sloppy silent no-op, strict TypeError), named-function-expression inner bindings with immutable self-reference, destructuring hole-path binding without defaults, class method installation with define semantics (writable/non-enumerable/configurable attributes — constructor property no longer enumerable). Async generators implemented end-to-end (`77b88d9`): %AsyncGeneratorFunction% intrinsic chain, spec queue machine (next/return/throw enqueue completion requests returning promises, FIFO draining, yield fulfills head, completion fulfills done:true, abrupt completion rejects, queue drain on completion), await-inside-body dual suspension (launch interception no longer treats async generators as async functions — an async result promise would shadow the generator back-reference in captured continuations), for-await-of compilation (next-call/await/done-value extraction loop). Async-generator corpus (language/statements/async-generator, 110 tests) tier0: **43/110 passed (39%)** from zero, zero harness errors — all cases execute. Remaining: yielded-thenable awaiting (yield Promise.reject semantics implemented but the deferred settle path drops resolution — primitives settle directly), for-await iterator-close awaiting, yield* in async generators, await-as-identifier contextual keyword positions, interleaving-order exactness. Yielded-value awaiting fixed: the settle continuation read the closure target one hop short of the generator object (async-generator corpus 43→50/110). Contextual yield/await reference rejection landed (sync 581→591, async 50→54), empty-pattern RequireCoercible coercion (591→599), yield-in-formal-parameters rejection plus a parser-wide fix for sloppy contextual keywords as property names — `keyword_token_name` routed through `Option::or` whose eagerly-evaluated catch-all `return None` fired before sloppy hits could surface (599→**605/640, 94.5%**). Async iteration completed end-to-end (`956a16d`): Op::GetAsyncIterator implements the ECMA-262 §7.4.2 protocol with sync fallback, %AsyncIteratorPrototype% now exists as a distinct object carrying the @@asyncIterator identity per §27.1.3, and the for-await loop emission key-operand encoding fixed (GetProp keys are registers, not constant indexes — every next/done/value lookup had read garbage). language/statements/for-await-of corpus: **15→110/150 tier0**. Directional full-corpus baseline (frozen binary, 300-test chunks): **47.0% tier0** (24427/52000 aggregated, pre for-await fix). Remaining async gaps: iterator close on break/exception, async yield* delegation, microtask-ordering exactness in async-from-sync continuations. Destructuring member-expression targets implemented (`ca43023`): recursive expression-target destructuring through the Place::{Name,Prop,Super} machinery covers `[x.y] = …`, `{p: x.y} = …`, nested/default/rest/computed forms in assignment and for-of/for-await heads — for-await-of 110→**122/150**, harness errors 31→17. Escaped reserved words now rejected in identifier/binding positions while remaining valid IdentifierNames (`8db21ec`): the lexer surfaces escaped-keyword tokens distinctly and the parser accepts them only in property/method positions — assignment-destructuring 245→**288/368**. Destructuring iterators close on abrupt binding completion with per-element try regions so exceptions from iterator stepping itself correctly skip the close (`fb648dc`). Class static initialization blocks implemented end-to-end (`aebb0e6`) — parser, compiled thunks executed in source order at class definition time, correct interleaving with static fields — plus removal of the stale harness feature gate: language/statements/class 177→197/255, harness errors 38→11. Class/object method names exempted from strict binding-name validation — method names are IdentifierNames, not binding identifiers — class corpus to **205/255**, 11 harness errors. ES2025 iterator helpers implemented end-to-end (`a5be79a`): abstract %Iterator% constructor, lazy map/filter/take/drop helpers below %IteratorHelperPrototype% with unified next dispatch and abrupt-completion closing, reduce/forEach/some/every/find/toArray consumers, Iterator.from, %ArrayIteratorPrototype% rechained below %IteratorPrototype% per §23.1.3 — built-ins/Iterator slice (map+filter+take+toArray, 52 tests) 0→**40/52 tier0**, zero harness errors, Iterator ungated in both the feature table and the capability scanner. Parser-wide ASI fix in the same commit: prefix ++/-- wrongly enforced the postfix-only no-LineTerminator rule, so every `++x` opening a line after ASI was a syntax error corpus-wide — the iterator slice alone gained 15 tests from it (25→40/52). Array.from implemented (`7d7463c` — was entirely absent despite pervasive test262 harness usage): @@iterator consumption and ToLength-clamped array-like fallback with counter-indexed mapping/thisArg — built-ins/Array/from 38/47, iterator slice to 44/52. flatMap implemented (`d670f29`) through GetIteratorFlattenable with persistent inner-iterator state — all ten ES2025 iterator helpers now exist. Known defect: the combined iterator-helpers corpus aborts under parallel runner execution though every test passes individually — a VM stability issue in shared-state or GC under concurrency, not helper logic.
- **N08 JavaScript core**: Promise core merged at `7277476`; capture spans, named groups, Unicode capture names, parser validation, canonicalization, and UTF-16 `hasIndices` spans merged at `8688573` (`7a742ce`). Promise construction, chaining, fulfillment/rejection, thenable assimilation, self-resolution rejection, FIFO microtask draining, snapshots, GC preservation, combinators, `finally`, `try`, `withResolvers`, real species lookup, and `AggregateError` are integrated. `Promise[Symbol.species]` is the correct receiver-returning constructor accessor, intrinsic function `name` is an own configurable property backed by the function object's internal slot, and the focused upstream `Promise/Symbol.species` tier is **5/5 passed**. The exact Object/property model merged at `9b27156` and was extended with exact string/array length keys, canonical key ordering, `ObjectDefineProperties`, entries/values, own-descriptor maps, and `Object.is`. Template substitutions now lex as expressions, uninitialized `let` bindings initialize to undefined, and specification-internal arrays use data-property creation so inherited indexed setters cannot recurse or corrupt Promise/array results. The full Reflect object model merged at `628755d` (`0d11072`): all 13 Reflect methods, sparse property descriptors, symbol-preserving key conversion, `ValidateAndApplyPropertyDescriptor`-style define logic, receiver-aware `[[Set]]`, `construct` with `newTarget`, ordered own keys (integer indices, strings, symbols), attributed array elements with writable length, and `AEJSCEL2` snapshot encoding. The comprehensive internal `CreateDataProperty` object-operation layer merged at `f4bf4d2`: object spread/rest, array literals, rest arrays, iterator-to-list conversion, Promise combinator storage, and Object result-object construction all define own data properties without invoking inherited accessors, while `Object.assign` keeps its spec-correct `[[Set]]` semantics. ECMA-262 RegExp `/v` (unicodeSets) mode merged at `9ccdcd0` (`65be57f`): nested classes, `\\q{...}` string disjunctions, homogeneous `&&`/`--` chains, strict class-set escapes, `\\p`/`\\P` binary/general-category/script properties via ICU4X, the seven properties of strings with generated Unicode emoji sequence data, set algebra with compile-time case folding, and a 45-case Node/V8 differential oracle; focused result 32/32 `ae-regex` tests passed. Direct/indirect `eval` is integrated with the Reflect object model at `5acc172`: direct eval preserves caller variable environments, strictness, `this`, `new.target`, and super permissions; indirect eval uses the global environment; non-string input is returned unchanged; non-constructor native calls reject `new`; `%Function.prototype%` carries the spec `length`/`name` data properties. Upstream `test/built-ins/eval` is **9/10 passed**, with the sole remaining harness error caused by unavailable private class fields. Async functions and `await` are integrated: async declarations/expressions/methods/arrows compile and execute with real frame suspension/resumption through promise reactions; continuations preserve registers, lexical environments, argument stacks, exception/pending-completion state, variable environments, snapshots, and GC movement; `%Function%` and `%AsyncFunction%` dynamic constructors parse independent parameter/body source texts and create global closures. Upstream measurements are `built-ins/AsyncFunction` **17/18 passed** (sole harness error: cross-realm unavailable), `language/expressions/async-function` **83/93 passed**, `language/expressions/async-arrow-function` **58/60 passed**, `language/expressions/await` **18/22 passed** (all 4 remaining harness errors require absent generators or async iteration), and `language/statements/async-function` **71/74 passed**. Remaining failures are primarily shared parameter-environment/mapped-arguments and named-function-expression binding semantics rather than async suspension itself. Generators, modules, `Proxy`, `Date`, `Intl`, and `Temporal` remain absent. RegExp modifiers, JS `/d` indices objects, duplicate named groups in disjoint alternatives, complete array-length redefinition, true arguments exotic objects, and RegExp prototype accessors remain open.
- **N09 live DOM ranges**: merged at `0da2790` (`4c39730`). Documents own live range registries; insertion/removal maintain boundary points and document selection. Focused `ae-dom` result: 26/26 tests passed. Range mutation methods, character-data hooks, `StaticRange`, shadow-DOM selection, and WebIDL range objects remain open.
- **N11 flex/grid auto margins**: merged at `1b0381b` (`a13a06e`). Auto margins retain identity through sizing, consume positive free space before content distribution/alignment, suppress stretch, and handle cross-axis overflow in both flex and grid. Focused geometry result: 107/107 tests passed. Broader flex/grid feature matrices remain incomplete.
- **N14 Web Storage**: primitive merged at `a47f26b` (`c308499`); DOM exposure merged at `81d00c7` and integrated with Promise combinators at `8d6c4cf`. Transactional local/session areas store exact UTF-16 code units, preserve deterministic ordering, enforce quota atomically, copy session areas, expose real `Storage` legacy platform objects, enforce opaque-origin security behavior, and deliver data-only storage events through the DOM-manipulation task queue. Focused integrated results include `ae-runtime` 14/14, `ae-storage` 21/21, and `ae-js-vm` 46/46 at the lane handoff. JS listener callbacks and a DOMException interface object remain outside the current tier.
- **N16 multi-memory Wasm**: merged at `f0b8132` (`ab7dc44`). Indexed linear memories, validated memarg memory indices, per-memory bulk operations, active data initialization, imported memories, cross-memory copies, and non-wrapping 33-bit effective addresses are implemented. Focused `ae-wasm` result: 102/102 tests passed; lane `cargo xtask verify` passed. Fixed-width SIMD merged at `ddce06d` (`37199cb`): all 236 fixed opcodes, vector constants/lanes/shuffle/swizzle, integer/floating arithmetic and conversions, memory forms, validation, globals, locals, parameters/results, and select are implemented. Focused `ae-wasm` result on main: 116/116 tests passed and Clippy is clean; the isolated lane passed full `cargo xtask verify` and 13,072 exact upstream SIMD assertions. Relaxed SIMD remains explicitly unsupported; memory64 and threads remain open. The real upstream WAST executor merged at `db2ac63` (`6b7ee9f`): WAT text is compiled to actual binaries, spectest imports are linked, instances/invocations/globals execute through `ae-wasm`, and the lane measured **19,155/20,887 assertions (91.71%)** across 92 files. Fixed-width SIMD text-format compilation merged at `242d367` (`6b76538`): all 236 fixed-width SIMD mnemonics compile from WAT, lane/memory forms and exact malformed/invalid diagnostics are covered, SIMD floating min/max NaN quieting is corrected, and the upstream fixed-width SIMD suite passes **25,523/25,523 assertions**. Typed function/exception/extern references are now integrated at `dccbd5e` and merged with async main: concrete function-type references are module-type-aware, `ref.func` declaration rules are enforced, typed constant expressions and element items are validated by reference subtyping, non-null locals and tables are rejected or initialized correctly, and the focused `ae-wasm` result is **116/116 tests passed**. Store-linked WebAssembly instances are implemented at `1927858`: function instances have store-wide identity, shared tables preserve cross-instance function references, memories/globals/tables link as store objects, exception tags retain identity across re-exports, and failed instantiation preserves required partial store writes. `linking.wast` is exact at **174/174 directives** and `imports.wast` is exact at **221/221 directives**. Table initializer expressions, concrete typed reference tables, typed element segments, correct declarative-segment dropping, active externref element encoding, `table.init` text-index ordering, indexed validation diagnostics, and constant-expression validation are now integrated. `table.wast` is exact at **46/46 directives**, `br_table.wast` is exact at **188/188 directives**, `ref_is_null.wast` is exact at **22/22 directives**, and `elem.wast` is exact at **161/161 directives**. A fresh broad upstream sweep across all 156 core, multi-memory, exception-handling, reference-type, GC-adjacent, and fixed-width SIMD WAST files measured **47,000/47,332 directives matched** (332 mismatches and zero explicitly unsupported directives), with fixed-width SIMD remaining exact at **25,523/25,523 assertions**. Abstract reference null hierarchies and non-null local initialization are now integrated: `ref_null.wast` is exact at **34/34 directives**, `ref.wast` at **13/13**, and `local_init.wast` at **10/10**. Text alignment malformedness, numeric literal grammar, and binary LEB128 scalar classification have also been corrected: `align.wast` is exact at **165/165 directives**, `const.wast` at **778/778**, `float_literals.wast` at **179/179**, `int_literals.wast` at **51/51**, `i32.wast` at **460/460**, `i64.wast` at **416/416**, and `binary-leb128.wast` improved to **77/91 directives**, and `exports.wast` is exact at **98/98 directives**. Exact mutability, empty-initializer, and contextual unknown-global validation make `global.wast` exact at **124/124 directives**. Contextual implicit/explicit memory-index validation and data identifier diagnostics make `data.wast` exact at **69/69 directives**. Obsolete keyword diagnostics make `obsolete-keywords.wast` exact at **11/11 directives**. Structured block type-use ordering, unnamed block parameters, duplicate else detection, folded-if condition shape, and missing-else type validation make `block.wast` exact at **223/223**, `loop.wast` at **121/121**, and `if.wast` at **245/245**. Text-format local index validation now preserves the spec oracle distinction from indexed binary diagnostics, making `local_get.wast` exact at **36/36**, `local_set.wast` at **53/53**, and `local_tee.wast` at **98/98**. Exact function declaration ordering, duplicate function/local diagnostics, folded end rejection, and contextual missing-type classification make `func.wast` exact at **187/187**. Remaining WAST work includes section-boundary scalar diagnostic precedence, recursion-heavy timeout behavior, recursive type canonicalization, GC struct/array/i31 values, and relaxed SIMD.
- **N14 typed crypto primitives**: merged at `cd7d4fa` (`ec2c2ae`). SHA digests, HMAC, AES-GCM including arbitrary non-empty IVs and truncated tags, HKDF, PBKDF2, Ed25519, and X25519 are implemented as typed primitives with positive and negative test vectors. Focused `ae-storage` result: 20/20 tests passed. This is not yet the WebCrypto WebIDL surface; RSA/ECDSA/AES-CBC/AES-CTR/AES-KW, key import/export, usages, algorithm normalization, and JS exception mapping remain open.
- **N17 HTML-AAM/AccName and agent integration**: merged at `d21b6d3` (`b7e4ffa` on top of the HTML-AAM lane). The accessibility implementation now has broad native HTML-AAM role and AccName coverage, and `ae-agent` preserves distinct role names, heading levels, and owned descriptions through snapshots, outlines, and diffs. Focused results: 47/47 `ae-a11y` and 7/7 `ae-agent` tests passed. Native platform AT integration and full external html-aam/accname corpus execution remain open.
- Full `cargo xtask verify` passed on integrated main after the N11/N09 merges and again after the N17/regex/Object/Number integration sequence; the exact Object-model integration passed all verification gates in `integration-main-object` before merge to `main`; final evidence is rerun after every subsequent integrated merge.

### Cross-Machine Handoff State (2026-12-02)

`main` is at the RegExp-unicodeSets merge with 53/53 `ae-js-vm` tests, 32/32 `ae-regex` tests, and clean clippy on changed crates. Full `cargo xtask verify` **passed all gates** on the Reflect/CreateDataProperty/regex-integrated main at `601714f` (123 test targets green, `target/verify-handoff.log`). All unmerged work is committed on local branches (no git remote exists; use the bundle `../aux-engine-handoff.bundle` or push branches to a remote):

- `lane/n08-eval` (`bfe5ce1`): complete direct/indirect eval, verified in lane; merge requires semantic reconciliation with the Reflect object model in `exec_ops.rs`/`native.rs`, then fix `eval.length` non-configurability, then remove the Test262 eval capability guard.
- `lane/n08-async-await`: WIP commit of async functions/`await` implementation (823+ insertions across syntax/bytecode/VM); state unknown beyond compiling lane tests earlier; dominant remaining Promise harness-error blocker (`await-dictionary`).
- `lane/n16-wast-conformance`: completed and integrated as `dccbd5e`, then merged with async main. The concrete function-type subtype bug, WAT type-use/local handling, memarg diagnostics, large-table trap classification, typed constant expressions, and typed element segments were repaired without weakening SIMD coverage; `ae-wasm` is **116/116** and the integrated main passed full `cargo xtask verify`.
- Number conformance note: the Reflect integration worktree measured Number at 252/340 (up from 247/340) but this has not been remeasured on final main; remeasure Number/Object/Promise after the eval merge.

Upstream conformance corpora are not in the repo or bundle; re-clone and pin them on the new machine: `git clone https://github.com/tc39/test262 /tmp/test262 && git -C /tmp/test262 checkout 380d42b73e4b386bdd4364655ca130b03c3ba735` and `git clone https://github.com/WebAssembly/spec /tmp/aux-wasm-spec-reference && git -C /tmp/aux-wasm-spec-reference checkout bd8d0ce97aec7c9e85cef104c387327a2c4e675b`. Runners take corpus paths as CLI arguments; nothing is hardcoded. After copying the repo, run `git worktree prune` once to drop stale `/tmp` worktree registrations. Obsolete pre-merge scratch diffs are archived under `target/handoff-archive/` for insurance; everything valuable is committed on branches.

Latest upstream WAST conformance measurement (after `0d7bbda`): **47,325/47,325 directives matched across all 156 recursively-discovered `.wast` files - the upstream WebAssembly core corpus is fully exact, including all binary malformed/invalid diagnostic precedence.** Constant expressions decode through a typeless structural scan before validation, matching the reference decoder's ordering. Exact suites include binary-leb128, custom, data, call, utf8-invalid-encoding, unreached-invalid, simd_load, call_indirect, return_call_indirect, type-rec, type-equivalence, annotations, token, comments, names, instance, elem, table, linking, imports, global, exports, select, br_table, align, simd_align, const, int/float literals, i32/i64, memory_grow, table_grow, ref/ref_null/ref_func/ref_is_null, local_init, start, if/block/loop/br/func, and fixed-width SIMD (25,523/25,523 assertions). `cargo xtask verify` passes all gates at every commit. Post-core progress: relaxed SIMD merged at `f0dd0cb` — all 20 `0x100..0x113` opcodes with upstream's deterministic choices (swizzle/truncation/min-max/laneselect/q15mulr alias strict semantics, unfused madd/nmadd, wrapping i8-pair dot products); the constant-expression scan mirrors decoder coverage and corpus conformance stayed exact. GC reference values are underway: `i31ref` with `ref.i31`/`i31.get_s`/`i31.get_u`/`ref.eq` merged at `18023d5`, and struct values (`struct.new`, `struct.new_default`, `struct.get`/`_s`/`_u`, `struct.set`) merged at `63426e5` with store-arena object identity, packed `i8`/`i16` field storage, null traps matching upstream's exact messages, and WAT struct field-name resolution. Core array values (`array.new`, `array.new_default`, `array.new_fixed`, `array.get`/`_s`/`_u`, `array.set`, `array.len`) merged at `88efaa6` with the same arena identity, bounds/null traps in upstream's exact words, and packed element storage. GC bulk array forms (`array.new_data`/`new_elem`/`fill`/`copy`/`init_data`/`init_elem`) merged at `0ec43ba` with data/element segment integration, upstream's direction-aware overlap copy, and segment-kind trap discrimination. Extern/any conversions merged at `3163766` with correct hierarchy-tagged null re-tagging. Runtime type tests and casts (`ref.test`, `ref.cast`) merged at `149ebc4` with structural runtime type identity: GC objects carry canonical type keys, a store-wide transitive supertype closure resolves indexed type matches soundly across modules, and abstract targets test hierarchy membership. `br_on_cast`/`br_on_cast_fail` merged at `7f56322` with upstream's diff-type validation, completing the GC reference instruction surface. Remaining Wasm milestones: memory64 and threads/atomics.

Handoff order of operations completed through the WAST lane: eval merged semantically, async/`await` merged at `5dae8e4`, typed-reference/WAST execution merged afterward, and full `cargo xtask verify` passed on the resulting integrated main. Object exact string/array length-key work is already present through the Object-model integration (`99192fc` is the integrated equivalent of transferred `8f59cfe`). Future conformance work should remeasure Number/Object/Promise after additional object/arguments fixes and should attack cross-module Wasm linking/sharing, GC reference values, exact scalar diagnostics, and relaxed SIMD rather than reintegrating already-merged lanes.

---

## 2. Executable Dependency Graph

**Legend:** Solid arrows (`-->`) = hard implementation prerequisite (interface, schema, or core runtime required to write code). Dashed arrows (`-.->`) = integrated acceptance prerequisite (implementation proceeds in parallel against stable contracts; final gate requires integration).

```mermaid
flowchart TD
  N00["N00: M0 Workspace, IPC, Sandbox & CI Ratchets"]
  N01["N01: M0 Specgen, WPT/Test262 Runners & Differential Oracles"]

  N02["N02: M1 URL (Verus), Encoding & Core Networking (TLS/QUIC/H1-H3)"]
  N03["N03: M1 HTML5, FastPath, Quirks, XML & Safe XSLT 1.0"]
  N04["N04: M1 CSS Syntax, Values, Selectors 4 & Serial Style"]
  N05["N05: M1 Text (HarfRust/Skrifa/ICU4X) & Block/Inline Layout"]
  N06["N06: M1 Clean-Room GPU HAL (ae-gpu/ae-shader) & Hybrid Raster"]

  N07["N07: M2 Dual-Region Unified GC & 32 GB Heap Sandbox"]
  N08["N08: M2 JS Frontend, Bytecode, Tier 0 Asm VM, Annex B & Regex"]
  N09["N09: M2 WebIDL Codegen, Event Loop & Core DOM"]

  N10["N10: M3 Forms, Editing, Selection, OS IME & Off-Thread Compositor"]
  N11["N11: M4 Parallel Style, Modern CSS, Full LayoutNG & Fragmentation"]
  N12["N12: M5 Site Isolation, OOPIFs, Partitions & Un-Nerfed WebExtensions"]

  N13["N13: M6 Shared ae-codegen (e-graph/SMT-ISLE) & 4-Tier JS JIT"]
  N14["N14: M7 Pure-Rust MVCC Storage, Workers, BFCache & Full Device APIs"]
  N15["N15: M8 Per-Site Decoders, Hardware Media, Audio, WebRTC, WebGPU, WebNN & PDF"]
  N16["N16: M9 Complete Wasm + Unified GC + JS-Wasm Cross-Inlining"]

  N17["N17: M10 Owned Native A11y (NSAccessibility/AT-SPI) & Native DevTools"]
  N18["N18: M11 Standalone Multi-Lang SDK (ae-embed) & Reference Shells"]
  N19["N19: M12 Agent-Native Semantic Tree, Quiescence, CoW Fork & Replay"]
  N20["N20: M13 Formal Proof Closure, PGO/BOLT Tuning & Red Team"]
  N21["N21: M13 North-Star Graduation & 1.0 Daily-Driver Certification"]

  N00 --> N01
  N00 --> N02
  N00 --> N03
  N00 --> N04
  N00 --> N05
  N00 --> N06
  N00 --> N07
  N00 --> N13

  N01 -. oracle gate .-> N02
  N01 -. oracle gate .-> N03
  N01 -. oracle gate .-> N04
  N01 -. oracle gate .-> N05
  N01 -. oracle gate .-> N06

  N03 --> N09
  N04 --> N05
  N04 --> N11
  N05 --> N06
  N05 --> N11
  N07 --> N08
  N08 --> N09
  N07 --> N09

  N06 --> N10
  N09 --> N10
  N09 --> N11
  N02 --> N12
  N09 --> N12
  N10 --> N12

  N08 --> N13
  N09 -. DOMJIT .-> N13
  N02 --> N14
  N09 --> N14
  N06 --> N15
  N02 --> N15
  N10 --> N15
  N07 --> N16
  N13 --> N16

  N10 --> N17
  N11 -. full geometry .-> N17
  N12 -. OOPIF stitching .-> N17

  N12 --> N18
  N17 --> N18
  N14 --> N19
  N17 --> N19
  N18 -. SDK surface .-> N19

  N11 --> N20
  N12 --> N20
  N13 --> N20
  N14 --> N20
  N15 --> N20
  N16 --> N20
  N18 --> N20
  N19 --> N20
  N20 --> N21
```

### Critical Path Analysis

1. **Longest serial engineering spine**: `N00` -> `N07 (Dual-Region Unified GC & 32 GB Cage)` -> `N08 (Tier 0 JS VM)` -> `N13 (Unified ae-codegen + 4-Tier JIT)` -> `N16 (Wasm + JS-Wasm Cross-Inlining)` -> `N20 (Formal Closure & Tuning)` -> `N21 (Graduation)`.
2. **Second parallel critical spine**: `N00` -> `N04/N05 (Style + LayoutNG)` -> `N09 (DOM)` -> `N10 (Interactive + Compositor)` -> `N11 (Full LayoutNG + Fragmentation)` + `N12 (OOPIFs + Extensions)` -> `N17/N18/N19` -> `N20` -> `N21`.
3. **Biggest parallelism unlocks**: Locking `ae-base`, `ae-ipc-schema`, and `ae-specgen` in `N00`/`N01` unlocks **7 simultaneous independent workstreams** (Networking, HTML/XML/XSLT, CSS/Style, Text/Layout, Bare-Metal GPU/Raster, Unified GC/JS, and Compiler Backend `ae-jit-masm`/`ae-codegen`) with zero cross-lane file conflicts.

---

## 3. Requirement-to-Node Coverage Table

Every section of [SPEC.md](../SPEC.md) is mapped to explicit owner nodes:

| SPEC Section | Requirement Area | Owner Node(s) | Final Gate Node |
| --- | --- | --- | --- |
| §1 | North-star WPT, Test262, Speedometer, JetStream, MotionMark, RSS, energy, security | `N01`, `N13`, `N15`, `N20` | `N21` |
| §4 | Process topology, spare pool, OS sandboxes (macOS/Linux), capability IPC, 32 GB heap cage, Spectre/CFI | `N00`, `N07`, `N12`, `N13` | `N20`, `N21` |
| §5 | Tier 0/1/2 memory safety, unsafe ledger ratchet, Vest/Verus/Kani/Lean 4/SMT/CHERI proofs | `N00`, `N02`, `N07`, `N13`, `N15` | `N20` |
| §6 | HTTP/1.1, clean-room `ae-h2`/`ae-h3`, QUIC, TLS/PQ, DNS, ORB, Fetch, cache, cookies, proxies, OHTTP hook | `N02`, `N12` | `N21` |
| §7 | `ae-specgen`, HTML5 + SIMD + preload + `HTMLFastPathParser`, Quirks, CSS3/Selectors4, URL, Encoding, XML/XSLT 1.0 | `N01`, `N02`, `N03`, `N04` | `N21` |
| §8 | WHATWG Event Loop, microtasks, rendering loop, `WindowProxy`, OOPIF history, BFCache, prerender, `StoragePartition` | `N09`, `N12`, `N14` | `N21` |
| §9 | Dual-Region Unified GC (`ae-gc`), SoA `NodeSlot`, `Gc<'gc, T>`, WebIDL + DOMJIT, full DOM | `N07`, `N09`, `N13` | `N21` |
| §10 | Parallel Stylo-class restyle, `:has`, `@scope`, container queries, anchors, animations, Oklch Auto Dark Mode | `N04`, `N11` | `N21` |
| §11 | 4-pillar LayoutNG (`ConstraintSpace`, `ExclusionSpace`, `BreakToken`, `FragmentTree`), all contexts, fragmentation | `N05`, `N11` | `N21` |
| §12 | HarfRust, Skrifa, ICU4X, optimal line breaking (`pretty`/`balance`), color fonts, sandboxed WOFF2 | `N05`, `N15` | `N21` |
| §13 | PaintNG cached display lists, clean-room hybrid `ae-raster`, bare-metal `ae-gpu`/`ae-shader`, compositor, HDR/VRR | `N06`, `N10`, `N15` | `N21` |
| §14 | 4-tier JS VM + `ae-codegen`, NaN-boxed + compressed slots, DOMJIT, Annex B, Intl/Temporal, dual Regex | `N08`, `N13` | `N21` |
| §15 | 3-tier Wasm (IPInt, baseline, `ae-codegen`), Wasm GC, SIMD, threads, exceptions, JSPI, JS↔Wasm inlining | `N16` | `N21` |
| §16 | Per-site decoders, hardware video/audio, `rav1d`, Web Audio + PCM tap, WebRTC, WebGL/WebGPU, WebNN, PDF | `N15` | `N21` |
| §17 | Workers/Worklets, pure-Rust MVCC `ae-storage-kv` + CoW overlays, IndexedDB/OPFS, full device APIs, WebExtensions | `N12`, `N14` | `N21` |
| §18 | Forms, customizable `<select>`, `contenteditable`, `EditContext`, Selection, OS IME, DnD, Find-in-Page | `N10` | `N21` |
| §19 | Renderer a11y tree, AccName/AAM, OOPIF stitching, owned `NSAccessibility` & `AT-SPI` adapters | `N17` | `N21` |
| §20 | CDP, WebDriver BiDi & Classic, Perfetto tracing, owned native Aux Engine DevTools UI | `N17` | `N21` |
| §21 | Standalone `ae-embed` (Rust, C ABI, Swift, Kotlin, Python, TS), `ae-shell`, `ae-shell-headless` | `N18` | `N21` |
| §22 | `ae-agent`: semantic tree/outline/diff, quiescence actor, atomic snapshots, CoW fork, cold snapshot, provenance, WebMCP, replay | `N19` | `N21` |
| §23–§24 | Perf lab, PGO/LTO/BOLT, SIMD, Fuzzilli/Domato/cargo-fuzz farm, differential Chromium/Gecko/V8 oracles, red team | `N01`, `N20` | `N21` |

---

## 4. Outcome Node Registry

### N00 — M0 Workspace, Core Primitives, IPC, Sandbox & CI Ratchets
- **State**: `accepted` (bootstrapped and verified via `cargo xtask verify` on 2026-11-29; commit `3eed331`)
- **Requirements covered**: §4 (process skeleton, macOS/Linux sandbox, capability IPC), §5 (Tier 0/1/2 policy, unsafe ledger), §29 (anti-slop CI gates)
- **Implementation prerequisites**: None
- **Scope**: Workspace `Cargo.toml` with strict Rust 2024 lints, `crates/ae-base`, `crates/ae-ipc-schema`, `crates/ae-ipc`, `crates/ae-sandbox`, `crates/ae-kernel`, `crates/ae-renderer`, `crates/ae-testing`, `xtask`, `security/unsafe-ledger.toml`, `deny.toml`, `wpt-exclusions.toml`, `.github/workflows/ci.yml`, `oxlint` + `anti-slop` plugin.
- **Ownership**: Integrator (baseline commit)
- **Acceptance**: `cargo xtask verify` passes cleanly; real Seatbelt-sandboxed `ae-renderer` spawns via `ae-kernel`'s spare pool on macOS, proves sandbox rejects forbidden filesystem read, completes typed `InitRenderer` → `AssignSite` → `Ping`/`Pong` → `Shutdown` IPC round-trip, and exits 0.
- **Resources**: Local macOS arm64 + GitHub Actions macOS/Linux runners.
- **Effort / confidence**: Small, high confidence.

### N01 — M0 Specgen, WPT/Test262 Runners & Differential Oracles
- **State**: `active` (Wave 1 checkpoint merged from `lane/n01-specgen-oracles` @ `5154090` after independent adversarial verification; full acceptance awaits pinned upstream CI mirrors & real reference oracle binaries)
- **Requirements covered**: §1 (test infrastructure), §7 (`ae-specgen`), §24 (WPT, Test262, html5lib, differential oracles, fuzz farm harnesses)
- **Implementation prerequisites**: `N00` (`ae-base`, `ae-testing`, `xtask`)
- **Scope**: `crates/ae-specgen` ingesting pinned `webref` + WHATWG HTML/URL/ARIA tables; `ae-testing` drivers for WPT (`wpt.fyi` output + per-directory ratchet), Test262, `html5lib-tests`, Wasm spec suite, Chromium/Gecko/V8 differential runner, Perf lab telemetry schema, and `cargo-fuzz` + Vest decoder verification harness.
- **Ownership**: `crates/ae-specgen/`, `crates/ae-testing/`, `tools/oracles/`, `fuzz/`
- **Acceptance**: `ae-specgen` deterministically generates sample HTML/CSS/WebIDL/AAM tables with zero diffs across runs; WPT/Test262/html5lib smoke harness executes and emits ratchet-verified JSON reports.
- **Resources**: Pinned spec mirrors (`webref`, WPT, Test262, html5lib), Chromium/Gecko/V8 oracle binaries in CI.
- **Effort / confidence**: Medium, high confidence.

### N02 — M1 Formally Verified URL, Encoding & Clean-Room Core Networking
- **State**: `verified` (checkpoint merged from `lane/n02-url-encoding-net` @ `1d69f25`. Full WPT `/fetch`, a 24-hour fuzz run, and executed Verus proofs are still open.)
- **Requirements covered**: §5 (Verus URL proof), §6 (HTTP/1.1, clean-room `ae-h2`/`ae-h3`, QUIC, TLS/PQ, DNS, Fetch, ORB, cache, cookies, proxies, UA/Client Hints, optional OHTTP reputation hook)
- **Implementation prerequisites**: `N00` (`ae-base`, `ae-ipc-schema`, `ae-ipc`)
- **Acceptance prerequisites**: `N01` (WHATWG URL, Encoding, WPT `/fetch`, `/cors`, `/url` suites)
- **Scope**: `crates/ae-url` (with Verus proofs), `crates/ae-encoding`, `crates/ae-net` (HTTP/1.1, clean-room HTTP/2 & HTTP/3 over `quinn`, `rustls`+`aws-lc-rs`, `hickory-dns`, RFC 9111 double-keyed cache, RFC 6265bis + CHIPS + Storage Access API, ORB, CSP/CORS, system proxy + sandboxed PAC, WebSocket/WebTransport/SSE).
- **Ownership**: `crates/ae-url/`, `crates/ae-encoding/`, `crates/ae-net/`
- **Acceptance**: 100% WHATWG URL & Encoding tests; Verus proof green for `ae-url`; WPT `/fetch`, `/cors`, `/websockets` at or above best shipping engine; zero panics under 24h `cargo-fuzz`.
- **Effort / confidence**: Large, high confidence.

### N03 — M1 HTML5, FastPath Parser, Quirks, XML & Pure-Rust XSLT 1.0
- **State**: `verified` (checkpoint merged from `lane/n03-html-xml-xslt` @ `41aa56d`. html5lib tree, tokenizer, and serializer corpora passed on the lane. Full WPT `/xslt` and the OASIS corpus are not vendored. `format-number` has no locale data. `key()` indexes the source document only.)
- **Requirements covered**: §7 (HTML5 tokenizer/tree builder, SIMD scanner, speculative preload scanner, `HTMLFastPathParser`, Declarative Shadow DOM, Quirks Mode, XML/XHTML, pure-safe-Rust XSLT 1.0)
- **Implementation prerequisites**: `N00` (`ae-base`), `N01` (`ae-specgen` HTML tables)
- **Acceptance prerequisites**: `N01` (`html5lib-tests`, WPT `/html/syntax`, `/quirks`, `/xslt`)
- **Scope**: `crates/ae-html`, `crates/ae-xml`, `crates/ae-xslt` (all Tier 0 `#![forbid(unsafe_code)]` except optional SIMD leaf in `ae-base`).
- **Ownership**: `crates/ae-html/`, `crates/ae-xml/`, `crates/ae-xslt/`
- **Acceptance**: 100% `html5lib-tests` tokenizer + tree-builder + serializer; 100% WPT `/quirks`; `HTMLFastPathParser` >= 5x faster than full tree builder on Speedometer fragment bench with 100% differential equivalence; pure-Rust XSLT passes WPT `/xslt` & OASIS corpus.
- **Effort / confidence**: Medium-Large, high confidence.

### N04 — M1 CSS Syntax, Typed Values, Selectors 4 & Serial Cascade
- **State**: `verified` (checkpoint merged from `lane/n04-css-style` @ `0ed864a`. The 12 cascade findings are fixed on the lane and its verify passed. Container, style, and scroll queries still need a layout engine. Full WPT CSS suites were not run.)
- **Requirements covered**: §7 (CSS Syntax 3, typed values, compiled Selectors 4), §10 (cascade, layers, `@scope`, nesting, custom properties, initial serial restyle)
- **Implementation prerequisites**: `N00` (`ae-base`), `N01` (`ae-specgen` CSS tables)
- **Acceptance prerequisites**: `N01` (WPT `/css/css-syntax`, `/css/selectors`, `/css/css-cascade`)
- **Scope**: `crates/ae-css`, initial `crates/ae-style` (cascade, rule tree, Bloom filters, computed value structs, shared immutable stylesheet arcs, shared UA stylesheet).
- **Ownership**: `crates/ae-css/`, `crates/ae-style/`
- **Acceptance**: WPT `/css/css-syntax`, `/css/selectors`, `/css/css-cascade`, `/css/css-variables` at or above best shipping engine; differential CSS parsing against Stylo/Chromium clean.
- **Effort / confidence**: Large, high confidence.

### N05 — M1 Text Engine & Initial LayoutNG (Block + Inline)
- **State**: `verified` (checkpoint merged from `lane/n05-layout` @ `f9dff0d`. Block, inline, and float geometry tests passed on the lane. Flex, grid, tables, positioning, and the WPT/CSS2 reftest suites are still open.)
- **Requirements covered**: §11 (4-pillar `ConstraintSpace`/`ExclusionSpace`/`BreakToken`/`FragmentTree`, flat `InlineItems`, Block + Inline + Floats), §12 (`HarfRust`, `Skrifa`, `ICU4X`, fallback, optimal line breaking, color fonts)
- **Implementation prerequisites**: `N00`, `N04` (computed style struct contract)
- **Acceptance prerequisites**: `N01` (CSS2 + `css-text` reftest harness), `N06` (CPU rasterizer for reftests)
- **Scope**: `crates/ae-text`, initial `crates/ae-layout` (4-pillar architecture + Block/Inline/Float formatting contexts + font discovery via CoreText/fontconfig).
- **Ownership**: `crates/ae-text/`, `crates/ae-layout/`
- **Acceptance**: CSS2 block/inline/float reftests and WPT `/css/css-text` at or above best shipping engine; zero layout panics under Domato fuzzing.
- **Effort / confidence**: Large, medium-high confidence.

### N06 — M1 Clean-Room Bare-Metal GPU HAL, Shader Compiler & Hybrid Rasterizer
- **State**: `verified` (checkpoint merged from `lane/n06-shader-gpu-raster` @ `019068e`. Live Metal golden on this Mac matched the CPU rasterizer at 0 LSB. Vulkan graphics and texture submission still return unsupported. No Vulkan hardware ran here. No naga differential.)
- **Requirements covered**: §13 (PaintNG display lists, clean-room hybrid `ae-raster` Tier A instanced + Tier B sparse-strip/compute + deterministic CPU raster, clean-room bare-metal Metal 3/4 & Vulkan 1.3 `ae-gpu`, clean-room `ae-shader` WGSL/GLSL → MSL/SPIR-V, `moxcms` HDR/P3)
- **Implementation prerequisites**: `N00` (`ae-base`, `ae-ipc-schema`, `ae-ipc`)
- **Acceptance prerequisites**: `N05` (`FragmentTree` display-list feeding), `N01` (pixel diff oracle)
- **Scope**: `crates/ae-shader`, `crates/ae-gpu`, `crates/ae-raster`, `crates/ae-paint`.
- **Ownership**: `crates/ae-shader/`, `crates/ae-gpu/`, `crates/ae-raster/`, `crates/ae-paint/`
- **Acceptance**: Deterministic CPU rasterizer produces bit-identical output across Apple Silicon and Linux x86-64; Metal 3/4 and Vulkan 1.3 GPU backends match CPU golden pixels within <= 1 LSB; `ae-shader` passes differential validation against `naga` on WGSL/GLSL corpus.
- **Effort / confidence**: Very Large, medium confidence (shader compiler + Metal/Vulkan HAL validation).

### N07 — M2 Dual-Region Unified GC & 32 GB Heap Sandbox
- **State**: `verified` (checkpoint merged from `lane/n07-gc-cage` @ `f8aee93`. `cargo xtask verify` passed on the lane. Acceptance is still open: executed Verus, Miri/TSan, and a real sub-0.5 ms p99 measurement.)
- **Requirements covered**: §4 (32 GB shift-by-3 compressed cage, External Pointer Table, Trusted Space), §5 (Verus GC & cage safety proofs), §9 (`ae-gc`: nursery scavenger + Immix/LXR mark-region, concurrent SATB marking, compile-time `Gc<'gc, T>`, auto write barriers, ephemerons/WeakRef, snapshots)
- **Implementation prerequisites**: `N00` (`ae-base`, `security/unsafe-ledger.toml`)
- **Scope**: `crates/ae-gc` (Tier 2 runtime crate with Verus + Kani harnesses + Miri/HWASan stress suite).
- **Ownership**: `crates/ae-gc/`
- **Acceptance**: Sub-0.5 ms p99 STW pauses under allocation stress; Verus proofs pass for tri-color SATB invariants & External Pointer Table type safety; Miri/ASan/TSan/Loom clean; verified 32 GB virtual reservation and > 8 GB live-heap allocation without OOM.
- **Effort / confidence**: Large, medium confidence (formal concurrency proofs + low-pause tuning).

### N08 — M2 JS Frontend, Bytecode, Tier 0 Assembly Interpreter, Annex B & Regex
- **State**: `verified` (checkpoint merged from `lane/n08-js` @ `30746df`. Interpreter, parser, bytecode, regex, and the arm64 dispatch emitter are in. Test262 was not run. BigInt literals and integer arithmetic are in (`lane/n08-bigint` @ `ccf50a3`). Mixing a BigInt with a Number throws a TypeError, and division by zero throws a RangeError. The `BigInt` global and `BigInt.asIntN`/`asUintN` are in (`lane/n08-bigint-global` @ `ed9f4c1`). `BigInt(1.5)` is a RangeError and `new BigInt` is a TypeError. BigInt wrappers and `BigInt.prototype` are in (`lane/n08-bigint-prototype` @ `2857f69`). Primitive and boxed receivers support `valueOf`, `toString` in every radix from 2 through 36, and decimal `toLocaleString` under ECMA-262. JSON serialization honors `toJSON` before rejecting a BigInt. Current and legacy realm snapshots restore with a rooted BigInt prototype. Ordinary `Map` objects are in (`lane/n08-map` @ `3e238fb`). `set`, `get`, `has`, `delete`, `clear`, `size`, `forEach`, and key, value, and entry iterators follow ECMA-262. `+0` and `-0` are one key, `NaN` matches `NaN`, and object keys match by identity. A snapshot taken before `Map` still restores. Ordinary `Set` objects are in (`lane/n08-set` @ `eff2448`). `add`, `has`, `delete`, `clear`, `size`, `forEach`, and value and entry iterators follow ECMA-262. `keys`, `values`, and `@@iterator` are one function. `+0` and `-0` are one value, and the stored value is `+0`, for both `Map` and `Set`. `NaN` matches `NaN`, and object values match by identity. A snapshot taken before `Set` still restores. `Array.prototype.find`, `findIndex`, `some`, `every`, and `at` are in (`lane/n08-array` @ `8081a97`). Predicate methods skip holes. `at` follows ToAbsoluteIndex. `Array.prototype.flat` and `flatMap` are in (`lane/n08-flat` @ `80f5c0f`). `flat` defaults to one level. A negative depth flattens nothing. Holes are skipped. `flatMap` maps, then flattens one level. A cyclic array at infinite depth is a `RangeError`. `WeakMap` objects are in (`lane/n08-weakmap` @ `cd40582`). `delete`, `get`, `has`, `set`, `getOrInsert`, and `getOrInsertComputed` follow ECMA-262. Entries are ephemerons, so a value stays reachable only while its key does. Object keys match by identity. An unregistered symbol is a key, and `Symbol.for` is not. `getOrInsertComputed` overwrites with the callback return. A snapshot restores each map, and a snapshot taken before `WeakMap` still restores. `WeakSet` objects are in (`lane/n08-weakset` @ `855d37b`). `add`, `delete`, and `has` follow ECMA-262. Membership is an ephemeron whose value is the member, so a value stays reachable only while something else keeps it alive. Object values match by identity. An unregistered symbol is a value, and `Symbol.for` is not. A snapshot restores each set, and a snapshot taken before `WeakSet` still restores. `ArrayBuffer`, `DataView`, and typed arrays are in (`lane/n08-typedarray` @ `fb935c0`). The eleven element kinds include `BigInt64Array` and `BigUint64Array`. Constructors require `new`. Typed arrays are little-endian. `DataView` selects endianness per call. A resizable buffer keeps `maxByteLength`. `transfer` detaches the source and moves the bytes. Integer indexes follow the exotic object rules. A snapshot restores each attached buffer, and collection releases a dead buffer's bytes. `keys` and `entries` are in (`lane/n08-ta-methods` @ `f4a6402`). A detached buffer throws when the iterator is created and on the next step. `map`, `filter`, `reduce`, `reduceRight`, `sort`, `find`, `findIndex`, `some`, `every`, `from`, and `of` are in (`lane/n08-ta-methods` @ `eb8388c`). A throwing comparator leaves the array unchanged, and `-0` sorts before `+0`. `@@species` is absent, so `map`, `filter`, `slice`, and `subarray` use the receiver's constructor. `findLast`, `findLastIndex`, `lastIndexOf`, `copyWithin`, `toReversed`, `toSorted`, and `with` are in (`lane/n08-ta-methods` @ `99c4d8e`). `toReversed`, `toSorted`, and `with` use the built-in constructor for the same element type. An overlapping `copyWithin` keeps the original bytes. Number constructor constants are in and negative BigInt bitwise operations use infinite two's-complement semantics (`lane/n08-core-semantics` @ `98b22b3`). `Number.MIN_VALUE` is the smallest denormalized value, and the constants are non-writable, non-enumerable, and non-configurable. Switch statements are breakable targets, labeled switches resolve labeled breaks, and unlabeled continues inside a switch target the enclosing loop (`lane/n08-switch-break` @ `fe4eddd`). `SharedArrayBuffer` and `Atomics` are absent. `Intl.NumberFormat` remains open. Modules, async, generators, and most web builtins are still absent.)
- **Requirements covered**: §14 (streaming lexer/parser, lazy preparse, register bytecode, `ae-jit-masm` threaded arm64/x86-64 interpreter, NaN-boxed `JsValue` + compressed slots, shapes, ICs, builtins, Annex B + `IsHTMLDDA`, `ICU4X` Intl, `temporal_rs`, dual backtracking+linear `ae-regex`, Realm heap snapshot)
- **Implementation prerequisites**: `N07` (`ae-gc`)
- **Acceptance prerequisites**: `N01` (Test262 + V8/JSC differential harness)
- **Scope**: `crates/ae-js-syntax`, `crates/ae-js-bytecode`, `crates/ae-jit-masm`, `crates/ae-js-vm`, `crates/ae-regex`.
- **Ownership**: `crates/ae-js-syntax/`, `crates/ae-js-bytecode/`, `crates/ae-jit-masm/`, `crates/ae-js-vm/`, `crates/ae-regex/`
- **Acceptance**: Test262 **>= 99.5%** in Tier 0 interpreter (100% Stage 4 + 100% Annex B); Realm boot from CoW snapshot < 2 ms; `ae-regex` linear automaton equivalence verified + zero catastrophic backtracking on ReDoS corpus.
- **Effort / confidence**: Very Large, high confidence.

### N09 — M2 WebIDL Codegen, WHATWG Event Loop & Dual-Region SoA DOM
- **State**: `verified` (checkpoint merged from `lane/n09-dom` @ `ad4b245`. WebIDL descriptors, SoA DOM, shadow attach, custom elements, capture/bubble, mutation records, and the microtask checkpoint are in. WPT was not run. Popover, dialog, rendering updates, and HTML insertion steps are still absent.)
- **Requirements covered**: §8 (WHATWG Event Loop, microtasks, rendering loop, `WindowProxy`), §9 (`ae-webidl` bindings + DOMJIT descriptors, `ae-dom` SoA `NodeSlot` tables, Shadow DOM, Custom Elements, Events, MutationObserver, Popover, `<dialog>`, `document.all`)
- **Implementation prerequisites**: `N01` (`ae-specgen`), `N03` (`ae-html`), `N07` (`ae-gc`), `N08` (`ae-js-vm`)
- **Scope**: `crates/ae-webidl`, `crates/ae-runtime`, `crates/ae-dom`.
- **Ownership**: `crates/ae-webidl/`, `crates/ae-runtime/`, `crates/ae-dom/`
- **Acceptance**: WPT `/dom`, `/html/webappapis`, `/shadow-dom`, `/custom-elements` at or above best shipping engine; zero JS↔DOM wrapper allocations verified in heap profiler.
- **Effort / confidence**: Very Large, high confidence.

### N10 — M3 Forms, Editing, Selection, OS IME & Off-Main-Thread Compositor
- **State**: `verified` (checkpoint merged from `lane/n10-compositor` @ `d21110b`. Tile compositor, form data set, selection, and the IME session state machine are in. One offscreen Metal frame passed. AppKit IME, CALayer, IOSurface, Wayland, contenteditable, drag-and-drop, clipboard, and find-in-page are still absent. The 120 Hz counter is scheduler accounting, not a display trace.)
- **Requirements covered**: §13 (`ae-compositor`, tiling, off-main-thread scroll/pinch/animations, macOS `CALayer`/`IOSurface` & Linux Wayland delegated surfaces, VRR scheduler), §18 (forms, customizable `<select>`, `contenteditable`, `EditContext`, Selection/Range, `NSTextInputClient`/IBus IME, DnD, clipboard, Find-in-Page)
- **Implementation prerequisites**: `N06` (`ae-paint`/`ae-raster`/`ae-gpu`), `N09` (`ae-dom`/`ae-runtime`)
- **Scope**: `crates/ae-compositor`, editing/forms/IME modules in `crates/ae-dom`.
- **Ownership**: `crates/ae-compositor/`, `crates/ae-dom/src/editing/`, `crates/ae-dom/src/forms/`, `crates/ae-dom/src/ime/`
- **Acceptance**: WPT `/editing`, `/selection`, `/html/semantics/forms` at or above best shipping engine; zero dropped frames at 120 Hz on scroll corpus on macOS and Linux.
- **Effort / confidence**: Large, medium-high confidence.

### N11 — M4 Parallel Style, Modern CSS, Full LayoutNG & Unified Fragmentation
- **State**: `verified` (checkpoint merged from `lane/n11-layout` @ `5f2fc5e`. Flex, explicit grid, fixed and auto tables, a size container query, and a two-fragmentainer break are in. Block, inline, and float formatting remain. Absolute positioning for out-of-flow boxes with definite insets or a stretch size is in from `lane/n11-absolute` @ `5af1858`. The containing block is the padding edge of the nearest non-static ancestor, or the layout root. Static position for a direct block-level child with a definite size is in from `lane/n11-static` @ `5b877a6`. A missing static position stays unsupported. A definite `min-*` or `max-*` on a size that already solves is applied from `lane/n11-minmax` @ `9a714a5`. Max is applied first, then min, so min wins when it is greater. A stretch that is already larger than `min-width` stays at that stretch. Inline shrink-to-fit for `width: auto` is in from `lane/n11-shrink` @ `c1ac9bb`. A stretch stays a stretch. A definite width does not shrink. Auto margins on a shrink-to-fit axis become 0. Auto margins on a definite-size static-position axis become 0, and the recorded static position fills that axis (`lane/n11-automargin` @ `310b7e9`). A specified margin stays. A missing static position stays unsupported and is not placed at 0. Block-axis shrink-to-fit for plain block containers is in from `lane/n11-bshrink` @ `eea875e`. Fixed boxes share it. Nested absolute and fixed boxes can use hypothetical positions recorded by normal-flow static block ancestors (`lane/n11-nested-absolute` @ `42b95cf`). The static parent direction chooses the inline edge, and the containing block direction resolves overconstraints. Inline-level boxes, flex, grid, and table items, and floats stay unsupported. Fixed boxes place against the root padding edge through the same solver (`lane/n11-fixed` @ `605bd1e`). A fixed box inside a relative, absolute, or fixed ancestor still uses the root. Transform and filter containing blocks are not modeled. Sticky, an absolute or fixed layout root, subgrid, multicol, ruby, MathML, and WPT parity are still absent.)
- **Requirements covered**: §10 (parallel Stylo-class restyle, `:has`, container queries, anchor positioning, CSS Color 4/5, View Transitions, Scroll-Driven animations, Oklch Auto Dark Mode), §11 (Flex, Grid+Subgrid+Grid Lanes, Tables, Multicol, Ruby, MathML Core, native SVG, logical writing modes, unified `BreakToken` fragmentation, `content-visibility: auto`)
- **Implementation prerequisites**: `N04`, `N05`, `N09`
- **Scope**: Full parallel `crates/ae-style` and full `crates/ae-layout`.
- **Ownership**: `crates/ae-style/`, `crates/ae-layout/`
- **Acceptance**: Every `/css/*` WPT directory (including `/css/css-break` > 98.5%, `/css/css-grid`, `/css/css-anchor-position`, `/css/css-contain`) strictly at or above best shipping engine; differential Chromium/Gecko layout-box & screenshot corpus clean.
- **Effort / confidence**: Very Large, medium confidence (fragmentation + grid/table/anchor interactions).

### N12 — M5 Strict Site Isolation, OOPIFs, Partitions & Un-Nerfed WebExtensions
- **State**: `verified` (checkpoint merged from `lane/n12-isolation` @ `7eca47f`. Site-per-process, out-of-process frames, partitioned cookies and caches, MV3 rules, blocking webRequest, an isolated extension host, and the native-messaging codec are in. Seatbelt stays deny-by-default and ae-sandbox stays at 10 unsafe blocks. Linux namespaces, seccomp, Landlock, extension packaging, and the rest of chrome.* are still absent.)
- **Requirements covered**: §4 (site-per-process, origin isolation, OOPIF hit-test/focus/scroll/selection/print, full macOS Seatbelt & Linux namespaces/seccomp/Landlock enforcement), §8 (decoupled `StoragePartition`, traversable OOPIF session history), §17 (`ae-extensions`: MV3 + un-nerfed MV2 blocking `webRequest` + Native Messaging + isolated extension host)
- **Implementation prerequisites**: `N02` (`ae-net`), `N09` (`ae-runtime`/`ae-dom`), `N10` (`ae-compositor`)
- **Scope**: Full `crates/ae-kernel`, `crates/ae-sandbox`, `crates/ae-renderer`, `crates/ae-extensions`.
- **Ownership**: `crates/ae-kernel/`, `crates/ae-sandbox/`, `crates/ae-renderer/`, `crates/ae-extensions/`
- **Acceptance**: Cross-site leak & OOPIF WPT suites 100% clean; new site-isolated renderer launch < 5 ms from spare pool; WPT WebExtensions + real uBlock Origin (MV2 & MV3), 1Password (with Native Messaging), React DevTools, and Vimium pass automated suites.
- **Effort / confidence**: Very Large, medium-high confidence.

### N13 — M6 Shared `ae-codegen` & 4-Tier JS Optimizing JIT
- **State**: `verified` for the integer core @ `1f67996`, the baseline integer-add JIT @ `deef6bd`, straight-line integer arithmetic @ `146edc4`, straight-line f64 add/sub/mul @ `5d2115b`, straight-line f64 division @ `32cb7d5`, straight-line f64 remainder @ `1afc165`, and non-finite f64 add/sub/mul @ `a3f9d7e`. `20 + 22` is 42 and `(20 + 22) * 2 - 4` is 80. `1.5 + 1.25` emits `FADD` and returns `2.75`. `1.5 / 0.5` emits `FDIV` and returns `3`. `1 / 0` emits and returns `Infinity`. `(1 / 0) + 1` emits `FADD` and returns `Infinity`. `(-1 / 0) + 1` returns `-Infinity`. `(1 / 0) - (1 / 0)` and `(1 / 0) * 0` emit and return `NaN`. `(-1 / 0) * (-1 / 0)` and `1e308 * 2` emit `FMUL` and return `Infinity`. `Infinity` and `NaN` return with `FMOV` and no `FCVTZS`. `5 % 2` emits `FDIV` and `FRINTZ` and returns `1`. `1 % 0` emits and returns `NaN`. `-5 % 2` returns `-1`. `-4 % 2` returns `-0`. Wide integer leaves materialize blinded with a fresh key (`lane/n13-wideimm` @ `1f1b6d8`). `1000000+1` emits and the plain constant never appears in the code. String concatenation, `1.5 << 1`, and a shift whose mask disagrees with JavaScript still deopt. Each float compile blinds multi-lane constants with a fresh non-zero key from `/dev/urandom` (`lane/n13-blind` @ `53bed0a`). Computed unary minus flips the IEEE-754 sign bit (`lane/n13-neg` @ `e3b9832`). `-(1.5+1.25)` returns the bits of `-2.75` with `FADD` and `EOR` and no `FCVTZS`. `-(1/0)` returns `-Infinity`. `-(0/0)` flips the sign of that NaN. `-(20+22)` returns `-42` with `FCVTZS`. A finite constant minus stays folded. Unsigned right shift lowers to the existing logical shift when both operands are known integers and the six-bit result equals the JavaScript five-bit result (`lane/n13-ushr` @ `3a7fdcf`). `8 >>> 1` returns 4. `1 >>> 40` returns 0. A constant shift folds to that immediate. `-1 >>> 0` stays interpreted and returns 4294967295. A runtime operand deopts. There is no new opcode. Unary plus of a known number reuses that number (`lane/n13-plus` @ `bfe1e8f`). `+(20+22)` returns 42 and emits the same code as `20+22`. `+(1.5+1.25)` returns the bits of `2.75`. `+(1/0)` returns `Infinity`. `+42` and `+'x'` stay interpreted. A runtime operand deopts. Computed bitwise not complements a known integer when the result equals the JavaScript `ToInt32` result (`lane/n13-not` @ `39d879e`). `~(20+22)` returns -43 and emits `EOR`. `~(0/0)`, `~(1/0)`, and `~42` deopt. Unary `!` stays interpreted because the straight-line JIT has no boolean result. Loop OSR, DOMJIT, Tier 2, Tier 3, SMT ISLE, and Lean deopt proofs are still open.
- **Requirements covered**: §4 (JIT W^X, constant blinding, Spectre bounds-check masking, optional OOP JIT), §5 (SMT ISLE verifier, Lean 4 deopt/OSR proof, SMT bounds-check elimination), §14 (Tier 1 baseline, Tier 2 fast SSA, Tier 3 `ae-codegen` e-graph + ISLE + SSA regalloc + DOMJIT inlining, bidirectional OSR/deopt)
- **Implementation prerequisites**: `N00` (`ae-base`), `N08` (`ae-js-vm`/`ae-jit-masm`); `N09` for DOMJIT intrinsics
- **Scope**: `crates/ae-codegen`, `crates/ae-jit`, `proofs/isle-smt/`, `proofs/lean-deopt/`.
- **Ownership**: `crates/ae-codegen/`, `crates/ae-jit/`, `proofs/`
- **Acceptance**: **Speedometer 3.x** and **JetStream 3** strictly beat the fastest shipping engine on pinned Apple Silicon & Linux hardware; Test262 >= 99.8% across all 4 tiers forced on; SMT ISLE & Lean 4 deopt proofs pass; 72h Fuzzilli differential fuzzing zero crashes/mismatches.
- **Effort / confidence**: Very Large, medium confidence (peak JIT tuning + formal verification).

### N14 — M7 Pure-Rust MVCC Storage, Workers, BFCache & Full Device APIs
- **State**: `verified` (checkpoint merged from `lane/n14-storage` @ `b39364c`. In-memory MVCC B+ tree, IndexedDB-shaped stores, an OPFS-shaped file map, Cache API quotas, SHA-256, HMAC-SHA-256, AES-GCM, a software WebAuthn ceremony, and in-process dedicated, shared, service-worker, and worklet mailboxes. Disk durability, structured clone, BFCache, the Navigation API, FedCM, and device APIs were not built. No WPT pass rate.)
- **Requirements covered**: §8 (Navigation API, BFCache, Speculation Rules prerender), §17 (`ae-storage-kv` pure-Rust MVCC B-tree with CoW overlays, `ae-storage` IndexedDB/OPFS/Cache API/File System Access, `ae-workers` Dedicated/Shared/Service Workers & Worklets, WebAuthn, FedCM, WebCrypto, full device APIs)
- **Implementation prerequisites**: `N02` (`ae-net`), `N09` (`ae-runtime`/`ae-dom`)
- **Scope**: `crates/ae-storage-kv`, `crates/ae-storage`, `crates/ae-workers`, device/crypto modules in `crates/ae-dom`/`crates/ae-kernel`.
- **Ownership**: `crates/ae-storage-kv/`, `crates/ae-storage/`, `crates/ae-workers/`
- **Acceptance**: WPT `/IndexedDB`, `/service-workers`, `/streams`, `/navigation-api`, `/webauthn`, `/WebCryptoAPI` at or above best shipping engine; `ae-storage-kv` IndexedDB throughput beats Chromium; CoW overlay fork verified < 1 ms at storage layer.
- **Effort / confidence**: Very Large, high confidence.

### N15 — M8 Per-Site Decoders, Hardware Media, Audio, WebRTC, WebGPU, WebNN & PDF
- **State**: `verified` (checkpoint merged from `lane/n15-media` @ `33da3de`. PNG, one-page PDF text, in-memory audio mix, an in-process WebRTC data loopback, CPU WebNN, and one Metal compute dispatch are in. VideoToolbox, rav1d, WebCodecs, MSE, WebGL, and WPT were not run.)
- **Requirements covered**: §5 (Vest-verified image/font/media/PDF container parsers), §16 (`ae-codec`, `ae-media` hardware VideoToolbox/VA-API + `rav1d` + MSE + WebCodecs + ClearKey/sandboxed CDM, `ae-audio` Web Audio + PCM tap, `ae-webrtc` pure Rust, Canvas 2D, WebGL 1/2, WebGPU on `ae-gpu`/`ae-shader`, `ae-webnn` CoreML/MPS/Vulkan, `ae-pdf` viewer & vector print)
- **Implementation prerequisites**: `N02` (`ae-net`), `N06` (`ae-gpu`/`ae-shader`/`ae-raster`), `N10` (`ae-compositor`)
- **Scope**: `crates/ae-codec`, `crates/ae-media`, `crates/ae-audio`, `crates/ae-webrtc`, `crates/ae-webnn`, `crates/ae-pdf`.
- **Ownership**: `crates/ae-codec/`, `crates/ae-media/`, `crates/ae-audio/`, `crates/ae-webrtc/`, `crates/ae-webnn/`, `crates/ae-pdf/`
- **Acceptance**: **MotionMark 1.3** strictly beats fastest shipping engine; WPT `/webrtc`, `/webgpu`, `/webnn`, `/webcodecs`, `/2dcontext`, `/webaudio` at or above best shipping engine; hardware video overlays active on macOS and Linux; Vest proofs & 24h decoder fuzzing clean.
- **Effort / confidence**: Very Large, medium confidence (WebRTC + WebGPU + hardware video surface integration).

### N16 — M9 Complete WebAssembly + Unified GC + JS↔Wasm Cross-Inlining
- **State**: `verified` (checkpoints merged from `lane/n16-wasm` @ `952e4b3`, `lane/n16-floats` @ `5cd921e`, and `lane/n16-float-rest` @ `6ba3060`. Integer arithmetic, control flow, calls, integer memory, host imports, and f32/f64 const, arithmetic, comparisons, abs, neg, ceil, floor, trunc, nearest, sqrt, min, max, and copysign run. Division by zero yields an infinity. `nearest` is ties-to-even. `min` of `-0` and `+0` is `-0`. GC structs allocate through `ae-gc`. A 10000-frame countdown returns. f32 and f64 load and store copy IEEE bits in little-endian order (`lane/n16-float-mem` @ `8f7254e`). An access that does not fall inside the memory traps and does not grow it. Non-trapping conversions `0xB2`–`0xBB` and reinterpret `0xBC`–`0xBF` run (`lane/n16-convert` @ `cd35cf3`). Integer-to-float uses round-ties-to-even. Reinterpret copies bits, including a NaN payload. Non-saturating truncations `0xA8`–`0xAB` and `0xAE`–`0xB1` truncate toward zero and trap with `Trap::InvalidConversionToInteger` when the value is NaN, infinite, or out of range (`lane/n16-trunc` @ `9278de9`). `i32.trunc_f64_s` of `-2147483648.0` is `i32::MIN`. `i32.trunc_f32_u` of `-0.9` is `0`, and `-1.0` traps. Saturating truncations `0xFC 0x00`–`0x07` do not trap (`lane/n16-sat` @ `5e13506`). NaN becomes `0`, and an out-of-range value saturates. A bare `0xFC` is malformed. `memory.fill` (`0xFC 0x0B`) and `memory.copy` (`0xFC 0x0A`) run on memory 0 (`lane/n16-bulk` @ `dd97724`). The address and length are added as `u64` values before any write. An overlapping copy moves bytes inside that memory. A zero length at the end of memory writes nothing. An active data segment with prefix `0x00` initializes memory 0 (`lane/n16-data` @ `9ada788`). A segment that does not fit traps before it writes. After that copy the segment is dropped. A passive segment with prefix `0x01` is stored and is not copied at instantiation (`lane/n16-minit` @ `dee50ed`). `memory.init` (`0xFC 0x08`) copies from that segment into memory 0. A dropped active segment traps when `memory.init` asks for a non-zero length, and the bytes already written stay. `data.drop` (`0xFC 0x09`) empties one segment and does not write memory (`lane/n16-drop` @ `74aa8fe`). A later `memory.init` of a non-zero length traps, and the bytes already written stay. Dropping a segment that is already empty succeeds. The start function runs once after element and data initialization (`lane/n16-start` @ `f59bdc0`). A trap fails instantiation. A start function with parameters or results is rejected. Active data prefix `0x02` names memory 0 (`lane/n16-data02` @ `8294799`). It is copied at instantiation and then dropped. A non-zero memory index is rejected. The data count section is optional (`lane/n16-datacount` @ `d1e08d1`). A present count must equal the number of data segments. Modules that omit it still run `memory.init`. One funcref table and `call_indirect` (`0x11`) run (`lane/n16-table` @ `29f1772`). An active element segment with prefix `0x00` fills table 0. An out-of-range index traps, an empty slot traps, and a numeric type mismatch traps without calling. `return_call` (`0x12`) and `return_call_indirect` (`0x13`) replace the current frame (`lane/n16-retcall` @ `c3ad9f6`). Instructions after the tail call do not run. A callee whose results differ from the current function is rejected. `call_ref` and `return_call_ref` stay unsupported. A table of 100_000 slots instantiates. `table.size` (`0xFC 0x10`) returns that declared length (`lane/n16-tsize` @ `43e9f24`). An element segment does not change it. A passive element with prefix `0x01` stays empty until `table.init` (`0xFC 0x0C`) copies it (`lane/n16-einit` @ `8e401b8`). An active element is dropped after its instantiation copy. A later `table.init` of that dropped segment traps when the length is not zero, and the slots already written stay. `elem.drop` (`0xFC 0x0D`) empties one segment and does not write the table (`lane/n16-edrop` @ `bcd9726`). A later `table.init` of a non-zero length traps, and the slots already written stay. Dropping a segment that is already empty succeeds. `table.copy` (`0xFC 0x0E`) copies slots inside that one table (`lane/n16-tcopy` @ `86d04fc`). An overlapping copy moves backward when the destination is above the source. The length stays the declared minimum. Element prefix `0x02` names table 0 (`lane/n16-elem02` @ `992a12a`). It is copied at instantiation and then dropped. A non-zero table index is rejected. Prefix `0x03` is declarative (`lane/n16-declarative` @ `9c5eca4`). It is not copied. `table.init` and `elem.drop` of it are rejected. Prefix `0x04` is active on table 0. Each init expression is `ref.func`, nullable `ref.null`, or `global.get` of an earlier immutable nullable funcref (`lane/n16-elem04` @ `f9fa93c`, `lane/n16-elemnull` @ `b05c55a`, `lane/n16-elemglobal` @ `1c48fb0`). On a nullable segment, a mutable global, a non-null funcref, a numeric global, and a missing global are rejected. Prefixes `0x05`, `0x06`, and `0x07` may be non-null `(ref func)` (`lane/n16-elemnn` @ `47f52f0`). `ref.null` does not initialize that segment. `global.get` must be an immutable global of that exact type. Prefix `0x05` is a passive segment of those expressions (`lane/n16-elem05` @ `555e8b0`). Instantiation does not copy it. `table.init` copies it, including a null, and does not drop it. Prefix `0x06` is active on table 0 (`lane/n16-elem06` @ `fe2f791`). It is copied at instantiation and then dropped. A non-zero table index is rejected. Prefix `0x07` is declarative (`lane/n16-elem07` @ `f2fdc15`). It is not copied. `table.init` and `elem.drop` reject it. `ref.null` writes a null slot. An element offset `ref.null` stays an unsupported constant expression. `table.get` and `table.set` move a funcref in table 0 (`lane/n16-funcref` @ `c0f66a1`). `ref.null` pushes null. `ref.func` pushes a function index. A null slot still traps `call_indirect`. The table is not grown. `call_ref` and `return_call_ref` call the funcref on the stack (`lane/n16-callref` @ `3ba9106`). A null traps. A signature mismatch traps. Instructions after `return_call_ref` do not run. `table.grow` (`0xFC` `0x0F`) and `table.fill` (`0xFC` `0x11`) run on table 0 (`lane/n16-tgrow` @ `6a97f72`). `table.grow` appends funcref slots and returns the old length. A negative delta, an overflow, a new length above the declared maximum, or a failed reservation returns `-1` and leaves the table unchanged. Delta 0 returns the current length and writes nothing. `table.fill` writes a funcref range and does not grow the table. `n == 0` at the current length succeeds. A range past the end traps and writes nothing. `ref.as_non_null` (`0xD4`) pops a funcref and pushes it as non-null (`lane/n16-refasnonnull` @ `a0918ef`). A null traps with `Trap::NullReference` and pushes nothing. A non-null funcref still satisfies a nullable funcref operand. `br_on_non_null` (`0xD6`) pops a funcref (`lane/n16-brnonnull` @ `990b6e9`). A non-null funcref is the label's last branch value. A null is consumed and the following instruction runs. The label type must end in a non-null funcref. A block type may carry a funcref. A funcref local starts null (`lane/n16-funclocal` @ `438d474`). `local.set` and `local.tee` keep the reference, and an `i32` local beside it is unchanged. A non-null funcref local is rejected. A nullable funcref global is `ref.null` or an in-range `ref.func` (`lane/n16-funcglobal` @ `8f192dd`). `global.get` and `global.set` move it, and an `i32` global beside it is unchanged. An earlier immutable global of the same type, imported or defined, can initialize a later global and an element or data offset (`lane/n16-constglobal` @ `1637e82`). A mutable global, a type mismatch, a self-reference, and a forward reference are rejected. `i32.add`, `i32.sub`, `i32.mul`, and the `i64` forms may combine those constants (`lane/n16-extconst` @ `32dea63`). The arithmetic wraps. A float const, `ref.null`, `ref.func`, or `0xFB` after the first instruction stays unsupported. The one funcref table may be imported (`lane/n16-tableimport` @ `69bb8c8`). Host slots are its initial contents. The length is at least the declared minimum, and the host maximum fits the declared maximum. `table.grow` stops at the host maximum. A short table, an out-of-range function, a kind mismatch, externref, a non-null table, and a second table are rejected. The one funcref table may be exported (`lane/n16-tableexport` @ `0297225`). `Instance::table` returns its slots. A missing table, an index other than 0, and a tag export are rejected. A tag section defines tags after memory and before global (`lane/n16-throw` @ `5a7620e`). Each tag is attribute `0x00` and a function type with no results. `throw` pops those parameters and traps with an uncaught exception. A `try_table` catch branches to its label with the tag parameters (`lane/n16-trytable` @ `0099c68`). The first matching catch wins, and inner handlers are searched first. `catch_all` branches to its label with no values (`lane/n16-catchall` @ `e0e9b4b`). An earlier handler wins, including a `catch_all`. `catch_ref` branches with the tag parameters and one non-null exnref (`lane/n16-catchref` @ `394cf23`). `catch_all_ref` branches with one non-null exnref and no payload values (`lane/n16-catchallref` @ `01c4013`). `throw_ref` rethrows the caught exnref and allocates nothing (`lane/n16-throwref` @ `7ab0d2c`). A null exnref traps, and an uncaught rethrow traps. `ref.null exn` pushes a null exnref (`lane/n16-refnullexn` @ `b0882c3`). It does not satisfy a non-null exnref, and other heap types stay rejected. `Instance::tag` returns an exported tag's index (`lane/n16-tagexport` @ `6fea82d`). Two tags of the same type keep different indices. An imported tag takes the next index before defined tags, and `ImportValue::Tag` links it (`lane/n16-tagimport` @ `970c694`). A non-null funcref global is `ref.func` or an earlier immutable non-null funcref (`lane/n16-funcglobal-nn` @ `bb0707b`). `ref.null` does not initialize it. A null import is rejected. A nullable funcref parameter and result round-trip through `call`, `call_ref`, `call_indirect`, and `return_call` (`lane/n16-funcsig` @ `22edc0f`). An `i32` parameter beside the funcref is unchanged. A non-null funcref parameter and result round-trip (`lane/n16-funcsig-nn` @ `98a217d`). A null does not satisfy a non-null parameter. A non-null funcref local is still rejected. Typed `select` (`0x1C`) may choose a funcref (`lane/n16-selectref` @ `a29c66c`) or an exnref (`lane/n16-selectexn` @ `cf5ff4f`). Untyped `select` still rejects an exnref, and an exnref does not mix with a funcref or a number in one select. A non-null funcref satisfies a nullable annotation. A nullable funcref does not satisfy a non-null annotation. Untyped `select` still rejects a funcref. A nullable exnref global is `ref.null exn` or an earlier immutable nullable exnref (`lane/n16-exnstore` @ `d68c76e`). `global.get` and `global.set` move a caught exception, and an `i32` global beside it is unchanged. A non-null exnref global, an externref global, and a numeric or funcref initializer stay rejected. `ref.is_null`, `ref.as_non_null`, `br_on_null`, and `br_on_non_null` accept an exnref and keep the funcref behavior. A funcref does not satisfy an exnref operand, and an exnref does not satisfy a funcref operand. A nullable exnref parameter and result round-trip through `call`, `call_ref`, `call_indirect`, and `return_call`. A null does not satisfy a non-null exnref parameter or result. Instructions after `return_call` do not run. Multiple nullable funcref tables run (`lane/n16-multitable` @ `2161462`). Each defined or imported table keeps separate slots and its own effective maximum. Active element prefixes `0x02` and `0x06` select an existing table. `call_indirect`, `return_call_indirect`, `table.get`, `table.set`, `table.size`, `table.grow`, `table.fill`, and `table.init` use their table index. `table.copy` copies within or between tables, including null slots, and checks both ranges before writing. Missing table indices are rejected. An exported table returns its own slots through `Instance::table`. All 78 ae-wasm tests and the lane's `cargo xtask verify` passed on Rust 1.99.0. Opaque externref identities cross calls and host boundaries, and can be stored in nullable locals and globals (`lane/n16-externref` @ `72d82a8`). Non-null externref parameters, results, and globals reject null. Reference null tests, branches, typed `select`, and inline block result types accept externref. Nullable externref tables and element segments run (`lane/n16-exttable` @ `253215e`). Each table keeps its own element type. `table.get`, `table.set`, `table.grow`, `table.fill`, `table.copy`, and `table.size` move host identities. `call_indirect` requires a funcref table. A copy between a funcref table and an externref table is rejected. `Instance::extern_table` returns an exported externref table, and `ImportValue::ExternTable` links an import. Non-null funcref and externref tables are in (`lane/n16-nntable` @ `7971d04`). A non-null table has no null default. Constant active elements must cover `0..minimum`, and a hole is invalid with `uninitialized table`. A non-constant offset that leaves a hole traps `Trap::UninitializedElement`. `table.set`, `table.grow`, and `table.fill` reject null. `0x63 0x70` and `0x63 0x6F` stay nullable. `table.copy` copies a non-null source into a nullable table of the same heap. `ref.eq` remains open. The baseline compiler, GC opcodes, SIMD, threads, and the spec suite were not built. No WPT pass rate.)
- **Requirements covered**: §15 (`ae-wasm`: IPInt interpreter, baseline, `ae-codegen` peak tier with JS↔Wasm & Wasm↔DOM cross-inlining, Wasm GC on `ae-gc`, SIMD/relaxed SIMD, threads, exceptions, tail calls, memory64, JSPI, Component Model)
- **Implementation prerequisites**: `N07` (`ae-gc`), `N13` (`ae-codegen`)
- **Scope**: `crates/ae-wasm`.
- **Ownership**: `crates/ae-wasm/`
- **Acceptance**: 100% WebAssembly spec suite & WPT `/wasm`; differential fuzzing against Wasmtime/Cranelift & V8 clean; Wasm GC & JS↔Wasm call benchmarks beat shipping engines.
- **Effort / confidence**: Large, high confidence (reuses `ae-codegen` + `ae-gc`).

### N17 — M10 Owned Native Accessibility & Native Aux Engine DevTools
- **State**: `verified` (checkpoint merged from `lane/n17-a11y` @ `b23a298`. AccName covers button, link, heading, textbox, and image, including one-hop `aria-labelledby`, and a CDP/BiDi session evaluates through `ae-js-vm`. A 2048-node chain is named. NSAccessibility, AT-SPI, VoiceOver, Orca, OOPIF stitching, and the rest of CDP/BiDi were not run.)
- **Requirements covered**: §19 (`ae-a11y`: renderer a11y tree, AccName/AAM, OOPIF stitching, owned `NSAccessibility` & `AT-SPI` bridges), §20 (`ae-devtools`: CDP, WebDriver BiDi & Classic, Perfetto tracing, owned native DevTools UI in `devtools-ui/` linted with Oxlint + `anti-slop`)
- **Implementation prerequisites**: `N10` (`ae-dom`/`ae-compositor`)
- **Acceptance prerequisites**: `N11` (full `FragmentTree`), `N12` (OOPIFs)
- **Scope**: `crates/ae-a11y`, `crates/ae-devtools`, `devtools-ui/`.
- **Ownership**: `crates/ae-a11y/`, `crates/ae-devtools/`, `devtools-ui/`
- **Acceptance**: 100% WPT `accname`, `wai-aria`, `html-aam`, `core-aam`, `svg-aam`; VoiceOver (macOS) & Orca (Linux) AT suites pass; Puppeteer & Playwright test suites green over CDP and BiDi; `devtools-ui/` passes `oxlint` + renders inside Aux Engine itself with zero errors.
- **Effort / confidence**: Large, high confidence.

### N18 — M11 Standalone Multi-Language Embedding SDK & Reference Shells
- **State**: `verified` (checkpoint merged from `lane/n18-embed` @ `87c79bb`. `ae-embed` evaluates JavaScript through CDP `Runtime.evaluate` and reads accessible names. The C ABI is version 1. The headless shell prints one eval and the reference shell prints the ABI version and names. No AppKit window, Swift, Kotlin, measured cold start, or RSS.)
- **Requirements covered**: §21 (`ae-embed` Rust API, versioned C ABI `libaux_engine`, generated Swift/Kotlin/Python/TypeScript bindings, `ae-shell` headed reference browser, `ae-shell-headless` CLI/server)
- **Implementation prerequisites**: `N12` (`ae-kernel`/`ae-extensions`), `N17` (`ae-a11y`/`ae-devtools`)
- **Scope**: `crates/ae-embed`, `crates/ae-shell`, `crates/ae-shell-headless`, `bindings/{c,swift,kotlin,python,ts}/`.
- **Ownership**: `crates/ae-embed/`, `crates/ae-shell/`, `crates/ae-shell-headless/`, `bindings/`
- **Acceptance**: Top-100 web-app daily-driver suite passes in `ae-shell` on macOS and Linux; cold start < 150 ms; RSS <= 70% of Chromium; TS bindings pass `oxlint` + `anti-slop`; C/Swift/Python/TS binding smoke suites green.
- **Effort / confidence**: Medium-Large, high confidence.

### N19 — M12 Agent-Native Engine Superpowers
- **State**: `verified` (checkpoint merged from `lane/n19-agent` @ `4f4f5c4`. Owned semantic tree, caller-budgeted preorder outline, id-ordered diff, an ephemeral storage fork, and a quiescence counter. An 8192-node chain is outlined. WebMCP, record/replay, Set-of-Mark, style provenance, and WebArena were not built.)
- **Requirements covered**: §22 (`ae-agent`: sub-ms semantic tree + budgeted outline + in/out-of-viewport diffs, `read_page`, true-quiescence action engine, atomic visual+semantic snapshots with Set-of-Mark, < 10 ms CoW `fork_ephemeral`, cold snapshot/restore, real style/geometry hidden-text provenance tagging, W3C WebMCP, deterministic mode & bit-identical record/replay, resource budgets)
- **Implementation prerequisites**: `N14` (CoW `ae-storage-kv`), `N17` (`ae-a11y`/`ae-devtools`)
- **Acceptance prerequisites**: `N18` (`ae-embed`/`ae-shell-headless`)
- **Scope**: `crates/ae-agent`.
- **Ownership**: `crates/ae-agent/`
- **Acceptance**: Incremental semantic tree + diff < 0.5 ms; CoW page fork < 10 ms; 100% bit-identical deterministic replay across macOS and Linux; decisive latency and task-success win over Chromium + CDP on WebArena / Mind2Web benchmarks.
- **Effort / confidence**: Large, high confidence.

### N20 — M13 Formal Proof Closure, PGO/BOLT/Energy Tuning & Red Team
- **State**: `verified` (checkpoint merged from `lane/n20-proofs` @ `0bdecbe`. Verus 0.2026.11.29.f823b28 `--no-cheating` accepted the GC model, 4 verified, and the URL model, 8 verified. Those files are models, not a proof extracted from `ae-gc` or `ae-url`. Verus used Rust 1.100.0. The repo pin stays 1.99.0. Kani, Lean, Miri, CHERI, SMT ISLE, PGO, BOLT, energy, and the red team were not run. This does not start N21.)
- **Requirements covered**: §5 (every formal proof closed, unsafe ledger ratcheted to floor, CHERI provenance canary green), §23 (PGO, LTO, BOLT, runtime SIMD, memory <= 70% Chromium, energy <= Safari on Apple Silicon), §24 (independent external red team & bug bounty)
- **Implementation prerequisites**: `N11`, `N12`, `N13`, `N14`, `N15`, `N16`, `N18`, `N19`
- **Scope**: Whole-engine profiling, proof completion across `proofs/`, memory/power optimization, external red-team findings remediation.
- **Ownership**: Integrator + dedicated Verification & Performance Optimization lanes.
- **Acceptance**: Zero open formal proof gaps; zero critical/high external red-team findings; every perf, memory, and energy metric beats target on pinned macOS & Linux perf lab.
- **Effort / confidence**: Large, medium confidence (external red-team wait + tail perf tuning).

### N21 — M13 North-Star Graduation & 1.0 Daily-Driver Certification
- **State**: `planned` (waits on `N20`)
- **Requirements covered**: §1 (Definition of Done — every single north-star row green simultaneously)
- **Implementation prerequisites**: `N20`
- **Scope**: Single immutable release candidate audited across one pinned WPT revision, Test262, html5lib/URL/Wasm suites, pinned perf lab, security audit receipts, and full `ae-shell` daily-driver certification on macOS and Linux.
- **Ownership**: Integrator + independent adversarial sign-off verifier.
- **Acceptance**: All Section 1 north-star metrics simultaneously green on one commit hash with archived reproducible evidence bundle.

---

## 5. Shared-Resource & Contract Reservation Table

To prevent concurrent AI lanes from colliding on shared files or hardware, every shared seam has **one exclusive writer** at a time. Feature workers submit narrow additive proposals to the Integrator rather than directly editing reserved files.

| Shared Surface / Resource | Exclusive Owner | Coordination Rule |
| --- | --- | --- |
| Root `Cargo.toml`, `Cargo.lock`, `deny.toml` | **Integrator** | Workers propose crate additions/deps in PR notes; Integrator batches workspace member & lockfile updates |
| `security/unsafe-ledger.toml` | **Integrator + Verifier** | Every Tier 1/2 `unsafe` addition requires proof artifact + verifier sign-off before ledger update |
| `crates/ae-base/` | **Integrator (additive contract)** | Frozen per minor version; new shared atoms/IDs added via additive PRs before consumer lanes start |
| `crates/ae-ipc-schema/` | **Integrator (schema owner)** | Strictly additive versioned message schemas; decoder & fuzz tests updated atomically with schema |
| `crates/ae-gc/` handle API (`Gc<'gc, T>`) | **Lane `N07` until frozen, then Integrator** | Freeze public rooting & allocation traits early so `N08`, `N09`, `N16` build cleanly against them |
| `crates/ae-embed/` public API | **Lane `N18` / Integrator** | Semver-gated; breaking changes require migration note |
| Pinned Perf Lab (macOS arm64 + Linux) | **Serialized CI Queue** | Exclusive benchmark runs only; never share host during Speedometer/JetStream/MotionMark/power capture |
| `wpt-exclusions.toml` | **Owner-approved / Integrator** | Additions strictly limited to non-standard ad-tech/deprecated specs with written spec citation |

---

## 6. First Parallel Execution Wave & Dispatch Briefs

The moment `N00` (this initial baseline commit) passes `cargo xtask verify`, **6 parallel implementation lanes + 1 Integrator** can launch immediately on isolated git worktrees:

| Lane | Node | Owned Directories | Consumes | Next Ready Queue After Merge |
| --- | --- | --- | --- | --- |
| **Integrator** | Coordination & Gatekeeper | `Cargo.toml`, `security/unsafe-ledger.toml`, `crates/ae-base/`, `crates/ae-ipc-schema/`, `.github/` | All worker branches | Batches M0/M1 merges, runs full `cargo xtask verify` + oracle ratchets |
| **Worker 1 (Oracles & Codegen)** | `N01` | `crates/ae-specgen/`, `crates/ae-testing/`, `tools/oracles/`, `fuzz/` | `N00` baseline | `N03` (HTML5) or `N14` (Storage) |
| **Worker 2 (Unified GC & Cage)** *(Critical Path)* | `N07` | `crates/ae-gc/` | `N00` (`ae-base`) | `N08` (JS VM) -> `N13` (JIT) |
| **Worker 3 (URL & Networking)** | `N02` | `crates/ae-url/`, `crates/ae-encoding/`, `crates/ae-net/` | `N00` (`ae-base`, `ae-ipc`) | `N12` (Isolation/Extensions) |
| **Worker 4 (Bare-Metal GPU & Raster)** | `N06` | `crates/ae-shader/`, `crates/ae-gpu/`, `crates/ae-raster/`, `crates/ae-paint/` | `N00` (`ae-base`, `ae-ipc`) | `N10` (Compositor) -> `N15` (Media/WebGPU) |
| **Worker 5 (HTML / XML / XSLT)** | `N03` | `crates/ae-html/`, `crates/ae-xml/`, `crates/ae-xslt/` | `N00` + `N01` spec tables | `N09` (DOM) |
| **Worker 6 (CSS & Compiler Backend Foundation)** | `N04` (then `N13` `ae-codegen` core) | `crates/ae-css/`, `crates/ae-style/` | `N00` + `N01` CSS tables | `N05` (Text & LayoutNG) |

### Copy-Pasteable First-Wave Dispatch Briefs

- **Worker 1 (`N01`)**:
  > Deliver `N01` from `N00` baseline commit. Own `crates/ae-specgen/`, `crates/ae-testing/`, `tools/oracles/`, `fuzz/`. Implement deterministic `webref`/WHATWG table codegen and `wpt.fyi`/Test262/`html5lib`/differential oracle runners with regression ratcheting. Propose `Cargo.toml` additions to Integrator. Verify `cargo xtask verify` + deterministic codegen tests + smoke oracle run. Return branch ref, check output, and remaining gaps.
- **Worker 2 (`N07` — Critical Path)**:
  > Deliver `N07` from `N00` baseline commit. Own `crates/ae-gc/`. Implement the Dual-Region Unified GC (32 GB shift-by-3 compressed pointer cage, type-tagged External Pointer Table, Trusted Space, bump nursery scavenger, Immix/LXR mark-region old space, concurrent SATB marking, compile-time `Gc<'gc, T>`). Every `unsafe` block must include a `// SAFETY:` proof and proposed `security/unsafe-ledger.toml` entry + Verus/Kani harness. Verify Miri/ASan/TSan stress tests and p99 pause < 0.5 ms.
- **Worker 3 (`N02`)**:
  > Deliver `N02` from `N00` baseline commit. Own `crates/ae-url/`, `crates/ae-encoding/`, `crates/ae-net/`. Implement Tier 0 (`#![forbid(unsafe_code)]`) WHATWG URL (with Verus proof model), encoding glue, HTTP/1.1, clean-room `ae-h2`/`ae-h3` over `quinn`, `rustls`+`aws-lc-rs`, `hickory-dns`, RFC 9111 cache, RFC 6265bis + CHIPS, ORB, and optional OHTTP URL reputation hook. Verify 100% WHATWG URL/Encoding tests and fuzz smoke.
- **Worker 4 (`N06`)**:
  > Deliver `N06` from `N00` baseline commit. Own `crates/ae-shader/`, `crates/ae-gpu/`, `crates/ae-raster/`, `crates/ae-paint/`. Implement bare-metal Metal 3/4 (macOS) & Vulkan 1.3 (Linux) HAL, clean-room WGSL/GLSL -> MSL/SPIR-V compiler (`naga` differential oracle), hybrid instanced + sparse-strip GPU rasterizer, and bit-identical deterministic CPU rasterizer. Verify GPU vs CPU <= 1 LSB across test scenes and shader differential suite.
- **Worker 5 (`N03`)**:
  > Deliver `N03` from `N00` baseline commit. Own `crates/ae-html/`, `crates/ae-xml/`, `crates/ae-xslt/` (Tier 0 `#![forbid(unsafe_code)]`). Implement WHATWG HTML5 tokenizer, tree builder, speculative preload scanner, `HTMLFastPathParser`, Quirks Mode, streaming XML, and pure-safe-Rust XSLT 1.0. Verify 100% `html5lib-tests` + fast-path equivalence tests.
- **Worker 6 (`N04`)**:
  > Deliver `N04` from `N00` baseline commit. Own `crates/ae-css/`, `crates/ae-style/` (Tier 0 `#![forbid(unsafe_code)]`). Implement CSS Syntax 3, typed property/value parsers, compiled Selectors 4 matcher, rule tree, ancestor Bloom filters, cascade (`@layer`, `@scope`, nesting), and shared immutable stylesheet arcs. Verify WPT `/css/css-syntax`, `/css/selectors`, `/css/css-cascade`.

---

## 7. Integration, Differential Oracles, & Evidence Reuse Protocol

1. **Rolling Ready Queue**: Do not stall fast lanes waiting for slower siblings. As soon as any node passes its focused checks and independent verifier audit, the Integrator merges it to `main`, updates node states in this file, and dispatches the highest critical-path ready node.
2. **Independent Adversarial Verification**: No implementing worker approves its own milestone gate. A separate verifier reviews every `unsafe` block against `security/unsafe-ledger.toml`, runs differential oracles (Chromium, Gecko, V8, JSC, Wasmtime, `naga`, `libwebrtc`), and runs fuzzers before flipping a node to `verified`.
3. **Ratchet-Only Gates**: Every merge to `main` executes `cargo xtask verify` (fmt, clippy `-D warnings`, tests, `cargo-deny`, unsafe-ledger & anti-slop ratchet, `oxlint`) plus applicable conformance/perf ratchets. Regressions block merge unconditionally.
4. **Evidence Reuse**: Validated unit, proof, and conformance receipts remain valid across unrelated merges and are re-run whenever an owned crate, upstream dependency, compiler toolchain, or oracle harness changes, plus unconditionally at M13 (`N21`).
5. **Anti-Slop Enforcement**: Zero `todo!()`, `unimplemented!()`, `unwrap()`/`expect()` on untrusted inputs, dead code, or hardcoded test/site hacks.

---

## 8. Terminal Completion Criteria & Execution Handoff

Aux Engine is complete when **Node `N21`** is accepted:
- Every requirement in Section 3 is mapped to a `verified` & `accepted` node.
- Every North-Star metric in [SPEC.md §1](../SPEC.md#1-mission-philosophy-and-north-star-targets) passes simultaneously on one commit hash on pinned macOS (arm64) and Linux (x86-64/arm64) hardware.
- Zero open formal proof failures, zero unresolved external red-team high/critical findings, and `ae-shell` passes full daily-driver certification.

### Reusable Execution Prompt

```text
Execute docs/ROADMAP-EXECUTION-GRAPH.md toward M13 North-Star Graduation of Aux Engine per SPEC.md.
Start from the verified N00 baseline commit on main. Use up to 6 parallel implementation workers in isolated git worktrees plus 1 Integrator (and an independent adversarial verifier at each milestone gate).
Dispatch ready outcomes from the rolling queue starting with Wave 1 (N01, N07, N02, N06, N03, N04), strictly enforcing the Shared-Resource & Contract Reservation Table in Section 5.
Run `cargo xtask verify` on every merge; treat all conformance, formal proof, unsafe-ledger, and perf ratchets as hard gates. Keep docs/ROADMAP-EXECUTION-GRAPH.md updated as nodes transition from ready -> active -> verified -> accepted. Finish only when N21's Definition of Done holds.
```
