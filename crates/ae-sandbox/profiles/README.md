# macOS Seatbelt Role Allowlist Metrics

Measured `(allow ...)` rule counts across `crates/ae-sandbox/profiles/*.sb` (enforced at build time
by `build.rs` and `src/profile_policy.rs`):

| Role | Base `(allow ...)` rules | Scoped runtime rule | Explicit extra deny |
| --- | ---: | --- | --- |
| `renderer` | 1 (`sysctl-read`) | forbidden | none (`MAP_JIT` retained for JS JIT) |
| `decoder` | 1 (`sysctl-read`) | forbidden | `(deny dynamic-code-generation)` |
| `extension-host` | 1 (`sysctl-read`) | forbidden | none |
| `storage` | 1 (`sysctl-read`) | +1 `file-read* file-write* (subpath "<profile_dir>")` | default-deny without scope |
| `network` | 3 (`sysctl-read`, outbound IP, `/var/run/mDNSResponder`) | +1 `file-read* file-write* (subpath "<cache_dir>")` | inbound/bind denied |
| `gpu` | 2 (`sysctl-read`, 3 named GPU `iokit-open` user clients) | forbidden | no files, net, or Mach lookup |

Comparison: `renderer.sb` has **1** `(allow ...)` rule (`(allow sysctl-read)`). Chromium's public
macOS renderer sandbox (`sandbox/policy/mac/renderer.sb`) is substantially wider (dozens of rules
for fonts, Mach services, sysctls, and framework reads); Aux brokers fonts through
`ae_sandbox::macos::font_broker` instead of granting filesystem or Mach access to renderers.
We do not vendor or scrape Chromium's `.sb` file, so no exact upstream line count is asserted here.
