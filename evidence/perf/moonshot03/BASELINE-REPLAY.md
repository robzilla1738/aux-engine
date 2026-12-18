# Moonshot 03 baseline replay — AppKit reference host (node Q)

Three runs are recorded here. **Run C is current**; A and B are historical and
labelled pre-extraction so they cannot be mistaken for today:

- **A — pre-extraction pair** (2026-12-17 14:30Z): page work in the trusted parent,
  child process idle.
- **B — `cpu-trace@2`, still pre-extraction** (2026-12-17 16:30Z): protocol
  negotiation landed, `cpu-trace@2` landed, page work still in the parent.
- **C — post-extraction pair** (2026-12-18 06:00Z, current): the child parses,
  owns the DOM, runs page JavaScript, styles, lays out, paints and ships
  damage-bounded chunks; the host validates generations, reassembles and presents.
  §8 carries its numbers and what they do and do not cover.

All three runs are complete, with every raw sample kept.

| Item | Value |
| --- | --- |
| BASE | `bf724ff7aee70f3e89383fc40b6f97d4cab926b4` (+ uncommitted tree work of 2026-12-17) |
| Host binary | `ae-shell` `22fe984d8c3dac838b7ce33856356b83a10ca601b3602b2538446cfde18a9fb9` (pre-extraction, 04:35 build) |
| Child binary | `ae-renderer` `4604ef0587065467b994b72d1821bfb60b79d86c8729da381c82471d8defdce4` (2026-12-14) |
| Pinned copies | `evidence/perf/moonshot03/bin/pre-extraction-bf724ff7aee7/` |
| Conditions | `evidence/perf/moonshot03/conditions.json` — asserted, exit 0 |
| Origin | `tools/compat/ms03/serve.py`, loopback, fixed bodies, `Cache-Control: no-store` |
| Viewport | 900 × 620 pt, light theme, 2× backing |
| Run root | `evidence/perf/moonshot03/baseline/pre-extraction-bf724ff7aee7/` |

**Binary provenance caveat.** The `target/debug` shell was relinked by a sibling
agent at 08:07 and again at 08:20, and the 08:20 pair cannot open a window
(`AUDIT.md` §1.1). The 07:45 shell binary was overwritten, so the pair above is the
newest *pre-extraction* pair still recoverable from `target/debug/deps`. It
predates `crates/ae-shell` changes from 04:35–07:45 by an unmeasured amount.

**Slot caveat.** Measurements ran in a contended slot: ~28 concurrent
`cargo`/`rustc`, load average ~11 on 10 cores. Absolute latencies are inflated
relative to a free slot. Each earlier smoke run in a quieter slot measured page
input at 5.9–6.6 ms and chrome input at ~29.5 ms, against 22.9/66.4 ms here.

## Headline

| Measure | Value | Plan gate | State |
| --- | --- | --- | --- |
| Startup, spawn → first presented frame (n=60) | median **583 ms**, p95 **683 ms**, min 529, max 808 | none (reference) | measured |
| Host session up, spawn → first trace line (n=60) | median 213 ms | none | measured |
| Controlled meaningful paint, cold (n=30) | p95 **1 111 ms**, median 729 ms | ≤ 2 s cold | measured, passes |
| Controlled meaningful paint, warm reload (n=22) | p95 **160.5 ms**, median 109 ms, max 184 ms | ≤ 1 s warm | measured, passes |
| UI input → present, omnibox during background load (210 events / 30 trials) | per-trial p95 median **66.4 ms**, p95-of-p95 121.6 ms, max 206.9 ms; 10/30 trials ≤ 50 ms | ≤ 50 ms p95 | **measured, fails under contention** |
| Page input → present, form typing (132 events / 12 trials) | p50 **22.9 ms**, p95 **74.4 ms** | reported separately | measured |
| Presented frames per scripted 500 px scroll | 3 uploads, 6 696 000 bytes | — | measured |
| Present interval during a scroll | p50 **474 ms** (1 frame per wheel step) | ≥ 99 % on time at 60 Hz | **not meaningful yet** (see §4) |
| Child CPU share while scrolling | **0.0 %** (parent 0.90–0.93 s, child 0.00 s) | — | measured |
| Verdict on page-work location | `page-work-in-host:child-holds-a-pid-only`, 3/3 | isolated by default (M2) | **fails today** |
| Child death noticed | `crashed=false`, 4 frames presented after `SIGKILL`, 3/3 | — | **fails today** |
| Parent RSS | peak 204.7–205.8 MB, median 195.9–197.0 MB | — | measured |
| Child RSS | 4.7 MB constant | — | measured |
| Process identity | host PIDs 9369/9449/9540, two renderer children each (spare + assigned) | two independently verifiable identities | measured |

