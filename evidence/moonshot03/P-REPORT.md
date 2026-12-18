# Node P report — page execution behind the process boundary

Revision: BASE `bf724ff7aee70f3e89383fc40b6f97d4cab926b4` (dirty tree). Node P write
set only: `crates/ae-ipc-schema/`, `crates/ae-ipc/`, `crates/ae-kernel/`,
`crates/ae-renderer/`. Nothing committed.

**Stage reached: transport and execution complete for M1; the parent-side
presentation swap is a patch, not merged.** Six of six required proofs pass
headlessly against real sandboxed children. The AppKit path still presents
in-process because wiring it lives in `crates/ae-shell/**`; the patch is
`evidence/moonshot03/P-SHELL-PATCH.md` and the manual reproduction is in it.

## 1. Discovery (before any change)

`evidence/moonshot03/P-DISCOVERY.md`. Summary: the child never saw HTML. It
booted, applied Seatbelt, took a site lock and answered `Ping`. The trusted
parent did everything else — `Embed::load_html`, `run_document_scripts`,
`layout_live_document`, `paint_live_document`, `ae-raster`, and the AppKit
presentation — so a child PID was a registry entry, and "crash recovery"
re-ran a parent parse after a synthesized `notify_crash` string.

## 2. What changed

**Protocol (ae-ipc-schema).** Version 2 with `Hello`/`HelloAck`/`Reject`
negotiation before any document message; version 1 accepted as a legacy opener
(see §6). New messages: `CreateView`, `LoadDocument`, `Tick`, `Scroll`,
`Resize`, `Cancel`, `Shutdown{reason}`; `DocLoaded`, `FrameHeader`,
`FrameChunk`, `TickDone`, `Cancelled`, `Error{code}`, `ShuttingDown{reason}`.
Typed ids (`ViewId`, `NavId`, `TaskId`, `FrameSeq`) that cannot be zero on the
wire. Every receiver re-derives stride, byte count and chunk count instead of
trusting the sender.

**Transport (ae-ipc).** Frames accumulate through a retained partial buffer, so
a deadline can expire mid-frame without losing bytes; `recv_within` returns
`Timeout` (retryable) and `Closed` separately; `try_recv` gives a non-blocking
pump; `send_raw`/`recv_raw` let a peer pick the wire version at runtime. Bounded
queues: `MAX_PENDING_COMMANDS` (64) in the child, one in-flight frame plus
`MAX_FRAME_BYTES` (16 MiB) in the kernel.

**Child (ae-renderer).** Now owns parsing, DOM, JavaScript, style, layout, paint
and rasterization. It requires builtin fonts and inert resource lookups because
Seatbelt still allows only `sysctl-read`. Cancellation is checked at stage
boundaries by the non-blocking pump; commands that arrive mid-task queue up and
overflow is reported as `QueueFull` instead of growing.

**Kernel (ae-kernel).** Negotiation, view generations (`ViewBook`), stale-frame
rejection (`superseded-view`, `older-navigation`, `replayed-sequence`,
`foreign-process`), frame validation/reassembly, observed child exits
(`poll_exits`, exactly one report per death because the handle is dropped on
collection), `restore_frame`, per-request deadlines, and a JSONL trace writer.

## 3. What the parent still does (honest gaps)

- Hit-testing, `getBoundingClientRect`, focusables, `getComputedStyle` queries,
  find-in-page and history still answer from the parent when the shell is the
  host, because `EvalFrame`/`HitTestFrame`/input messages are not in this
  protocol yet. The patch labels the parent copy a **shadow**.
- Resources are inline only: `document_dir`/`document_url` are unset in the
  child, so external CSS/fonts/images stay inert until node N is pulled forward.
- Damage is currently full-frame (`paint_kind = 1`); there is no repaint-only
  path and no shared-memory ring — pixels travel as 64 KiB chunks on the control
  channel, so a frame costs one copy in the child and one in the parent.
