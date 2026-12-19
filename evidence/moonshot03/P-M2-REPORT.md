# Node P, M2 step 1 — queries and input over IPC

Revision: HEAD `0bfaf50dc` (dirty; `ae-js-vm` is mid-edit by node J, so
`ae-shell` does not link right now for reasons outside this change).
Write set: `ae-ipc-schema`, `ae-ipc`, `ae-kernel`, `ae-renderer` only. Nothing
committed.

## 1. What landed (engine side)

| message | direction | carries |
| --- | --- | --- |
| `Eval` / `EvalDone` | both | expression, then value + mutation count |
| `HitTest` / `HitTestDone` | both | point, then element tag, id, nearest `href`, border box |
| `Focusables` / `FocusablesDone` | both | the document's sequential focus stops |
| `VisibleText` / `VisibleTextDone` | both | rendered text |
| `Pointer` / `InputDone` | both | down/up/move/wheel + deltas, button, click count, modifiers |
| `Key` / `InputDone` | both | down/up, `key`, `code`, text, modifiers, repeat |
| `Ime` / `InputDone` | both | preedit / commit / cancel + text |

Every one of them carries `(view, nav)` and is checked **twice**: the kernel
refuses before writing when the frame's generation moved
(`KernelError::Stale`, counted as `frame_misses` with
`why_stale=guarded-before-send`), and the child re-checks on arrival
(`ErrorCode::StaleGeneration`, counted as `why_stale=child-rejected`). A refused
message never touches the document.

The child executes all of it against its own document: hit testing is the
runtime's own `document.elementFromPoint` (flat tree, clipping, transforms are
the engine's, not a re-implementation), typing and IME go to
`document.activeElement`, a click dispatches `pointerdown/mousedown/…/click` and
focuses the hit element with the caret at the end. A command that changes the
document answers `painted` and is followed by a frame, so the host presents the
result of the interaction rather than having to ask again.

Two limits, stated: events are script-dispatched, so `isTrusted` is false until
the trusted-dispatch slot bridge exists, and hit results are described by
`tag`/`id`/`href` rather than a renderer-local `NodeSlot`, so the host resolves
by selector instead of by slot.

## 2. Proof — `kernel-demo interaction`, real sandboxed child

```
loaded view 1 nav 1
eval document.querySelectorAll('p').length = 1
hit at (60,30): found=true tag="INPUT" id="q" bounds=(20.0, 20.0, 206.0, 25.2)
focus stops: [(1, "input#q"), (2, "a#go")]
visible text: " typed pages  next … "
pointer down changed=true up changed=false
typed value after keys and IME commit: "ok日"
link click handler ran "1" time(s)
reloaded on nav 2
stale generation refused: older-navigation
counters errors=0 cancellations=0 deadline_exits=0 dropped=0 frame_misses=1 copies=4
```

Trace: `evidence/moonshot03/0bfaf50dc/P-interaction.jsonl`. The link's click
listener is the page's own, so `__hits == 1` proves the event reached the child's
own dispatch, not a parent copy. `frame_misses=1` is the refused stale hit test.

Regression: the earlier five proofs still pass unchanged
(`P-script-mutation`, `P-two-sites`, `P-suspend` unchanged, `P-terminate`,
`P-version-mismatch`, `P-legacy-handshake`).

## 3. The two negative detectors

**Engine side is now testable and green in `cargo test -p ae-kernel`:**

- `a_superseded_generation_is_rejected_before_send` — eval, hit test and pointer
  on a retired navigation all return `Stale(OlderNavigation)`, the current
  generation still answers, and `frame_misses >= 3`.
- `a_second_commit_for_one_navigation_is_a_duplicate` — replaying a `DocLoaded`
  for an already-committed `(view, nav)` returns
  `KernelError::DuplicateCommit` and traces `error what=duplicate-commit`.

**Detector side needs the host**, because `negatives.py` reads host JSONL and
stdout: `frame_rejected` lines and `crashed=true`. Patch:
[`P-M2-PATCH.md`](P-M2-PATCH.md) §"The two negative detectors". Until it is
applied, `stale_frame` and `duplicate_commit` stay red for the same reason as
before — the host, not the boundary.

## 4. What the shadow still answers, by file and function

`crates/ae-shell/src/interactive/mod.rs` (62 functions still touch
`frame.view.embed()`; `geometry.rs` and `viewport_renderer.rs` back them).

**Replaceable now with the landed messages — patch supplied, engine can carry it:**

