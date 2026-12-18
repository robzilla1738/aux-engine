# Moonshot 03 negative tests — post-extraction run (node Q)

Run 2026-12-18T06:18Z against the current pair (`ae-shell ef5c195c…`,
`ae-renderer aa6e89cc…`, both in
`evidence/perf/moonshot03/bin/post-extraction2-000551/`), slot held, conditions
asserted. Detector self-test green first (12/12, `negatives/SELF-TEST.txt`).

**Result: 1 of 5 boundaries holds. 4 are red** — the same set as the
pre-extraction pair, and the window presents throughout.

| Test | Pre-extraction | Now | What changed |
| --- | --- | --- | --- |
| `frozen_page` | fail | **fail** | a 300 ms wait now takes **2 503 ms** (+2 203 ms), against +2 439 ms before: unchanged in practice. Chrome echo is 72.6 ms at p95, over the 50 ms ceiling. The page does present while blocked (6 frames), which is the one sub-check that improved. |
| `early_exit` | pass | **pass** | holds again: ten steps in order, terminal close, frame after the last input. The detector still bites (forced SIGKILL variant). |
| `stale_frame` | fail | **fail** | 3 frames presented after `SIGKILL`, `crashed=false`, 0 rejections. Unchanged. |
| `ignored_input` | fail | **fail** | unchanged: one scroll, `scroll_y=0`, 0 px, no upload. |
| `duplicate_commit` | fail | **fail** | unchanged: one commit per nav, but two full uploads between byte-identical captures. |

A pair measured 20 minutes earlier (`5db214ad…`, 23:47Z) read **differently** and
is recorded in `BASELINE-REPLAY.md` §9.2 as C0: it presented one frame per run and
then nothing, so `frozen_page`'s scheduling slack looked fixed at +12 ms and
`duplicate_commit` passed because there was nothing left to duplicate. Treat the
+12 ms figure as an artifact of the freeze; on the current pair the host blocks
again.

Evidence: `evidence/perf/moonshot03/negatives/e976761884b0-20261218T061812Z/results.json`.

## Full output

```text
[frozen_page] FAIL
    FAIL scheduled_wait_not_stretched: wait_ms 300 at step 2 took 2503.5 ms (slack 2203.5 ms, limit 60.0 ms)
    FAIL chrome_echo_within_limit: chrome input-to-present p95=72590.0 us (limit 50000.0 us)
    ok   page_represented_while_blocked: 6 page frame(s) inside the blocked window
[early_exit] PASS
    ok   exit_zero / terminal_close_receipt / declared_step_count / ordered_complete_sequence
    ok   span_covers_declared_waits: wall=3990 ms vs declared waits 1500 ms
    ok   frame_after_last_input: 1 frame(s) after the last input
    ok   detects_forced_early_exit: forced SIGKILL at 700 ms is reported as a failure
[stale_frame] FAIL
    ok   child_killed: kill at 1079914042 ns
    FAIL death_observed: crashed='false'
    FAIL frames_rejected_after_death: 0 frame_rejected event(s)
    FAIL post_death_frames_marked: 3 frame(s) presented after death, 0 of them classified
[ignored_input] FAIL
    ok   wheel_reached_host: 1 scroll input event(s)
    FAIL scroll_caused_present: no upload within 100.0 ms of any scroll
    FAIL scroll_changed_pixels: 0 px changed (floor 200 of 2232000) max delta 0
    FAIL receipt_scroll_reflects_input: scroll_y='0'
[duplicate_commit] FAIL
    ok   one_commit_per_navigation: commits per nav={'1': 1}
    FAIL no_duplicate_present_of_identical_content: identical captures (0 px changed) with 2 full upload(s) between them
```

## Reading these carefully

- `frozen_page` is now internally split: the page keeps producing frames while its
  JavaScript blocks (the extraction working) but the pump still stalls 2.2 s, so a
  scheduled wait stretches exactly as before. The extraction moved the work without
  yet removing the wait.
- `stale_frame` is no longer vacuous: 3 frames do present after the death, and none
  of them is classified.
- `early_exit` passing is real (frame after the last input, ordered steps, terminal
  close) and the forced-kill variant still fires, so it is not a hollow green.

## What flips each row green

1. **`frozen_page`** — the pump must stop waiting synchronously on the child
   while page JavaScript blocks, and chrome echo must come in under 50 ms.
2. **`early_exit`** — already green; keep it.
3. **`stale_frame`** — observe the child exit in the host receipt (`waitpid`/EOF)
   and reject frames from the dead generation.
4. **`ignored_input`** — the scroll must produce pixels, not only `scroll_y`.
5. **`duplicate_commit`** — stop re-uploading byte-identical content.

## How to re-run

```sh
python3 tools/compat/ms03/negatives.py --self-test
python3 tools/compat/ms03/negatives.py \
    --shell evidence/perf/moonshot03/bin/post-extraction2-000551/ae-shell
```
