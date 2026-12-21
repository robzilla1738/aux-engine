# Moonshot 05 — Speed and Truth baseline

Baseline `main` SHA: `78981346836b756743e69e26166f53d8d229457d`
(2026-12-21). Governing contract: `SPEC.md` §1, §23, §24, §29.
Prior wave dashboard: `docs/MOONSHOT-04-STATUS.md`.

This document records measured baseline receipts only. Unrun gates remain
unmeasured and are never reported as met.

## Baseline conditions

- Release build: Linux x86-64 Boat VM `bx_uuv9a5qv` (Ubuntu 24.04, 8 vCPU,
  15 GiB, rustc 1.99.0), `cargo build --release -p ae-shell-headless --bin
  ae-shell-headless -p ae-renderer --bin ae-renderer`.
- Aux measurement: `ae-shell-headless render <url> <png> --width 1280
  --report <json>`, one cold process per page, default full-page capture
  (no explicit height), `/usr/bin/time -v` wall/user/sys/peak RSS.
- Chrome measurement on the same VM: system `Google Chrome
  151.0.7922.108`, headless CDP navigation at desktop 1280x800, `load` event
  wall time, LCP via `PerformanceObserver`, process-tree peak RSS.
- The prompt baseline was GitHub repo page 12.0 s, Wikipedia article 6.9 s,
  MDN home 4.8 s. The fresh measurements below reproduce the same order of
  magnitude on this VM revision; network variance is visible.

## Measured baseline (before Moonshot 05 changes)

| Page | Aux wall | Aux user / sys | Aux peak RSS | Aux canvas | Chrome load | Chrome LCP | Chrome tree RSS |
| --- | ---: | ---: | ---: | --- | ---: | ---: | ---: |
| GitHub repo (`https://github.com/rust-lang/rust`) | 13.07 s | 10.66 / 0.34 s | 738.2 MB | 1280x3695 | 1.43 s | 1.22 s | 1,202.9 MB |
| Wikipedia article (`https://en.wikipedia.org/wiki/Web_browser`) | 4.99 s | 4.26 / 0.14 s | 198.1 MB | **1280x768** | 0.32 s | 0.19 s | 1,136.4 MB |
| MDN home (`https://developer.mozilla.org/`) | 4.23 s | 1.29 / 0.15 s | 266.1 MB | 1280x3196 | 0.23 s | 0.67 s | 1,142.7 MB |

Observed baseline defects:

- Wikipedia full-page capture is clipped to the 768 px default viewport height.
- GitHub file-list rows remain in the loading skeleton in the rendered page.
- Aux CPU/wall time is far above Chrome (GitHub user CPU 10.66 s; Wikipedia
  4.26 s), while peak RSS is already below Chrome in these single-page runs.
- No phase trace existed at baseline; phase breakdown and the 300-page replay
  corpus are added by Lane S in this wave.

Raw receipts: `evidence/moonshot05/baseline/` (`*.json`, `*.out`, `*.err`,
`chrome-*.json`).

## Baseline conformance / scoreboard gates (inherited from Moonshot 04)

- CI green at `789813468`: all six GitHub Actions jobs and Perf Lab success.
- Full WPT with wptserve/testdriver: unmeasured (only targeted slices).
- Full Test262 all four tiers: unmeasured as one run; prior tier-0/tier-2
  receipts only.
- 10,000-site corpus / 300 journeys: unmeasured.
- 100-site lab latest evidence dates from `63f3e5bc8`.
- Pinned Speedometer 3 / JetStream 3 / MotionMark 1.3 / memory / energy:
  unmeasured on pinned host.
