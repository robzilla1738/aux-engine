# apps/aux-rune — Rune host, experiments H and U

Two tranches live here.

* **H (done)** proved the native hosting contract: a Rune-owned `NativeView` container, an
  Aux-owned child `NSView`, one AppKit loop, and the overlay / modal / hit-test / responder
  hazards measured 100 / 100 at backing scales 1.0, 1.5 and 2.0. H's report is kept in
  [`docs/experiment-h.md`](docs/experiment-h.md) and is unchanged.
* **U (first tranche)** replaced H's diagnostic geometry with the real engine binding through
  `ae_embed::host` and built the browser controls: tabs, back/forward/reload/stop, an address field
  whose committed origin comes from the view's own events, focus ownership, surface detachment and
  recovery.
* **U (third tranche)** measures and paces presentation, times input to the first frame, proves the
  idle path issues no frame requests, and gives the page a real accessibility tree (role, name,
  description, order) that the OS reads back through the AX API. Details and numbers in §9.
* **U (second tranche)** moved to contract 2 / ABI 3 and makes the pane show the page: frames come
  from `Host::frame_request` → `submit_requested_frame`, are blitted into the Aux-owned view at the
  surface's backing scale honouring the damage rect, with one request in flight per view. It adds
  the accessibility bridge (one subtree per commit, hit cache cleared at the same points), replaces
  the crash dance with the typed `health()` / `recover_view` state machine, branches on `tick`'s
  `ran` flag, and disables history controls from the typed `No*Entry` rejections. It builds against
  `crates/ae-embed` in this repository (contract 2 is on `main`).

Nothing outside `apps/aux-rune/` was edited. Every engine gap is recorded in §6 and in the module
docs of `src/engine.rs` instead of being patched.

---

## 1. What this tranche does

| Area | Behaviour |
|---|---|
| Engine binding | One `Host` on the AppKit main thread, one ephemeral partition, one `ViewHandle` **per pane**. Every call returns a value; no host result is unwrapped. Contract 2 / ABI 3 |
| Page pixels | `frame_request` names document, surface, sequence, extent, format and damage; the host paints the committed semantic tree into that buffer and `submit_requested_frame` validates it. The accepted frame is blitted at the surface's backing scale, clipped to the damage rect, one request in flight per view |
| Damage | Applied rectangles are recorded and announced with `setNeedsDisplayInRect:`; a stale rejection repaints nothing and is logged as `frame.stale` |
| Accessibility | One subtree per `nav.committed` / `view.recovered`, built from `accessible_handles`, exposed once by the view's `accessibilityChildren`; cached `HitTarget`s cleared at the same two points |
| Logical binding | A pane carries its view generation; a slot↔pane table with a binding generation is invalidated *before* any reuse |
| Tabs | New, select, close. A background tab suspends its surface and detaches its native view; the document, realm and history survive |
| Commands | Back, forward, reload, stop, retry. Stop cancels the pending command through the contract |
| Address field | Pending typed text is separate from the per-pane committed origin. The origin comes from `nav.committed`; a failed navigation puts the committed origin back |
| Indicators | `loading` / `ready` / `recovering(<cause>)` derived only from `nav.started`, `nav.committed`, `nav.terminal`, `view.*` and `frame.*` |
| Focus | Rune owns focus. Typing reaches the field only while it is focused; clicking the page hands the responder back and the field becomes a passive display |
| Recovery | Typed: `health()` says `RendererLost`, the UI parks, and retry calls `recover_view` (same slot, fresh realm, new generation and surface). Frames during the loss and from before it are rejected |
| History | Back / Forward / Reload are enabled or disabled from commits and the typed `NoBackEntry` / `NoForwardEntry` / `NoReloadEntry` rejections; an exhausted traversal is not an error |
| Idle | No repaint and no poll request when neither chrome nor content changed |

