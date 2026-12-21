# Moonshot 05 — shell defects (m05/defects)

Baseline `main` SHA: `78981346836b756743e69e26166f53d8d229457d`.
Branch: `m05/defects`. Scope: the two shell defects recorded in
`evidence/moonshot05/BASELINE.md`.

## 1. Wikipedia full-page capture clipped to viewport height

Root cause: `canvas_size` in `crates/ae-shell-headless/src/render.rs` used
only `layout_root.height` when no explicit scroll viewport was requested.
Pages with `html, body { height: 100% }` keep the root box at the viewport
height while overflowing descendants extend the document's scrollable
overflow region, so the default full-page canvas clipped at 768 px.

Fix: pass the document's `scrollable_overflow_height()` into `canvas_size`;
default full-page capture uses `layout_root.height.max(scrollable_height)`.
An explicit `scroll: Some(...)` / `--height` still clips to the requested
viewport.

Guarding evidence:

- `crates/ae-shell-headless/tests/pages/full-page-viewport-overflow.html`
  (`html, body { height: 100% }`, 1200 px overflowing content).
- `crates/ae-shell-headless/tests/full_page_capture.rs`: default render is
  320x1200 with content painted at y=1100; explicit 320x300 viewport stays
  300 px tall.
- `crates/ae-shell-headless/tests/cli.rs`:
  `render_explicit_height_clips_to_the_requested_viewport` checks the CLI
  `render --width 320 --height 300` PNG header reports 320x300.

Baseline receipt `evidence/moonshot05/baseline/wikipedia.json` recorded
1280x768. On the tall local fixture the pre-fix binary produced 1024x768; the
post-fix test asserts 320x1200.

## 2. GitHub file-list rows remain in the loading skeleton

Root cause: custom element reactions ran a full-document upgrade scan and a
scan of every recorded custom element after every tree mutation
(`ce_after_mutation`). During GitHub's React/MessageChannel hydration, DOM
mutations inside one scheduler callback caused that callback to spend ~60 s
in the reaction pass. The budgeted render's first `pump(1)` hit the existing
6 s hard evaluation deadline (`evaluation wall-clock deadline exceeded`),
which is intentionally swallowed for budgeted renders, so the callback was
aborted and the 77 `.Skeleton` rows remained in the rendered DOM/PNG.

Reproduction (local mirror of `https://github.com/rust-lang/rust` with real
captured HTML/CSS/API JSON; no site-specific code in the engine):

- Pre-fix budgeted CLI-equivalent render: pump iteration 0 failed after
  6.01 s with the evaluation deadline error; skeleton count stayed 77;
  render 10.4–10.5 s total.
- Pre-fix unbudgeted render: the first MessageChannel `deliver` callback
  took 60.7 s, total 73.6 s; after it, hydration removed the skeletons.
- Root-cause profile: call graph dominated by
  `ce_after_mutation -> ce_process_loop -> ce_try_upgrade ->
  ce_definition_by_name` from every DOM mutation.

Fix: tree mutation methods now record the inserted/removed subtrees as
reaction roots; `ce_process` visits only those subtrees in document order,
filters non-custom (non-hyphenated) local names before any definition lookup,
and carries nested callback mutations through a pending root queue plus the
existing dirty/re-entrancy loop. `customElements.define` enqueues the document
as a root for its one document-wide upgrade pass; `customElements.upgrade`
keeps explicit subtree upgrade behavior.

Guarding evidence:

- `crates/ae-shell-headless/tests/pages/hydration-custom-elements.html`:
  deterministic fixture with 2500 ordinary elements, 16 registered unused
  custom element definitions, skeleton rows, and a MessageChannel hydration
  task that performs 1000 small `textContent` mutations and replaces the
  skeleton rows with loaded rows.
- `crates/ae-shell-headless/tests/bounded_hydration.rs`: budgeted 2 s render
  must finish the task (console `HYDRATED`) and paint green loaded rows, not
  the red skeletons. Test runs in ~0.10 s after the fix; before the fix the
  same callback hits the 6 s deadline and leaves red skeletons.
- `crates/ae-runtime/tests/custom_elements.rs`:
  `nested_mutations_from_callbacks_queue_reactions_in_the_same_pass` plus all
  13 existing registry/lifecycle tests pass.

Post-fix local mirror render: budgeted run removes all 77 skeletons
(`SKELCHANGE:0`), no deadline error; unbudgeted render drops from 73.6 s to
14.5 s with `skel:0`.

## Follow-up: GC rooting under completed hydration

Running the scoped hydration path on the real GitHub page exposed invalid
freed/pending-sweep GC pointers once GC pressure reached the newly exercised
hydration code (`String.prototype.replace`/`RegExp[Symbol.replace]` and nested
custom-element reactions):

- `RegExp.prototype [Symbol.replace]` cached match result objects, capture
  values, and replacement arguments in bare `Val` vectors across allocations
  and user replacer callbacks; a moving collection left stale pointers.
- The scoped custom-element passes also retained store/record/definition
  `Val`s across connectivity queries and lifecycle callbacks and did not root
  the record/wrapper before invoking a callback.

Both paths now publish native roots (`with_native_roots`/`root_native`) for
match arrays, captures, named groups, replacement arguments, definitions,
records, and wrappers, and re-fetch the custom-element store after any host
call. A local GitHub mirror render with forced GC stress in every custom-element
`connectedCallback` previously failed inside `regexp_sym_replace` with
`invalid, freed, or pending-sweep GC pointer`; after the fix the same render
reports `errs []`.

Guarding test:
`crates/ae-js-vm/src/lib.rs::dom_tests::nested_custom_element_reaction_roots_survive_minor_and_major_gc`
nests custom-element creation/appends from `connectedCallback`, allocates
enough garbage in those callbacks to force minor collections, runs
`Realm::collect_minor`/`collect_major` between evaluations, and exercises a
global regexp replace with an allocating replacer callback.

## Focused verification run on this branch

- `cargo fmt --all` / `cargo fmt --all -- --check`.
- `cargo test --release -p ae-shell-headless --test bounded_hydration --test
  full_page_capture`: 3 passed.
- `cargo test --release -p ae-shell-headless --test cli`: 3 passed.
- `cargo test --release -p ae-runtime --test custom_elements`: 14 passed.
- `cargo clippy --release -p ae-js-vm -p ae-runtime -p ae-shell-headless --tests -- -D warnings`: clean.

## Honest gaps

- The GitHub reproduction used a local mirror of the captured page with local
  API JSON; environment DNS was unavailable, so the live GitHub URL was not
  re-measured on this host. The mirror still lacks a few lazy subresources
  (recorded as 404 resource failures), which do not affect the file-list
  hydration path.
- The mirror's post-fix budgeted canvas is 1280x3551 versus 1280x3519
  unbudgeted because the 2 s budget still stops later post-load frames/timers;
  the skeleton removal evidence is the console/DOM state probe
  (`SKELCHANGE:0`) and the deterministic green-pixel fixture.
- Full workspace `cargo xtask verify` was not run in this lane; only focused
  fmt/clippy/tests listed above.
