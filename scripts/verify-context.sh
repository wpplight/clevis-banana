#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

CARGO="${CARGO:-cargo}"
CLEVIS_REPO="${CLEVIS_REPO:?CLEVIS_REPO must point at a Clevis checkout with release binaries}"
CLEVIS="${CLEVIS_BIN:-$CLEVIS_REPO/target/release/clevis}"
CLEVIS_HOST="${CLEVIS_HOST_BIN:-$CLEVIS_REPO/target/release/clevis-host}"
RUN_DIR="$ROOT/.clevis-context"

for binary in "$CLEVIS" "$CLEVIS_HOST"; do
  if [ ! -x "$binary" ]; then
    echo "missing Clevis binary: $binary (set CLEVIS_REPO or CLEVIS_BIN/CLEVIS_HOST_BIN)" >&2
    exit 1
  fi
done
for library in libclevis_system_nexusdb.so libclevis_cli_control.so libclevis_common_storage.so; do
  if [ ! -f "$CLEVIS_REPO/target/release/$library" ]; then
    echo "missing Clevis plugin artifact: $CLEVIS_REPO/target/release/$library" >&2
    exit 1
  fi
done
for manifest in plugins/sys/nexusdb/plugin.clevis plugins/sys/cli-control/plugin.clevis plugins/common/storage/plugin.clevis; do
  if [ ! -f "$CLEVIS_REPO/$manifest" ]; then
    echo "missing Clevis plugin manifest: $CLEVIS_REPO/$manifest" >&2
    exit 1
  fi
done

cleanup() {
  if [ -n "${HOST_PID:-}" ]; then
    kill "$HOST_PID" 2>/dev/null || true
    wait "$HOST_PID" 2>/dev/null || true
  fi
  rm -rf "$RUN_DIR"
}
trap cleanup EXIT

rm -rf "$RUN_DIR"
mkdir -p "$RUN_DIR/plugins/sys/nexusdb" "$RUN_DIR/plugins/sys/cli-control" \
  "$RUN_DIR/plugins/common/storage" "$RUN_DIR/plugins/agent/context" "$RUN_DIR/data"

"$CARGO" build -p clevis-agent-context >/dev/null

cp "$CLEVIS_REPO/plugins/sys/nexusdb/plugin.clevis" "$RUN_DIR/plugins/sys/nexusdb/"
ln -sf "$CLEVIS_REPO/target/release/libclevis_system_nexusdb.so" "$RUN_DIR/plugins/sys/nexusdb/"
cp "$CLEVIS_REPO/plugins/sys/cli-control/plugin.clevis" "$RUN_DIR/plugins/sys/cli-control/"
ln -sf "$CLEVIS_REPO/target/release/libclevis_cli_control.so" "$RUN_DIR/plugins/sys/cli-control/"
cp "$CLEVIS_REPO/plugins/common/storage/plugin.clevis" "$RUN_DIR/plugins/common/storage/"
ln -sf "$CLEVIS_REPO/target/release/libclevis_common_storage.so" "$RUN_DIR/plugins/common/storage/"
cp plugins/agent/context/plugin.clevis "$RUN_DIR/plugins/agent/context/"
ln -sf "$ROOT/target/debug/libclevis_agent_context.so" "$RUN_DIR/plugins/agent/context/"

cat > "$RUN_DIR/clevis.conf" <<'EOF'
plugin_dir ${CLEVIS_CONTEXT_PLUGIN_DIR}
data_dir ${CLEVIS_CONTEXT_DATA_DIR}
control_socket ${CLEVIS_CONTEXT_SOCKET}
db_shards 1
trust_policy permissive
retire_delay_ms 400
drain_timeout_ms 2000
EOF

export CLEVIS_CONTEXT_PLUGIN_DIR="$RUN_DIR/plugins"
export CLEVIS_CONTEXT_DATA_DIR="$RUN_DIR/data"
export CLEVIS_CONTEXT_SOCKET="$RUN_DIR/control.sock"
export CLEVIS_CONFIG="$RUN_DIR/clevis.conf"
SOCK="$RUN_DIR/control.sock"

cat > "$RUN_DIR/helpers.py" <<'PY'
import json
import struct
import sys


def enc_s(value):
    raw = value.encode()
    return struct.pack("<Q", len(raw)) + raw


def dec_s(buf, off=0):
    n = struct.unpack_from("<Q", buf, off)[0]
    off += 8
    return buf[off:off + n].decode(), off + n