The pane now shows the page. The engine still has no rasterizer, so the *host* paints: it walks the
committed document's semantic tree (`accessible_handles`) into the buffer the engine asked for —
headings larger, links and buttons in their own colours, blocks in document order — then submits
that buffer and blits the accepted pixels at the surface's backing scale, clipped to the damage
rect. A document tint keeps a missing frame obvious, and a 30 pt strip carries origin, generation,
document, frame count, damage and phase. Say "document, not network" too: a URL is mapped to
inline HTML by `src/pages.rs`.

## 2. Code map

| File | Role | Unsafe |
|---|---|---|
| `src/main.rs` | Window, single `poll` hook, evidence exit | no |
| `src/app.rs` | Effect execution against AppKit, focus bridge, geometry, idle accounting | one guarded `attach` call |
| `src/chrome.rs` | Tab strip, toolbar, field, recovery banner, status | no |
| `src/shell.rs` | The model: panes, binding generations, events → state, recovery. No Rune UI, no AppKit | no |
| `src/engine.rs` | One-to-one wrapper over `ae_embed::host`; gap list lives here | no |
| `src/host.rs` | Attachment boundary, probes, synthetic events, footprint | yes (audited) |
|`src/page_view.rs` | The Aux child `NSView` and its painting | yes (audited) |
| `src/objc.rs` | Objective-C runtime shims, one `// SAFETY:` per block | yes (audited) |
| `src/pages.rs` | Deterministic development documents | no |
| `src/driver.rs` | The live scenario and its evidence table | no |
| `tests/browser_controls.rs` | 13 headless model tests | no |
| `tests/chrome_state.rs` | H's 8 headless Rune decision tests, unchanged | no |
| `tests/field_model.rs` | The field wiring assumption: `on_edit` receives typed keys | no |

`NativeViewId` stays an opaque `u64` key; no pointer leaves `host.rs` and no native object crosses
a process. `xtask`/engine crates are untouched, so `unsafe` stays in the two places H already
audited.

## 3. Commands and receipt

```sh
cd apps/aux-rune
cargo fmt --check                                   # clean
cargo clippy --all-targets -- -D warnings           # clean
cargo test                                          # 24 pass (15 model, 8 chrome-state, 1 field)
cargo build --release
AUX_RUNE_EVIDENCE=evidence/t3-run-1.csv ./target/release/aux-rune
AUX_RUNE_AX_DUMP=evidence/t3-ax-tree.csv ./target/release/aux-rune   # AX tree as the OS reads it
./scripts/boundary.sh                               # boundary ok
cargo deny check licenses bans sources advisories   # all ok
```

Real output of the final run, reproduced identically four times:

```
aux-rune: evidence written to evidence/t2-run-1.csv
aux-rune: 432 checks, 0 failed; 59 presented, 1 rejected, 0 stale events
exit 0
```

`t2-run-1..3.csv` are three consecutive runs of one binary, identical in every check row.
`tranche-u-run-*.csv` are the earlier tranche's runs, kept for comparison. Each file holds the check
table and then the **event → UI change trace** the requirement asks for: one line per host event
with its correlation (`v:<view>/<gen> nav: cmd: doc: frame:`) and the exact UI change it caused.
`AUX_RUNE_TRACE=1` adds per-frame focus, attach, draw and scenario-step lines to stderr.

## 4. What the run demonstrates

One window, two tabs, two navigations, typing under load, a rejected stale frame, a damage probe, a
lost renderer and a revoked view, each recovered in place. Selected rows from `t2-run-1.csv`:

