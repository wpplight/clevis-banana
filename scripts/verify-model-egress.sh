#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

CARGO="${CARGO:-cargo}"
CLEVIS_REPO="${CLEVIS_REPO:?CLEVIS_REPO must point at a Clevis checkout with release binaries}"
CLEVIS="${CLEVIS_BIN:-$CLEVIS_REPO/target/release/clevis}"
CLEVIS_HOST="${CLEVIS_HOST_BIN:-$CLEVIS_REPO/target/release/clevis-host}"
RUN_DIR="$ROOT/.clevis-model-egress"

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
  if [ -n "${SERVER_PID:-}" ]; then
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  if [ -z "${CLEVIS_MODEL_EGRESS_KEEP:-}" ]; then
    rm -rf "$RUN_DIR"
  fi
}
trap cleanup EXIT

rm -rf "$RUN_DIR"
mkdir -p "$RUN_DIR/plugins/sys/nexusdb" "$RUN_DIR/plugins/sys/cli-control" \
  "$RUN_DIR/plugins/common/storage" "$RUN_DIR/plugins/agent/model" "$RUN_DIR/data"

"$CARGO" build -p clevis-agent-model >/dev/null

cp "$CLEVIS_REPO/plugins/sys/nexusdb/plugin.clevis" "$RUN_DIR/plugins/sys/nexusdb/"
ln -sf "$CLEVIS_REPO/target/release/libclevis_system_nexusdb.so" "$RUN_DIR/plugins/sys/nexusdb/"
cp "$CLEVIS_REPO/plugins/sys/cli-control/plugin.clevis" "$RUN_DIR/plugins/sys/cli-control/"
ln -sf "$CLEVIS_REPO/target/release/libclevis_cli_control.so" "$RUN_DIR/plugins/sys/cli-control/"
cp "$CLEVIS_REPO/plugins/common/storage/plugin.clevis" "$RUN_DIR/plugins/common/storage/"
ln -sf "$CLEVIS_REPO/target/release/libclevis_common_storage.so" "$RUN_DIR/plugins/common/storage/"
cp plugins/agent/model/plugin.clevis "$RUN_DIR/plugins/agent/model/"
ln -sf "$ROOT/target/debug/libclevis_agent_model.so" "$RUN_DIR/plugins/agent/model/"

cat > "$RUN_DIR/clevis.conf" <<'EOF'
plugin_dir ${CLEVIS_MODEL_EGRESS_PLUGIN_DIR}
data_dir ${CLEVIS_MODEL_EGRESS_DATA_DIR}
control_socket ${CLEVIS_MODEL_EGRESS_SOCKET}
db_shards 1
trust_policy permissive
retire_delay_ms 400
drain_timeout_ms 2000
EOF

export CLEVIS_MODEL_EGRESS_PLUGIN_DIR="$RUN_DIR/plugins"
export CLEVIS_MODEL_EGRESS_DATA_DIR="$RUN_DIR/data"
export CLEVIS_MODEL_EGRESS_SOCKET="$RUN_DIR/control.sock"
export CLEVIS_CONFIG="$RUN_DIR/clevis.conf"
SOCK="$RUN_DIR/control.sock"

cat > "$RUN_DIR/helpers.py" <<'PY'
import base64
import json
import struct
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def enc_s(value):
    raw = value.encode()
    return struct.pack("<Q", len(raw)) + raw


def dec_s(buf, off=0):
    n = struct.unpack_from("<Q", buf, off)[0]
    off += 8
    return buf[off:off + n].decode(), off + n


def cli_payload(response):
    data = json.loads(response)
    if not data.get("ok"):
        raise SystemExit(json.dumps(data, ensure_ascii=False))
    return bytes.fromhex(data.get("payload_hex", ""))


def serve(port_file, capture_file):
    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            length = int(self.headers.get("content-length", "0"))
            body = self.rfile.read(length)
            with open(capture_file, "ab") as handle:
                handle.write(body + b"\n")
            payload = json.dumps({
                "id": "chatcmpl-e2e",
                "model": "gpt-test",
                "choices": [{
                    "message": {"role": "assistant", "content": "ok"},
                    "finish_reason": "stop"
                }]
            }).encode()
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    with open(port_file, "w") as handle:
        handle.write(str(server.server_address[1]))
    server.serve_forever()


