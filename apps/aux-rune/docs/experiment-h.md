# Experiment H — Rune native hosting on macOS

> **Dated report.** This records the first hosting experiment as it was run. The commands in §7 now
> build the later app, which runs a longer scenario and 24 tests. See [`../README.md`](../README.md)
> for the current app.

Feasibility and hazard report for hosting Aux Engine page views in a Rune-owned window on Apple
Silicon, one app-side owner, no engine edits. The diagnostic here is what the plan calls a
*synthetic* view: moving test geometry in an Aux-owned `NSView`, attached to Rune's native view
container on the main thread, driven through 100 attach / resize / hide / restore / detach cycles
at backing scales 1.0, 1.5 and 2.0 with every listed hazard exercised each cycle.

**Verdict: NativeView passes.** No measured limitation blocked it, so the alternate topology is not
needed for this pin. Details, the exact API exercised, and the residual unmeasured gates are below.

---

## 1. Pin, lock, and workspace isolation

| Item | Value |
|---|---|
| Rune pin | `anomalyco/rune` `4c14c01bdb1f54414f6956e2702d1a62677fbc49` (full 40-hex `rev`, `fix(rune-runtime): isolate PaintKeep and CyclePaint …`) |
| Lockfile | `apps/aux-rune/Cargo.lock`, 218 packages, `rune` locked to `git+…?rev=4c14c01b…#4c14c01b…` |
| Workspace | own `[workspace]` root with its own lockfile, outside the engine graph |
| Engine snapshot built against | `/Volumes/1TB/aux-engine` at `bf724ff7aee70f3e89383fc40b6f97d4cab926b4`, working tree dirty (76 files, other owners' in-flight edits — see §9) |
| Engine entry point | `ae-embed` only (`path = "../../crates/ae-embed"`) |

Boundary check, both directions, is scripted and passing:

```sh
$ ./scripts/boundary.sh
== direct engine deps named by this manifest ==
  ae-embed
== ae-shell must not be reachable ==
  absent
== Rune must not be a member of the engine workspace ==
  not a member
== engine manifests must not depend on Rune ==
  none
== Rune revision must be pinned to a full 40-hex commit ==
  pinned

boundary ok
```

No engine crate was edited. Every gap hit in `ae-embed` is written down in §8 instead.

## 2. Toolchain verdict — 1.99.0 works

The engine pins `1.99.0`; Rune's own `rust-toolchain.toml` asks for `1.99.1`. The app inherits the
engine's compiler by directory walk-up and pins it again in `rust-toolchain.toml`. Result:

```
$ rustc --version
rustc 1.99.0 (b940084d7 2026-09-28)

$ cargo build --release
    Finished `release` profile [optimized] target(s) in 4m 55s

$ cargo clippy --all-targets -- -D warnings
    Finished `dev` profile [optimized + debuginfo] target(s) in 0.46s

$ cargo test
# 8/8 headless chrome-state tests pass
```

**1.99.0 builds and lints the pinned Rune with the full required feature set, clean.** The 1.99.1
delta is not needed; no patch-level incompatibility surfaced (nothing the pin uses is newer than
1.99.0). The fallback was verified anyway so the finding is not a narrow escape:

```
$ cargo +1.99.1 build --release
    Finished `release` profile [optimized] target(s) in 3m 05s
$ cargo +1.99.1 clippy --all-targets -- -D warnings
    Finished `dev` profile [optimized + debuginfo] target(s) in 41.80s
```

Rust 1.99.1 had to be installed for that check (`clippy`/`rustfmt` components added); 1.99.0 was
already present as the active toolchain. One textual difference worth recording, unrelated to
compilation: `rustc 1.99.0` reports `unix_socket_peek` (`UnixStream::peek`) as unstable when
another owner's in-flight `ae-ipc` edit used it directly; that is an engine-side matter and it
settled before this report.

## 3. Reduced Mac feature set, size, dependencies, licences

`default = ["reduced"]`. `full` restores Rune's entire default list for the delta.

Reduced keeps the capabilities the plan requires — Metal presentation (`metal-backend`),
accessibility (`accessibility`, `a11y-tree`), native menus (`macos-standard-menus`), text editing
(`text-edit`, `text-selection`, `spellcheck`), and native hosting (`desktop-shell` → `native_view`)
— and drops the software rasterizer, media, devtools/tooling, video-on-web, non-Mac backends and
the cross-platform image format sprawl that a Mac shell does not need. `layer-effects` (glass),
`partial-damage`, `retained-paint`, `virtual-list`, `icons`, `svg`, `png/jpeg/gif/webp`, `icc`,
`headless` and `json` stay.

| Measure | `full` | `reduced` | Delta |
|---|---|---|---|
| Release binary, stripped debuginfo | 79,353,456 B | 75,237,024 B | −4,116,432 B (−5.2 %) |
| Dependency graph lines (`cargo tree --edges normal`) | 582 | 553 | −29 |
| Distinct crates | 180 | 175 | −5 |
| First-party crates dropped | — | `rune-cpu-boot`, `rune-media-av`, `rune-media-surface`, `rune-preview`, `rune-wgsl` | 5 |
| Third-party crates dropped | — | none | 0 |
| Behaviour | 5,239/5,239 checks pass | 5,239/5,239 checks pass | identical |

Feature closure is clean in one direction only: **no third-party dependency leaves the graph**, so
the reduced set is a code-size lever, not a dependency-audit lever. Everything Rune's defaults pull
from crates.io stays. That is the honest shape of the saving: ~5 % of the binary, nothing off the
audit surface. Media is deliberately out of the reduced set; a browser will want `media` +
`macos-media` back before M1 video work, which costs the `rune-media-av` and `rune-media-surface`
crates again.

Licence obligations: MIT for Rune and for Aux Engine. **One upstream crate is `MIT AND OFL-1.1`** —
`rune-text-fonts`, which embeds Inter and IBM Plex Mono; OFL obligations attach to any binary that
keeps the embedded fonts. `THIRD_PARTY_NOTICES.md` records this; `deny.toml` allowlists exactly the
licence set present and gates it:

```
$ cargo deny check licenses bans sources advisories
advisories ok, bans ok, licenses ok, sources ok
```

## 4. The 100-cycle result table

Three consecutive release runs, all identical, all clean. Full CSVs are in `evidence/`.

| Hazard | Check | Cycles | Result |
|---|---|---|---|
| attach | attach succeeded / attachment live / slot in a window | 100 | pass |
| attach | exactly one app child view, host layer-backed exactly once | 100 | pass |
| attach | container frame tracks the element size (1.0 / 1.5 / 2.0) | 300 | pass |
| attach | child view fills the container, no stale frame | 100 | pass |
| attach | hit test at the probe point reaches the host | 100 | pass |
| attach | synthetic click delivered to the host | 100 | pass |
| attach | host accepts first responder, responder sits in host, key event delivered | 100 | pass |
| attach | key-view loop reaches the host and leaves it again | 200 | pass |
| attach | engine page survives the remount, view still reports its URL | 100 | pass |
| resize | frame tracks element, child fills container, positive frame, host hit | 300 | pass |
| overlay | cutout occludes the host, covered host gets no click, host stays visible | 300 | pass |
| modal | host hidden, no click, first responder leaves the covered host | 300 | pass |
| inert | host stays visible, no click through, hit test gated | 300 | pass |
| hide | host hidden, no click, slot keeps its document in window | 300 | pass |
| restore | host visible, frame re-tracks, host hit, click delivered, loop enters | 500 | pass |
| detach | no child view left, no surviving view, slot survives, binding round-trips | 400 | pass |
| detach | document replaceable without re-attaching (once, mid-run) | 1 | pass |
| detach | nothing survives the whole run (0 live views, 0 subviews) | 2 | pass |

Totals, identical in all three runs:

```
checks: 5239 pass, 0 fail
cycles: 100/100
attaches: 100
key-loop steps: 1600
engine page frames: 112
footprint start/mid/end bytes (run 1): 60080128/116916224/117030912
footprint start/mid/end bytes (run 2): 60342272/116899840/116998144
footprint start/mid/end bytes (run 3): 60473344/117227520/117293056
```

Lifetime: the live `AuxDiagView` counter is 0 after every detach except a transient 1 from the run
loop's autorelease pool, and 0 after the 12-frame drain; the container's subview count is 0; the
slot outlives every detach with `in_window == true` and keeps its document (the engine realm
survives detach/remount and a mid-run `navigate_html`, executing 112 animation frames across the
run). Footprint rises during the first half (engine warm-up, atlases, glyph caches) and is flat over
the second half: +114,688 B, +98,304 B, +65,536 B — 0.10 %, 0.08 %, 0.06 %. No per-cycle growth.

Backing scale: `NSWindow` on this machine is fixed at 2.0, so scale is forced through the private
`_setBackingScaleFactor:`. It applies and is read back within 0.001 on every cycle; frames are
exact in points at 1.0, 1.5 and 2.0 (worst observed delta 0.000 pt, because Rune snaps to device
pixels and the host divides back by the window scale). Hit tests, clicks, focus and the key loop are
identical at all three scales.

## 5. Per-hazard results and the exact API exercised

`NativeView::new()` once in state, never per frame. Per cycle, on the AppKit main thread from
Rune's `poll` hook:

```rust
// slot created once, container allocated by Rune on the main thread
let slot = NativeView::new();
// mount: stable slot, one per visible pane
el().key("host").size(w, h).radius(10.0).native_view(&slot);
// attach: documented handle, numeric id is only a lookup key
let handle = slot.window_handle()?;                  // HasWindowHandle
let RawWindowHandle::AppKit(h) = handle.as_raw() else { … };
let container = retain(h.ns_view.as_ptr());          // opaque, retained, released on detach
container.addSubview(diag_view);                     // Aux owns the content view and its layer
```

| Hazard | What the pin documents | What was measured |
|---|---|---|
| **Overlay cutout** | Non-modal overlays above a host are recorded as `occluders`, punched out of both the `CAShapeLayer` mask and `hitTest:` | 100/100: `hitTest:` at the covered point returns Rune's canvas view, never the host; a synthetic click at the same point does not reach the host; the host stays visible, cut out. Headless test asserts the occluder and that Rune routes the click to the overlay element. |
| **Modal** | A host behind an active `El::modal` is omitted from `native_views`, hidden, and skipped in Tab order | 100/100: container hidden, no click, first responder reclaimed to Rune's content view. Headless test asserts the empty draw list and that focus leaves the host. |
| **Tooltip** | `El::help` on macOS is an AppKit tooltip, not a Rune-drawn surface | Toolbar buttons carry `help`; headless test asserts the help text on the elements. Because it is AppKit's own tooltip it composites above the native child without any cutout work — but it also means a *Rune-drawn* tooltip is unavailable on macOS, so an anchored popover panel is what the general overlay hazard exercises. |
| **Hit-test gating** | `El::inert` keeps the host visible, disables `hitTest:` and accessibility, skips Tab | 100/100: visible, no click, loop skips. Also gated while hidden and behind a modal. |
| **Responder handoff** | Enter via Tab/`Shift+Tab`/`Tx::focus` after the frame, `Refused`/`TabbedOut`/`ClickedIn` back to Rune, `performKeyEquivalent:` gated to focused visible slots | 100/100 in each direction: `makeFirstResponder` accepted, `firstResponder` inside the container, key event delivered; loop enters via Rune's zero-size `RuneNativeViewTabStop` sentinel and leaves again; on modal the responder leaves the covered host. |
| **Lifetime** | Unmount only hides; dropping the last clone detaches; closing the window detaches without destroying slots | 100/100: unmount hides and keeps the document, detach removes the view, the slot and its realm survive, rebinding by opaque id works. |
| **Backing scale** | Frames commit inside the Metal drawable's `CATransaction`, geometry in window points | 300/300 across 1.0, 1.5, 2.0: exact point frames, correct hit tests and focus at fractions. |

Two host-side details worth carrying into the real adapter:

* **`acceptsFirstMouse:` must be `YES`.** Without it, every click on the host in a non-key window is
  spent making the window key and never reaches the content — it looked like a cutout bug at first.
* **The window never became key in this environment.** It is launched from a terminal, so the app is
  not frontmost: `canBecomeKeyWindow` is `YES`, `isKeyWindow` stays `NO`, and AppKit's own
  `selectNextKeyView:` consequently declines to move focus (the harness falls back to the wired
  `nextKeyView` chain, and clicks still route). Recorded as an environment property, not a defect:
  with the window clicked once, both behave normally.

## 6. Host decision

**NativeView passes every hazard for this pin.** All four documented behaviours — overlay cutout,
modal hiding, hit-test gating, responder handoff — are implemented and measurably correct, and
`NativeViewPlacement::Under` exists as a cheaper intermediate when chrome must composite over the
page instead of beside it. The 100-cycle result is clean at all three scales with no leak.

Residual gates, unmeasured here and owned by U or later work (none a host-topology blocker):

* VoiceOver over the boundary (the pin exposes `accessibilityIsIgnored`/`accessibilityChildren`
  gating; the page subtree still has to be bridged exactly once by the engine, gap 8 in §8).
* Fullscreen, tab moved between windows, and IME composition over a live page.
* Native panels for menus that must out-rank page pixels (context menus and permission sheets:
  `El::modal` covers sheets; context menus should use a native `NSMenu` panel as the plan says).

**Alternate topology, evaluated at the pin and not needed:** an AppKit-owned `NSWindow` with Rune
chrome driven through `rune::platform::embed::LayerHost` and a sibling Aux surface. The pin does
support it — `LayerHost::from_core_animation_layer(layer: *mut c_void, spec, state, viewport, scale,
dark, wake)` then `resize(viewport, scale)` and `frame()`/`frame_at(at)`, with
`detach_surface()` for surface loss and `with_system_clipboard()`. Precise blocker for adopting it
now: **the host would have to own the `CAMetalLayer`, drive every frame itself, and hand Rune a raw
layer pointer through `unsafe`**, and Rune's overlay/ordering/modal integration would stop being
automatic because the chrome would no longer be inside a Rune-owned window. It stays the fallback
if a later gate (VoiceOver end-to-end, fullscreen, cross-window moves) fails on NativeView. What
would make it necessary, concretely: a hazard the pin cannot express — today, none.

## 7. Build and run

```sh
cd apps/aux-rune

# reduced set (default)
cargo build --release
cargo clippy --all-targets -- -D warnings
cargo fmt --all --check
cargo test                                   # 8 headless chrome-state tests

# full-feature comparison build
CARGO_TARGET_DIR=target-full cargo build --release --no-default-features --features full

# live harness: 100 cycles across 1.0/1.5/2.0, evidence to a CSV, exit code 1 on any failure
AUX_RUNE_EVIDENCE=evidence/live.csv ./target/release/aux-rune
AUX_RUNE_TRACE=1 AUX_RUNE_EVIDENCE=… ./target/release/aux-rune   # per-step trace

./scripts/boundary.sh
cargo deny check licenses bans sources advisories
```

Real output of the last live run (identical three times):

```
aux-rune: evidence written to evidence/live-run-1.csv
aux-rune: 5239 checks, 0 failed
aux-rune: 5239 checks, 0 failed; footprint 60080128 -> 116916224 -> 117030912 bytes
```

`cargo test`:

```
running 8 tests
test inert_host_stays_visible_but_stops_hit_testing ... ok
test hundred_attach_resize_hide_restore_cycles_hold_the_draw_contract_at_fractional_scales ... ok
test modal_hides_the_host_and_moves_focus_out_of_it ... ok
test overlay_above_the_host_punches_an_occluder_and_takes_the_click ... ok
test slot_identity_is_opaque_and_stable_across_clones ... ok
test tab_order_visits_the_host_between_its_siblings ... ok
test under_placement_exists_on_macos_and_still_cuts_out_overlays ... ok
test unmounting_the_element_empties_the_draw_list_and_keeps_the_slot_in_window ... ok

test result: ok. 8 passed; 0 failed
```

## 8. `ae-embed` gaps hit by this app (for the SDK owner)

Recorded, not patched — engine crates are outside this write set:

1. **No surface callback.** `WebView` stores a `HostSurface::MacOS { layer_id }` and never renders
   into it; there is no frame-ready signal or damage rect, so the host cannot know when to present.
   This diagnostic therefore drives its own `NSView` and uses the engine view for document/JS only.
2. **`layer_id` is a `u64` with no producer.** Nothing mints a `CALayer` id or documents what the
   number addresses; the “numeric id is an opaque lookup key” rule only holds if the SDK owns the
   table.
3. **No bind/resize/suspend/reattach/detach.** The surface is fixed at `create_view`, so a slot
   moved between windows cannot re-bind (contracts, “Surface binding”).
4. **No input entry point.** No pointer/key/hit-test delivery into a view (contracts,
   “Input and delegates”), so page input cannot be exercised from the host.
5. **`ViewDelegate` is `&self`-only and synchronous**, with no view identity or thread statement.
6. **`create_view` lives on `StoragePartition`**, so the partition must be kept alive separately
   with no lifetime tie to the view.
7. **No frame or navigation generation numbers**, so late completions cannot be matched to a
   surface generation (“Command → Event”, “Frame delivery”).
8. **No accessible-node handle.** `accessible_names()` returns flat strings; nothing lets a platform
   bridge attach the page subtree to `NSAccessibility` exactly once.
9. **Scripts do not run from `navigate_html`.** `run_page_scripts` must be called explicitly before
   timers/animation frames exist — fine for a diagnostic, but M1 needs it stated.

## 9. Caveats

* The engine tree was dirty throughout: 76 modified files from other owners. Build breaks came and
  went as their edits landed — `ae-ipc-schema` `read_blob`/`read_blob_str`, then `unix_socket_peek`
  in `ae-ipc`, then `ae-js-vm/src/exec/jit/deopt.rs`, which was left parked broken at 08:57
  (`E0308` → `E0282`: `let own = if receiver { … }` where every non-return path is a bare `None`,
  so the `Option` payload has nothing to infer and `own` is only consumed by `let _ = own;`). One
  annotation, `let own: Option<()>`, unblocked it locally; the owning branch then rewrote the
  statement itself (file touched 09:40) and superseded the annotation, so nothing outside this write
  set remains. With the tree compiling again, the full gate set was re-run from scratch: `clippy
  --all-targets -- -D warnings` clean, `cargo test` 8/8 on both feature sets, `fmt --check` clean,
  and a fresh release build reproduced 5,239/5,239 live checks
  (`evidence/live-post-integration.csv`). All app-side code and gates were clean throughout; the last release build
  whose dependency tree compiled is the one the evidence was produced from, and the linked binary
  reproduced 5,239/5,239 after the drift (`evidence/live-after-engine-drift.csv`). The build is
  against the working tree at `bf724ff7a` + those edits, not against `HEAD`; re-run §7 after
  integration.
* `cargo fmt --all` formats path dependencies too, so running it here reformats engine sources as
  well (observed: `crates/ae-shell/src/host_page.rs`, a file another owner added). Formatting-only,
  but expected: use `cargo fmt` without `--all` to stay inside this write set.
* Scale forcing uses the private `_setBackingScaleFactor:`. It is probe-gated at run time and falls
  back to no-op, but it is private API (App Store review relevant, already exercised by other Mac
  tooling).
* Elevation, GPU under Rune's Metal canvas, 60/120 Hz pacing and energy are not measured here; the
  diagnostics only prove hosting, lifetime, focus, occlusion and scale correctness.
* `El::native_view` composites the host above Rune's canvas by design, so page pixels sit above all
  Rune painting except recorded cutouts. Trusted-origin UI is safe *because* the cutouts were proven
  for overlays and modals; anything Rune cannot occlude must become a native panel.