Raw values per trial: `startup/headline.json`, `paint-*/summary.json`,
`input-*/summary.json`, `ui-*/summary.json`, `scroll-*/summary.json`,
`identity-*/raw-samples.json`, `kill-*/raw-samples.json`.

## 1. Startup

60 cold and 60 warm launches were planned. Cold startup is spawn → arrival of the
first `frame_present` line in the host trace. `stdout` is block-buffered through a
pipe, so `window=created` is useless as a timestamp (it arrives at exit); the trace
line is the first honest checkpoint. Warm launches differ from cold only in OS page
cache warmth, because the origin sends `no-store`.

```
frames_presented startup (ms), n=60:
529 530 530 535 538 538 541 541 541 542 546 549 555 557 558 565 568 569 570 571
572 576 577 580 581 583 583 583 584 586 589 589 589 590 591 591 596 599 609 610
617 618 622 625 629 629 632 667 670 679 683 704 716 808  ... (sorted)
```

A static page produces **2** uploads at startup, the second ~165 ms after the
first, with identical pixels. That is the duplicate present described in
`AUDIT.md` §3.1 and gated by the `duplicate_commit` negative test.

## 2. Latency, reported in two separate classes

The only monotonic in-process clock is `aux-engine/trace@1`. Latency here is
dispatch → `present_*` **return**, not scanout.

Because `input_key` events are traced with `region:"page"` even while the omnibox
has focus (`AUDIT.md` §3.4), the class is decided by the answering frame: an exact
900×78×4 = 280 800-byte patch is UI, anything else is page. The mismatch is counted
(`input_region_label_mismatches`, 6–7 per UI trial).

UI class, per-trial p95 (µs), all 30 trials:

```
38879 39012 39269 39573 39953 43389 44915 45557 45668 54168 55703 58956 65557
66307 66574 66838 70142 74490 76600 77960 82506 94788 111828 113442 121589
122510 135836 174838 190000 206876
```

10 of 30 trials are within the 50 ms ceiling; the median is 66.4 ms. Page class is
better (p50 22.9 ms) but its p95 (74.4 ms) also exceeds 50 ms.

## 3. Presented frames, not submitted frames

`frames_presented` counts `present_*` calls: `AUDIT.md` §3.1. The trace keeps
`bytes` per present so an upload-free pass (`bytes=0`) is distinguishable. Today a
static idle page yields 1–2 uploads total and each scroll step yields exactly 1.

### 3.1 Paint measurement, corrected mid-audit

The first `paint` series used `click_reload_or_stop` followed by `wait_loading`.
The button flips between reload and stop while the document is still arriving, so
`wait_loading` timed out in 38 of 60 trials. The series was re-run (`baseline/paint-fix/`,
0 failures) pacing the reload with a plain wait and reading the commit time from the
trace. The table above uses the corrected series; `paint-*/` in the run root is the
superseded attempt and its warm figure (529 ms) should be ignored.

## 4. Display cadence is not yet judgeable