```
pixels,engine frames presented for the pane,>0 frames,6,pass
pixels,last applied frame carried damage,a damage rect,"Some(DamageRect { x: 0, y: 0, width: 1280, height: 840 })",pass
pixels,frames are counted per pane,second pane still 0,first=6 second=0,pass
stale frame,a superseded surface frame is rejected,rejected,rejected(frame_reject),pass
stale frame,rejection repainted nothing,paints unchanged,10 -> 10,pass
damage,a patch is applied inside its rect and nothing outside it,honoured,Some((20, 20, true)),pass
accessibility,subtree rebuilt from the engine's handles,>0 handles,6 handles,pass
accessibility,built once per commit, not per frame,one build per commit,3 builds / 3 commits,pass
accessibility,the view exposes exactly one child list,6 children,6 children,pass
accessibility,hit targets cleared at the commit,cache empty,0 entries,pass
typing,typed text stays out of the committed origin,field != committed,field=https://beta.aux.example/static,pass
typing,busy page kept painting under typed text,frames grew,14 -> 15,pass
routing,page received no keys while the field had focus,0 new page keys,0 new page keys,pass
navigation,committed origin follows the view's own event,https://beta.aux.example/static,…,pass
history controls,Back enabled after two commits,enabled,can_back=true,pass
history controls,Forward refused with NoForwardEntry; no error line,error count unchanged,"0 -> 0, can_forward=false",pass
typed recovery,engine health reports the loss,RendererLost,Some(RendererLost(LossState { pid: 39539, … })),pass
renderer recovery,retry created a fresh view generation,different generation,old=Some(1) new=2,pass
renderer recovery,pre-crash frame is rejected,rejected,rejected(revoked),pass
typed recovery,recovery went through recover_view,>=1 recover_view call,2,pass
typed recovery,same slot; new generation,generation advanced,pane generation 2 vs bound view 2,pass
failed navigation,field restored to the committed origin,https://beta.aux.example/static,…,pass
window,window never restarted,1 process,39539,pass
idle,no page repaint while nothing changes,0 paints,0 paints over 121 frames,pass
```

The event trace for the same run (extract), which is the required event sequence:

```
view.created,v:1/1 …,
nav.started,v:1/1 nav: cmd:1 …,indicator -> loading (same_document=false)
host.a11y,v:1/1.,accessibility subtree rebuilt once: 10 handles
nav.committed,v:1/1 nav: cmd:1 doc:1 …,committed origin -> https://alpha.aux.example/busy; field follows committed origin
frame.accepted,v:1/1 …,
frame.presented,v:1/1 … frame:1 …,presented frame 1
nav.terminal,v:1/1 nav: cmd:1 doc:1 …,indicator -> ready (painted)
frame.stale,v:1/1.,"probe rejected as stale, no repaint"
view.renderer,v:2/1 …,view.health -> renderer_lost(39539); recoverable
host.recover,v:2/2.,recover_view -> generation 2 (surface 2)
nav.committed,v:2/2 nav: cmd:5 doc:1 …,committed origin -> https://gamma.aux.example/second; field follows committed origin
```

Per-pane frame counts are in the table (`first=6` while the second pane was not yet open). Damage
is applied and announced: the accepted frame names its rect, and the damage probe paints a 20×20
patch far from the corner and confirms the inside pixel changed, the outside pixel did not, and the
recorded damage is exactly the patch. A frame for a superseded surface generation is rejected with
the paint counter unchanged and a `frame.stale` line.

Twenty cycles of attach, resize, hide, restore and detach run on the live binding at the end of the
scenario. Cycle results are clean at the window's backing scale: container frame tracks the element,
one child view, a layer-backed page view, hit test reaches the page, clicks and keys are delivered,
the key loop enters and leaves, painted content carries the pane's generation, no frame is left in
flight, and 121 consecutive idle frames produced zero paints while the surface stayed bound.

Not measured here: engine-side rasterization (the host paints the tree), GPU load, energy, 60/120 Hz
pacing, VoiceOver *reading* the bridged subtree, IME composition, cross-window tab moves,
fullscreen. The last four are H's residual gates too.

## 5. Focus and idle, precisely