def command():
    name = sys.argv[1]
    if name == "context-payload":
        response = json.loads(sys.stdin.read())
        if not response.get("ok"):
            raise SystemExit(json.dumps(response, ensure_ascii=False))
        payload = bytes.fromhex(response.get("payload_hex", ""))
        sys.stdout.write(payload.decode())
    elif name == "json-check":
        data = json.loads(sys.argv[2])
        expression = sys.argv[3]
        if not eval(expression, {"d": data}):
            raise AssertionError(f"{expression} failed for {data}")
    elif name == "json-equal":
        left = json.loads(sys.argv[2])
        right = json.loads(sys.argv[3])
        if left != right:
            raise AssertionError(f"responses differ: {left} != {right}")
    elif name == "storage-get-hex":
        sys.stdout.write((enc_s(sys.argv[2]) + enc_s(sys.argv[3])).hex())
    elif name == "storage-list-hex":
        sys.stdout.write((enc_s(sys.argv[2]) + enc_s(sys.argv[3])).hex())
    elif name == "storage-list-check":
        response = json.loads(sys.argv[2])
        if not response.get("ok"):
            raise SystemExit(json.dumps(response, ensure_ascii=False))
        raw = bytes.fromhex(response.get("payload_hex", ""))
        count = struct.unpack_from("<Q", raw, 0)[0]
        off = 8
        keys = []
        for _ in range(count):
            key, off = dec_s(raw, off)
            keys.append(key)
        expected = sys.argv[3]
        if expected not in keys:
            raise AssertionError(f"missing key {expected!r} in {keys!r}")
        print("keys=" + ",".join(keys))
    else:
        raise SystemExit(f"unknown helper command: {name}")


command()
PY

start_host() {
  rm -f "$SOCK" "$SOCK.token"
  "$CLEVIS_HOST" serve --config "$RUN_DIR/clevis.conf" > "$RUN_DIR/host.log" 2>&1 &
  HOST_PID=$!
  for _ in $(seq 1 120); do
    if [ -S "$SOCK" ]; then
      return 0
    fi
    if ! kill -0 "$HOST_PID" 2>/dev/null; then
      echo "clevis-host exited early" >&2
      cat "$RUN_DIR/host.log" >&2
      exit 1
    fi
    sleep 0.1
  done
  echo "timed out waiting for control socket" >&2
  cat "$RUN_DIR/host.log" >&2
  exit 1
}

stop_host() {
  if [ -n "${HOST_PID:-}" ]; then
    kill "$HOST_PID" 2>/dev/null || true
    wait "$HOST_PID" 2>/dev/null || true
    HOST_PID=""
  fi
}

assert_contains() {
  local haystack="$1" needle="$2" label="$3"
  if [[ "$haystack" != *"$needle"* ]]; then
    echo "ASSERT FAILED ($label): missing '$needle' in: $haystack" >&2
    exit 1
  fi
}

expect_fail() {
  local label="$1"
  local needle="$2"
  shift 2
  set +e
  local output
  output="$("$@" 2>&1)"
  local code=$?
  set -e
  if [ "$code" -eq 0 ]; then
    echo "EXPECTED FAILURE ($label): $output" >&2
    exit 1
  fi
  assert_contains "$output" "$needle" "$label"
}

call_context() {
  local response
  response="$("$CLEVIS" call /agent/context "$1" --payload "$2" --socket "$SOCK")"
  printf '%s' "$response" | python3 "$RUN_DIR/helpers.py" context-payload
}

json_check() {
  python3 "$RUN_DIR/helpers.py" json-check "$1" "$2"
}

json_equal() {
  python3 "$RUN_DIR/helpers.py" json-equal "$1" "$2"
}

start_host

echo "== context 1: host loads nexusdb, /common/storage and agent-context =="
SNAP="$("$CLEVIS" snapshot --socket "$SOCK")"
python3 - "$SNAP" <<'PY'
import json
import sys

snapshot = json.loads(sys.argv[1])
plugins = {entry["plugin_id"]: entry for entry in snapshot["plugins"]}
assert plugins["nexusdb"]["path"] == "/system/nexusdb", plugins["nexusdb"]
assert plugins["storage"]["path"] == "/common/storage", plugins["storage"]
assert plugins["storage"]["trust_class"] == "system", plugins["storage"]
assert plugins["agent-context"]["path"] == "/agent/context", plugins["agent-context"]
assert "/agent/context" in plugins["agent-context"]["services"], plugins["agent-context"]
PY

GRANT="$("$CLEVIS" grant agent-context /common/storage --socket "$SOCK")"
assert_contains "$GRANT" '"effective":true' "agent-context granted /common/storage"
"$CLEVIS" grant cli /agent/context --socket "$SOCK" >/dev/null
RELOAD="$("$CLEVIS" plugin reload agent-context \
  --library "$RUN_DIR/plugins/agent/context/libclevis_agent_context.so" \
  --manifest "$RUN_DIR/plugins/agent/context/plugin.clevis" \
  --socket "$SOCK")"
