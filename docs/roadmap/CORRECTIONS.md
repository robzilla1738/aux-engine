# Roadmap Corrections

Factual corrections where the external roadmap edition (`roadmap_sha256` in
[packets.json](packets.json)) differs from this repository or pinned WPT
revision `791182be1d23ddd7e5d05b14d07fd53fe6c76c7f`. Corrections here take
precedence over the external roadmap. Never record unfixed security defects
here.

## WPT directory paths

- **`NET-08`**: The roadmap refers to `http-cache` WPT. At pinned WPT
  `791182be1d23ddd7e5d05b14d07fd53fe6c76c7f`, those tests live under
  `fetch/http-cache` (covered under top-level `fetch`), not top-level
  `http-cache`.
- **`R27`**: The roadmap groups `scroll-animations` inside `DOM(css/...)`. At
  the pinned WPT revision, `scroll-animations` is a top-level directory
  (`scroll-animations`), not `css/scroll-animations`. It is mapped to `R27`
  under `included_directories` in [wpt-owners.json](wpt-owners.json).
- **`R33`**: The roadmap names `css-scoping` under `css/`. At the pinned WPT
  revision, `css/css-scoping` does not exist (`css/css-shadow` is present
  instead and remains mapped to `CONF-LOOP` until the orchestrator assigns it).
- **`css/reference` and `css/support`**: These are non-test support/reference
  directories inside `css/`. They are mapped to `CONF-LOOP` in
  [wpt-owners.json](wpt-owners.json) so every `css/*` directory has an explicit
  owner entry.

## Multi-packet WPT directory assignments

Where more than one packet mentions a top-level WPT or `css/*` directory,
[wpt-owners.json](wpt-owners.json) assigns a single primary owner; the
orchestrator may split subdirectories later:

| Directory | Assigned owner | Other packets referencing a subset or layer |
|---|---|---|
| `cookies` | `NET-06` | `NET-01`, `NET-02` |
| `fetch` | `NET-05` | `NET-01` (`fetch/api/basic`), `NET-09` (`fetch/content-encoding`, `fetch/compression-dictionary`) |
| `webdriver` | `DEV-03` | `TRUTH-06` |
| `service-workers` | `WRK-04` | `STO-04` (`service-workers/cache-storage`) |
| `webmessaging` | `HOST-07` | `WRK-03` (`webmessaging/broadcastchannel`) |
| `permissions` | `API-05` | `UI-02` (prompts/settings; `UI-02` owns `permissions-policy`) |
| `webauthn` | `API-05` | `UI-07` (UI/keychain integration) |
| `picture-in-picture` | `UI-09` | `MEDIA-02` |
| `mathml` | `R11` | `DOM-12` (DOM bindings) |
| `css/css-animations` | `API-08` | `R27` (scroll/view timelines) |
| `css/css-transitions` | `API-08` | `R27` (discrete transitions, `@starting-style`) |
| `css/css-page` | `R12` | `PDF-01` (print reftests) |

Top-level `css`, `dom`, and `html` remain owned by `CONF-LOOP` because their
subdirectories are split across multiple packets.

## File ownership boundaries in Wave 0

- **`HOST-10` vs `TRUTH-23`**: Both Wave 0 packets touch `fuzz/` in prose.
  `TRUTH-23` owns `fuzz/**`, so [packets.json](packets.json) scopes `HOST-10`
  to `crates/ae-ipc-schema/**`, `idl/*.aeidl`, and `crates/ae-idl/**`; new fuzz
  target registration is coordinated through `TRUTH-23`.
- **`SEC-03` and `SEC-04`**: Both packets keep `"as named in Annex S"` as
  their file pattern placeholder. `tools/ci/check_packets.py` exempts that
  literal placeholder from overlap checks.

## Old-node mapping

- Section 15.1 of the external roadmap maps packet prefixes to `N05`–`N21`
  differently from the current node titles in
  [ROADMAP-EXECUTION-GRAPH.md](../ROADMAP-EXECUTION-GRAPH.md) (for example,
  `N08`/`N09` are JS Frontend and WebIDL/DOM in the execution graph, `N12` is
  Site Isolation/WebExtensions, and `N16` is WebAssembly). `packets.json`
  records the section 15.1 mapping verbatim for the prefixes it names.
- Prefixes not enumerated in section 15.1 (`PROG`, `CONF-LOOP`, `PERF-LOOP`,
  `LOOP`, `INPUT`, `HTML`, `IMG`, `PDF`, `RTC`, `ML`, `RUNE`) are mapped to the
  closest matching nodes in `docs/ROADMAP-EXECUTION-GRAPH.md`.