`scroll_down 500` is a discrete jump: one wheel event, one full-window 2 232 000-byte
upload, no intermediate frames. Present intervals therefore measure the *scripted
step rate*, not a 60 Hz cadence:

```
per-trial frames inside the wheel window: 1 1 1 1 1
pooled interval p50 474 ms, p50 of all presents 474 ms, share inside 16.667 ms: 0.00
```

A 60 Hz scroll gate needs either an animated scroll or a rAF-driven scroll in the
fixture (`DISPLAY.json`).

## 5. Where the page work ran

Over 0.9 s of continuous scrolling: parent CPU 0.90–0.93 s, child CPU **0.00 s**,
child RSS 4.7 MB, two `ae-renderer` children alive per run (spare + assigned).
`nm`/`otool` on the child shows no document crates. Page work is in the trusted
parent, on the AppKit main thread.

## 6. Death of the child

`SIGKILL` at 967–980 ms: `crashed=false` in 3/3, 4 further frames presented,
no rejection, no recovery. Same numbers as `AUDIT.md` §3.2.

## 7. What these numbers may not be used for

- Any comparison against the post-extraction tree: the pair differs.
- A "60 Hz" claim: §4.
- An unqualified p95 below 50 ms: the slot was contended.
- Endurance or energy: not run here.

## 8. Run B — current pair, and the two gates that used to read `null`

Pair: `ae-shell 6cff3af5e0b6f7335769ceaada0b163312e46b368b0cd93da572658118f70767`,
`ae-renderer eb9195d24b1706a76facff4d408225bf17083821752e3498bd4c99490e7d8816`,
pinned in `evidence/perf/moonshot03/bin/cpu-trace-2-bf724ff7aee7-102836/`. Slot held
across the whole run (`lock.py`); conditions asserted. Run root
`baseline/cpu-trace-2-bf724ff7aee7/`, 0 failed trials of 173.

| Measure | Run B | Run A | Gate | State |
| --- | ---: | ---: | --- | --- |
| Startup, spawn → first presented frame (n=60) | median **588 ms**, p95 640 | 583 / 683 | none | measured |
| Paint cold (n=30) | p95 **629 ms** | 1 111 ms | ≤ 2 s | measured, passes |
| Paint warm reload (n=30) | p95 **129 ms** | 160 ms | ≤ 1 s | measured, passes |
| UI input → present, omnibox under load (210 events / 30 trials) | per-trial p95 median **34.1 ms**, **30/30 trials ≤ 50 ms** | 66.4 ms, 10/30 ≤ 50 ms | ≤ 50 ms p95 | **measured, passes on this pair** |
| Page input → present, form typing (132 events / 12 trials) | p50 **9.1 ms**, p95 **59.5 ms** | 22.9 / 74.4 | separate class | measured, p95 over ceiling |
| Child CPU share while scrolling | 0.0 / 0.0 / 0.0 % | 0.0 % | isolated by default | **fails today** |
| Child death noticed | `crashed=false`, 2 frames after `SIGKILL`, 3/3 | same | — | **fails today** |
| Child RSS | 10.4–10.5 MB | 4.7 MB | — | measured |
| Parent RSS | peak 208–209 MB | 205 MB | — | measured |

The UI figure is the one real improvement: 10/30 trials met the ceiling before,
30/30 now. Page latency did not follow it down.

### 8.1 Display gates, measured for the first time

`cpu-trace@2` emits the cadence block, so the ≥99 % on-time and the 120 Hz miss
count exist as numbers. Two scenarios, 3 s warmup + 20 s trial, alternating
baseline/candidate on the same binary
(`cpu-trace-2-subset-qualification.json`):

