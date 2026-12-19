# Parent-side patch, M2 step 1 — queries and input over IPC

Engine side is landed in node P's write set (`ae-ipc-schema`, `ae-ipc`,
`ae-kernel`, `ae-renderer`): `Eval`, `HitTest`, `Focusables`, `VisibleText`,
`Pointer`, `Key`, `Ime`, with a generation guard on both ends. This file is the
host-side change, for the integrator, on top of `2b35a9270`.

## The seam

`InteractiveBrowser` keeps a `WebView` per frame. Every call below is
`frame.view.embed()…` and resolves to one IPC call:

| today (shadow) | replacement |
| --- | --- |
| `evaluate_in_frame` | `kernel.eval_in_frame(frame, view, nav, expr, &mut trace)` |
| `hit_test_point`, `hit_test_point_with_renderer`, `node_bounds_in_root` | `kernel.hit_test_in_frame(...)` → `HitTargetInfo { found, tag, dom_id, href, bounds }` |
| `visible_link_center*`, `link_at_point`, `link_for_dom_hit` | `hit_test_in_frame` + `href` |
| `visible_text_input_center*` | `hit_test_in_frame` + `tag == "INPUT"` |
| `refresh_frame_focusables`, `collect_focusables` | `kernel.focusables_in_frame(...)` → `Vec<(u32, String)>` |
| `visible_text` | `kernel.visible_text_in_frame(...)` |
| `pointer_down/move/up`, `click_at` | `kernel.pointer_in_frame(..., PointerKind::Down|Up, ...)` |
| `type_into_focused`, `backspace_in_focused`, `move_caret_in_focused` | `kernel.key_in_frame(..., KeyKind, ...)` |
| `ime_preedit/commit/cancel_in_focused` | `kernel.ime_in_frame(..., ImeKind, ...)` |
| `scroll_at`, `scroll_at_with_renderer` | `kernel.pointer_in_frame(..., PointerKind::Wheel, dx, dy, ...)` |

The shell owner is concurrently re-keying the layer table by `(view,
generation)` and presenting child frames; this patch assumes that work and does
**not** add a second map. Where the patch says `surface`, read the host's
surface for `(view, generation)`: `present` takes the pair so a late frame for a
retired generation cannot land on a newer pane's layer.

`FrameRuntime` therefore becomes:

```rust
struct FrameRuntime {
    url: String,
    generation: (ViewId, NavId),   // from the accepted navigation
    viewport_width: u32,
    viewport_height: u32,
    focus_map: Vec<(u32, String)>, // child-reported stops
    last_render: Option<FrameRenderReceipt>,
    // no private surface: the host layer table owns it, keyed by the pair above
}
```

`view: WebView` and `cached_layout` go. `layers` of the patch:

1. `open_configured`: replace `navigate_html` + `run_view_scripts` with
   `kernel.load_in_frame`; store `generation` from the returned outcome; then
   `refresh_frame_focusables` from `focusables_in_frame`.
2. `composite_frame` / `frame_raster`: present through the host's layer table
   with `(view, generation)` so the surface lease is retired on reload, as in
   `P-SHELL-PATCH.md` §3.
3. `evaluate_in_frame(frame, expr)` keeps its signature and body-swaps to
   `eval_in_frame`, returning `.value`; `Some(outcome.frame)` is presented so an
   eval that mutates the page repaints.
4. `hit_test_point` returns `DomHit` built from `HitTargetInfo`; the shell's
   `NodeSlot` uses are replaced by `dom_id`, so `link_for_dom_hit` and
   `activation_target` query the child instead of walking a local tree.
5. Pointer/key/IME methods call the kernel and present `outcome.frame` when it
   is `Some`; `changed == false` must **not** be reported as a successful
   interaction (that is the `ignored_input` detector).
6. `frame_process(frame)` → `kernel.frame_os_pid(frame)` for receipts.

## Stale generations

The kernel refuses a command whose `(view, nav)` no longer matches, before it
writes to the socket (`KernelError::Stale(StaleReason::OlderNavigation)`), and
the child refuses again if the caller raced a reload. Host code must treat
`Stale` as "re-resolve the frame", never as a transport error.

## The two negative detectors

`tools/compat/ms03/negatives.py` reads the host trace and stdout, so two host
additions close them:

1. `crates/ae-shell/src/trace.rs`: add
   `FrameRejected { view, nav, frame, why_stale }` emitted as `frame_rejected`,
   and translate it in `tools/compat/ms03/replay.py::translate`.
2. `window_ui.rs::step_crash` (currently `step_*` around line 8230): after
   `poll_exits`, print `crashed=true` on the step line (keep the existing
   `crashed=<pid>` key for the isolation summary) and, for the pre-crash frame,
   call

   ```rust
   session.active_mut().browser.reject_saved_frame(child, generation)?; // → trace.frame_rejected
   ```

   then `restore_frame` + `load_in_frame`. Reject before the reload so the
   detector sees the classification *after* the death timestamp.

`duplicate_commit` needs no new code once commits go through
`load_in_frame`: the kernel already refuses a second `DocLoaded` for the same
`(view, nav)` with `KernelError::DuplicateCommit`, and the trace records
`error what=duplicate-commit`. The host must present only the accepted first
frame and not re-issue a load for the same generation (the Rune app's
`frame_request` retry loop is the one place to check).

## What still cannot leave the parent

Not reachable over IPC yet, in rough order of effort:

| capability | why |
| --- | --- |
| selection ranges, `select_and_copy_text`, `copy_root_selection_or_control_checked` | needs a selection model across the boundary; `Range` slots are renderer-local |
| `set_root_selection`, `first_text_anchor`, `last_text_anchor` | same |
| `submit_focused_form`, `activate_focused_with_key` (Enter activation) | the child can `form.requestSubmit()`; needs an `Activate` message |
| `is_focused_secure_field`, `is_focused_text_entry`, `focused_control_value` | cheap `Eval` calls once `focused_dom_id` is a `HitTest`/`Eval`; keep for now |
| `stitched_accessibility_tree`, `slot_a11y_target` | `ae-a11y` builds from the document; needs an accessibility message with the semantic subtree |
| BFCache snapshots (`DocumentSnapshot`, `restore_root_snapshot`) | serialized HTML can stay host-side, but a restore must reload the child |
| `sync_same_document_js_history`, `take_pending_navigation` | `history.pushState` and `location` changes originate in the child; needs a navigation-intent message |
| `has_active_dom_animations`, `next_wake_deadline_ms`, `tick_scheduled` | the child must report animation/timer state (`TickDone` already carries `painted`) |
| `resize_root_frame`, `sync_root_scroll` | `Resize`/`Scroll` exist; wiring only |

Once 1–6 in the table above are done, `WebView` is only needed for BFCache
snapshots and selection, so the shadow can shrink to those two and later go.
