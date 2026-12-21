# Extensions (N12) inventory and implementation — 2026-12-19

Scope: `crates/ae-extensions/**` (Tier 0, `#![forbid(unsafe_code)]`). Baseline
`37cdbae58` plus this lane's uncommitted work.

## Implemented before this lane

- **MV3 declarative rules** (`src/rules.rs`): `urlFilter` constructs `*`, `^`,
  `|`, `||`, case-insensitive matching, resource kinds, priority then
  allow > redirect > block then lower id; duplicate rule ids rejected; no
  declarative rule count cap.
- **Blocking MV2 `webRequest`** (`src/gate.rs`): blocking listener expressions
  evaluated in the extension realm, registration order before declarative
  rules, cancel/continue/redirect decisions, unsafe redirect schemes rejected,
  unknown decision is an error.
- **Isolated extension host** (`src/host.rs`): one `ae-js-vm` realm per
  extension id, distinct from page realms; script size and URL bounds; JS
  string escaping.
- **Native messaging framing** (`src/native.rs`): 4-byte little-endian length
  prefix, 1 MiB host-to-browser cap rejected before allocation, exact-buffer
  decode with truncation/trailing-byte errors.

## Implemented in this lane

- **Chrome match patterns** (`src/match_pattern.rs`): `<scheme>://<host><path>`
  with `http`/`https`/`*`/`file`/`ftp` and `<all_urls>`, `*` / exact /
  `*.subdomain` hosts, ports ignored, `/`-prefixed path globs, query matching,
  validation rejects ports, credentials, unsupported schemes, empty path.
  Source: Chrome Extensions "Match patterns".
- **Content scripts** (`src/content_script.rs`): `ContentScript`,
  `ContentScriptRegistry`, validation (matches, JS/CSS present, 1 MiB source
  cap), duplicate id rejection, `run_at` ordering
  (`document_start` < `document_end` < `document_idle`), `all_frames`,
  `match_about_blank`, `exclude_matches`, isolated-world plan entries.
  Source: Chrome Extensions "Content scripts".
- **Unpacked manifest parsing** (`src/manifest.rs`): MV2/MV3 `manifest_version`,
  name/version, `permissions` and `host_permissions` match patterns,
  `background.service_worker` (MV3) / `background.scripts` (MV2, rejected in
  MV3), `action`/`browser_action` title, and validated `content_scripts`.
  Source: Chrome Extensions manifest format. No CRX3 archive/signature support.
- **Extension storage** (`src/storage.rs`): `ExtensionStorage` with per-extension
  `local`, `sync`, and `session` areas; `local`/`session` 10 MiB quota, `sync`
  102,400-byte total / 8,192-byte per-item / 512-item quotas; failed writes are
  atomic and leave state unchanged. Source: Chrome Extensions `chrome.storage`.
- **Runtime message passing** (`src/messaging.rs`, `ExtensionHost::on_message`):
  engine-stamped `MessageSender` (extension id, context, URL, frame id,
  top-frame flag), 64 MiB cap, cross-extension send rejected, handler expression
  evaluated in the owning extension realm with `message` and `sender`, optional
  reply (`undefined` = no reply). Source: Chrome Extensions "Message passing".
- **Native messaging JSON envelopes** (`src/native.rs`): `encode_json_message`
  (browser-to-host 32-bit frame limit) and `decode_json_message`
  (host-to-browser 1 MiB cap) with UTF-8 validation. Source: Chrome Extensions
  "Native messaging protocol".
- **Declarative condition domains** (`src/rules.rs`, `src/gate.rs`):
  `requestDomains`, `excludedRequestDomains`, `initiatorDomains` builders and
  `FilterEngine::intercept_with_context`; domain validation rejects wildcards.
  Source: Chrome Extensions `declarativeNetRequest.RuleCondition`.

## Still missing

- `chrome.*` / `browser.*` JavaScript API globals exposed inside extension and
  content-script realms (`tabs`, `windows`, `scripting`, `runtime` ports,
  `alarms`, `permissions`, `bookmarks`, `idle`, `browsingData`, `publicSuffix`,
  `action`, `storage` JS bindings); current storage/messaging APIs are Rust
  engine APIs, not injected JS globals.
- Content-script execution against live documents/isolated worlds and CSS
  injection; this lane implements declaration, matching, ordering, and plan
  isolation flags only.
- Additional DNR action types (`modifyHeaders`, `upgradeScheme`,
  `allowAllRequests`), `regexFilter`, `tabIds`, `domainType`, dynamic/session
  rule lifecycle, and extension permission enforcement.
- Additional MV2 `webRequest` hooks/phases (`onBeforeSendHeaders`,
  `onHeadersReceived`, header modification, request filters, `extraInfoSpec`).
- Native messaging host process launch, host manifest/permission validation,
  and stdio lifecycle; codec only.
- CRX3 packaging, signature verification, and unpacked directory loader.
- Service-worker lifecycle, extension pages, action popups, web-accessible
  resources, `chrome.runtime.connect` long-lived ports.

## WPT WebExtensions

`.corpora/wpt/web-extensions` is present (22 files: 7 `.extension.js` suites —
storage, alarms, runtime, idle, browsingData, bookmarks, publicSuffix — plus
manifest/background resources). These are browser-extension harness tests that
require loading an installed extension and expose `browser.*` globals. There is
no WebExtensions runner and no `browser.*`/`chrome.*` JS binding surface in this
crate, so the harness cannot run from what exists; no WPT pass totals are
claimed.

## Tests

`cargo test -p ae-extensions`: **26 passed, 0 failed** (plus 0 doc tests).
Unit tests cover match patterns, content-script ordering/frame/exclusion plans,
manifest validation and MV2/MV3 rejection cases, storage quotas/atomic
failures, message sender isolation and mismatch, native JSON framing caps/UTF-8,
declarative domain conditions, and the original rules/gate/host/native suites.
`cargo fmt --check` and `cargo clippy --no-deps -p ... --all-targets -- -D
warnings` pass for the scoped crates.
