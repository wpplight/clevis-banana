#!/usr/bin/env bash
# Real-host acceptance for Banana's settings-page surface.
#
# Requires a Clevis checkout built in release mode with the gear/settings shell
# (CLEVIS_ROOT, default /home/wpp/nexus/clevis) and an X11 DISPLAY. The
# renderer's screenshot service reads the window through X11, so Wayland is
# disabled for the run.
#
#   CLEVIS_ROOT=/path/to/clevis ./scripts/e2e-settings.sh
#
# Artifacts land in ${OUT_DIR:-artifacts/settings-page}:
#   home-before-gear.png        blank home canvas, Banana not mounted
#   banana-settings.png         gear management page with Banana in center slot
#   host.log, snapshots/*.json  host log and raw control-plane responses
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

CLEVIS_ROOT="${CLEVIS_ROOT:-/home/wpp/nexus/clevis}"
OUT_DIR="${OUT_DIR:-$ROOT/artifacts/settings-page}"
RUN_DIR="${RUN_DIR:-$ROOT/.clevis-settings-e2e}"
SETTLE="${SETTLE:-1.5}"

CLEVIS="$CLEVIS_ROOT/target/release/clevis"
HOST="$CLEVIS_ROOT/target/release/clevis-host"

if [ ! -x "$CLEVIS" ] || [ ! -x "$HOST" ]; then
  echo "missing Clevis binaries under $CLEVIS_ROOT/target/release" >&2
  exit 1
fi
if [ -z "${DISPLAY:-}" ]; then
  echo "DISPLAY is not set; the r-gpui screenshot service needs X11" >&2
  exit 1
fi

unset WAYLAND_DISPLAY
rm -rf "$RUN_DIR" "$OUT_DIR"
mkdir -p "$OUT_DIR/snapshots" "$RUN_DIR/plugins/ui/ui-bridge" \
         "$RUN_DIR/plugins/ui/render/r-gpui" "$RUN_DIR/plugins/sys/nexusdb" \
         "$RUN_DIR/plugins/agent"

cp "$CLEVIS_ROOT/plugins/ui/ui-bridge/plugin.clevis" "$RUN_DIR/plugins/ui/ui-bridge/"
ln -sf "$CLEVIS_ROOT/target/release/libclevis_ui_bridge.so" "$RUN_DIR/plugins/ui/ui-bridge/"
cp "$CLEVIS_ROOT/plugins/ui/render/r-gpui/plugin.clevis" "$RUN_DIR/plugins/ui/render/r-gpui/"
ln -sf "$CLEVIS_ROOT/target/release/libclevis_ui_renderer.so" "$RUN_DIR/plugins/ui/render/r-gpui/"
cp "$CLEVIS_ROOT/plugins/sys/nexusdb/plugin.clevis" "$RUN_DIR/plugins/sys/nexusdb/"
ln -sf "$CLEVIS_ROOT/target/release/libclevis_system_nexusdb.so" "$RUN_DIR/plugins/sys/nexusdb/"

for name in context model ui tools runtime banana; do
  mkdir -p "$RUN_DIR/plugins/agent/$name"
  cp "plugins/agent/$name/plugin.clevis" "$RUN_DIR/plugins/agent/$name/"
done
ln -sf "$ROOT/target/release/libclevis_agent_context.so" "$RUN_DIR/plugins/agent/context/"
ln -sf "$ROOT/target/release/libclevis_agent_model.so" "$RUN_DIR/plugins/agent/model/"
ln -sf "$ROOT/target/release/libclevis_agent_ui.so" "$RUN_DIR/plugins/agent/ui/"
ln -sf "$ROOT/target/release/libclevis_agent_tools.so" "$RUN_DIR/plugins/agent/tools/"
ln -sf "$ROOT/target/release/libclevis_agent_runtime.so" "$RUN_DIR/plugins/agent/runtime/"
ln -sf "$ROOT/target/release/libclevis_agent_banana.so" "$RUN_DIR/plugins/agent/banana/"

SOCK="$RUN_DIR/control.sock"
cat > "$RUN_DIR/clevis.conf" <<EOF
plugin_dir $RUN_DIR/plugins
data_dir $RUN_DIR/data
control_socket $SOCK
db_shards 1
EOF

cleanup() {
  if [ -n "${HOST_PID:-}" ]; then
    kill "$HOST_PID" 2>/dev/null || true
    wait "$HOST_PID" 2>/dev/null || true
  fi
  rm -rf "$RUN_DIR"
}
trap cleanup EXIT

