# Recorded page archives and the throttled replay proxy (TRUTH-13)

`page_archive.py` records a page once through a forward proxy and replays it
byte-for-byte under a fixed network profile from
[profiles.json](profiles.json). Replay-based page measurements use this tool;
`tools/perf/gen_replay_corpus.py` remains only for synthetic corpora and
backs no claim. It needs Python 3 and the `openssl` command.

## Commands

```sh
# Record what a browser loads for a page (http or https).
python3 -B tools/perf/archive/page_archive.py record \
  --url https://example.org/ --out /private/archives/mypage --page mypage \
  --browser /path/to/chrome

# Without --browser: the document and the subresources its markup names.
python3 -B tools/perf/archive/page_archive.py record \
  --url http://127.0.0.1:8000/page.html --out /private/archives/mypage --page mypage

# Serve an archive on a throttled loopback proxy (Ctrl-C to stop).
python3 -B tools/perf/archive/page_archive.py replay \
  --archive /private/archives/mypage --profile 3g-fast

# The gate: verify digests, then replay twice and compare every answer. Pass
# --summary with the committed summary.json to hold the manifest to it; the
# copy inside the archive only finds an edit that left it alone.
python3 -B tools/perf/archive/page_archive.py check \
  --archive /private/archives/mypage --profile cable --out /tmp/archive-check.json

# The negative control: flip one archived byte; the check must go red.
python3 -B tools/perf/archive/page_archive.py check \
  --archive /private/archives/mypage-copy --negative-control

# Unit tests; AUX_CHROME_BIN also runs the recording with a real browser.
cd tools/perf/archive && python3 -B -m unittest test_page_archive test_shared_link
```

## What is recorded and replayed

- Every method. A request matches its recording on method, URL, `Range` and
  request body; anything else answers 504.
- Status, headers and body as the server sent them. Replay adds no `Server`
  or `Date` of its own.
- Redirects, and responses that were cut short: they replay cut short.
- The throttle is one link per direction shared by every connection, headers
  and small bodies included. Latency is added once per request. TCP and TLS
  handshakes, DNS and HTTP/2 are not modelled; the proxy speaks HTTP/1.1.

## https

The proxy ends TLS itself. Each recording and each replay makes its own
certificate authority whose private keys never have a name on disk; its
certificates sit in a temporary directory, deleted afterwards. Nothing is
installed on the machine. The recording browser runs in a
throwaway profile and accepts that authority by its public key pin
(`--ignore-certificate-errors-spki-list`), so no other browser or profile
trusts it. The proxy verifies the real server's certificate; `--origin-ca`
adds a root for a lab server. `replay` prints the certificate and pins a
measuring browser must be given.

A Chromium makes some requests of its own (account and safe-browsing
lookups) that switches cannot all turn off; they are recorded like any other.

## Privacy (owner decision O6)

Archives are **private**, and the recorder refuses to write one inside a
repository. Never commit a recorded third-party page: no
`manifest.json`, no `bodies/`. They hold response headers (cookies included)
and request bodies. The committable surface is `summary.json` (page name,
digests, totals) and check reports/receipts, which name entries by number,
not URL. The repository's own tests record self-made pages only.

## Format

```
<archive>/manifest.json   # aux-engine/page-archive/2, digest-sealed
<archive>/bodies/<sha256> # exact response and request bytes, content-addressed
<archive>/summary.json    # committable: names, digests, totals
```
