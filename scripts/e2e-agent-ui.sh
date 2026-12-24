#!/usr/bin/env bash
# Real-host acceptance for /agent/ui with the real r-gpui adapter.
#
# Requires a Clevis checkout built in release mode with /ui/bridge and
# /ui/render/r-gpui (CLEVIS_ROOT) and an X11
# DISPLAY. Run cargo build --release --workspace first.
#
#   CLEVIS_ROOT=/path/to/clevis ./scripts/e2e-agent-ui.sh
#
# Artifacts land in ${OUT_DIR:-artifacts/agent-ui}:
#   snapshots/snapshot.json               /agent/ui snapshot (real r-gpui elements)
#   snapshots/click-missing.txt           typed ELEMENT_NOT_FOUND error
#   snapshots/type-text-non-editable.txt  typed ELEMENT_NOT_EDITABLE (r-gpui type_text on a button)
#   snapshots/type-text.txt               real r-gpui type_text into banana.input
#   snapshots/elements-after-type.json    raw r-gpui elements with banana.input value
#   snapshots/tools-list.json             /agent/tools normal-scope list (UI tools only)
#   snapshots/tools-list-banana.json      /agent/tools banana-scope list (UI + clevis.* tools)
#   snapshots/tools-click-demo-fly.json   /agent/tools click through /agent/ui
#   snapshots/tools-type-confirm.txt      typed CONFIRMATION_REQUIRED (unconfirmed)
#   snapshots/tools-type.json             /agent/tools type through /agent/ui -> r-gpui
#   snapshots/tools-type-non-editable.txt typed ELEMENT_NOT_EDITABLE passthrough
#   snapshots/tools-screenshot.json       /agent/tools execute screenshot metadata
#   snapshots/tools-audit.json            /agent/tools audit events
#   snapshots/banana-after-flight.json    Banana state after click
#   snapshots/screenshot.json             /agent/ui screenshot metadata + bytes
#   r-gpui-agent-ui-screenshot.png        screenshot decoded from /agent/ui
#   host.log
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

CLEVIS_ROOT="${CLEVIS_ROOT:?CLEVIS_ROOT must point at a Clevis checkout with release binaries}"
OUT_DIR="${OUT_DIR:-$ROOT/artifacts/agent-ui}"
RUN_DIR="${RUN_DIR:-$ROOT/.clevis-agent-ui-e2e}"
SETTLE="${SETTLE:-1.0}"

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
if ! command -v python3 >/dev/null 2>&1; then
  echo "python3 is required to decode the screenshot response" >&2
  exit 1
fi

unset WAYLAND_DISPLAY
rm -rf "$RUN_DIR" "$OUT_DIR"
mkdir -p "$OUT_DIR/snapshots" "$RUN_DIR/plugins/ui/ui-bridge" \
         "$RUN_DIR/plugins/ui/render/r-gpui" "$RUN_DIR/plugins/sys/nexusdb" \
         "$RUN_DIR/plugins/common/storage" "$RUN_DIR/plugins/agent"

cp "$CLEVIS_ROOT/plugins/ui/ui-bridge/plugin.clevis" "$RUN_DIR/plugins/ui/ui-bridge/"
ln -sf "$CLEVIS_ROOT/target/release/libclevis_ui_bridge.so" "$RUN_DIR/plugins/ui/ui-bridge/"
cp "$CLEVIS_ROOT/plugins/ui/render/r-gpui/plugin.clevis" "$RUN_DIR/plugins/ui/render/r-gpui/"
ln -sf "$CLEVIS_ROOT/target/release/libclevis_ui_renderer.so" "$RUN_DIR/plugins/ui/render/r-gpui/"
cp "$CLEVIS_ROOT/plugins/sys/nexusdb/plugin.clevis" "$RUN_DIR/plugins/sys/nexusdb/"
ln -sf "$CLEVIS_ROOT/target/release/libclevis_system_nexusdb.so" "$RUN_DIR/plugins/sys/nexusdb/"
cp "$CLEVIS_ROOT/plugins/common/storage/plugin.clevis" "$RUN_DIR/plugins/common/storage/"
ln -sf "$CLEVIS_ROOT/target/release/libclevis_common_storage.so" "$RUN_DIR/plugins/common/storage/"