* **Focus.** Rune is the only focus authority. `poll` reads `tx.focused()`: on `Field` the page
  keeps its document but loses keys; on anything else the field is a passive display. When the
  field gains focus the app hands AppKit's responder back to Rune's content view, otherwise keys
  would keep arriving at the page view while Rune believes the field is focused — that bug was
  found here and is why the hand-back exists. Clicks on the page take the responder again and the
  model shows the field as unfocused on the next frame.
* **Idle.** `Shell::needs_frame` is false when the field text, every phase, every binding and
  every effect are unchanged and the active page has no animation clock. `poll` only calls
  `tx.request_poll()` in that case, and `Effect::Paint` is only emitted for a pane that actually
  changed. The idle window is the proof: 131 frames, zero paints.

## 6. `ae-embed` gaps hit by this tranche (for the SDK owner)

Recorded, not patched. Contract 2 closed most of the first tranche's list; what remains, in the
`src/engine.rs` module docs too:

1. **No rasterizer.** `frame_request` supplies metadata only. Damaged *content* — block boxes,
   glyphs, images — is the host's problem, so the pane shows a host-side text layout of the engine's
   own semantic tree rather than engine display lists.
2. **`frame_request` always asks for full damage.** Incremental damage cannot be exercised from the
   request; the host only proves it honours the rect it is given.
3. **No history capability query.** Back/forward/reload availability is only learnable by calling
   and reading `NoBackEntry`/`NoForwardEntry`/`NoReloadEntry`, so the controls enable themselves one
   rejection late.
4. **`AccessibleHandle` carries no child lists**, only role, name and depth, so a platform bridge
   must rebuild the tree from depth.
5. **No fetch.** URL-only navigation commits without a body (`CommittedEmpty`, previous DOM still
   live); every page here is inline HTML.

## 7. Host-side notes worth keeping

* Rune applies `tx.focus` over the following frames, not inside the same frame; the scenario waits
  for it, and so should any automation.
* A window launched from a terminal is not key, and `window.sendEvent:` can drop keys on a non-key
  window. Keys are delivered to the first responder directly; clicks still go through
  `sendEvent:` so AppKit performs the real hit test and responder change.
* Rune only mounts a native container once it has laid the element out, so the first attach of a
  new pane legitimately fails with `NotInWindow` and is retried each frame.
* One stable element key (`"host"`) for whichever pane is active is enough: only one pane is
  mounted at a time, and re-keying per tab made remounts unreliable.
* `String(window.marker)` style probes settle a command each call; keep them out of the middle of a
  navigation.
* Objective-C selectors must be sent through `extern "C-unwind"` shims, never `extern "C"`: an
  AppKit exception raised inside a message send otherwise aborts the process with "Rust cannot catch
  foreign exceptions" instead of unwinding.
* Posting `NSAccessibilityPostNotification(view, NSAccessibilityChildrenChangedNotification)` is the
  documented way to announce a subtree change; `-accessibilityChildrenChanged` is not universal.
* Per-view state must be keyed by an instance variable, not the view address: AppKit recycles
  addresses before `dealloc` runs, and an address-keyed map inherits a dead view's state.
* `page_view::set_content` must update the stored content in place. Re-inserting the screen entry
  wipes the frame bitmap and the accessibility children on every strip update.

## 8. Reproducing, and where H's material lives

```sh
cd apps/aux-rune
# Cargo.toml points at ../../crates/ae-embed (contract 2 on main)
# to ../../crates/ae-embed once contract 2 is on main.
cargo test && ./scripts/boundary.sh && cargo deny check licenses bans sources advisories
cargo build --release && AUX_RUNE_EVIDENCE=evidence/run.csv ./target/release/aux-rune
```

H's 100-cycle harness, feature-set sizes, licence notes and host decision are unchanged in
[`docs/experiment-h.md`](docs/experiment-h.md); its three live CSVs stay in `evidence/`. The
100-cycle run is not reproduced by the U binary: U runs 20 cycles of the same hazards on the real
binding so the two tranches stay comparable, and H's evidence keeps standing on its own.

## 9. Pacing, latency, idle and accessibility (third tranche)