assert_contains "$RELOAD" '"status":"committed"' "initial context reload"

echo "== context 2: append, history and idempotent append_once =="
RESP="$(call_context append '{"session_id":"e2e","role":"user","content":"hello context"}')"
json_check "$RESP" 'd["sequence"] == 1 and d["total"] == 1'
RESP="$(call_context append '{"session_id":"e2e","role":"assistant","content":"hi context"}')"
json_check "$RESP" 'd["sequence"] == 2 and d["total"] == 2'

RESP="$(call_context append_once '{"session_id":"e2e","request_id":"req-1","role":"user","content":"idempotent"}')"
json_check "$RESP" 'd["sequence"] == 3 and d["total"] == 3 and d["duplicate"] is False'
RESP="$(call_context append_once '{"session_id":"e2e","request_id":"req-1","role":"user","content":"idempotent"}')"
json_check "$RESP" 'd["sequence"] == 3 and d["total"] == 3 and d["duplicate"] is True'

HISTORY="$(call_context history '{"session_id":"e2e"}')"
json_check "$HISTORY" 'len(d["entries"]) == 3 and d["entries"][0]["content"] == "hello context"'

echo "== context 3: compaction and persistence through /common/storage =="
RESP="$(call_context compact '{"session_id":"e2e","keep_recent":1,"force":true}')"
json_check "$RESP" 'd["changed"] is True and d["compacted"] == 2 and d["remaining"] == 1 and d["summary"]["covered_from_sequence"] == 1 and d["summary"]["covered_through_sequence"] == 2'
HISTORY="$(call_context history '{"session_id":"e2e"}')"
json_check "$HISTORY" 'len(d["entries"]) == 2 and d["entries"][0]["role"] == "system" and d["summary"]["strategy"] == "extractive-v1"'

SESSION_KEY_HEX="$(python3 -c 'import sys; print(sys.argv[1].encode().hex())' "e2e")"
EXPECTED_KEY="agent.context.v2.session.$SESSION_KEY_HEX"
LIST_HEX="$(python3 "$RUN_DIR/helpers.py" storage-list-hex /agent/context agent.context.v2.session.)"
LIST_RESP="$("$CLEVIS" call /common/storage list --hex "$LIST_HEX" --as agent-context --socket "$SOCK")"
python3 "$RUN_DIR/helpers.py" storage-list-check "$LIST_RESP" "$EXPECTED_KEY" >/dev/null

echo "== context 4: invalid session input and cross-path isolation =="
expect_fail "invalid session rejected" "BAD_REQUEST" \
  "$CLEVIS" call /agent/context append --payload '{"session_id":" ","role":"user","content":"x"}' --socket "$SOCK"

DENIED_HEX="$(python3 "$RUN_DIR/helpers.py" storage-get-hex /agent/other anything)"
expect_fail "cross-path storage access denied" "cannot access storage path" \
  "$CLEVIS" call /common/storage get --hex "$DENIED_HEX" --as agent-context --socket "$SOCK"

echo "== context 5: plugin reload and host restart recover history =="
RELOAD="$("$CLEVIS" plugin reload agent-context \
  --library "$RUN_DIR/plugins/agent/context/libclevis_agent_context.so" \
  --manifest "$RUN_DIR/plugins/agent/context/plugin.clevis" \
  --socket "$SOCK")"
assert_contains "$RELOAD" '"status":"committed"' "context reload"
RELOADED_HISTORY="$(call_context history '{"session_id":"e2e"}')"
json_equal "$HISTORY" "$RELOADED_HISTORY"

stop_host
start_host
# Internal caller grants (cli) are runtime-only in Clevis; the
# agent-context -> /common/storage grant is persisted and not re-issued here.
"$CLEVIS" grant cli /agent/context --socket "$SOCK" >/dev/null
RESTARTED_HISTORY="$(call_context history '{"session_id":"e2e"}')"
json_equal "$HISTORY" "$RESTARTED_HISTORY"

echo "== context 6: clear resets history and sequence =="
RESP="$(call_context clear '{"session_id":"e2e"}')"
json_check "$RESP" 'd["removed"] == 2'
RESP="$(call_context history '{"session_id":"e2e"}')"
json_check "$RESP" 'len(d["entries"]) == 0 and d.get("summary") is None'
RESP="$(call_context append '{"session_id":"e2e","role":"user","content":"after clear"}')"
json_check "$RESP" 'd["sequence"] == 1 and d["total"] == 1'

stop_host
echo "verify-context: ok"