for name in context model ui tools runtime banana workspace; do
  mkdir -p "$RUN_DIR/plugins/agent/$name"
  cp "plugins/agent/$name/plugin.clevis" "$RUN_DIR/plugins/agent/$name/"
done
mkdir -p "$RUN_DIR/plugins/agent/banana-state"
cp "plugins/agent/banana-state/plugin.clevis" "$RUN_DIR/plugins/agent/banana-state/"
ln -sf "$ROOT/target/release/libclevis_agent_context.so" "$RUN_DIR/plugins/agent/context/"
ln -sf "$ROOT/target/release/libclevis_agent_model.so" "$RUN_DIR/plugins/agent/model/"
ln -sf "$ROOT/target/release/libclevis_agent_ui.so" "$RUN_DIR/plugins/agent/ui/"
ln -sf "$ROOT/target/release/libclevis_agent_tools.so" "$RUN_DIR/plugins/agent/tools/"
ln -sf "$ROOT/target/release/libclevis_agent_runtime.so" "$RUN_DIR/plugins/agent/runtime/"
ln -sf "$ROOT/target/release/libclevis_agent_banana.so" "$RUN_DIR/plugins/agent/banana/"
ln -sf "$ROOT/target/release/libclevis_agent_workspace.so" "$RUN_DIR/plugins/agent/workspace/"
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
sleep "$SETTLE"

# Home surfaces are mounted by default; keep the settings page closed so the
# full-bleed two-column home UI (sidebar/chat; the banana.agent overlay is
# hidden this round) is visible. Register a normal project session so the
# center composer (banana.input) exists.
"$CLEVIS" call /agent/workspace workspace_register --socket "$SOCK" \
  --payload '{"id":"ws-ui","name":"UI Project","dir_path":"/tmp/ui-project"}' >/dev/null
"$CLEVIS" call /agent/workspace session_create --socket "$SOCK" \
  --payload '{"workspace_id":"ws-ui","session_id":"ui-s1","name":"UI Session","preset":"normal"}' >/dev/null
for _ in $(seq 1 150); do
  if "$CLEVIS" call /ui/render/r-gpui elements --socket "$SOCK" --payload '{}' 2>/dev/null | python3 -c '
import json, sys
outer = json.load(sys.stdin)
payload = outer.get("payload", outer)
data = json.loads(payload) if isinstance(payload, str) else payload
nodes = {element.get("node_id") for element in data.get("elements", [])}
sys.exit(0 if "banana.input" in nodes else 1)
' 2>/dev/null; then
    break
  fi
  sleep 0.1
done
sleep 0.8

"$CLEVIS" call /agent/ui snapshot --socket "$SOCK" --payload '{}' \
  > "$OUT_DIR/snapshots/snapshot.json"
python3 - "$OUT_DIR/snapshots/snapshot.json" <<'PY'
import json, sys
def load_payload(path):
    with open(path, encoding="utf-8") as handle:
        value = json.load(handle)
    if isinstance(value, dict) and "payload" in value:
        payload = value["payload"]
        return json.loads(payload) if isinstance(payload, str) else payload
    return value
data = load_payload(sys.argv[1])
elements = {element["id"]: element for element in data["elements"]}
assert "banana.sidebar.avatar" in elements, f"missing banana.sidebar.avatar in {sorted(elements)}"
assert not any(str(key).startswith("banana.agent") for key in elements), f"banana overlay must be hidden: {sorted(elements)}"
assert elements["banana.sidebar.avatar"]["disabled"] is False
assert elements["banana.sidebar.avatar"].get("bounds") is None
assert "banana.input" in elements, f"missing banana.input in {sorted(elements)}"
assert elements["banana.input"]["kind"] == "text_input", elements["banana.input"]
assert "banana.send" in elements, f"missing banana.send in {sorted(elements)}"
assert "banana.model.selector" in elements, f"missing banana.model.selector in {sorted(elements)}"
assert "banana.sidebar.settings" not in elements, f"sidebar settings row must be removed: {sorted(elements)}"
print(f"snapshot: {len(elements)} elements; banana.sidebar.avatar (Banana chat entry), banana.input, banana.model.selector and banana.send present; single gear settings entry; banana overlay hidden")
PY