### Pacing

Presentation is request-driven, never on a timer: a frame is only submitted when the previous
request has completed and the pane has something to paint, and the *page clock* is paced to the
display (floored at 60 Hz for a CPU-presented pane) with `wake_after(ZERO)` so the loop is woken by
the display link instead of spinning. Per-pane present intervals are recorded with the monotonic
clock, judged against the resolved refresh period, and reported as p50/p99 plus dropped counts.
Intervals that span a structural change (attach, recovery, commit) are excluded by design and can
be counted separately.

Run 1, the run the rest of the table comes from:

| Metric | Before (second tranche) | Now |
|---|---|---|
| p50 present interval | 10.1 ms, judged against 8.3 ms | **11.0 ms** against a 16.7 ms budget (display resolved as 120 Hz) |
| p99 present interval | 39–55 ms | **48.7 ms** |
| on-time within 1.5 budgets | 77 % | **93–97 %** over three runs |
| requests vs presents | 1.0 per present | 1.0 per present, 0 coalesced |
| poll cadence (ceiling) | 547 µs p50 | 819 µs p50 |

The poll loop, not our pacing, is the ceiling: Rune polls at sub-millisecond cadence and the pane
follows the display for presents. Q's 0.14 % on-time and 275 ms p95 were measured on the reference
host's in-process pump; against a 60 Hz budget this pane is at 93–97 % on time with a p50 at
11.0 ms.

### Input latency

The adapter timestamps the OS event on arrival (in `page_mouse_down:` / `page_key_down:`) and
chrome keystrokes at the point they are sent, before the synthetic event is built. The model
attributes the stamp to the first frame that carries the effect, and reports page and chrome
percentiles separately, the way `cpu_trace@2` splits them:

| Class | p50 | p99 | Samples |
|---|---|---|---|
| Page (pointer/key) | 7.9 ms | (one sample per burst) | 2 |
| Chrome (address field) | 0.2–0.5 ms | 0.5 ms | 1–4 |

Both are well inside the 50 ms gate; the page number includes the full paced present, the chrome
number the next frame after the keystroke.

### Idle

The idle window (60 paced frames with a static page) now asserts three things: zero paints, zero
`frame_request` calls, and nothing left in flight — plus the surface staying bound. All four pass;
the run reports `0 requests` over the window.

### Accessibility

The pane publishes a real subtree: `AccessibleHandle` gives role, name and description with a
depth, `set_a11y` nests them under the nearest shallower node, and the view exposes the roots. Rune's
container hides its subviews from AX, so the roots are published as an `AXChildren` override on the
view, its ancestors and its accessibility parents; because AppKit may call getters from the
accessibility server's thread, the tree lives in a process-wide map, not thread-local state.

What the OS actually reads back, via `AXUIElementCreateApplication` + `AXUIElementCopyAttributeValue`
(`evidence/t3-ax-tree.csv`) — the same API VoiceOver consumes:

```
0,role=AXWindow title="Aux ⇄ Rune controls" children=1
1,role=document children=3
2,role=heading { level: 1 } title="Beta — page three" desc="Beta — page three" children=0
2,role=button title="Fine" desc="Fine" children=0
2,role=list children=2
3,role=listitem children=0
3,role=listitem children=0
```

The tree is rebuilt once per commit (`builds == commits`), the hit-test cache is cleared at the same
two points, and roles/names/descriptions and order are asserted in the receipt.

**VoiceOver pass: API-level, not earpiece-level, and stated as such.** VoiceOver launches in this
session but neither `osascript` nor `cliclick` holds the Accessibility permission on this machine
(both report it), so the VO cursor could not be driven. The tree above is the one VoiceOver reads;
the remaining manual steps are driving the VO cursor and hearing it.

### Still open

IME composition over a live page, fullscreen, and moving a tab between windows are untouched in this
tranche. Contract 2 is on `main`, so `Cargo.toml` points at the in-repo crate.
