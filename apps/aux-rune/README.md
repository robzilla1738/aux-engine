# aux-rune

Aux in a [Rune](https://github.com/anomalyco/rune) window: tabs, an address field, history,
reload and stop, a second window for a moved tab, and pages rendered by sandboxed
`ae-renderer` processes.

```sh
cargo build -p ae-renderer                      # from the repository root, same target directory
cd apps/aux-rune
cargo run --release -- https://example.com/     # or set AUX_RENDERER to the renderer's path
```

## How it fits together

| File | Role |
|---|---|
| `src/engine.rs` | The only engine code: `ae_embed`'s asynchronous SDK. CPU frames go from the view's thread into a Rune `NativeSurface` with `push_dirty_bytes`; everything else is queued for the UI thread |
| `src/shell.rs` | The model: tabs, committed addresses, history, recovery. No Rune, no engine |
| `src/input.rs` | What keys and pointers mean, as browser commands and as page events |
| `src/page_view.rs` | The page element: the surface, its input, input methods, and accessibility elements over the page's semantic tree |
| `src/chrome.rs`, `src/app.rs` | The window: strip, toolbar, address field, banner, status |
| `src/automation.rs` | The journey runner's socket, only with `--automation` |

The app has no `unsafe` code and no native child view: the page is a surface the window draws,
so overlays draw over it. Its only engine dependency is `ae-embed` (`scripts/boundary.sh`).

Shortcuts: ⌘T new tab, ⌘W close, ⌘L address, ⌘R reload, ⌘. stop, ⌘[ and ⌘] back and
forward, ⇧⌘M move the tab to the other window.

## Tests

```sh
cargo test                       # the model, key mapping and Rune behaviour, headless
./scripts/boundary.sh
cargo deny check licenses bans sources advisories
```

The window itself is driven by `tools/compat/rune-journeys.ts`, against a built app:

```sh
# Local pages: typing, clicking, history, scrolling, a killed renderer, reload,
# and frames compared pixel for pixel with the headless shell.
node tools/compat/rune-journeys.ts --app <aux-rune> --headless <ae-shell-headless> --fixtures
# The pinned 100-site journeys (live network).
node tools/compat/rune-journeys.ts --app <aux-rune> --priority-only --out <dir>
```

`--automation <socket>` makes the window take one JSON command per line on a Unix socket that
only this user can open: `navigate`, `state`, `viewport`, `click`, `type`, `key`, `scroll`,
`evaluate`, `screenshot`, `new_tab`, `close_tab`, `move_tab`, `back`, `forward`, `reload`,
`stop` and `quit`. Without the flag there is no socket.

## Not done yet

- Frames are copied to the CPU and back to the GPU. Zero-copy pages are RUNE-03.
- Dialogs, downloads, permissions, context menus and find are UI-01 and later.
- The engine runs no in-process accessibility actions, so the elements over the page can be
  read but not operated through assistive technology (RUNE-04).

Earlier experiments on hosting an AppKit view are recorded in
[`docs/experiment-h.md`](docs/experiment-h.md) and
[`docs/experiments-h-and-u.md`](docs/experiments-h-and-u.md).