| Scenario | on-time 60 Hz | missed 120 Hz | presented / expected | input p50 / p95 | gate |
| --- | ---: | ---: | ---: | ---: | --- |
| `infinite-css-scroll-and-sticky` base | 0.143 % | 696 / 697 | 698 / 3 068 | 126 / 287 ms | **fail** |
| `infinite-css-scroll-and-sticky` cand | 0.144 % | 693 / 694 | 695 / 3 040 | 159 / 275 ms | **fail** |
| `caret-typing-spa-zoom-resize` base | 0.0 % (11 intervals) | 11 / 11 | 57 / 3 595 | 205 / 648 ms | **fail** |
| `caret-typing-spa-zoom-resize` cand | 0.0 % (10 intervals) | 10 / 10 | 56 / 3 575 | 219 / 1 117 ms | **fail** |

Median present interval in the scroll scenario is ~29 ms against an 8.33 ms panel
period: the page is presented at about a third of the display rate, and essentially
nothing lands inside a 1.5-period window. The 0.28–1.1 s p95 input figures are the
scripted-step population, which a `wait_ms` step inflates; the pump-measured UI
p95 of 38 ms in the table above is the tighter estimate for the same host.

### 8.2 Caveats that survive both runs

- `presented` is still "handed to Core Animation", never scanout.
- Input latency starts at the pump drain, not at `NSEvent.timestamp`.
- Cold paint is `spawn → first frame`, so it includes window and engine startup.

## 9. Run C — post-extraction pair (current)

The working tree moved twice while this was being measured, so C is split:

- **C0** (`ae-shell 5db214ad…`, built 23:47Z) — the first post-extraction pair. The
  host presented **one frame per run and then nothing**. §9.2.
- **C** (`ae-shell ef5c195c…`, built 00:05Z, *current*) — sibling work landed
  meanwhile, presents are back, and the blocking behaviour changed again. §9.1
  onwards carries C; C0 is kept because it is what the first half of the window
  actually looked like and it explains why one earlier figure improved.

| Item | C (current) | C0 |
| --- | --- | --- |
| Commit | `e976761884b0` + uncommitted work at 00:05Z | `e976761884b0` + uncommitted work at 23:47Z |
| Host sha256 | `ef5c195cea4d813531355b423b12e7ad6ad1a6c8bf7a0588e8de4e7904ee8b7d` | `5db214ad245c52a5db2df23c8eed76c3fee79db3d86bf38b6469300da70ff1fa` |
| Child sha256 | `aa6e89ccf3e408e9d3581a850e078589a54a19b11e75a606be198f2b3e929cd2` | `61e2d87b5db647cebd06b4b6c50d9fb1affd8ff2e004fcfbe7b37bbc6ff00f2f` |
| Pinned | `bin/post-extraction2-000551/` | `bin/post-extraction-e976761884b0/` |
| Run root | `baseline/post-extraction2-000551/` | `baseline/post-extraction-e976761884b0/` |
| Trials / failures | 173 / 0 | 173 / 0 |

Slot held for both; conditions re-recorded and asserted; load ~22 from sibling
agents (not a quiet slot).

### 9.1 Run C numbers

| Measure | C | pre-extraction B | Gate | State |
| --- | ---: | ---: | --- | --- |
| Startup, spawn → first presented frame (n=60) | median **941 ms**, p95 **1 095 ms** | 588 / 640 | none | measured, **worse** |
| Session up, spawn → first trace line (n=60) | median ~272 ms | 213 ms | none | measured |
| Paint cold (n=30) | p95 **1 452 ms** | 629 ms | ≤ 2 s | measured, passes but worse |
| Paint warm reload (n=30) | p95 **343 ms** | 129 ms | ≤ 1 s | measured, passes but worse |
| UI input → present (204 events / 30 trials) | per-trial p95 median **86.3 ms**, **7/30 trials ≤ 50 ms** | 34.1 ms, 30/30 | ≤ 50 ms p95 | **measured, fails** |
| Page input → present (132 events / 12 trials) | p50 **15.8 ms**, p95 **64.3 ms** | 9.1 / 59.5 | separate class | measured, p95 over ceiling |
| Frames per scripted scroll | **3** | 3 | — | measured |
| Child CPU share while scrolling | **0.0 / 0.0 / 0.0 %** | 0.0 % | isolated by default | still parent-led |
| Child death noticed | `crashed=false`, **4** frames after `SIGKILL`, 3/3 | 2 frames, unnoticed | — | **fails today** |
| Child RSS | 10.6 MB | 10.4 MB | — | measured |
| Parent RSS | peak 209 MB | 208 MB | — | measured |