if "$CLEVIS" call /agent/ui click --socket "$SOCK" \
  --payload '{"target":"banana.missing"}' > "$OUT_DIR/snapshots/click-missing.txt" 2>&1; then
  echo "missing target unexpectedly succeeded" >&2
  exit 1
fi
if ! grep -q 'ELEMENT_NOT_FOUND' "$OUT_DIR/snapshots/click-missing.txt"; then
  echo "missing target did not report ELEMENT_NOT_FOUND" >&2
  cat "$OUT_DIR/snapshots/click-missing.txt" >&2
  exit 1
fi
echo "missing target: ELEMENT_NOT_FOUND"

if "$CLEVIS" call /agent/ui type_text --socket "$SOCK" \
  --payload '{"target":"banana.missing","text":"hello"}' > "$OUT_DIR/snapshots/type-text-missing.txt" 2>&1; then
  echo "type_text into a missing target unexpectedly succeeded" >&2
  exit 1
fi
if ! grep -q 'ELEMENT_NOT_FOUND' "$OUT_DIR/snapshots/type-text-missing.txt"; then
  echo "type_text into a missing target did not report ELEMENT_NOT_FOUND" >&2
  cat "$OUT_DIR/snapshots/type-text-missing.txt" >&2
  exit 1
fi
if "$CLEVIS" call /agent/ui type_text --socket "$SOCK" \
  --payload '{"target":"banana.sidebar.avatar","text":"hello"}' > "$OUT_DIR/snapshots/type-text-non-editable.txt" 2>&1; then
  echo "type_text into a button unexpectedly succeeded" >&2
  exit 1
fi
if ! grep -q 'ELEMENT_NOT_EDITABLE' "$OUT_DIR/snapshots/type-text-non-editable.txt"; then
  echo "type_text into a button did not report ELEMENT_NOT_EDITABLE" >&2
  cat "$OUT_DIR/snapshots/type-text-non-editable.txt" >&2
  exit 1
fi
echo "type_text: missing -> ELEMENT_NOT_FOUND; button -> ELEMENT_NOT_EDITABLE"

"$CLEVIS" call /agent/ui type_text --socket "$SOCK" \
  --payload '{"target":"banana.input","text":"hello via ui"}' \
  > "$OUT_DIR/snapshots/type-text.json"
python3 - "$OUT_DIR/snapshots/type-text.json" <<'PY'
import json, sys
with open(sys.argv[1], encoding="utf-8") as handle:
    value = json.load(handle)
data = json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value
assert data.get("ok") is True, data
print("type_text: /agent/ui -> r-gpui banana.input ok")
PY
"$CLEVIS" call /ui/render/r-gpui elements --socket "$SOCK" --payload '{}' \
  > "$OUT_DIR/snapshots/elements-after-type.json"
python3 - "$OUT_DIR/snapshots/elements-after-type.json" <<'PY'
import json, sys
def load_payload(path):
    with open(path, encoding="utf-8") as handle:
        value = json.load(handle)
    return json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value
data = load_payload(sys.argv[1])
element = next((e for e in data.get("elements", []) if e.get("node_id") == "banana.input"), None)
assert element is not None, data
assert element.get("kind") == "text_input", element
assert element.get("value") == "hello via ui", element
print("r-gpui elements: banana.input value updated to 'hello via ui'")
PY

"$CLEVIS" call /agent/tools list --socket "$SOCK" --payload '{}' \
  > "$OUT_DIR/snapshots/tools-list.json"
"$CLEVIS" call /agent/tools list --socket "$SOCK" \
  --payload '{"session_id":"banana","preset":"banana"}' \
  > "$OUT_DIR/snapshots/tools-list-banana.json"
python3 - "$OUT_DIR/snapshots/tools-list.json" "$OUT_DIR/snapshots/tools-list-banana.json" <<'PY'
import json, sys
def load_payload(path):
    with open(path, encoding="utf-8") as handle:
        value = json.load(handle)
    return json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value
