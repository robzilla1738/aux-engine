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
* **U (this tranche)** moves to contract 2 / ABI 3 and makes the pane show the page: frames come
  from `Host::frame_request` → `submit_requested_frame`, are blitted into the Aux-owned view at the
  surface's backing scale honouring the damage rect, with one request in flight per view. It adds
  the accessibility bridge (one subtree per commit, hit cache cleared at the same points), replaces
  the crash dance with the typed `health()` / `recover_view` state machine, branches on `tick`'s
  `ran` flag, and disables history controls from the typed `No*Entry` rejections. It builds against
  the `sdk-contracts` worktree until contract 2 lands on `main` (see `Cargo.toml`).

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
AUX_RUNE_EVIDENCE=evidence/t2-run-1.csv ./target/release/aux-rune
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
# Cargo.toml points at ../../worktrees/sdk-contracts/crates/ae-embed for contract 2; flip it back
# to ../../crates/ae-embed once contract 2 is on main.
cargo test && ./scripts/boundary.sh && cargo deny check licenses bans sources advisories
cargo build --release && AUX_RUNE_EVIDENCE=evidence/run.csv ./target/release/aux-rune
```

H's 100-cycle harness, feature-set sizes, licence notes and host decision are unchanged in
[`docs/experiment-h.md`](docs/experiment-h.md); its three live CSVs stay in `evidence/`. The
100-cycle run is not reproduced by the U binary: U runs 20 cycles of the same hazards on the real
binding so the two tranches stay comparable, and H's evidence keeps standing on its own.
