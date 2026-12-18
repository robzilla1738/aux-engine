# Parent-side patch for node P (integrator applies)

`crates/ae-shell/**` and `crates/ae-appkit/**` are outside node P's write set.
This is the exact change needed for the AppKit reference path to present
**child-produced** frames (proof 6), written against BASE
`bf724ff7aee70f3e89383fc40b6f97d4cab926b4`.

## What the patch does and does not do

It moves **presentation** onto the isolated path: the pixels an AppKit pane shows
come from the sandboxed child, the receipt's `process_id` is the child's real OS
pid, and a child death is observed instead of synthesized.

It keeps the parent `WebView` as an explicitly labelled **shadow** for the
questions M1 does not route over IPC yet — `evaluate_in_frame`, hit-testing,
`getBoundingClientRect` probes, find-in-page, focusables, `visible_text`. Those
queries still answer from a parent document, so a page load currently executes
its scripts twice (once in the child, once in the shadow). The diagnostic
surface must say so; removing the shadow is the M2 job once `EvalFrame`,
`HitTestFrame` and input messages exist.

## 1. `FrameRuntime` gains the isolated fields

`crates/ae-shell/src/interactive/mod.rs`

```rust
#[derive(Debug)]
struct FrameRuntime {
    url: String,
    view: WebView,              // shadow: queries only, never presented
    viewport_width: u32,
    viewport_height: u32,
    focus_map: Vec<(u32, NodeSlot)>,
    last_render: Option<FrameRenderReceipt>,
    cached_layout: RefCell<Option<CachedLayout>>,
    /// Real OS pid of the child that owns this frame (was a registry id only).
    renderer_os_pid: Option<u32>,
    /// Latest frame the child produced for the current generation.
    child_frame: Option<ChildFrameSlot>,
    /// Presentation target; the only pixels AppKit reads.
    surface: Surface,
}

/// One accepted child frame plus the generation it belongs to.
#[derive(Debug)]
struct ChildFrameSlot {
    view: ViewId,
    nav: NavId,
    seq: FrameSeq,
    width: u32,
    height: u32,
    damage: DamageRect,
}
```

`Surface` is the kernel-side presentation helper (see `crates/ae-kernel/src/session.rs`
`note_presented`); if the integrator prefers, keep the buffer in the shell and
call `kernel.note_presented` for counting — either way it is a `Vec<u8>` of
`width * height * 4`.

## 2. `open_configured`: load through the child

Replace the `partition.create_view` / `navigate_html` / `run_view_scripts` block
(mod.rs:541-561) with a child load, keeping the shadow load behind it:

```rust
// Isolated load: the child parses, scripts, styles, lays out and paints.
let outcome = kernel.load_in_frame(root_frame, initial_url, initial_html, &mut trace)?;
let surface = Surface::new(viewport.0, viewport.1);
let mut runtime = FrameRuntime::new_isolated(root_frame, initial_url, surface);
runtime.renderer_os_pid = outcome.os_process_id;
runtime.child_frame = Some(ChildFrameSlot::from(&outcome));
kernel.note_presented(&outcome, &mut trace)?;

// Shadow load for M1 queries only; scripts run here a second time.
let mut view = partition.create_view(...)?;
view.navigate_html(initial_url, initial_html)?;
view.set_document_view(...);
runtime.view = view;
runtime.focus_map = collect_focusables(&runtime.view)?;
```

`InteractionBrowser` gains `trace: Trace` (created next to the surface, path from
`AUX_TRACE_JSONL`) and a `DiagnosticsSource` field whose value is
`"child"` for pixels and `"shadow"` for queries.

## 3. `composite_frame`: present the child frame

`composite_frame` currently paints `document` in-process (mod.rs:3927-3972).
Replace the `external_presenter` branch body so the receipt describes the child:

```rust
let frame = self.frame_ref(frame_id)?;
let os_pid = self.kernel.frame_os_pid(frame_id)?;
let slot = frame.child_frame.as_ref().ok_or_else(|| {
    InteractionError::InvalidState("frame has no child-produced pixels".into())
})?;
let _ticket = self.schedule.begin_frame(self.clock_ns)?;
self.clock_ns = self.clock_ns.saturating_add(8_333_333);
let render_us = elapsed_us(started);
self.frame_times_us.push(render_us);
let receipt = FrameRenderReceipt {
    frame_id,
    process_id: self.kernel.frame_process(frame_id)?,
    width: slot.width,
    height: slot.height,
    png_bytes: 0,
    non_background_pixels: count_non_background(&frame.surface),
    display_items: 0,
    selected_fragments: 0,
    ready_tiles: 1,
    gpu_presented: false,
    render_us,
};
```

and `DiagnosticFrame { renderer_os_pid: Some(os_pid), source: "child" }` on the
trace line. `frame_raster` returns `frame.surface` instead of
`paint_live_document_raster`, so `measure_ring_pixels` measures child pixels.

## 4. `crash_and_restart_child_frame`: observe, do not synthesize

Replace `self.frame_ref(frame_id)?.view.notify_crash(...)` (mod.rs:3372) with:

```rust
// One crash report per death, produced by the kernel from the real exit.
let exits = self.kernel.poll_exits(&mut self.trace)?;
let exit = exits.iter().find(|e| e.frame_id == frame_id)
    .ok_or_else(|| InteractionError::InvalidState("no observed child exit".into()))?;
trace.frame_rejected(...); // every pre-crash ChildFrameSlot is now stale
```

Then `kernel.restart_process`/`restore_frame`, then
`kernel.load_in_frame(frame_id, &frame_url, recovery_html, &mut self.trace)`, and
store the new `ChildFrameSlot`. Do **not** re-`navigate_html` in the parent for
pixels — only to refresh the shadow, if the shadow is kept.

## 5. Shutdown

`InteractiveBrowser::shutdown` must call `self.kernel.shutdown()` and
`self.trace.close()`; the trace must never be dropped open.

## Verification to paste into the milestone report

```
cargo build -p ae-shell
AUX_TRACE_JSONL=evidence/moonshot03/$(git rev-parse --short HEAD)/P-preview-appkit.jsonl \
  ./target/debug/ae-shell --window https://site-a.test/ ...      # two panes, one site each
# 1. confirm the receipt's renderer_pid equals `pgrep -f ae-renderer`
# 2. `kill -STOP <pane-2 pid>`; type in the address field; scroll pane 1
# 3. `kill -KILL <pane-2 pid>`; expect exactly one crash line, fresh nav, stale frames rejected
```

## Manual reproduction script (until the patch lands)

The demo binary reproduces every kernel-side step the patch will call:

```
cargo build -p ae-renderer -p ae-kernel --bins
B=$(git rev-parse --short HEAD); mkdir -p evidence/moonshot03/$B
./target/debug/kernel-demo suspend --trace evidence/moonshot03/$B/P-headless-suspend.jsonl --out /tmp/p3
./target/debug/kernel-demo terminate --trace evidence/moonshot03/$B/P-headless-terminate.jsonl --out /tmp/p4
```

The AppKit pane is not involved in those runs, which is exactly what proof 6
still has to close.