normal = load_payload(sys.argv[1])
banana = load_payload(sys.argv[2])
element_ids = {element["id"] for element in normal["elements"]}
normal_tools = {tool["name"] for tool in normal["tools"]}
banana_tools = {tool["name"] for tool in banana["tools"]}
ui_tools = {"list", "click", "type", "scroll", "drag", "screenshot"}
assert "banana.sidebar.avatar" in element_ids, sorted(element_ids)
assert normal_tools == ui_tools, sorted(normal_tools)
assert not any(name.startswith("clevis.") for name in normal_tools), sorted(normal_tools)
assert banana_tools == ui_tools | {"clevis.discover", "clevis.describe", "clevis.invoke"}, sorted(banana_tools)
for tool in normal["tools"]:
    assert tool["input_schema"].get("type") == "object", tool
print(f"tools list: normal={len(normal_tools)} UI tools, banana={len(banana_tools)} tools; {len(element_ids)} elements")
PY

"$CLEVIS" call /agent/tools execute --socket "$SOCK" \
  --payload '{"name":"click","arguments":{"target":"banana.sidebar.avatar"},"confirmed":false}' \
  > "$OUT_DIR/snapshots/tools-click-demo-fly.json"
python3 - "$OUT_DIR/snapshots/tools-click-demo-fly.json" <<'PY'
import json, sys
with open(sys.argv[1], encoding="utf-8") as handle:
    value = json.load(handle)
data = json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value
assert data.get("ok") is True, data
assert data.get("output", {}).get("clicked") is True, data
print("tools execute: click banana.sidebar.avatar ok")
PY

if "$CLEVIS" call /agent/tools execute --socket "$SOCK" \
  --payload '{"name":"type","arguments":{"target":"banana.input","text":"hello from tools"},"confirmed":false}' \
  > "$OUT_DIR/snapshots/tools-type-confirm.txt" 2>&1; then
  echo "unconfirmed type unexpectedly succeeded" >&2
  exit 1
fi
if ! grep -q 'CONFIRMATION_REQUIRED' "$OUT_DIR/snapshots/tools-type-confirm.txt"; then
  echo "unconfirmed type did not return CONFIRMATION_REQUIRED" >&2
  cat "$OUT_DIR/snapshots/tools-type-confirm.txt" >&2
  exit 1
fi
echo "tools execute type without confirmation: CONFIRMATION_REQUIRED"

"$CLEVIS" call /agent/tools execute --socket "$SOCK" \
  --payload '{"name":"type","arguments":{"target":"banana.input","text":"hello from tools"},"confirmed":true}' \
  > "$OUT_DIR/snapshots/tools-type.json"
python3 - "$OUT_DIR/snapshots/tools-type.json" <<'PY'
import json, sys
with open(sys.argv[1], encoding="utf-8") as handle:
    value = json.load(handle)
data = json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value
assert data.get("ok") is True, data
output = data.get("output", {})
assert output.get("target") == "banana.input", output
assert output.get("text_len") == len("hello from tools"), output
print(f"tools execute type confirmed: {output}")
PY

if "$CLEVIS" call /agent/tools execute --socket "$SOCK" \
  --payload '{"name":"type","arguments":{"target":"banana.sidebar.avatar","text":"hello"},"confirmed":true}' \
  > "$OUT_DIR/snapshots/tools-type-non-editable.txt" 2>&1; then
  echo "type into a button unexpectedly succeeded" >&2
  exit 1
fi
if ! grep -q 'ELEMENT_NOT_EDITABLE' "$OUT_DIR/snapshots/tools-type-non-editable.txt"; then
  echo "confirmed type into a button did not pass through ELEMENT_NOT_EDITABLE" >&2
  cat "$OUT_DIR/snapshots/tools-type-non-editable.txt" >&2
  exit 1
fi
echo "tools execute type confirmed success and non-editable passthrough"

