# Moonshot 05 — regex cost receipt

Baseline: `78981346836b756743e69e26166f53d8d229457d` on branch `m05/regex`.
Lane ownership: `crates/ae-regex` and its tests/examples.

## Reproduction

```sh
cargo run --release -p ae-regex --example regex_bench
```

The example runs fixed iteration counts over deterministic inputs and prints a
result checksum for every workload. Timings are wall clock milliseconds on the
same macOS arm64 host; checksums are identical before and after for every
workload, demonstrating unchanged match results.

## Root cause on baseline

Representative heavy Test262 cases are the generated
`built-ins/RegExp/CharacterClassEscapes` and
`built-ins/RegExp/property-escapes/generated` files, which build strings
covering most of Unicode and run a simple class or property-escape pattern over
them.

Two costs dominated `ae-regex` on those inputs:

1. `nfa.rs` simulated each match as a recursive DFS with a heap `Frame` whose
   `saves: Vec` was cloned at every state, a fresh `active`/`failed` `HashSet`
   updated on every transition, and a per-start-index attempt loop. On a
   non-matching `/\s/` over ~2M UTF-16 units that is millions of allocations and
   hash operations.
2. `text::class_matches` scanned every finite range of a class linearly for
   every input character. Unicode property classes such as `\p{XID_Start}` have
   hundreds of ranges, so a full-string anchored match was quadratic in range
   count per character.

`backtrack.rs` additionally cloned the whole `Thread` (capture vector and
counter vector) at every `Split` and cloned the `Class` instruction on every
dispatch.

## Changes

- `nfa.rs`: pruned-priority Thompson/Pike VM. One ordered, deduplicated thread
  list is advanced per input position with dense generation-stamped visited
  arrays. Captures share a copy-on-write `Rc` slot vector (no per-character
  allocation; zero groups reuse an empty template). Lookarounds run the same
  anchored VM in their own direction. Still `EngineKind::Linear` for patterns
  without backreferences; patterns the automaton declines still use the
  backtracker.
- `backtrack.rs`: compiled instruction program with precompiled class
  predicates, explicit choice stack plus an undo journal for capture slots and
  repetition counters (`O(1)` choice push, no thread/capture/counter vector
  cloning at splits), and fast single-code-unit paths for literals, `.`, and
  classes. Semantics for captures, backreferences, Unicode, lookarounds,
  modifiers, and empty repeat iterations are preserved.
- `class.rs`: compiled `ClassMatcher` with sorted, merged ranges, an ASCII
  bitmap, shorthand/complement flags, and binary-search range membership.
- Guarding tests: `crates/ae-regex/tests/heavy_workloads.rs` plus an
  internal differential test comparing the linear engine and backtracker on
  captures, lookaround, Unicode, flags, and modifier classes.

## Microbenchmark before/after

| Workload | Before ms/iter | After ms/iter | Speedup |
| --- | ---: | ---: | ---: |
| `space_negative_bmp_bmp_units` (`/\s/`, 2.09M non-space units) | 993.254 | 44.176 | ~22.5x |
| `space_negative_unicode` (`/\s/u`, all Unicode scalars) | 480.652 | 24.982 | ~19.2x |
| `property_class_anchored` (`^\p{Alphabetic}+$/u`, 200k `a`) | 166.236 | 7.787 | ~21.3x |
| `nested_quantifier_no_match` (`^(?:a+)+$`, 256 `a` + `b`) | 0.448 | 0.020 | ~22.4x |
| `backref_anchored_match` (`^(a+)\1$`, 2000 `a`) | 1.255 | 0.634 | ~2.0x |
| `counted_repeat_unanchored` (`^(?:a){20,40}$`, 200 `a`) | 0.010 | 0.012 | unchanged (already sub-µs) |

## Test262 spot checks (Tier 0, release runner, jobs=1)

| Slice | Pass | Before | After |
| --- | ---: | ---: | ---: |
| `CharacterClassEscapes/` (12 cases) | 12/12 | 45.2 s | 22.6 s |
| `property-escapes/generated/XID_Start.js` | 1/1 | 7.5 s | 3.9 s |

The remaining time in those whole-test numbers is dominated by the JavaScript
harness `buildString`/loop execution in `ae-js-vm`, outside this lane; the
isolated `ae-regex` work above is the lane's measured improvement.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy -p ae-regex --all-targets -- -D warnings`
- `cargo test -p ae-regex` (release and debug; unit, `unicode_sets`,
  `unicode_sets_oracle`, `heavy_workloads`)
- `cargo test -p ae-js-vm --release --lib regexp` (13 passed, 0 failed)
- Bounded Test262 Tier 0 heavy slices above: `CharacterClassEscapes/` 12/12
  and `property-escapes/generated/XID_Start.js` 1/1

## Honest gaps

- Full four-tier Test262 and the whole `built-ins/RegExp/` directory were not
  completed in this lane (the all-tier orchestrator owns the full corpus); only
  the two bounded heavy slices above and focused unit/integration tests were
  measured.
- Lookaround assertions recursively invoke the anchored linear VM per assertion
  site rather than being compiled into the outer automaton; they avoid
  exponential backtracking but an unbounded assertion inside an unanchored scan
  can still be superlinear in input length.
- Patterns with backreferences remain on the compiled backtracker because they
  are not regular languages; worst-case exponential behavior is inherent to the
  ECMA-262 leftmost-first semantics there, bounded by the existing step limit.
- The whole-test spot-check timings include non-regex JavaScript VM time, so
  they are not a pure regex benchmark; the microbenchmark is the regex receipt.
