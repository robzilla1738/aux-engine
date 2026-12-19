# Moonshot 03 trace format (frozen)

Frozen by node B, 2026-12-17, before any integration measurement. Every
measurement node (P, Q, I, D, J) appends to this format; a change is a version
bump of `schema` and a note in the milestone report.

One JSON object per line (JSONL), UTF-8, one file per run at
`evidence/moonshot03/<12-char-base-sha>/<node>-<run-id>.jsonl`. Lines are
append-only and monotonic within a file.

## Common fields (every line)

| Field | Type | Meaning |
| --- | --- | --- |
| `schema` | string | `aux-engine/moonshot03-trace/1` |
| `seq` | integer | per-file monotonic sequence, starts at 1 |
| `t_ns` | integer | monotonic nanoseconds since process start (`mach_continuous_time`) |
| `node` | string | producing node: `P`, `I`, `D`, `J`, `N`, `S`, `Q`, `U`, `H` |
| `kind` | string | event kind (below) |
| `host` | string | `rune`, `preview`, or `headless` |
| `view` | string, optional | opaque view handle with generation, e.g. `view-3.1` |
| `site` | string, optional | schemeful site, e.g. `https://example.com` |
| `partition` | string, optional | storage partition id |
| `renderer_pid` | integer, optional | child PID owning the document |
| `host_pid` | integer, optional | presenting process |
| `nav` | integer, optional | navigation id |
| `frame` | integer, optional | frame sequence for the view generation |
| `task` | integer, optional | task id |

## Event kinds

| `kind` | Extra fields |
| --- | --- |
| `baseline` | `commit`, `toolchain`, `rune_pin`, `display`, `refresh_hz`, `profile` |
| `attach` / `detach` / `restore` / `hide` / `resize` | `cycle`, `scale`, `points` (`w`,`h`), `pixels` (`w`,`h`) |
| `spawn` / `terminate` / `suspend` / `resume` | `reason`, `exit_status` |
| `nav_started` / `nav_redirected` / `nav_committed` / `nav_failed` | `url_redacted`, `status`, `same_document` |
| `dom_mutation` | `count`, `first_selector_redacted` |
| `frame_produced` / `frame_presented` / `frame_rejected` | `damage` (`x`,`y`,`w`,`h`), `bytes`, `copies`, `why_stale` |
| `input` | `kind` (`key`,`click`,`scroll`,`ime`,`paste`), `latency_us` |
| `deadline_exit` / `cancelled` / `dropped` / `error` | `what`, `detail_redacted` |
| `cpu` | `tree_percent`, `window_seconds` |
| `memory` | `rss_kb`, `peak_rss_kb`, `source` |

## Rules

- Timestamps are monotonic and comparable across processes on one machine run;
  wall-clock time is never used for ordering.
- Payloads are redacted: URLs keep scheme, host and path, query strings drop to
  `?<n>`. Page text is never copied into a trace.
- Counters stay separate: an error, a cancellation, a deadline exit, a dropped
  message, a frame miss and a copy are distinct `kind`s, never one "issues"
  number.
- A frame is only "presented" when the presentation call returned; a submitted
  frame is `frame_produced`.
- `Q` re-derives every headline number from the JSONL, not from report prose.

## Additions after the freeze (additive only, `schema` unchanged)

- `stale_input` — a command (`Eval`, `HitTest`, `Pointer`, `Key`, `Ime`, …)
  refused because the caller's generation was retired. Kept apart from
  `frame_rejected`: a stale *frame* is a missed presentation, a stale *command* is
  a refused interaction, and collapsing them hid which side regressed.
- Counter `stale_inputs` in the final `counters` line, separate from
  `frame_misses` for the same reason.

Neither changes an existing key or kind, so `@1` consumers keep working.
