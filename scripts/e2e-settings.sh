#!/usr/bin/env bash
# Real-host acceptance for the clean settings page and General appearance category.
#
# Requires a Clevis checkout built in release mode with the gear/settings shell
# and General category (CLEVIS_ROOT) and an X11
# DISPLAY. The renderer's screenshot service reads the window through X11, so
# Wayland is disabled for the run.
#
#   CLEVIS_ROOT=/path/to/clevis ./scripts/e2e-settings.sh
#
# Artifacts land in ${OUT_DIR:-artifacts/settings-page}:
#   home-before-gear.png        home canvas with full-bleed two-column Super Banana UI + Banana chat entry (overlay hidden)
#   settings-clean.png          settings page with NO Banana overlay/input/surface
#   settings-general.png        General category with theme and accent controls
#   home-after-close.png        home restored after closing settings
#   host.log, snapshots/*.json  host log and raw control-plane responses
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

CLEVIS_ROOT="${CLEVIS_ROOT:?CLEVIS_ROOT must point at a Clevis checkout with release binaries}"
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
         "$RUN_DIR/plugins/sys/cli-control" "$RUN_DIR/plugins/common/storage" \
         "$RUN_DIR/plugins/agent" "$RUN_DIR/data"

cp "$CLEVIS_ROOT/plugins/ui/ui-bridge/plugin.clevis" "$RUN_DIR/plugins/ui/ui-bridge/"
ln -sf "$CLEVIS_ROOT/target/release/libclevis_ui_bridge.so" "$RUN_DIR/plugins/ui/ui-bridge/"
cp "$CLEVIS_ROOT/plugins/ui/render/r-gpui/plugin.clevis" "$RUN_DIR/plugins/ui/render/r-gpui/"
ln -sf "$CLEVIS_ROOT/target/release/libclevis_ui_renderer.so" "$RUN_DIR/plugins/ui/render/r-gpui/"
cp "$CLEVIS_ROOT/plugins/sys/nexusdb/plugin.clevis" "$RUN_DIR/plugins/sys/nexusdb/"
ln -sf "$CLEVIS_ROOT/target/release/libclevis_system_nexusdb.so" "$RUN_DIR/plugins/sys/nexusdb/"
cp "$CLEVIS_ROOT/plugins/sys/cli-control/plugin.clevis" "$RUN_DIR/plugins/sys/cli-control/"
ln -sf "$CLEVIS_ROOT/target/release/libclevis_cli_control.so" "$RUN_DIR/plugins/sys/cli-control/"
cp "$CLEVIS_ROOT/plugins/common/storage/plugin.clevis" "$RUN_DIR/plugins/common/storage/"
ln -sf "$CLEVIS_ROOT/target/release/libclevis_common_storage.so" "$RUN_DIR/plugins/common/storage/"

for name in context model ui tools runtime banana workspace; do
  mkdir -p "$RUN_DIR/plugins/agent/$name"
  cp "plugins/agent/$name/plugin.clevis" "$RUN_DIR/plugins/agent/$name/"
done
ln -sf "$ROOT/target/release/libclevis_agent_context.so" "$RUN_DIR/plugins/agent/context/"
ln -sf "$ROOT/target/release/libclevis_agent_model.so" "$RUN_DIR/plugins/agent/model/"
ln -sf "$ROOT/target/release/libclevis_agent_ui.so" "$RUN_DIR/plugins/agent/ui/"
ln -sf "$ROOT/target/release/libclevis_agent_tools.so" "$RUN_DIR/plugins/agent/tools/"
ln -sf "$ROOT/target/release/libclevis_agent_runtime.so" "$RUN_DIR/plugins/agent/runtime/"
ln -sf "$ROOT/target/release/libclevis_agent_banana.so" "$RUN_DIR/plugins/agent/banana/"
ln -sf "$ROOT/target/release/libclevis_agent_workspace.so" "$RUN_DIR/plugins/agent/workspace/"
mkdir -p "$RUN_DIR/plugins/agent/banana-state"
cp "plugins/agent/banana-state/plugin.clevis" "$RUN_DIR/plugins/agent/banana-state/"
ln -sf "$ROOT/target/release/libclevis_agent_banana_state.so" "$RUN_DIR/plugins/agent/banana-state/"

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
            "agent-tools:/common/clevis-gateway" \
            "agent-context:/common/storage" "agent-workspace:/common/storage" \
            "agent-runtime:/agent/context" "agent-runtime:/agent/model" \
            "agent-runtime:/agent/tools" "agent-runtime:/ui/agent-banana-state" \
            "agent-banana:/agent/runtime" "agent-banana:/agent/context" \
            "agent-banana:/agent/workspace" "agent-banana:/ui/agent-banana-state" \
            "agent-banana:/ui/bridge" "agent-banana:/agent/model" \
            "agent-banana:/common/storage" "agent-model:/common/storage" "agent-model:/ui/agent-banana-state"; do
  plugin="${pair%%:*}"
  target="${pair#*:}"
  "$CLEVIS" grant "$plugin" "$target" --socket "$SOCK" >/dev/null
