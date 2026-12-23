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
  for p in context model ui tools workspace banana-state banana runtime; do
    "$CLEVIS" rpc check "plugins/agent/$p"
  done
  "$CLEVIS" rpc check .
else
  echo "CLEVIS CLI not found; skipped rpc checks" >&2
fi

"$CARGO" check --workspace
"$CARGO" test --workspace

CLEVIS_REPO="${CLEVIS_REPO:?CLEVIS_REPO must point at a Clevis checkout with release binaries}"
if [ -x "$CLEVIS_REPO/target/release/clevis-host" ] && [ -x "$CLEVIS_REPO/target/release/clevis" ] && [ -x "$ROOT/scripts/verify-context.sh" ]; then
  "$ROOT/scripts/verify-context.sh"
else
  echo "Clevis host artifacts not found under $CLEVIS_REPO; skipped context host e2e" >&2
fi

if [ -x "$CLEVIS_REPO/target/release/clevis-host" ] && [ -x "$CLEVIS_REPO/target/release/clevis" ] && [ -x "$ROOT/scripts/e2e-runtime.sh" ]; then
  "$ROOT/scripts/e2e-runtime.sh"
else
  echo "Clevis host artifacts or scripts/e2e-runtime.sh not available; skipped runtime host e2e" >&2
fi

echo "verify: ok"