for spec in \
  'scroll|{"name":"scroll","arguments":{"target":"banana.sidebar.avatar","delta":{"x":0,"y":120,"width":0,"height":0}},"confirmed":false}' \
  'drag|{"name":"drag","arguments":{"target":"banana.sidebar.avatar","to":{"x":10,"y":20,"width":0,"height":0}},"confirmed":false}'; do
  tool="${spec%%|*}"
  payload="${spec#*|}"
  if "$CLEVIS" call /agent/tools execute --socket "$SOCK" --payload "$payload" \
    > "$OUT_DIR/snapshots/tools-$tool-unsupported.txt" 2>&1; then
    echo "$tool unexpectedly succeeded without an r-gpui RPC" >&2
    exit 1
  fi
  if ! grep -q 'UNSUPPORTED' "$OUT_DIR/snapshots/tools-$tool-unsupported.txt"; then
    echo "$tool did not pass through UNSUPPORTED" >&2
    cat "$OUT_DIR/snapshots/tools-$tool-unsupported.txt" >&2
    exit 1
  fi
done
echo "tools execute scroll/drag: UNSUPPORTED passthrough"

"$CLEVIS" call /agent/tools execute --socket "$SOCK" \
  --payload '{"name":"screenshot","arguments":{},"confirmed":false}' \
  > "$OUT_DIR/snapshots/tools-screenshot.json"
python3 - "$OUT_DIR/snapshots/tools-screenshot.json" <<'PY'
import json, sys
with open(sys.argv[1], encoding="utf-8") as handle:
    value = json.load(handle)
data = json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value
output = data.get("output", {})
assert data.get("ok") is True, data
assert output.get("format") == "png", output
assert output.get("width", 0) > 0 and output.get("height", 0) > 0, output
assert output.get("bytes_len", 0) > 0, output
print(f"tools execute screenshot: {output['width']}x{output['height']} ({output['bytes_len']} bytes)")
PY

if "$CLEVIS" call /agent/tools execute --socket "$SOCK" \
  --payload '{"name":"clevis.discover","arguments":{},"confirmed":false}' \
  > "$OUT_DIR/snapshots/tools-discover-normal.txt" 2>&1; then
  echo "normal scope unexpectedly exposed clevis.discover" >&2
  exit 1
fi
if ! grep -q 'TOOL_NOT_ALLOWED' "$OUT_DIR/snapshots/tools-discover-normal.txt"; then
  echo "normal scope clevis.discover did not return TOOL_NOT_ALLOWED" >&2
  cat "$OUT_DIR/snapshots/tools-discover-normal.txt" >&2
  exit 1
fi
echo "tools execute clevis.discover normal scope: TOOL_NOT_ALLOWED"

if "$CLEVIS" call /agent/tools execute --socket "$SOCK" \
  --payload '{"name":"clevis.discover","arguments":{},"confirmed":false,"session_id":"banana","preset":"banana"}' \
  > "$OUT_DIR/snapshots/tools-discover-banana.txt" 2>&1; then
  echo "banana clevis.discover unexpectedly succeeded without a ClevisGateway provider" >&2
  exit 1
fi
if ! grep -q 'GATEWAY_UNAVAILABLE' "$OUT_DIR/snapshots/tools-discover-banana.txt"; then
  echo "banana clevis.discover did not report GATEWAY_UNAVAILABLE" >&2
  cat "$OUT_DIR/snapshots/tools-discover-banana.txt" >&2
  exit 1
fi
echo "tools execute clevis.discover banana scope: GATEWAY_UNAVAILABLE (honest gap)"

if "$CLEVIS" call /agent/tools execute --socket "$SOCK" \
  --payload '{"name":"clevis.invoke","arguments":{"service":"/agent/tools","method":"list","payload":{}},"confirmed":false,"session_id":"banana","preset":"banana"}' \
  > "$OUT_DIR/snapshots/tools-invoke-confirm.txt" 2>&1; then
  echo "unconfirmed clevis.invoke unexpectedly succeeded" >&2
  exit 1
fi
if ! grep -q 'CONFIRMATION_REQUIRED' "$OUT_DIR/snapshots/tools-invoke-confirm.txt"; then
  echo "unconfirmed clevis.invoke did not return CONFIRMATION_REQUIRED" >&2
  cat "$OUT_DIR/snapshots/tools-invoke-confirm.txt" >&2
  exit 1
