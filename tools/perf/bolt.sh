#!/bin/sh
# Post-link BOLT layout for Linux lab hosts (docs/perf-tuning.md).
# No-op with a message where llvm-bolt is unavailable (including macOS).
# Usage: tools/perf/bolt.sh --binary <path>
set -eu

BINARY=""
while [ $# -gt 0 ]; do
  case "$1" in
    --binary) BINARY="$2"; shift 2 ;;
    *) echo "usage: tools/perf/bolt.sh --binary <path>" >&2; exit 1 ;;
  esac
done
[ -n "$BINARY" ] || { echo "usage: tools/perf/bolt.sh --binary <path>" >&2; exit 1; }

if ! command -v llvm-bolt >/dev/null 2>&1; then
  echo "bolt: llvm-bolt not on PATH; leaving $BINARY untouched"
  exit 0
fi
case "$(uname -s)" in
  Linux) ;;
  *) echo "bolt: supported on Linux only; leaving $BINARY untouched"; exit 0 ;;
esac

llvm-bolt "$BINARY" -o "$BINARY.bolt" --lite=0 \
  --reorder-blocks=normal --reorder-functions=hfsort+ --split-functions \
  && mv "$BINARY.bolt" "$BINARY"
echo "bolt: optimized $BINARY"
