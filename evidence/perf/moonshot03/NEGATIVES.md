# Moonshot 03 negative tests — results on BASE (node Q)

Run 2026-12-17T17:10Z against the pinned current pair
(`ae-shell 6cff3af5…`, `ae-renderer eb9195d2…`, both in
`evidence/perf/moonshot03/bin/cpu-trace-2-bf724ff7aee7-102836/`). The same run
against the earlier pre-extraction pair gave the same 4/5 verdict.
Conditions: `evidence/perf/moonshot03/conditions.json` (contended slot, load ~11).

Detector self-test first — it must be green before the results mean anything:

```console
$ python3 tools/compat/ms03/negatives.py --self-test
12/12 detectors bite          # log: negatives/SELF-TEST.txt
```

**Result: 1 of 5 boundaries holds today. 4 are red.** That is the intended
outcome for a boundary that does not exist yet; each red row is a target, not a
regression.

| Test | Result | Why |
| --- | --- | --- |
| `frozen_page` | **FAIL** | a 300 ms scheduled wait took 2 439 ms while page JS blocked the host (chrome echo p95 43 ms, inside the ceiling) |
| `early_exit` | PASS | close receipt, step sequence and span all hold; forced-SIGKILL sub-check proves the detector bites |
| `stale_frame` | **FAIL** | 2 frames presented after the child was `SIGKILL`ed, `crashed=false`, zero rejections |
| `ignored_input` | **FAIL** | `scroll_down 400` on a non-scrollable page: `scroll_y=0`, 0 px changed, no upload, step still `ok` |
| `duplicate_commit` | **FAIL** | one commit per nav (ok), but two full 2 232 000-byte uploads between byte-identical captures |

Evidence: `evidence/perf/moonshot03/negatives/bf724ff7aee7-20261217T171044Z/results.json`
(each run keeps its `raw-samples.json`, `trace.jsonl`, `host-trace.jsonl` and `shots/`).

## Full output

```text
[frozen_page] FAIL
    FAIL scheduled_wait_not_stretched: wait_ms 300 at step 2 took 2438.7 ms (slack 2138.7 ms, limit 60.0 ms)
    ok   chrome_echo_within_limit: chrome input-to-present p95=42571.0 us (limit 50000.0 us)
    ok   page_represented_while_blocked: 6 page frame(s) inside the blocked window
[early_exit] PASS
    ok   exit_zero / terminal_close_receipt / declared_step_count / ordered_complete_sequence
    ok   span_covers_declared_waits: wall=2653 ms vs declared waits 1500 ms
    ok   frame_after_last_input: 1 frame(s) after the last input
    ok   detects_forced_early_exit: forced SIGKILL at 700 ms is reported as a failure
[stale_frame] FAIL
    ok   child_killed: kill at 1053425958 ns
    FAIL death_observed: crashed='false'
    FAIL frames_rejected_after_death: 0 frame_rejected event(s)
    FAIL post_death_frames_marked: 2 frame(s) presented after death, 0 of them classified
[ignored_input] FAIL
    ok   wheel_reached_host: 1 scroll input event(s)
    FAIL scroll_caused_present: no upload within 100.0 ms of any scroll
    FAIL scroll_changed_pixels: 0 px changed (floor 200 of 2232000) max delta 0
    FAIL receipt_scroll_reflects_input: scroll_y='0'
[duplicate_commit] FAIL
    ok   one_commit_per_navigation: commits per nav={'1': 1}
    FAIL no_duplicate_present_of_identical_content: identical captures (0 px changed) with 2 full upload(s) between them
```

## What each test asserts, and what flips it green

Tolerances are constants at the top of `negatives.py`, copied from the plan or
from v3-strict, never tuned per run: 50 ms chrome echo, 60 ms scheduling slack,
200 changed pixels, 100 ms ignore window, 500 ms death notice.

1. **`frozen_page`** — for every `wait_ms N` step, the observed span must be
   `≤ N + 60 ms`; chrome input must present within the 50 ms plan ceiling; the page
   must still produce a frame inside the blocked window. *Green when:* the host's
   pump keeps running while page work blocks (a child renderer, or a yielding
   event loop). Today the page's own JS blocks the AppKit thread, so a 300 ms wait
   becomes 2.6 s and the omnibox echo falls to 54 ms.
2. **`early_exit`** — exit 0, `close_reason=user-closed`, every declared step once
   and in order, terminal `close`, wall span at least the declared waits, at least
   one frame after the last input. Also runs a second variant killed at 700 ms and
   requires the detector to fire — it does, so this row is provably bitting, not
   vacuously green.
3. **`stale_frame`** — the child must be killed, the death must reach the receipt
   within 500 ms, frames after death must be classified, and post-death frames must
   not be silently accepted. *Green when:* `ae-kernel` observes the child exit
   (`waitpid`/EOF) and the shell rejects frames from the dead generation.
4. **`ignored_input`** — the wheel event must reach the host, an upload must follow
   within 100 ms, pixels must change (≥ 200), and `scroll_y` must move. *Green
   when:* interaction steps assert their own effect instead of logging `ok`
   unconditionally.
5. **`duplicate_commit`** — exactly one `nav_committed` per navigation id, and no
   two full uploads between byte-identical captures. The commit half already holds;
   the present half does not. *Green when:* the host stops re-uploading unchanged
   content (or classifies the second upload as a re-present).

## How to re-run

```sh
python3 tools/compat/ms03/negatives.py --self-test
python3 tools/compat/ms03/negatives.py \
    --shell evidence/perf/moonshot03/bin/pre-extraction-bf724ff7aee7/ae-shell
```

Exit code is 1 while any boundary is red, so this can be wired into CI once the
integrator wants a hard gate.
