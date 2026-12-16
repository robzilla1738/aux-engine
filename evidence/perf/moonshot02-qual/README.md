# Moonshot 02 Node Q Qualification Harness (Mac Apple Silicon)

Controlled timing and 1-hour soak harness for final Moonshot 02 qualification of packaged `Aux Engine Preview.app` builds (`aux-engine/moonshot02-qualification@1`).

## Gates Measured

1. **Controlled Local HTTP Timings (`30` cold + `30` warm)**:
   - Deterministic threaded loopback HTTP server (`fixture_server.py`) recording per-request server handling times.
   - Separately reports `dnsMs`, `serverMs`, `engineMs`, and `totalMs` (`min`, `p50`, `p90`, `p95`, `max`, `mean`).
2. **Priority Live Site Timings (`3` cold + `3` warm per site)**:
   - Separately probes origin DNS & HEAD TTFB (`dns_ms`, `server_ms`) and reports `engineMs` vs `totalMs` across cold launches and warm reloads.
3. **1-Hour 12-Tab `>=100`-Op Soak (`--soak-secs 3600`)**:
   - Opens 12 tabs (`Cmd+T`), executes `>=100` navigations, scrolls, tab switches, and Back actions continuously across the full window, samples process-tree CPU & RSS at 1 Hz, and verifies `0` crashes + first-10-min vs last-10-min RSS footprint drift `<= 15%`.

Timed runs keep `AUX_TRACE_JSONL` and `AUX_CPU_TRACE_JSON` disabled and use isolated clipboard (`AUX_CLIPBOARD_ISOLATED=1`) and disposable `TMPDIR` profiles.

## Usage

```bash
python3 evidence/perf/moonshot02-qual/test_qualify.py

python3 evidence/perf/moonshot02-qual/qualify.py \
  --app "/path/to/Aux Engine Preview.app" \
  --engine-sha <git-sha> \
  --label moonshot02-q-final \
  --out evidence/perf/moonshot02-qual/moonshot02-q-report.json
```