- `Tick` runs timers but does not dispatch input; typing into a page element is
  still a parent-side operation in the reference host.

## 4. Trace

Format frozen by node B: `evidence/moonshot03/TRACE-FORMAT.md`, schema
`aux-engine/moonshot03-trace/1`. Writer: `crates/ae-kernel/src/trace.rs`.
Files: `evidence/moonshot03/bf724ff7a/P-*.jsonl` — one per proof, monotonic
`t_ns` from a per-process base, redacted URLs (`?<n>`), separate counters for
`error`, `cancelled`, `deadline_exit`, `dropped`, `frame_rejected`, `copies`,
and a final `counters` line.

## 5. Proofs (real output)

All runs: `cargo build -p ae-renderer -p ae-kernel --bins`, then
`./target/debug/kernel-demo <scenario> --trace ... --out ...`. Host is an
unsandboxed headless presenter; children are real `ae-renderer` processes under
the unchanged Seatbelt profile.

**1 — script mutates the DOM in the child, that child's frame is presented.** Pass.

```
host pid 19803 renderer os pid 19805 extent 800x300
loaded view 1 nav 1 frame 1 dom_mutations 41 script_errors 0 child_us 87821
presented 1920000 bytes at 800x600, body pixel [192, 57, 43, 255], dot pixel [18, 52, 86, 255]
```

The page's own script appends 40 `div`s and sets `document.body` to `#c0392b`.
The parent receives `dom_mutations = 41` and pixels that only exist if that ran:
body `[192,57,43]`, dot `[18,52,86]`. Trace `P-script-mutation.jsonl`: `spawn`
(renderer_pid), `nav_started` (view-1, nav 1), `copies` (child→kernel), `dom_mutation`
(count 41), `frame_produced` (frame 1), `copies` (kernel→surface),
`frame_presented`, `counters` all zero. Host pid ≠ renderer pid.

**2 — two live sites, two children, distinct verifiable PIDs.** Pass.

```
host pid 19786 site-a child 19788 site-b child 19789
site-a frame 1 from pid 19788 px [192, 57, 43, 255]; site-b frame 1 from pid 19789 px [31, 111, 235, 255]
```

`frame_os_pid` comes from `Child::id()`, not from a registry counter, and each
frame's `process_id` differs. Both sites are locked in different children by the
existing site-assignment code.

**3 — SIGSTOP one child; typing and the sibling stay responsive.** Pass.

```
typed 42 chars into the address field, worst 0 us, root child 19839
scroll y=250 presented frame 2 in 30935 us
scroll y=400 presented frame 3 in 47440 us
scroll y=600 presented frame 4 in 47092 us
scroll y=800 presented frame 5 in 48085 us
stopped child answered in 1202092 us: renderer deadline expired
after SIGCONT the stopped child presented frame 3
counters errors=1 cancellations=0 deadline_exits=1 ...
```

The suspended child is bounded by the 1.2 s request deadline instead of hanging
the host; the surviving tab keeps presenting. Chrome typing is host state (0 µs,
stated as such). After `SIGCONT` the same child resumes presenting.

**4 — kill only that child: one crash report, restore by fresh navigation,
pre-crash frames rejected.** Pass.

```
before kill: root 19856, victim 19858, victim frame 1
crash reports 1 (second poll 0) for victim 19858
restored victim frame with process 3
restored child pid 19888 presented frame 1 on nav 3 (was nav 2)
pre-crash frame re-offered: "superseded-view"
surviving root 19856 presented frame 2
```

`poll_exits` yields exactly one report; a second poll yields none. Restore is a
fresh child plus a new navigation; the pre-crash `(view, nav, frame)` tuple is
rejected as stale and counted in `frame_misses`.

**5 — a changed protocol version fails cleanly.** Pass.

```
ae-renderer: UnexpectedMessage: protocol mismatch: kernel offered 3..=3, renderer speaks 2..=2
v3..=3 against the real child: no shared protocol version: kernel offered 3..=3, renderer speaks 2..=2
offered (3, 3) spoke (2, 2)
after the mismatch, v2 session loaded and framed 1
```