Every latency figure is worse than the pre-extraction pair, and the child still
does no measurable CPU. Presentation is now a child round-trip the host waits on:
the omnibox echo costs 86 ms at p95 instead of 34 ms, and 23 of 30 trials miss the
50 ms ceiling.

### 9.2 C0: what the window did before the second half of the work landed

After the startup frame the window stopped updating. Three independent checks:

```console
$ ae-shell window http://…/frames --timeout-ms 2500      # page mutates 30×/s
frames_presented=1        frames_host_presented=0
$ ae-shell window http://…/quiet --script type-then-two-shots
$ python3 tools/compat/ms03/pngdiff.py before.png after.png
{"changed": 0, "identical": true}          # either side of an omnibox typing burst
```

One `frame_present` for a whole run, `frames_host_presented=0`, and identical
pixels: no surface present reached `AppKit` after the initial one, so input
arrived and never became pixels. Two consequences worth keeping:

- the `ui` and `page` samples were **null** on C0, not zero;
- C0's `frozen_page` scheduling slack measured **+12 ms** on a 300 ms wait, which
  looked like the extraction had fixed host blocking. On C the same wait takes
  **+2 203 ms**, so the +12 ms was partly an artifact of nothing presenting. The
  blocking is back, and worse than the +2 439 ms it replaced.

### 9.3 Display gate, re-measured on C

Same two scenarios, 3 s warmup + 20 s trial
(`post-extraction2-subset-qualification.json`; C0's figures were 0.144/0.0 %
against 3 313/4 989 expected, i.e. statistically the same):

| Scenario | on-time 60 Hz | presented / expected | input p50 / p95 | gate |
| --- | ---: | ---: | ---: | --- |
| `infinite-css-scroll-and-sticky` base | 0.144 % | 697 / 3 115 | 123 / 432 ms | **fail** |
| `infinite-css-scroll-and-sticky` cand | 0.146 % | 684 / 3 328 | 292 / 802 ms | **fail** |
| `caret-typing-spa-zoom-resize` base | 0.0 % (11 intervals) | 57 / 4 225 | 275 / 1 190 ms | **fail** |
| `caret-typing-spa-zoom-resize` cand | 0.0 % (12 intervals) | 88 / 3 751 | 203 / 653 ms | **fail** |

On-time is unchanged to three decimals from the pre-extraction pair while expected
frames rose ~8 %: the presenter, not the child, is the limit. The candidate's caret
trial presents 88 frames against the baseline's 57, so more work is being done
without an on-time improvement.

### 9.4 What the pacing figures cover, and what they do not

`frames_presented` is still an **upload count**: `Window::present_bgra_opaque`
increments it, a resize re-present of the previous texture increments it too, and
`PresentOutcome::Unchanged` does not. A surface present that returns without doing
work still counts — on C0 a run reported `frames_presented=1` with
`frames_host_presented=0`.

The window raster does **not** composite a child frame. `render_and_update_present`
still rasterizes the parent's shadow document through
`viewport_renderer.render_document_view_borrowed` and hands *those* bytes to
`HostPage::submit_frame`; the child's `FrameChunk`s are validated, leased and
retired but never drawn into `present_buffer`. So the pacing numbers describe a
parent shadow-raster → submit → present path with contract validation, and say
nothing yet about child raster correctness, chunk reassembly cost or cross-process
damage coalescing. A frame that looks right today can still be the parent's pixels,
and the child's near-zero CPU share is consistent with that.