def command():
    name = sys.argv[1]
    if name == "serve":
        serve(sys.argv[2], sys.argv[3])
    elif name == "payload-text":
        payload = cli_payload(sys.stdin.read())
        sys.stdout.write(payload.decode())
    elif name == "storage-list-hex":
        sys.stdout.write((enc_s(sys.argv[2]) + enc_s(sys.argv[3])).hex())
    elif name == "storage-get-hex":
        sys.stdout.write((enc_s(sys.argv[2]) + enc_s(sys.argv[3])).hex())
    elif name == "storage-list-keys":
        payload = cli_payload(sys.stdin.read())
        count = struct.unpack_from("<Q", payload, 0)[0]
        off = 8
        keys = []
        for _ in range(count):
            key, off = dec_s(payload, off)
            keys.append(key)
        print("\n".join(keys))
    elif name == "storage-get-payload":
        payload = cli_payload(sys.stdin.read())
        if not payload or payload[0] == 0:
            raise SystemExit("storage record not found")
        length = struct.unpack_from("<Q", payload, 1)[0]
        sys.stdout.write(payload[9:9 + length].decode(errors="replace"))
    elif name == "json-check":
        data = json.loads(sys.argv[2])
        expression = sys.argv[3]
        if not eval(expression, {"d": data}):
            raise AssertionError(f"{expression} failed for {data}")
    else:
        raise SystemExit(f"unknown helper command: {name}")


command()
PY

python3 "$RUN_DIR/helpers.py" serve "$RUN_DIR/http.port" "$RUN_DIR/captured.txt" \
  > "$RUN_DIR/http.log" 2>&1 &
SERVER_PID=$!
for _ in $(seq 1 100); do
  if [ -s "$RUN_DIR/http.port" ]; then
    break
  fi
  sleep 0.05
done
if [ ! -s "$RUN_DIR/http.port" ]; then
  echo "mock HTTP server did not start" >&2
  cat "$RUN_DIR/http.log" >&2
  exit 1
fi
PORT="$(cat "$RUN_DIR/http.port")"

cat > "$RUN_DIR/config.json" <<EOF
{
  "kind": "openai_chat_completions",
  "base_url": "http://127.0.0.1:$PORT/v1",
  "api_key": "sk-e2e-config-key",
  "model": "gpt-test",
  "retry": {"max_retries": 0, "initial_backoff_ms": 1, "max_backoff_ms": 5},
  "egress": {
    "enabled": true,
    "policy_version": "e2e-v1",
    "session_scope": "e2e-session",
    "salt": "e2e-salt",
    "literal_terms": ["E2E_LITERAL_SECRET"],
    "custom_rules": [
      {"id": "ticket", "pattern": "TICKET-[0-9]{4}", "kind": "ticket", "enabled": true}
    ],
    "allowlist": ["E2E_ALLOW_PUBLIC"],
    "replacement_format": "[REDACTED:{kind}:{digest}]",
    "matching": {"case_sensitive": true, "normalization": "none"}
  }
}
EOF

cat > "$RUN_DIR/config-v2.json" <<EOF
{
  "kind": "openai_chat_completions",
  "base_url": "http://127.0.0.1:$PORT/v1",
  "api_key": "sk-e2e-config-key",
  "model": "gpt-test",
  "retry": {"max_retries": 0, "initial_backoff_ms": 1, "max_backoff_ms": 5},
  "egress": {
    "enabled": true,
    "policy_version": "e2e-v2",
    "session_scope": "e2e-session",
    "salt": "e2e-salt",
    "literal_terms": ["E2E_LITERAL_SECRET", "E2E_SECOND_TERM"],
    "custom_rules": [
      {"id": "ticket", "pattern": "TICKET-[0-9]{4}", "kind": "ticket", "enabled": true}
    ],
    "allowlist": ["E2E_ALLOW_PUBLIC"],
    "replacement_format": "[REDACTED:{kind}:{digest}]",
    "matching": {"case_sensitive": true, "normalization": "none"}
  }
}
EOF