"$HOST" serve --config "$RUN_DIR/clevis.conf" > "$OUT_DIR/host.log" 2>&1 &
HOST_PID=$!
for _ in $(seq 1 100); do
  [ -S "$SOCK" ] && break
  sleep 0.1
done
if [ ! -S "$SOCK" ]; then
  echo "host did not open $SOCK" >&2
  tail -60 "$OUT_DIR/host.log" >&2
  exit 1
fi

"$CLEVIS" grant ui-bridge /ui --socket "$SOCK" >/dev/null
"$CLEVIS" grant cli /agent --socket "$SOCK" >/dev/null
"$CLEVIS" grant cli /ui --socket "$SOCK" >/dev/null
for pair in "agent-tools:/agent/ui" "agent-ui:/ui/render/r-gpui" \
            "agent-runtime:/agent/context" "agent-runtime:/agent/model" \
            "agent-runtime:/agent/tools" "agent-runtime:/ui/agent-banana" \
            "agent-banana:/ui/bridge"; do
  plugin="${pair%%:*}"
  target="${pair#*:}"
  "$CLEVIS" grant "$plugin" "$target" --socket "$SOCK" >/dev/null
  echo "granted $plugin -> $target"
done

for name in context model ui tools runtime banana; do
  "$CLEVIS" plugin reload "agent-$name" --socket "$SOCK" >/dev/null
  echo "reloaded agent-$name"
done

wait_ready() {
  for _ in $(seq 1 150); do
    if "$CLEVIS" call /ui/render/r-gpui info --socket "$SOCK" 2>/dev/null | grep -q 'ui_running...true'; then
      return 0
    fi
    sleep 0.1
  done
  echo "renderer window never became ready" >&2
  tail -80 "$OUT_DIR/host.log" >&2
  return 1
}
wait_ready
"$CLEVIS" call /ui/render/r-gpui activate --socket "$SOCK" --payload '{}' >/dev/null 2>&1 || true
sleep "$SETTLE"

"$CLEVIS" call /ui/render/r-gpui info --socket "$SOCK" > "$OUT_DIR/snapshots/renderer-info.json"
"$CLEVIS" call /ui/agent-banana status --socket "$SOCK" > "$OUT_DIR/snapshots/banana-idle-status.json"
"$CLEVIS" call /ui/render/r-gpui elements --socket "$SOCK" > "$OUT_DIR/snapshots/elements-home.json"
if grep -q 'remote:agent-banana/banana.panel' "$OUT_DIR/snapshots/elements-home.json"; then
  echo "Banana surface should not be mounted on the home canvas" >&2
  exit 1
fi
"$CLEVIS" call /ui/render/r-gpui screenshot --socket "$SOCK" \
  --payload "{\"out\":\"$OUT_DIR/home-before-gear.png\"}" > "$OUT_DIR/snapshots/screenshot-home.json"
echo "captured home canvas"

"$CLEVIS" call /ui/render/r-gpui click --socket "$SOCK" \
  --payload '{"id":"shell.settings.orb"}' > "$OUT_DIR/snapshots/click-gear.json"
sleep 0.8
"$CLEVIS" call /ui/render/r-gpui elements --socket "$SOCK" > "$OUT_DIR/snapshots/elements-settings.json"
if ! grep -q 'remote:agent-banana/banana.panel:banana.demo_fly' "$OUT_DIR/snapshots/elements-settings.json"; then
  echo "Banana surface is missing from the settings page elements" >&2
  cat "$OUT_DIR/snapshots/elements-settings.json" >&2
  exit 1
fi
"$CLEVIS" call /ui/render/r-gpui screenshot --socket "$SOCK" \
  --payload "{\"out\":\"$OUT_DIR/banana-settings.png\"}" > "$OUT_DIR/snapshots/screenshot-settings.json"
echo "captured settings page with Banana"

"$CLEVIS" call /ui/render/r-gpui click --socket "$SOCK" \
  --payload '{"id":"shell.settings.orb"}' > "$OUT_DIR/snapshots/click-gear-close.json"
sleep 0.5
"$CLEVIS" call /ui/render/r-gpui elements --socket "$SOCK" > "$OUT_DIR/snapshots/elements-home-after-close.json"
if grep -q 'remote:agent-banana/banana.panel' "$OUT_DIR/snapshots/elements-home-after-close.json"; then
  echo "Banana surface should be hidden again after closing the gear page" >&2
  exit 1
fi
echo "gear toggle hides Banana on the home canvas"

echo "acceptance artifacts in $OUT_DIR"
ls -1 "$OUT_DIR" "$OUT_DIR/snapshots"