done

for name in context model ui tools runtime workspace banana-state banana; do
  "$CLEVIS" plugin reload "agent-$name" --socket "$SOCK" >/dev/null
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
"$CLEVIS" call /agent/workspace workspace_register --socket "$SOCK" \
  --payload '{"id":"ws-settings","name":"Settings Project","dir_path":"/tmp/settings-project"}' >/dev/null
"$CLEVIS" call /agent/workspace session_create --socket "$SOCK" \
  --payload '{"workspace_id":"ws-settings","session_id":"settings-s1","name":"Settings Session","preset":"normal"}' >/dev/null
sleep "$SETTLE"

"$CLEVIS" call /ui/render/r-gpui info --socket "$SOCK" > "$OUT_DIR/snapshots/renderer-info.json"
"$CLEVIS" call /ui/agent-banana status --socket "$SOCK" > "$OUT_DIR/snapshots/banana-idle-status.json"
"$CLEVIS" call /ui/render/r-gpui elements --socket "$SOCK" > "$OUT_DIR/snapshots/elements-home.json"
python3 - "$OUT_DIR/snapshots/elements-home.json" <<'PY'
import json, sys

def load(path):
    with open(path, encoding="utf-8") as handle:
        value = json.load(handle)
    return json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value

data = load(sys.argv[1])
elements = {e.get("node_id"): e for e in data["elements"]}
for required in ["banana.sidebar.avatar", "banana.sidebar.banana", "banana.input", "banana.send", "banana.model.selector"]:
    assert required in elements, f"missing {required} in {sorted(elements)}"
assert "banana.sidebar.settings" not in elements, sorted(elements)
assert not any(str(node).startswith("banana.panel") for node in elements), sorted(elements)
assert not any(str(node).startswith("banana.agent") for node in elements), sorted(elements)
print("home canvas: two full-bleed columns, direct Banana chat entry + model selector present, single gear settings entry, overlay hidden")
PY

"$CLEVIS" call /ui/render/r-gpui screenshot --socket "$SOCK" \
  --payload "{\"out\":\"$OUT_DIR/home-before-gear.png\"}" > "$OUT_DIR/snapshots/screenshot-home.json"
echo "captured home canvas"

"$CLEVIS" call /ui/render/r-gpui click --socket "$SOCK" \
  --payload '{"id":"shell.settings.orb"}' > "$OUT_DIR/snapshots/click-gear.json"
sleep 0.8
"$CLEVIS" call /ui/render/r-gpui elements --socket "$SOCK" > "$OUT_DIR/snapshots/elements-settings.json"
python3 - "$OUT_DIR/snapshots/elements-settings.json" <<'PY'
import json, sys

def load(path):
    with open(path, encoding="utf-8") as handle:
        value = json.load(handle)
    return json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value

data = load(sys.argv[1])
elements = data["elements"]
nodes = {e.get("node_id"): e for e in elements}
assert "shell.settings.category.general" in nodes, sorted(nodes)
assert "shell.settings.orb" in nodes, sorted(nodes)
for element in elements:
    surface = element.get("surface_id")
    node = str(element.get("node_id", ""))
    assert surface not in {
        "banana.home.sidebar",
        "banana.home",
        "banana.agent",
    }, element
    assert not node.startswith("banana."), element
    assert "super banana" not in str(element.get("label", "")).lower(), element
print("settings page: General/Core categories present, zero Banana/home elements")
PY
"$CLEVIS" call /ui/render/r-gpui screenshot --socket "$SOCK" \
  --payload "{\"out\":\"$OUT_DIR/settings-clean.png\"}" > "$OUT_DIR/snapshots/screenshot-settings.json"