cat > "$RUN_DIR/request.json" <<'EOF'
{
  "messages": [
    {"role": "user", "content": "literal E2E_LITERAL_SECRET password=password-e2e-secret Bearer bearer-e2e-token-12345 allow E2E_ALLOW_PUBLIC ticket TICKET-1234"}
  ],
  "temperature": 0.2
}
EOF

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

call_model() {
  "$CLEVIS" call /agent/model run --payload "$(cat "$RUN_DIR/request.json")" --socket "$SOCK"
}

start_host

echo "== egress 1: host loads optional storage import without requiring it when disabled =="
SNAP="$("$CLEVIS" snapshot --socket "$SOCK")"
python3 "$RUN_DIR/helpers.py" json-check "$SNAP" 'any(p["plugin_id"] == "agent-model" and p["path"] == "/agent/model" for p in d["plugins"])'

echo "== egress 2: enabled without /common/storage grant fails explicitly =="
SET0="$("$CLEVIS" config set agent-model --file "$RUN_DIR/config.json" --socket "$SOCK")"
assert_contains "$SET0" '"saved":true' "egress config saved"
"$CLEVIS" grant cli /agent/model --socket "$SOCK" >/dev/null
expect_fail "enabled egress without storage grant" "EGRESS_FAILED" call_model

GRANT="$("$CLEVIS" grant agent-model /common/storage --socket "$SOCK")"
assert_contains "$GRANT" '"effective":true' "agent-model granted /common/storage"
"$CLEVIS" config set agent-model --file "$RUN_DIR/config.json" --no-reload --socket "$SOCK" >/dev/null
SET="$("$CLEVIS" config set agent-model --file "$RUN_DIR/config.json" --socket "$SOCK")"
assert_contains "$SET" '"saved":true' "egress config saved"
call_model >/dev/null
sleep 0.2

BODY1="$(sed -n '1p' "$RUN_DIR/captured.txt")"
for raw in E2E_LITERAL_SECRET password-e2e-secret bearer-e2e-token-12345 TICKET-1234; do
  if [[ "$BODY1" == *"$raw"* ]]; then
    echo "ASSERT FAILED: raw value leaked to outbound body: $raw" >&2
    echo "$BODY1" >&2
    exit 1
  fi
done
assert_contains "$BODY1" 'E2E_ALLOW_PUBLIC' "allowlist preserved"
assert_contains "$BODY1" "[REDACTED:literal:" "literal placeholder"
assert_contains "$BODY1" "[REDACTED:password:" "password placeholder"
assert_contains "$BODY1" "[REDACTED:bearer_token:" "bearer placeholder"
assert_contains "$BODY1" "[REDACTED:ticket:" "custom rule placeholder"

echo "== egress 3: providers exposes policy version/fingerprint without secrets =="
PROVIDERS="$("$CLEVIS" call /agent/model providers --payload '{}' --socket "$SOCK" | python3 "$RUN_DIR/helpers.py" payload-text)"
assert_contains "$PROVIDERS" '"egress"' "providers egress metadata"
assert_contains "$PROVIDERS" '"policy_version":"e2e-v1"' "policy version"
assert_contains "$PROVIDERS" '"policy_fingerprint"' "policy fingerprint"
for raw in e2e-salt E2E_LITERAL_SECRET E2E_ALLOW_PUBLIC sk-e2e-config-key; do
  if [[ "$PROVIDERS" == *"$raw"* ]]; then
    echo "ASSERT FAILED: providers leaked $raw: $PROVIDERS" >&2
    exit 1
  fi
done