| function | replacement |
| --- | --- |
| `evaluate_in_frame` | `eval_in_frame` |
| `hit_test_point`, `hit_test_point_with_renderer`, `node_bounds_in_root` | `hit_test_in_frame` + `bounds` |
| `link_at_point`, `link_for_dom_hit`, `visible_link_center*` | `hit_test_in_frame` + `href` |
| `visible_text_input_center*` | `hit_test_in_frame` + `tag` |
| `refresh_frame_focusables`, `collect_focusables` | `focusables_in_frame` |
| `visible_text` | `visible_text_in_frame` |
| `pointer_down`, `pointer_move`, `pointer_up`, `finish_pointer_*`, `click_at`, `activation_target` | `pointer_in_frame` |
| `type_into_focused`, `backspace_in_focused`, `delete_forward_in_focused`, `move_caret_in_focused` | `key_in_frame` |
| `ime_preedit_in_focused`, `ime_commit_in_focused`, `ime_cancel_in_focused` | `ime_in_frame` |
| `scroll_at`, `scroll_at_with_renderer`, `frame_scroll`, `sync_root_scroll` | `pointer_in_frame(Wheel)` / `Scroll` |
| `frame_raster`, `composite_frame`, `run_view_scripts*`, `open_configured`, `navigate_root_inner`, `attach_child_frame` | child frames; shadow load deleted |
| `focused_dom_id`, `focused_element_bounds`, `focused_local_bounds`, `focused_control_value`, `is_focused_text_entry`, `is_focused_secure_field` | `eval_in_frame` over `document.activeElement` |

**Not reachable yet — a new message each, listed in patch order:**

- Selection and clipboard: `select_all_in_root`, `clear_active_selection`,
  `set_root_selection`, `first_text_anchor`, `last_text_anchor`,
  `select_and_copy_text`, `copy_root_selection_or_control_checked`,
  `focused_text_control_info`, `write_control_value` — needs a selection model
  across the boundary; `Range` slots are renderer-local.
- Activation: `submit_focused_form`, `activate_focused_with_key` — needs an
  `Activate` message (`form.requestSubmit()` / Enter default action).
- Accessibility: `stitched_accessibility_tree`, `slot_a11y_target` — needs the
  semantic subtree over IPC; `ae-a11y` builds it from a document.
- History and navigation intent: `take_pending_navigation`,
  `sync_same_document_js_history`, `sync_root_spa_url`, `sync_js_history_len` —
  `pushState`/`location` originate in the child.
- Scheduling: `has_active_dom_animations`, `next_wake_deadline_ms`,
  `tick_scheduled`, `advance_animation_clock` — the child must report timer and
  animation state.
- BFCache: `checkpoint_root_document`, `save_current_entry_view_state`,
  `restore_root_snapshot`, `refresh_active_history_snapshot` — snapshots stay
  host-side but a restore must reload the child.
- Misc: `with_root_document` (callers get a `Document` by reference),
  `focused_element_id`, `set_focus_visible`, `resize_root_frame`.

So the shadow cannot be deleted in one step, but after the patch above it is
confined to selection, accessibility, history and scheduling — none of which the
input or hit-test paths touch.

## 5. Verification

`cargo fmt --all -- --check` clean; `cargo clippy -p ae-ipc-schema -p ae-ipc
-p ae-kernel -p ae-renderer --all-targets -- -D warnings` clean; `cargo test`
on the same four: 4 + 8 + 17 + 2 pass.

`ae-shell` currently fails to compile in `ae-js-vm` (node J's
`json_str_inner` arity), not in any crate of this change.

`unsafe`: no new block; `ae-ipc` stays at 1, the rest Tier 0. No
`security/unsafe-ledger.toml` delta.

## 6. Next

Shared memory and damage tracking, then the `Activate`/selection messages so the
remaining rows in §4 shrink. The interaction demo is the regression gate for
this path: `cargo build -p ae-renderer -p ae-kernel --bins` then
`./target/debug/kernel-demo interaction`.

## 5. Step 2 — shared-memory rings, damage, and the navigation leak

**Ring transport: working, sandbox-qualified.** Frames travel through a POSIX
shared-memory slot instead of chunks: the kernel creates the object, passes the
descriptor with `SCM_RIGHTS` on the `AttachRing` frame, and the child maps it
writable. Name lookup alone is not enough — macOS refuses a sandboxed creator's
object by name in both directions (EACCES) and also refuses a name reopen between
threads of one process; the inherited descriptor avoids both.

Damage is measured, not assumed: the child diffs the new raster against the
previous frame, coalesces row spans into at most eight rects (union on overflow)
and copies only those. A typed character cost **3 264 bytes** against a
1 920 000-byte frame (588× less on that frame); scrolling still copies roughly a
frame, which is correct — the pixels change. The kernel validates magic, version,
geometry, damage bounds and byte counts before borrowing, and falls back to the
chunk path unchanged when a renderer cannot map (`RingFailed`).

**Navigation leak: cause removed, residual measured.** The child now receives
`DestroyView` before a document swap and for a closing tab
(`IsolatedSession::destroy_view_in_frame`), dropping the `Page`, its realm and
its DOM. The view id survives the swap and the frame sequence is carried in
`LoadDocument.first_frame`, so the kernel no longer reads the restarted count as
`ReplayedSequence`. Verified: over 36 navigations across 12 tabs the child stays
at 10–11 live views instead of 36; tree RSS per navigation falls from the ~4 MB
baseline to **1.3–1.7 MB** (2 runs: 17.4 and 16.2 MB per … see below), measured
with `kernel-demo endurance` (`ps -o rss=` on all children).

Residual, honest: not zero. Each navigation still builds a fresh `Embed`/JS
realm and the allocator does not return the old arenas to the OS promptly, so
RSS creeps. Whether it plateaus inside the 10 % gate over an hour is **not
established** — this window is 36 navigations.