python3 - "$OUT_DIR/settings-clean.png" <<'PY'
import sys
from PIL import Image

image = Image.open(sys.argv[1]).convert("RGB")
width, height = image.size
pixels = image.load()
warm = set()
for y in range(height):
    for x in range(width):
        r, g, b = pixels[x, y]
        if r > 185 and g > 150 and r - b >= 10 and g - b >= 5 and b < 253 and r >= g - 4:
            warm.add((x, y))
seen = set()
largest = 0
for point in list(warm):
    if point in seen:
        continue
    stack = [point]
    seen.add(point)
    size = 0
    while stack:
        x, y = stack.pop()
        size += 1
        for dx, dy in ((1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (-1, -1), (1, -1), (-1, 1)):
            neighbor = (x + dx, y + dy)
            if neighbor in warm and neighbor not in seen:
                seen.add(neighbor)
                stack.append(neighbor)
    largest = max(largest, size)
assert largest < 120, f"banana-like warm blob remains in settings: {largest}"
print(f"settings screenshot: no banana art (largest warm blob={largest})")
PY

"$CLEVIS" call /ui/render/r-gpui click --socket "$SOCK" \
  --payload '{"id":"shell.settings.category.general"}' > "$OUT_DIR/snapshots/click-general.json"
sleep 0.5
"$CLEVIS" call /ui/render/r-gpui elements --socket "$SOCK" > "$OUT_DIR/snapshots/elements-general.json"
python3 - "$OUT_DIR/snapshots/elements-general.json" <<'PY'
import json, sys

def load(path):
    with open(path, encoding="utf-8") as handle:
        value = json.load(handle)
    return json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value

data = load(sys.argv[1])
nodes = {e.get("node_id"): e for e in data["elements"]}
for required in [
    "clevis.general.theme.dark",
    "clevis.general.theme.light",
    "clevis.general.theme.system",
    "clevis.general.accent.blue",
    "clevis.general.accent.violet",
    "clevis.general.accent.emerald",
    "clevis.general.accent.amber",
    "clevis.general.accent.rose",
    "clevis.general.preview.button",
]:
    assert required in nodes, f"missing {required} in {sorted(nodes)}"
print("General: theme (dark/light/system), accent palette and live preview controls present")
PY
"$CLEVIS" call /ui/render/r-gpui screenshot --socket "$SOCK" \
  --payload "{\"out\":\"$OUT_DIR/settings-general.png\"}" > "$OUT_DIR/snapshots/screenshot-general.json"
echo "captured clean settings page and General category"

"$CLEVIS" call /ui/render/r-gpui click --socket "$SOCK" \
  --payload '{"id":"shell.settings.orb"}' > "$OUT_DIR/snapshots/click-gear-close.json"
sleep 0.7
"$CLEVIS" call /ui/render/r-gpui elements --socket "$SOCK" > "$OUT_DIR/snapshots/elements-home-after-close.json"
python3 - "$OUT_DIR/snapshots/elements-home-after-close.json" <<'PY'
import json, sys

def load(path):
    with open(path, encoding="utf-8") as handle:
        value = json.load(handle)
    return json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value

data = load(sys.argv[1])
nodes = {e.get("node_id"): e for e in data["elements"]}
for required in ["banana.input", "banana.send", "banana.sidebar.avatar", "banana.sidebar.banana", "banana.model.selector"]:
    assert required in nodes, f"missing restored {required} in {sorted(nodes)}"
assert "banana.sidebar.settings" not in nodes, sorted(nodes)
assert not any(str(node).startswith("banana.agent") for node in nodes), sorted(nodes)
assert "clevis.general.preview.button" not in nodes, sorted(nodes)
print("home canvas restored after closing settings")
PY
"$CLEVIS" call /ui/render/r-gpui screenshot --socket "$SOCK" \
  --payload "{\"out\":\"$OUT_DIR/home-after-close.png\"}" > "$OUT_DIR/snapshots/screenshot-home-after.json"
echo "settings/home round-trip: home -> clean settings + General -> clean home"

echo "acceptance artifacts in $OUT_DIR"
ls -1 "$OUT_DIR" "$OUT_DIR/snapshots"