The child rejects before the handshake completes and exits with the distinct
code `3` (`PROTOCOL_MISMATCH_EXIT`); no `AssignSite` or document work happens,
and the typed error names both ranges. A normal session afterwards works.

**6 — same sequence from the AppKit reference path.** **Partial.** The engine
side of the reference host's blocker is fixed (below); the presentation swap is
the patch in `evidence/moonshot03/P-SHELL-PATCH.md`, so the pane does not yet
show child pixels and this proof cannot be claimed from AppKit.

## 6. AppKit blocker fixed here

The reference host's replay failed with
`ae-renderer: expected Hello, got InitRenderer`: an older peer opens with
`InitRenderer` and never negotiates. The child now chooses the wire version from
the opener — `Hello` → v2 negotiation, `InitRenderer@v1` → legacy lifecycle mode
(`PROTOCOL_LEGACY_VERSION = 1`) — and answers in that version. A stale host
binary works again without changes on its side:

```
legacy v1 opener accepted: ready=41 sandbox_enforced=true
legacy child exited with exit status: 0
```

(`P-legacy-handshake.jsonl`.) v1 carries lifecycle messages only; views, frames
and cancellation need v2.

## 7. Verification

```
cargo fmt --all -- --check                       # clean
cargo clippy -p ae-ipc-schema -p ae-ipc -p ae-kernel -p ae-renderer \
  --all-targets -- -D warnings                   # clean
cargo test  -p ae-ipc-schema -p ae-ipc -p ae-kernel -p ae-renderer
  4 + 8 + 13 + 2 passed, 0 failed                # ae-ipc-schema 8, ae-ipc 4, ae-kernel 13, ae-renderer 2
```

`unsafe`: no new block. `ae-ipc` stays at its ledger budget of 1 (the inherited
fd adoption); `ae-ipc-schema`, `ae-kernel`, `ae-renderer` remain Tier 0.
**`security/unsafe-ledger.toml` delta: none.**

## 8. What the integrator must apply

1. `evidence/moonshot03/P-SHELL-PATCH.md` — `FrameRuntime` child fields, child
   load, child-frame presentation, observed crash instead of `notify_crash`,
   shutdown and trace close. Also change `IsolatedSession` call sites that relied
   on the old one-shot handshake.
2. `Cargo.toml`: add `ae-shell-headless = { path = "crates/ae-shell-headless" }`
   to `[workspace.dependencies]`; `crates/ae-renderer/Cargo.toml` currently uses
   a direct path dependency and should switch to `.workspace = true` once the
   root manifest carries it. `ae-renderer` now legitimately depends on
   `ae-dom`, `ae-embed`, `ae-js-vm`, `ae-layout`, `ae-raster`, `ae-render-tree`,
   `ae-runtime`, `ae-shell-headless` — it executes pages, which is the point of
   the node, but it does enlarge that binary.
3. Run the demo scenarios after any renderer change; they are the fastest
   regression gate for the boundary (`cargo build -p ae-renderer -p ae-kernel
   --bins` then `kernel-demo <scenario>`).
4. Do not merge the shadow away yet: `EvalFrame`/`HitTestFrame`/input messages
   are the M2 work that lets `FrameRuntime.view` go.

## 9. Open gates

- AppKit presentation of child frames (proof 6) — patch pending, unmeasured.
- In-flight frames from a timed-out request are drained by the next request; a
  reply that arrives after *two* consecutive timeouts on the same child is
  discarded as a unit, which is correct but leaves the child's scroll position
  ahead of the last presented frame. No input path depends on it yet.
- Damage is full-frame; shared-memory rings and `IOSurface` leases are not here.
- `Tick` exists but nothing drives it on a clock in the demo beyond explicit
  calls, and no host sends input into a child yet.
- v1 compatibility covers lifecycle only; a v1 peer cannot load a page.
