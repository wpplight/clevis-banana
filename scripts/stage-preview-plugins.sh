#!/usr/bin/env bash
# Stage the complete Clevis + Banana plugin set into a plugin directory.
#
# Usage: scripts/stage-preview-plugins.sh <plugin_dir> [--without-gateway] [--with-pending-demo]
# Requires CLEVIS_ROOT to point at a Clevis checkout with release binaries.
#
# This is the canonical assembly source for local preview/restart runs: it
# includes every /common plugin (storage, registry and the trusted
# clevis-gateway provider) so banana-preset clevis.discover/describe/invoke
# are exposed after a reassembly or restart.
#
# --without-gateway omits /common/clevis-gateway to reproduce the missing
# optional dependency scenario in an isolated run directory (never for the
# normal preview assembly).
# --with-pending-demo adds a demo plugin with a missing required import so the
# dependency graph can show a pending/blocked plugin (used by the isolated
# missing-dependency e2e verification).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PLUGIN_DIR="${1:-}"
if [ -z "$PLUGIN_DIR" ]; then
  echo "usage: $0 <plugin_dir> [--without-gateway] [--with-pending-demo]" >&2
  exit 1
fi
shift
INCLUDE_GATEWAY=1
WITH_PENDING_DEMO=0
for option in "$@"; do
  case "$option" in
    --without-gateway) INCLUDE_GATEWAY=0 ;;
    --with-pending-demo) WITH_PENDING_DEMO=1 ;;
    *)
      echo "unknown option: $option" >&2
      exit 1
      ;;
  esac
done
if [ -z "${CLEVIS_ROOT:-}" ]; then
  echo "CLEVIS_ROOT is not set; point it at a Clevis checkout with release binaries" >&2
  exit 1
fi

stage_clevis() {
  local rel="$1" so="$2" manifest="$CLEVIS_ROOT/plugins/$1/plugin.clevis" artifact="$CLEVIS_ROOT/target/release/$2"
  if [ ! -f "$manifest" ] || [ ! -f "$artifact" ]; then
    echo "missing Clevis plugin artifact: $manifest or $artifact" >&2
    exit 1
  fi
  mkdir -p "$PLUGIN_DIR/$rel"
  cp "$manifest" "$PLUGIN_DIR/$rel/plugin.clevis"
  ln -sf "$artifact" "$PLUGIN_DIR/$rel/$so"
}

stage_banana() {
  local name="$1" dir="$PLUGIN_DIR/agent/$1" manifest="$ROOT/plugins/agent/$1/plugin.clevis"
  local so="libclevis_agent_${name//-/_}.so"
  local artifact="$ROOT/target/release/$so"
  if [ ! -f "$manifest" ] || [ ! -f "$artifact" ]; then
    echo "missing Banana plugin artifact: $manifest or $artifact" >&2
    exit 1
  fi
  mkdir -p "$dir"
  cp "$manifest" "$dir/plugin.clevis"
  ln -sf "$artifact" "$dir/$so"
}

mkdir -p "$PLUGIN_DIR"

# UI and system shell
stage_clevis "ui/ui-bridge" "libclevis_ui_bridge.so"
stage_clevis "ui/render/r-gpui" "libclevis_ui_renderer.so"
stage_clevis "sys/nexusdb" "libclevis_system_nexusdb.so"
stage_clevis "sys/cli-control" "libclevis_cli_control.so"

# Shared /common services: storage is required by context/workspace/registry,
# and clevis-gateway is the trusted controlled gateway for clevis.* tools.
stage_clevis "common/storage" "libclevis_common_storage.so"
stage_clevis "common/registry" "libclevis_common_registry.so"
if [ "$INCLUDE_GATEWAY" = 1 ]; then
  stage_clevis "common/clevis-gateway" "libclevis_common_gateway.so"
else
  rm -rf "$PLUGIN_DIR/common/clevis-gateway"
fi

# Agent plugins (banana state machine is a separate plugin)
for name in context model ui tools runtime banana workspace banana-state; do
  stage_banana "$name"
done

if [ "$WITH_PENDING_DEMO" = 1 ]; then
  mkdir -p "$PLUGIN_DIR/demo/pending-demo"
  cat > "$PLUGIN_DIR/demo/pending-demo/plugin.clevis" <<'EOF'
plugin pending-demo 0.1.0
description Demo plugin blocked by a missing required dependency used to verify pending status in the dependency graph
mount /demo/pending-demo
state 1
concurrency 1
backend native
build cargo
artifact libpending_demo.so

import /missing/required 1 {
  description Missing required dependency used for dependency graph verification
  rpc ping(bytes) -> bytes
}

provide /demo/pending-demo 1 {
  description Pending dependency demo interface
  rpc ping(bytes) -> bytes
}
EOF
  ln -sf "$CLEVIS_ROOT/target/release/libclevis_common_storage.so"     "$PLUGIN_DIR/demo/pending-demo/libpending_demo.so"
fi

if [ "$INCLUDE_GATEWAY" = 1 ]; then
  gateway_status="including /common/clevis-gateway"
else
  gateway_status="WITHOUT /common/clevis-gateway (missing-dependency scenario)"
fi
echo "staged preview plugins into $PLUGIN_DIR (including /common/registry; $gateway_status)"