echo "== egress 4: /common/storage registry metadata contains no plaintext =="
LIST_HEX="$(python3 "$RUN_DIR/helpers.py" storage-list-hex /agent/model egress/v1/)"
LIST_RESP="$("$CLEVIS" call /common/storage list --hex "$LIST_HEX" --as agent-model --socket "$SOCK")"
KEYS="$(printf '%s' "$LIST_RESP" | python3 "$RUN_DIR/helpers.py" storage-list-keys)"
for kind in "/policy/" "/map/" "/claim/"; do
  if [[ "$KEYS" != *"$kind"* ]]; then
    echo "ASSERT FAILED: missing storage key kind $kind in: $KEYS" >&2
    exit 1
  fi
done
while IFS= read -r key; do
  [ -n "$key" ] || continue
  GET_HEX="$(python3 "$RUN_DIR/helpers.py" storage-get-hex /agent/model "$key")"
  GET_RESP="$("$CLEVIS" call /common/storage get --hex "$GET_HEX" --as agent-model --socket "$SOCK")"
  PAYLOAD="$(printf '%s' "$GET_RESP" | python3 "$RUN_DIR/helpers.py" storage-get-payload)"
  for raw in E2E_LITERAL_SECRET password-e2e-secret bearer-e2e-token-12345 TICKET-1234 sk-e2e-config-key; do
    if [[ "$PAYLOAD" == *"$raw"* ]]; then
      echo "ASSERT FAILED: storage key $key leaked $raw" >&2
      echo "$PAYLOAD" >&2
      exit 1
    fi
  done
done <<< "$KEYS"

echo "== egress 5: plugin reload keeps byte-identical redacted request =="
"$CLEVIS" config set agent-model --file "$RUN_DIR/config.json" --socket "$SOCK" >/dev/null
call_model >/dev/null
sleep 0.2
BODY2="$(sed -n '2p' "$RUN_DIR/captured.txt")"
if [ "$BODY1" != "$BODY2" ]; then
  echo "ASSERT FAILED: reload changed redacted request bytes" >&2
  echo "BODY1=$BODY1" >&2
  echo "BODY2=$BODY2" >&2
  exit 1
fi

echo "== egress 6: host restart + same config reuses persisted registry mapping =="
stop_host
start_host
"$CLEVIS" grant cli /agent/model --socket "$SOCK" >/dev/null
call_model >/dev/null
sleep 0.2
BODY3="$(sed -n '3p' "$RUN_DIR/captured.txt")"
if [ "$BODY1" != "$BODY3" ]; then
  echo "ASSERT FAILED: host restart changed redacted request bytes" >&2
  echo "BODY1=$BODY1" >&2
  echo "BODY3=$BODY3" >&2
  exit 1
fi

echo "== egress 7: policy change is explicit and old mappings remain =="
"$CLEVIS" config set agent-model --file "$RUN_DIR/config-v2.json" --no-reload --socket "$SOCK" >/dev/null
"$CLEVIS" config set agent-model --file "$RUN_DIR/config-v2.json" --socket "$SOCK" >/dev/null
call_model >/dev/null
sleep 0.2
BODY4="$(sed -n '4p' "$RUN_DIR/captured.txt")"
if [ "$BODY1" == "$BODY4" ]; then
  echo "ASSERT FAILED: policy change did not change request bytes" >&2
  exit 1
fi
PROVIDERS2="$("$CLEVIS" call /agent/model providers --payload '{}' --socket "$SOCK" | python3 "$RUN_DIR/helpers.py" payload-text)"
assert_contains "$PROVIDERS2" '"policy_version":"e2e-v2"' "new policy version"
LIST_RESP2="$("$CLEVIS" call /common/storage list --hex "$LIST_HEX" --as agent-model --socket "$SOCK")"
KEYS2="$(printf '%s' "$LIST_RESP2" | python3 "$RUN_DIR/helpers.py" storage-list-keys)"
POLICY_COUNT="$(printf '%s\n' "$KEYS2" | grep -c '/policy/.*/meta$' || true)"
if [ "$POLICY_COUNT" -lt 2 ]; then
  echo "ASSERT FAILED: expected old and new policy metadata to coexist, got $POLICY_COUNT" >&2
  echo "$KEYS2" >&2
  exit 1
fi

stop_host
echo "verify-model-egress: ok"
