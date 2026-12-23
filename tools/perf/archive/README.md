# Recorded page archives and the throttled replay proxy (TRUTH-13)

`page_archive.py` records a page once through a plain HTTP forward proxy and
replays it byte-for-byte under a fixed network profile from
[profiles.json](profiles.json). Replay-based page measurements use this tool;
`tools/perf/gen_replay_corpus.py` remains only for synthetic corpora and
backs no claim.

## Commands

```sh
# Record (document + discovered same-scheme subresources) into an archive dir.
python3 -B tools/perf/archive/page_archive.py record \
  --url http://127.0.0.1:8000/page.html --out /private/archives/mypage --page mypage

# Serve an archive on a throttled loopback proxy (Ctrl-C to stop).
python3 -B tools/perf/archive/page_archive.py replay \
  --archive /private/archives/mypage --profile 3g-fast

# The gate: verify digests, then replay twice with identical bytes.
python3 -B tools/perf/archive/page_archive.py check \
  --archive /private/archives/mypage --profile cable --out /tmp/archive-check.json

# The negative control: flip one archived byte; the check must go red.
python3 -B tools/perf/archive/page_archive.py check \
  --archive /private/archives/mypage-copy --negative-control
```

Any HTTP client that honors an `http_proxy` can record through the proxy
(point a browser at `127.0.0.1:<port>`); the recorder refuses `CONNECT`, so
TLS pages are recorded only on a lab machine with the lab's own
interception CA, never silently tunneled and half-recorded.

## Privacy (owner decision O6)

Archives are **private**. Never commit a recorded third-party page: no
`manifest.json`, no `bodies/`. The committable surface is `summary.json`
(page name, digests, totals) and check reports/receipts. The repository's
own tests record a self-made page only.

## Format

```
<archive>/manifest.json   # aux-engine/page-archive/1, digest-sealed
<archive>/bodies/<sha256> # exact response bytes, content-addressed
<archive>/summary.json    # committable: names, digests, totals
```
