# Moonshot 03 qualification toolset (node Q)

Independent verification for the Rune-on-Mac and process-boundary milestone.
Nothing here trusts a receipt that means something else: every headline number is
re-derived from the frozen JSONL trace (`evidence/moonshot03/TRACE-FORMAT.md`).

Read `evidence/perf/moonshot03/AUDIT.md` before quoting any number from these
tools. It lists exactly what the current host can and cannot observe.

## Files

| File | Role |
| --- | --- |
| `conditions.py` | Records machine, display, refresh, power and thermal conditions once; `assert` fails on drift. |
| `serve.py` | Deterministic local HTTP origin with fixed routes, including a 2 s main-thread blocker and a 1 s motion fixture. |
| `trace.py` | Frozen-format trace writer plus `derive()`, which recomputes the headline numbers from the trace alone. |
| `pngdiff.py` | Pixel diff for window captures: changed-pixel count and peak channel delta. |
| `replay.py` | Baseline replay against the AppKit reference host: startup, paint, UI and page latency, presented frames, tree CPU split, RSS, PIDs, in-process vs child verdict. |
| `latency.py` | Display-timing analysis over a recorded run: present interval distribution against 60 Hz and 120 Hz periods. |
| `negatives.py` | The five required negative tests, each with a synthetic self-test proving the detector bites. |
| `verdict.py` | Per-milestone verdict template with the plan's thresholds copied verbatim. |
| `lock.py` | The exclusive measurement slot: `status`, `acquire`, `release`, and `run -- <command>` so a rebuild honours the slot. |
| `endurance.py` | The endurance gate: 12 tabs, one hour, ≥100 mixed ops, stall and wrong-view detection, 10 % footprint drift on whole-tree RSS. |

The shell's `aux-engine/cpu-trace@2` block (refresh rate and source, expected vs
presented frames, on-time share, missed 120 Hz frames, input percentiles split
chrome/page) is what `evidence/perf/preview-cpu/qualify.py` gates on. See
`evidence/perf/moonshot03/AUDIT.md` §6 for the semantics and the remaining asks.

`tools/compat/fixtures/ms03/` holds three `file://` smoke pages (`static`, `tall`, `form`) used for
the early experiments. The measured runs use `serve.py` routes instead, because
`file://` navigations emit no `nav_*` trace events (see `AUDIT.md` §3.4).

## Order of work

```sh
cargo build -p ae-shell -p ae-renderer      # skip while another build holds the slot

python3 tools/compat/ms03/conditions.py record \
    --out evidence/perf/moonshot03/conditions.json --measurement-slot "free"

python3 tools/compat/ms03/negatives.py --self-test
python3 tools/compat/ms03/negatives.py

python3 tools/compat/ms03/lock.py run --purpose "baseline replay" -- \
  python3 tools/compat/ms03/replay.py --suite all \
    --out-dir evidence/perf/moonshot03 --label "baseline-$(git rev-parse --short=12 HEAD)"
python3 tools/compat/ms03/latency.py \
    --run evidence/perf/moonshot03/baseline/<label> --suite scroll

python3 tools/compat/ms03/endurance.py --duration-s 3600

python3 tools/compat/ms03/verdict.py \
    --out evidence/perf/moonshot03/VERDICT.md --sha "$(git rev-parse HEAD)"
```

## Measurement slot

One timing run and one rebuild must not overlap. `replay.py`,
`negatives.py` and `endurance.py` hold `evidence/perf/moonshot03/.measurement-slot.lock` for their whole run and
exit `3` on a live holder. A rebuild wraps itself:

```sh
python3 tools/compat/ms03/lock.py run --purpose "relink" -- \
    cargo build -p ae-shell -p ae-renderer
```

A lock left by a dead process is reclaimed and the reclaim is reported. This
replaces the earlier "note the contention" convention, which could not stop a
sibling relink from landing mid-run.

## Rules baked in

- **Thresholds are constants at the top of each file**, copied from the plan, not
  tuned per run. `negatives.py` pins 50 ms UI echo, 60 ms scheduling slack,
  200 changed pixels, 100 ms ignore window, 500 ms death notice.
- **Counters stay apart.** `trace.py` keeps errors, cancellations, deadline
  exits, drops and rejected frames in separate keys.
- **No averaging away a failure.** Every trial row is written; the headline is a
  percentile over rows plus the raw list.
- **Conditions are asserted, not assumed.** A drifted run says so in its
  evidence instead of silently changing meaning: `negatives.py` writes
  `CONDITION-DRIFT.txt`, `replay.py` records it under `conditions` in
  `summary.json`, and `endurance.py` under `condition_drift`.
- **The toolset writes only** to the path passed to `--out-dir` or `--out`, plus
  the measurement lock in `evidence/perf/moonshot03/` and `/tmp/ms03-selftest`
  for the detector self-test.

## Exit codes

`0` all checks pass · `1` a check failed · `2` missing binary or input · `3`
condition drift from `conditions.py assert`, or a busy measurement slot from the
timing runs. `lock.py` itself returns `1` when the slot is busy.
