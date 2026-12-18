# Live-window replay (roadmap row 5), reference host

Every one of the eight canonical steps driven through posted `NSEvent`s into the
real AppKit pump, each step and each click, focus and accessibility record
carrying its own verdict. A failing live run prints the receipt and exits 1, so
a green result cannot be vacuous.

```
ae-shell replay --surface macos --window [--renderer <bin>|--ipc-worker] [--json]
```

Receipt from the acceptance run (abridged to the lines that carry a claim):

```
window=created 1120x760 page=1120x682 number=28133 location_offset=0.00,0.00
step=1 navigate_root_initial   pass  posted=(600.0,382.0) read_back=(600.0,382.0) offset=(0.0,0.0)
step=2 attach_cross_site_oopif pass  painted_pixels=39485 distinct_pid=true
step=3 hit_test_focus_and_type pass  focus 1 ring_painted=true pixels=688; search value="aux-engine"; child value="init-42"
step=4 select_copy_and_highlight pass highlight fragments=1; copied="Interactive"
step=5 stitched_accessibility_bounds pass landmarks=6 failed=
step=6 verify_state_and_partition_isolation pass state_isolated=true
step=7 crash_and_restart_oopif_renderer pass crashed=2 replacement=3 root=1 survivors_ok=true secret="alpha-only"
step=8 history_bfcache_back_and_forward pass back restored=true edits=true persisted=true
click=1 expected=search   hit=input#search        bounds=12.0,12.0,226.0,34.0  pass
click=2 expected=widget-input child=true hit=input#widget-input bounds=436.0,36.0,186.0,32.0 pass
focus=1 by=click expected=search ring_pixels=0 ring_painted=false pass
focus=1..5 by=tab ring_pixels=688/1056/1600/624/888 ring_painted=true pass
a11y="Workspace Search" bounds=12.0,12.0,226.0,34.0 slot_bounds=<identical> delta_px=0.00 hit_agrees=true
isolation=process:true state:true pass
recovery=pass  bfcache=restored_back:true persisted:true restored_forward:true pass
startup_us=629827
frames=presented:31 p50_us:118 p99_us:2241 deadline_us:8333 refresh_hz:120 dropped:0
rss=start:236879872 end:309051392 peak:322666496
result=pass steps=8 failed=0
```

The synthetic coordinate contract is calibrated (`posted` vs `read_back`, zero
offset), so a coordinate-mapping regression shows as a step failure rather than
as a plausible-looking miss.

## What this establishes, and what it does not

Establishes: real AppKit input reaches the page, hit testing agrees with the
accessibility bounds to 0.00 px across six landmarks including both child nodes,
keyboard focus paints a ring while pointer focus does not, a crashed child is
replaced and a survivor keeps its state, BFCache restores. Frame p50 is 118 µs
with zero dropped frames at 120 Hz **on the input-driven path**.

Does not establish, and is why the Q verdict still fails the display gate: the
window's own root raster does not composite a cross-site child (the render
passes an empty frame map), so per-frame paint counts and the ring scan rasterize
the live document through `InteractiveBrowser::frame_raster` instead of reading
presented pixels, and `frames_presented` remains an upload count rather than
scanout. Child compositing into the window render is an `ae-shell-headless`
item.

## Tests

Unit: percentile and dropped-frame accounting, bounds delta, "a ring only for
keyboard focus", per-step verdict serialisation, JSON completeness and escaping,
ring scan counting only outside the box, the plan covering all eight steps in
order, virtual key codes matching AppKit. GUI gate:
`cli::binary_replays_the_journey_in_a_live_window` (ignored by default, ran
green).