fi
echo "tools execute clevis.invoke without confirmation: CONFIRMATION_REQUIRED"

if "$CLEVIS" call /agent/tools execute --socket "$SOCK" \
  --payload '{"name":"clevis.invoke","arguments":{"service":"/agent/tools","method":"list","payload":{}},"confirmed":true,"session_id":"banana","preset":"banana"}' \
  > "$OUT_DIR/snapshots/tools-invoke-gateway.txt" 2>&1; then
  echo "clevis.invoke unexpectedly succeeded without a ClevisGateway provider" >&2
  exit 1
fi
if ! grep -q 'GATEWAY_UNAVAILABLE' "$OUT_DIR/snapshots/tools-invoke-gateway.txt"; then
  echo "confirmed clevis.invoke did not reach the gateway and report GATEWAY_UNAVAILABLE" >&2
  cat "$OUT_DIR/snapshots/tools-invoke-gateway.txt" >&2
  exit 1
fi
echo "tools execute clevis.invoke confirmed: GATEWAY_UNAVAILABLE (grant boundary, honest gap)"
ready=0
for _ in $(seq 1 50); do
  "$CLEVIS" call /ui/agent-banana status --socket "$SOCK" \
    > "$OUT_DIR/snapshots/banana-after-flight.json"
  if python3 - "$OUT_DIR/snapshots/banana-after-flight.json" 2>/dev/null <<'PY'
import json, sys
def load_payload(path):
    with open(path, encoding="utf-8") as handle:
        value = json.load(handle)
    return json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value
status = load_payload(sys.argv[1])
assert status.get("agent_expanded") is False, status
assert status.get("active_session_id") == "banana-singleton", status
assert status.get("chat", {}).get("session_id") == "banana-singleton", status
assert status.get("chat", {}).get("preset") == "banana", status
assert status.get("last_error") is None, status
PY
  then
    ready=1
    break
  fi
  sleep 0.1
done
if [ "$ready" -ne 1 ]; then
  echo "Super Banana direct chat did not open in the main column after /agent/ui click" >&2
  cat "$OUT_DIR/snapshots/banana-after-flight.json" >&2
  exit 1
else
  echo "click: /agent/tools -> /agent/ui -> r-gpui opened Super Banana direct chat in the main column"
fi

"$CLEVIS" call /agent/ui click --socket "$SOCK" \
  --payload '{"target":"#remote:agent-banana/banana.home.sidebar:banana.sidebar.ws.0.session.0"}' \
  > "$OUT_DIR/snapshots/click-cancel.json"
ready=0
for _ in $(seq 1 50); do
  "$CLEVIS" call /ui/agent-banana status --socket "$SOCK" \
    > "$OUT_DIR/snapshots/banana-after-cancel.json"
  if python3 - "$OUT_DIR/snapshots/banana-after-cancel.json" 2>/dev/null <<'PY'
import json, sys
def load_payload(path):
    with open(path, encoding="utf-8") as handle:
        value = json.load(handle)
    return json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value
status = load_payload(sys.argv[1])
assert status.get("agent_expanded") is False, status
assert status.get("active_session_id") == "ui-s1", status
assert status.get("chat", {}).get("session_id") == "banana-singleton", status
PY
  then
    ready=1
    break
  fi
  sleep 0.1
done
if [ "$ready" -ne 1 ]; then
  echo "normal project session did not become active via full renderer id selector click" >&2
  cat "$OUT_DIR/snapshots/banana-after-cancel.json" >&2
  exit 1
else
  echo "click: full renderer id selector returned to the normal project session via callback"
fi

"$CLEVIS" call /agent/ui screenshot --socket "$SOCK" --payload '{}' \
  > "$OUT_DIR/snapshots/screenshot.json"
python3 - "$OUT_DIR/snapshots/screenshot.json" "$OUT_DIR/r-gpui-agent-ui-screenshot.png" <<'PY'
import json, sys
with open(sys.argv[1], encoding="utf-8") as handle:
    value = json.load(handle)
data = json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value
raw = bytes(data["bytes"])
assert data["width"] > 0 and data["height"] > 0, data
assert raw.startswith(b"\x89PNG\r\n\x1a\n"), raw[:16]
with open(sys.argv[2], "wb") as handle:
    handle.write(raw)
