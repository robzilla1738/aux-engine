#!/bin/sh
# Dependency-boundary check, both directions.
#
# Outward: this workspace may reach the engine only through `ae-embed`; `ae-shell` and engine
# internals must stay transitive, and Rune must never appear in an engine manifest.
# Inward: the engine workspace must not take a dependency on this app or on Rune.
#
# Exit status is the number of violations, so CI can gate on it.
set -u
cd "$(dirname "$0")/.." || exit 1

fail=0
note() { echo "  violation: $*"; fail=$((fail + 1)); }

echo "== direct engine deps named by this manifest =="
direct=$(sed -n '/^\[dependencies\]/,/^\[/p' Cargo.toml | grep -oE '^ae-[a-z-]+' | sort -u)
echo "$direct" | sed 's/^/  /'
[ "$(printf '%s\n' "$direct" | wc -l | tr -d ' ')" = "1" ] || note "exactly one ae-* dependency is allowed"
[ "$direct" = "ae-embed" ] || note "the only engine entry point must be ae-embed"

echo "== ae-shell must not be reachable =="
if cargo tree --edges normal 2>/dev/null | grep -q 'ae-shell'; then
  note "ae-shell is in the dependency graph"
else
  echo "  absent"
fi

echo "== Rune must not be a member of the engine workspace =="
if grep -q 'aux-rune' ../../Cargo.toml; then
  note "the engine workspace lists this app as a member"
else
  echo "  not a member"
fi

echo "== engine manifests must not depend on Rune =="
rune_refs=$(grep -rl 'anomalyco/rune' ../../crates ../../Cargo.toml 2>/dev/null | wc -l | tr -d ' ')
if [ "$rune_refs" != "0" ]; then
  echo "  found in:"
  grep -rl 'anomalyco/rune' ../../crates ../../Cargo.toml 2>/dev/null | sed 's/^/    /'
  note "engine crates reference Rune"
else
  echo "  none"
fi

echo "== Rune revision must be pinned to a full 40-hex commit =="
if grep -qE 'rev = "[0-9a-f]{40}"' Cargo.toml; then
  echo "  pinned"
else
  note "rune must be pinned with a full rev, not a branch"
fi

echo
if [ "$fail" -eq 0 ]; then
  echo "boundary ok"
else
  echo "boundary FAILED ($fail)"
fi
exit "$fail"
