# Moonshot 05 Lane S — script allocation/GC root fix (`m05/scriptopt`)

Baseline commit: `2c1e190b3` (worktree `m05-scriptopt`).

## Root cause from local GitHub mirror profile

Sampling the release renderer on the captured local GitHub mirror
(`http://127.0.0.1:8765/rust-lang/rust`) during the post-load hydration task
showed the 5 s `MessageChannel` callback was dominated by allocation and
moving-GC pressure, not style/layout:

- ~39% of main-thread samples in GC core (`JsCell::trace`,
  `TrustedSpace::remove_cell`, `GcScope::get`, minor scavenge), and ~21% in
  `malloc`/`free`/`memmove`.
- `Op::LoadConst` cloned the constant-pool `String` and then `new_string`
  cloned it again into a fresh GC string cell on every execution of a string
  literal (property names, tag/class strings, option values).
- `GetName`/`SetName`/`Declare`/etc. called `const_str`, cloning the
  identifier `String` for every identifier access, and `GetProp` cloned its
  `PKey::Str` into `get` and again on the call.

## Fix

- Intern one primitive string cell per constant-pool string index for the
  lifetime of one interpreter epoch (one script/timer task), cached on
  `Interp::const_strings` and published/rewritten at moving-GC safepoints in
  `exec/safepoint.rs`. Primitive strings are immutable values, so sharing a
  cell is observationally identical.
- Added `new_string_owned` / `new_string_units_owned` so constant loading
  transfers owned text/code units into the cell instead of cloning twice.
- Hold the compiled `Program` in `Rc<Program>` so identifier opcodes run with
  borrowed constant-pool text (`with_const_str`) rather than a per-access
  `String` clone; linking uses `Rc::make_mut` and preserves append-only
  constant indices.
- Added `get_key` taking `&PKey`; `GetProp`/`GetPropMemo` use it directly
  instead of cloning the key string, while existing `get` callers keep the
  owned-key wrapper.

## Guarding test

`crates/ae-js-vm/src/lib.rs::tests::string_constant_cache_stays_rooted_across_gc_and_eval_links`
runs one interpreter epoch that loads string literals, uses them as property
keys, allocates enough garbage to trigger moving minor collections (asserts
`heap_stats().minor_collections > 0`), reloads those literals after the
collections, and links a new `eval` constant while the cache is populated.
All 506 `ae-js-vm` library tests pass.

## Measured local GitHub mirror render

Same captured local mirror, `render http://127.0.0.1:8765/rust-lang/rust
out.png --width 1280 --report report.json`, release build, 1280x800 viewport:

| Metric | Before (2c1e190b3) | After | Change |
| --- | ---: | ---: | ---: |
| Wall elapsed | 9.100 s | 7.37–7.47 s (3 runs) | ~-18–19% |
| `script_run` total | 6.809 s | 5.20–5.28 s | ~-1.55 s |
| `idle_wait` | 5.871 s | 4.35–4.41 s | ~-1.5 s |
| `style` total | 1.036 s | 0.986–0.999 s | unchanged-ish |
| `layout` total | 0.582 s | 0.562–0.567 s | unchanged-ish |
| PNG | 1280x3479, 671482 B | 1280x3479, 671482 B | byte-identical (`cmp`) |

## Focused verification

- `cargo fmt --all -- --check`: clean.
- `cargo clippy --release -p ae-js-vm --lib --tests -- -D warnings`: clean.
- `cargo test --release -p ae-js-vm --lib`: 506 passed, 0 failed.
- `cargo test --release -p ae-runtime --test custom_elements`: 14 passed.
- `cargo test --release -p ae-shell-headless --test bounded_hydration
  --test phase_trace`: 1 + 3 passed.

## Honest gaps

- Live Linux x86-64 GitHub/Wikipedia/MDN traces (`/tmp/m05-finalpre`) were not
  re-captured in this lane; measurements are on the deterministic local
  captured GitHub mirror, which includes local probe scripts.
- Remaining hotspots on the mirror: per-minor-GC scan of all old-space cells
  for nursery edges (GC core ~39% of callback samples before this fix; the
  string/allocation reduction lowers how often it runs but does not remove the
  full old-space scan), full style/layout rebuilds for CSSOM/geometry reads
  inside callbacks, and Wikipedia's repeated eager style passes per animation
  frame (7 style + 3 layout spans) are untouched.
- `cargo xtask verify` was not run; only focused fmt/clippy/tests above.
