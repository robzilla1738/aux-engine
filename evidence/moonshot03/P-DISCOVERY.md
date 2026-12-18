# Moonshot 03 — page ownership discovery (node P)

Recorded 2026-12-17 by node P before any code change, on BASE
`bf724ff7aee70f3e89383fc40b6f97d4cab926b4` (dirty tree per
`evidence/moonshot03/BASELINE.md`).

Question: **which untrusted document work runs in which process today?**

Answer: **none of it runs in the child.** The kernel spawns a strictly
sandboxed `ae-renderer` child, locks it to a site, pings it — and the shell then
parses, scripts, styles, lays out and rasterizes the same page in the trusted
parent process on the AppKit main thread. A child PID is a registry entry, not a
worker.

## 1. What the child is today

`crates/ae-renderer/src/main.rs`

| Step | Line | Work |
| --- | --- | --- |
| `apply_current_process_sandbox(Renderer)` | 23 | Seatbelt `(deny default)` + `sysctl-read`, before any byte |
| `RendererChannel::from_inherited_env()` | 26 | adopt fd 3 |
| `InitRenderer` | 28 | compare `protocol_version == PROTOCOL_VERSION`, else error out |
| `RendererReady` | 36 | report `sandbox_enforced` |
| loop | 42-62 | `AssignSite` (lock once), `Ping`, `Shutdown` |

`crates/ae-renderer/Cargo.toml` dependencies: `ae-base`, `ae-ipc`,
`ae-ipc-schema`, `ae-sandbox`. **Zero** document crates: no `ae-html`, `ae-dom`,
`ae-js-vm`, `ae-style`, `ae-layout`, `ae-paint`, `ae-raster`, `ae-runtime`,
`ae-embed`. The child never sees HTML.

## 2. What the parent does with the child

`crates/ae-shell/src/interactive/mod.rs`

| Step | Line | Work |
| --- | --- | --- |
| `open_configured` | 525-533 | `IsolatedSession::new(...)`, `warm_spare()` — real sandboxed spawn |
| 536 | `kernel.ping_process(root, nonce)` — feeds `spare_assign_us` |
| 541-558 | `partition.create_view(...)`; `view.navigate_html(initial_url, initial_html)` — **in-process parse** |
| 560-561 | `run_view_scripts(&mut view, ...)` — **in-process script execution** |
| 564-568 | `collect_focusables`, `kernel.set_focusables`, `start_root_history(snapshot_html)` |
| 615 | `composite_frame(root_frame)` — **in-process layout + paint + raster** |

`FrameRuntime` (`mod.rs:354-362`) holds `view: WebView`, `focus_map`,
`cached_layout`. `WebView` (`crates/ae-embed/src/sdk.rs:314`) owns `Embed`
(`crates/ae-embed/src/lib.rs:84`), which owns `document: Option<DocumentRef>`
over `ae-dom`, plus the JS `Session`. Everything below the kernel boundary is
`Rc`/`RefCell` on the main thread.

## 3. The five stages, by file and function

| Stage | Executes in | Entry point |
| --- | --- | --- |
| Parse | parent | `Embed::load_html` → `Document::set_document_html` (`ae-embed/src/lib.rs:429`) |
| DOM | parent | `ae-dom::Document` behind `RefCell`; reads via `Embed::document()` (`:221`), writes via `with_document_mut` (`:260`) |
| JS | parent | `run_view_scripts` (`mod.rs:4378`) → `WebView::run_page_scripts` → `Embed::run_document_scripts` (`:453`) → `ae-js-vm` `Session::run_script` |
| Style | parent | `geometry::layout_live_document` (`geometry.rs:291`) → `ae-runtime`/`ae-render-tree`/`ae-style` cascade inside `render_live_document_view` |
| Layout | parent | same call chain → `ae-layout` `FragmentTree` |
| Paint generation | parent | `geometry::paint_live_document(_raster)` (`geometry.rs:694/704`) → `ae-paint::DisplayListBuilder` |
| Raster | parent | `render_live_document_view` (`ae-shell-headless/src/render.rs:1541`) → `ae-raster` CPU |
| Presentation | parent | `FrameRenderReceipt{png_bytes, …}` from `composite_frame` (`mod.rs:3896`); the window path renders again through `viewport_renderer.rs` → AppKit `CGImage` |

Style/layout are computed twice in the headed path (once for hit-test/geometry
queries, once inside the presenter). Both copies are in the parent.

## 4. What "crash" and "isolation" actually prove today

`crash_and_restart_child_frame` (`mod.rs:3355`):

1. `view.notify_crash(...)` — a *string* handed to the in-process delegate; the
   child is not involved, so the "crashed renderer" keeps rendering nothing.
2. `kernel.restart_process` kills the PID and spawns a replacement (real OS
   work, real PID).
3. `partition.create_view(...)` + `navigate_html` re-parse `recovery_html` in
   the parent.

So "crash recovery" recovers a *process registry entry*, and the re-render is a
parent parse. The delegate "crash" notification is synthesized by the shell, not
observed from the child.

`kernel.frame_process()`/`ping_process()` are the only evidence linking a frame
to a live child, and `RendererHandle::ping` is a sync round trip.

## 5. What must move (M1 scope)

Move, behind the existing fd-3 channel and the existing site lock:

| Stage | New owner | Contract |
| --- | --- | --- |
| Parse | child | `LoadDocument{view, nav, task, url, html, scroll}` → `DocLoaded` |
| DOM + JS | child | script runs in the child; mutation count returns in `DocLoaded`/`TickDone` |
| Style, layout, paint, raster | child | child returns a validated `FrameHeader` + `FrameChunk`s for the parent to present |
| Presentation | parent | parent blits into its surface, drops stale generations, counts copies |
| Cancellation | child | `Cancel{task}` at stage checkpoints → `Cancelled` |
| Crash truth | parent | child death is observed (`waitpid`/EOF), never synthesized |
| Version | both | `Hello`/`HelloAck`/`Reject` negotiation before any document message |

Stays in the parent for M1 (deliberately, and stated as such): hit-testing
geometry queries (`getBoundingClientRect`, `elementFromPoint`), focus/util
queries, history/BFCache, chrome input dispatch, and network fetching — the
child gets inline documents only, with `document_dir`/`document_url` unset so
external references stay inert. Ambient filesystem and network stay denied.

Child-side render options are forced to builtin fonts with `system_fonts:
false`, because the Seatbelt profile denies file reads
(`ae-sandbox/src/lib.rs:145-152`: the only allow is `sysctl-read`).

## 6. Consequences for this milestone

- `ae-renderer` gains the document crates and becomes the owner of page work;
  the parent keeps only presentation, so a suspended child cannot block the
  host's chrome or a sibling child.
- The kernel needs a deadline-bounded receive (`ae-ipc` read timeout), a
  negotiation phase, an in-flight frame assembler with a cap, and explicit
  stale-frame rejection keyed by `(view generation, nav, frame)`.
- The shell still needs one integration step (section 6 of the report):
  `FrameRuntime` swaps `view: WebView` for a kernel `ViewHandle`, and
  `crash_and_restart_child_frame` drops `notify_crash` in favour of the observed
  child exit. Until the integrator applies it, the demo binary
  (`crates/ae-kernel/src/bin/kernel-demo.rs`) is the presenting host and the
  AppKit reproduction is a patch plus a manual script.
