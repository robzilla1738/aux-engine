# Moonshot 03 independent qualification evidence (node Q)

Start at **`AUDIT.md`**. It states what the harness can and cannot see, and it
lists the two blockers: the working tree cannot open a window at 08:20Z, and a
concurrent rebuild invalidated half of the first baseline run.

| File | Contents |
| --- | --- |
| `AUDIT.md` | Harness audit: verdict per existing tool, three behaviours confirmed by experiment, four more defects, missing instrumentation with owners. |
| `BASELINE-REPLAY.md` | Baseline replay of the AppKit reference host: startup, paint, UI and page latency, presented frames, tree CPU split, RSS, PIDs, in-process verdict, child-kill outcome. |
| `NEGATIVES.md` | The five required negative tests: 1 passes, 4 fail today, with the detector self-test that proves each one bites. |
| `VERDICT.md` | Verdict template per milestone, thresholds copied from the plan, status filled from `verdict-state.json`. |
| `conditions.json` | Frozen machine, display, refresh, power and thermal conditions. Every run asserts them. |
| `DISPLAY.json` | Present-interval analysis, plus why a scripted scroll cannot yet judge a 60 Hz cadence. |
| `cpu-trace-2-subset-qualification.json` | Pre-extraction qualification run where the display and input gates first had numbers. Both fail. |
| `post-extraction2-subset-qualification.json` | The same two scenarios on the current pair. Both still fail, on-time unchanged. |
| `endurance/` | Endurance scaffold runs; the first dies at the third `open_tab` (surface generation collision). |
| `bin/pre-extraction-bf724ff7aee7/` | Pinned pair for the architecture "before" run. |
| `bin/cpu-trace-2-bf724ff7aee7-102836/` | Pinned pair for the pre-extraction `cpu-trace@2` run. |
| `bin/post-extraction2-000551/` | Pinned current pair; every §9.1/§9.3 number came from it. |
| `bin/post-extraction-e976761884b0/` | The earlier post-extraction pair that presented one frame then froze (§9.2). |
| `baseline/pre-extraction-bf724ff7aee7/` | Run A: per-trial raw samples, host traces, frozen traces, window captures. |
| `baseline/cpu-trace-2-bf724ff7aee7/` | Run B: same shape, 0 failed trials, still pre-extraction. |
| `baseline/post-extraction2-000551/` | Run C (current): 0 failed trials, presentation restored. |
| `baseline/post-extraction-e976761884b0/` | Run C0: 0 failed trials, one frame per run. |
| `negatives/<sha>-<stamp>/` | Negative-test runs, including the forced-kill early-exit variant. |
| `negatives/SELF-TEST.txt` | 12/12 detector self-test log. |

## Reproduce

The `bin/` binaries are pinned by SHA-256 and are not in git. In a fresh checkout,
build `ae-shell` and `ae-renderer` at the pinned commit and point `PIN` at them.

```sh
PIN=evidence/perf/moonshot03/bin/pre-extraction-bf724ff7aee7
python3 tools/compat/ms03/conditions.py assert --against evidence/perf/moonshot03/conditions.json
python3 tools/compat/ms03/negatives.py --self-test
python3 tools/compat/ms03/negatives.py --shell $PIN/ae-shell
python3 tools/compat/ms03/lock.py run --purpose replay -- \
    python3 tools/compat/ms03/replay.py --shell $PIN/ae-shell --suite all
python3 tools/compat/ms03/latency.py --run <run-dir> --suite scroll
```

## Reading rules

- UI latency and page latency are always reported separately and are never merged.
- `presented` here means "handed to Core Animation", never "scanned out".
- A failure is quoted with its number, never averaged away.
- `unmeasured` is a legitimate, open result. It is not a pass.
