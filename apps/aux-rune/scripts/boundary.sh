#!/bin/sh
# Dependency-boundary check, both directions.
#
# Outward: this workspace may reach the engine only through `ae-embed`; `ae-shell` and engine
# internals must stay transitive, and every Rune dependency line must pin the same 40-hex rev.
# Inward: the engine workspace, lockfile, and bindings must not depend on this app or on Rune.
#
# Exit status is the number of violations, so CI can gate on it.
set -u
cd "$(dirname "$0")/.." || exit 1

fail=0
note() { echo "  violation: $*"; fail=$((fail + 1)); }

echo "== direct engine deps named by this manifest =="
direct=$(grep -oE '^ae-[a-z-]+' Cargo.toml | sort -u)
echo "$direct" | sed 's/^/  /'
[ "$(printf '%s\n' "$direct" | sed '/^$/d' | wc -l | tr -d ' ')" = "1" ] || note "exactly one ae-* dependency is allowed"
[ "$direct" = "ae-embed" ] || note "the only engine entry point must be ae-embed"
engine_paths=$(grep -oE '\.\./\.\./crates/[a-zA-Z0-9_-]+' Cargo.toml | sort -u)
[ "$engine_paths" = "../../crates/ae-embed" ] || note "manifest may only reference ../../crates/ae-embed (found: $engine_paths)"

echo "== ae-shell must not be reachable =="
if tree_out=$(cargo tree --edges normal); then
  if printf '%s\n' "$tree_out" | grep -q 'ae-shell'; then
    note "ae-shell is in the dependency graph"
  else
    echo "  absent"
  fi
else
  note "cargo tree failed"
fi

echo "== Rune must not be a member of the engine workspace =="
if grep -q 'aux-rune' ../../Cargo.toml; then
  note "the engine workspace lists this app as a member"
else
  echo "  not a member"
fi

echo "== engine manifests must not depend on Rune =="
manifest_hits=$(grep -rln --include='Cargo.toml' -iE 'anomalyco/rune|^[[:space:]]*rune(-[[:alnum:]_-]+)?[[:space:]]*=' ../../crates ../../xtask ../../Cargo.toml 2>/dev/null || true)
source_hits=$(grep -rl 'anomalyco/rune' ../../crates ../../xtask ../../Cargo.toml 2>/dev/null || true)
rune_refs=$(printf '%s\n%s\n' "$manifest_hits" "$source_hits" | sed '/^$/d' | sort -u)
if [ -n "$rune_refs" ]; then
  echo "  found in:"
  printf '%s\n' "$rune_refs" | sed 's/^/    /'
  note "engine crates reference Rune"
else
  echo "  none"
fi

echo "== engine Cargo.lock must not contain Rune packages =="
if [ ! -f ../../Cargo.lock ]; then
  note "engine Cargo.lock is missing"
else
  lock_hits=$(grep -inE '^[[:space:]]*name[[:space:]]*=[[:space:]]*"([^"]*[-_])?rune([-_][^"]*)?"|source[[:space:]]*=[[:space:]]*"git\+https://github\.com/anomalyco/rune' ../../Cargo.lock || true)
  if [ -n "$lock_hits" ]; then
    echo "  found:"
    printf '%s\n' "$lock_hits" | sed 's/^/    /'
    note "engine Cargo.lock contains a Rune package"
  else
    echo "  none"
  fi
fi

echo "== bindings/ must not reference Rune =="
if [ ! -d ../../bindings ]; then
  note "bindings/ directory is missing"
else
  binding_hits=$(grep -rinE '(^|[^[:alnum:]])rune([^[:alnum:]]|$)' ../../bindings || true)
  if [ -n "$binding_hits" ]; then
    echo "  found:"
    printf '%s\n' "$binding_hits" | sed 's/^/    /'
    note "bindings/ references Rune"
  else
    echo "  none"
  fi
fi

echo "== every Rune dependency must be pinned to the same 40-hex commit =="
rune_lines=$(grep 'anomalyco/rune' Cargo.toml || true)
if [ -z "$rune_lines" ]; then
  note "no anomalyco/rune dependency found in Cargo.toml"
else
  unpinned=$(printf '%s\n' "$rune_lines" | grep -vE 'rev = "[0-9a-f]{40}"' || true)
  revs=$(printf '%s\n' "$rune_lines" | grep -oE 'rev = "[0-9a-f]{40}"' | sort -u)
  rev_count=$(printf '%s\n' "$revs" | sed '/^$/d' | wc -l | tr -d ' ')
  if [ -n "$unpinned" ]; then
    echo "  unpinned:"
    printf '%s\n' "$unpinned" | sed 's/^/    /'
    note "every rune line must be pinned with a full 40-hex rev, not a branch or tag"
  elif [ "$rev_count" != "1" ]; then
    echo "  mismatched revs:"
    printf '%s\n' "$revs" | sed 's/^/    /'
    note "all rune lines must share one 40-hex rev"
  else
    expected_rev=$(printf '%s\n' "$revs" | sed 's/^rev = "\(.*\)"$/\1/')
    lock_revs=$(grep -oE 'git\+https://github\.com/anomalyco/rune[^"]*' Cargo.lock | sort -u || true)
    expected_lock="git+https://github.com/anomalyco/rune?rev=${expected_rev}#${expected_rev}"
    if [ -z "$lock_revs" ]; then
      note "Cargo.lock has no anomalyco/rune source entries"
    elif [ "$lock_revs" != "$expected_lock" ]; then
      echo "  lockfile revs:"
      printf '%s\n' "$lock_revs" | sed 's/^/    /'
      note "Cargo.lock Rune revision does not match Cargo.toml ($expected_rev)"
    else
      echo "  pinned ($expected_rev)"
    fi
  fi
fi

echo
if [ "$fail" -eq 0 ]; then
  echo "boundary ok"
else
  echo "boundary FAILED ($fail)"
fi
exit "$fail"
