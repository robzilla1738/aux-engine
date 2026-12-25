# WPT trusted-input directories and Chrome 160 parity — 2026-12-22

Release `wpt_dom_runner` runs of `uievents`, `pointerevents`, `input-events`,
and `touch-events` on Linux x86-64 (Boat.dev VM, `virtualized: true`), plus
`tools/conformance/wpt_harness.py` over the same selection (`--timeout-ms
180000`) and its comparison against the TRUTH-30 Chrome 160 reference
(`regression_details` lists every subtest Chrome passes and Aux does not).

## Direct runner totals (subtests)

| directory | pass | total | fail | error | unsupported |
|---|---:|---:|---:|---:|---:|
| uievents | 261 | 422 | 118 | 10 | 33 |
| pointerevents | 181 | 547 | 302 | 9 | 55 |
| input-events | 130 | 928 | 552 | 0 | 246 |
| touch-events | 77 | 184 | 97 | 1 | 9 |

Chrome-reference comparison: 606 / 6,486 subtests matched. The dominant gap
is structural: most of these suites drive input through
`test_driver.action_sequence`/`send_keys`, which the WPT DOM harness still
emulates with script-constructed events instead of routing through the
trusted native `InputDispatcher`, and many `pointerevents` variants need
wptserve. Routing the harness's testdriver into the native input stack is the
remaining INPUT-01 conformance work.
