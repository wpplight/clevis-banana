#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

CARGO="${CARGO:-cargo}"
CLEVIS="${CLEVIS:-clevis}"
RUN_DIR="$ROOT/.clevis-verify"

cleanup() {
  rm -rf "$RUN_DIR"
}
trap cleanup EXIT

rm -rf "$RUN_DIR"
mkdir -p "$RUN_DIR"

"$CARGO" fmt --check

if command -v "$CLEVIS" >/dev/null 2>&1; then
  for p in context model ui tools banana runtime; do
    "$CLEVIS" rpc check "plugins/agent/$p"
  done
else
  echo "CLEVIS CLI not found; skipped rpc checks" >&2
fi

"$CARGO" check --workspace
"$CARGO" test --workspace

echo "verify: ok"