print(f"screenshot: {data['width']}x{data['height']}, {len(raw)} PNG bytes")
PY

"$CLEVIS" call /agent/tools audit --socket "$SOCK" --payload '{"limit":100}' \
  > "$OUT_DIR/snapshots/tools-audit.json"
"$CLEVIS" call /agent/tools audit --socket "$SOCK" --payload '{"tool":"click"}' \
  > "$OUT_DIR/snapshots/tools-audit-click.json"
python3 - "$OUT_DIR/snapshots/tools-audit.json" "$OUT_DIR/snapshots/tools-audit-click.json" <<'PY'
import json, sys
def load_payload(path):
    with open(path, encoding="utf-8") as handle:
        value = json.load(handle)
    return json.loads(value["payload"]) if isinstance(value, dict) and "payload" in value else value
report = load_payload(sys.argv[1])
events = report["events"]
assert report["total"] >= 10, report
assert events, report
seqs = [event["seq"] for event in events]
assert seqs == sorted(seqs) and len(seqs) == len(set(seqs)), seqs
for event in events:
    assert event.get("caller_id"), event
    assert event.get("tool"), event
    assert isinstance(event.get("timestamp_ms"), int) and event["timestamp_ms"] > 0, event
def has(predicate):
    return any(predicate(event) for event in events)
assert has(lambda e: e["tool"] == "click" and e["target"] == "banana.sidebar.avatar" and e["outcome"] == "ok" and e["confirmed"] is False and e.get("error_code") is None and "click" in (e.get("result") or "")), events
assert has(lambda e: e["tool"] == "type" and e["outcome"] == "needs_confirmation" and e["error_code"] == "CONFIRMATION_REQUIRED" and e["confirmed"] is False), events
assert has(lambda e: e["tool"] == "type" and e["target"] == "banana.input" and e["outcome"] == "ok" and e["error_code"] is None and e["confirmed"] is True and "type into banana.input" in (e.get("result") or "")), events
assert has(lambda e: e["tool"] == "type" and e["target"] == "banana.sidebar.avatar" and e["outcome"] == "error" and e["error_code"] == "ELEMENT_NOT_EDITABLE" and e["confirmed"] is True), events
assert has(lambda e: e["tool"] == "scroll" and e["outcome"] == "error" and e["error_code"] == "UNSUPPORTED"), events
assert has(lambda e: e["tool"] == "drag" and e["outcome"] == "error" and e["error_code"] == "UNSUPPORTED"), events
assert has(lambda e: e["tool"] == "screenshot" and e["outcome"] == "ok" and "screenshot" in (e.get("result") or "")), events
assert has(lambda e: e["tool"] == "clevis.discover" and e["preset"] == "normal" and e["outcome"] == "denied" and e["error_code"] == "TOOL_NOT_ALLOWED"), events
assert has(lambda e: e["tool"] == "clevis.discover" and e["preset"] == "banana" and e["outcome"] == "error" and e["error_code"] == "GATEWAY_UNAVAILABLE"), events
assert has(lambda e: e["tool"] == "clevis.invoke" and e["preset"] == "banana" and e["outcome"] == "needs_confirmation" and e["error_code"] == "CONFIRMATION_REQUIRED" and e["target"] == "/agent/tools::list"), events
assert has(lambda e: e["tool"] == "clevis.invoke" and e["preset"] == "banana" and e["outcome"] == "error" and e["error_code"] == "GATEWAY_UNAVAILABLE" and e["confirmed"] is True and e["target"] == "/agent/tools::list"), events
filtered = load_payload(sys.argv[2])
assert filtered["total"] == 1 and len(filtered["events"]) == 1, filtered
assert filtered["events"][0]["tool"] == "click" and filtered["events"][0]["target"] == "banana.sidebar.avatar", filtered
print(f"tools audit: {report['total']} events, caller={events[0]['caller_id']}, confirmation/unsupported/scope records verified")
PY

echo "agent-ui acceptance artifacts in $OUT_DIR"
ls -1 "$OUT_DIR" "$OUT_DIR/snapshots"
