#!/usr/bin/env bash
# Real-host runtime e2e: Clevis host + mock OpenAI-compatible HTTP model.
#
# Uses the real Clevis host (CLEVIS_REPO) with
# the debug build of the agent plugins from this worktree. The Python mock
# model is a local ThreadingHTTPServer bound to 127.0.0.1:0 and scenarios are
# selected from the "Session: <id>" / "Preset: <name>" lines in the runtime's
# system prompt.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

CARGO="${CARGO:-cargo}"
CLEVIS_REPO="${CLEVIS_REPO:?CLEVIS_REPO must point at a Clevis checkout with release binaries}"
CLEVIS="${CLEVIS_BIN:-$CLEVIS_REPO/target/release/clevis}"
CLEVIS_HOST="${CLEVIS_HOST_BIN:-$CLEVIS_REPO/target/release/clevis-host}"
RUN_DIR="$ROOT/.clevis-runtime-e2e"
RES="$RUN_DIR/res"
SOCK="$RUN_DIR/control.sock"
CAPTURE="$RUN_DIR/http-captured.jsonl"

for binary in "$CLEVIS" "$CLEVIS_HOST"; do
  if [ ! -x "$binary" ]; then
    echo "missing Clevis binary: $binary (set CLEVIS_REPO or CLEVIS_BIN/CLEVIS_HOST_BIN)" >&2
    exit 1
  fi
done
for library in libclevis_system_nexusdb.so libclevis_cli_control.so \
               libclevis_common_storage.so libclevis_ui_bridge.so; do
  if [ ! -f "$CLEVIS_REPO/target/release/$library" ]; then
    echo "missing Clevis plugin artifact: $CLEVIS_REPO/target/release/$library" >&2
    exit 1
  fi
done
for manifest in plugins/sys/nexusdb/plugin.clevis plugins/sys/cli-control/plugin.clevis \
                plugins/common/storage/plugin.clevis plugins/ui/ui-bridge/plugin.clevis; do
  if [ ! -f "$CLEVIS_REPO/$manifest" ]; then
    echo "missing Clevis plugin manifest: $CLEVIS_REPO/$manifest" >&2
    exit 1
  fi
done

cleanup() {
  if [ -n "${CANCEL_BG_PID:-}" ] && kill -0 "$CANCEL_BG_PID" 2>/dev/null; then
    kill "$CANCEL_BG_PID" 2>/dev/null || true
    wait "$CANCEL_BG_PID" 2>/dev/null || true
  fi
  if [ -n "${HOST_PID:-}" ]; then
    kill "$HOST_PID" 2>/dev/null || true
    wait "$HOST_PID" 2>/dev/null || true
  fi
  if [ -n "${SERVER_PID:-}" ]; then
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  if [ -z "${CLEVIS_RUNTIME_E2E_KEEP:-}" ]; then
    rm -rf "$RUN_DIR"
  else
    echo "kept runtime e2e run dir: $RUN_DIR" >&2
  fi
}
trap cleanup EXIT

rm -rf "$RUN_DIR"
mkdir -p "$RUN_DIR/plugins/sys/nexusdb" "$RUN_DIR/plugins/sys/cli-control" \
  "$RUN_DIR/plugins/common/storage" "$RUN_DIR/plugins/ui/ui-bridge" \
  "$RUN_DIR/plugins/agent/context" "$RUN_DIR/plugins/agent/model" \
  "$RUN_DIR/plugins/agent/ui" "$RUN_DIR/plugins/agent/tools" \
  "$RUN_DIR/plugins/agent/runtime" "$RUN_DIR/plugins/agent/banana" \
  "$RUN_DIR/plugins/agent/banana-state" "$RUN_DIR/plugins/agent/workspace" \
  "$RUN_DIR/data" "$RES"

"$CARGO" build -p clevis-agent-context -p clevis-agent-model -p clevis-agent-ui \
  -p clevis-agent-tools -p clevis-agent-runtime -p clevis-agent-banana \
  -p clevis-agent-banana-state -p clevis-agent-workspace >/dev/null

cp "$CLEVIS_REPO/plugins/sys/nexusdb/plugin.clevis" "$RUN_DIR/plugins/sys/nexusdb/"
ln -sf "$CLEVIS_REPO/target/release/libclevis_system_nexusdb.so" "$RUN_DIR/plugins/sys/nexusdb/"
cp "$CLEVIS_REPO/plugins/sys/cli-control/plugin.clevis" "$RUN_DIR/plugins/sys/cli-control/"
ln -sf "$CLEVIS_REPO/target/release/libclevis_cli_control.so" "$RUN_DIR/plugins/sys/cli-control/"
cp "$CLEVIS_REPO/plugins/common/storage/plugin.clevis" "$RUN_DIR/plugins/common/storage/"
ln -sf "$CLEVIS_REPO/target/release/libclevis_common_storage.so" "$RUN_DIR/plugins/common/storage/"
cp "$CLEVIS_REPO/plugins/ui/ui-bridge/plugin.clevis" "$RUN_DIR/plugins/ui/ui-bridge/"
ln -sf "$CLEVIS_REPO/target/release/libclevis_ui_bridge.so" "$RUN_DIR/plugins/ui/ui-bridge/"

for name in context model ui tools runtime banana workspace; do
  cp "plugins/agent/$name/plugin.clevis" "$RUN_DIR/plugins/agent/$name/"
  ln -sf "$ROOT/target/debug/libclevis_agent_$name.so" "$RUN_DIR/plugins/agent/$name/"
done
cp "plugins/agent/banana-state/plugin.clevis" "$RUN_DIR/plugins/agent/banana-state/"
ln -sf "$ROOT/target/debug/libclevis_agent_banana_state.so" "$RUN_DIR/plugins/agent/banana-state/"

cat > "$RUN_DIR/clevis.conf" <<'EOF'
plugin_dir ${CLEVIS_RUNTIME_E2E_PLUGIN_DIR}
data_dir ${CLEVIS_RUNTIME_E2E_DATA_DIR}
control_socket ${CLEVIS_RUNTIME_E2E_SOCKET}
db_shards 1
trust_policy permissive
retire_delay_ms 400
drain_timeout_ms 2000
EOF

export CLEVIS_RUNTIME_E2E_PLUGIN_DIR="$RUN_DIR/plugins"
export CLEVIS_RUNTIME_E2E_DATA_DIR="$RUN_DIR/data"
export CLEVIS_RUNTIME_E2E_SOCKET="$SOCK"
export CLEVIS_CONFIG="$RUN_DIR/clevis.conf"

cat > "$RUN_DIR/mock_server.py" <<'PY'
import json
import re
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT_FILE = sys.argv[1]
CAPTURE_FILE = sys.argv[2]

CAPTURE_LOCK = threading.Lock()
RETRY_LOCK = threading.Lock()
RETRY_COUNTS = {}


def completion(content=None, tool_calls=None, finish_reason="stop"):
    message = {"role": "assistant", "content": content}
    if tool_calls is not None:
        message["tool_calls"] = tool_calls
    return {
        "id": "chatcmpl-e2e",
        "object": "chat.completion",
        "created": 1700000000,
        "model": "gpt-test",
        "choices": [
            {
                "index": 0,
                "message": message,
                "finish_reason": finish_reason,
            }
        ],
        "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18},
    }


def tool_call(call_id, name, arguments):
    return [
        {
            "id": call_id,
            "type": "function",
            "function": {
                "name": name,
                "arguments": json.dumps(arguments, separators=(",", ":")),
            },
        }
    ]


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_POST(self):
        length = int(self.headers.get("content-length", "0") or "0")
        raw = self.rfile.read(length)
        try:
            request = json.loads(raw.decode("utf-8"))
        except Exception:
            request = {}
        with CAPTURE_LOCK:
            with open(CAPTURE_FILE, "a", encoding="utf-8") as handle:
                text = raw.decode("utf-8", errors="replace").replace("\n", " ")
                handle.write(text.strip() + "\n")

        messages = request.get("messages") or []
        system_content = "\n".join(
            str(message.get("content") or "")
            for message in messages
            if message.get("role") == "system"
        )
        match = re.search(r"Session:\s*(\S+)", system_content)
        session = match.group(1) if match else "unknown"
        has_tool = any(message.get("role") == "tool" for message in messages)

        status = 200
        if session == "sess-multi":
            if not has_tool:
                payload = completion(
                    None,
                    tool_call("call_click_1", "click", {"target": "banana.button"}),
                    "tool_calls",
                )
            else:
                payload = completion("clicked banana.button", finish_reason="stop")
        elif session == "sess-confirm":
            if not has_tool:
                payload = completion(
                    None,
                    tool_call(
                        "call_type_1",
                        "type",
                        {"target": "banana.input", "text": "hello from e2e"},
                    ),
                    "tool_calls",
                )
            else:
                payload = completion("typed ok", finish_reason="stop")
        elif session == "sess-normal-gateway":
            if not has_tool:
                payload = completion(
                    None,
                    tool_call("call_disc_1", "clevis.discover", {}),
                    "tool_calls",
                )
            else:
                payload = completion("should not happen", finish_reason="stop")
        elif session == "banana-singleton":
            if not has_tool:
                payload = completion(
                    None,
                    tool_call("call_disc_banana", "clevis.discover", {}),
                    "tool_calls",
                )
            else:
                payload = completion("should not happen", finish_reason="stop")
        elif session == "sess-deny":
            if not has_tool:
                payload = completion(
                    None,
                    tool_call("call_deny_1", "click", {"target": "missing.button"}),
                    "tool_calls",
                )
            else:
                payload = completion("should not happen", finish_reason="stop")
        elif session == "sess-isolation":
            payload = completion("isolation ok", finish_reason="stop")
        elif session == "sess-retry":
            with RETRY_LOCK:
                count = RETRY_COUNTS.get(session, 0) + 1
                RETRY_COUNTS[session] = count
            if count == 1:
                status = 500
                payload = {"error": {"message": "transient e2e failure"}}
            else:
                payload = completion("retry ok", finish_reason="stop")
        elif session == "sess-timeout":
            time.sleep(0.5)
            payload = completion("too late", finish_reason="stop")
        elif session == "sess-cancel":
            time.sleep(1.5)
            payload = completion("late cancel", finish_reason="stop")
        elif session == "sess-after-restart":
            payload = completion("restarted ok", finish_reason="stop")
        else:
            payload = completion("default ok", finish_reason="stop")

        if status == 200 and request.get("stream"):
            self.send_response(200)
            self.send_header("content-type", "text/event-stream")
            self.send_header("cache-control", "no-cache")
            self.send_header("connection", "close")
            self.end_headers()

            def send_chunk(delta, finish_reason=None, usage=None):
                chunk = {
                    "id": payload.get("id", "chatcmpl-e2e"),
                    "object": "chat.completion.chunk",
                    "created": payload.get("created", 1700000000),
                    "model": payload.get("model", "gpt-test"),
                    "choices": [
                        {
                            "index": 0,
                            "delta": delta,
                            "finish_reason": finish_reason,
                        }
                    ],
                }
                if usage is not None:
                    chunk["usage"] = usage
                event = "data: " + json.dumps(chunk, separators=(",", ":")) + "\n\n"
                self.wfile.write(event.encode("utf-8"))
                self.wfile.flush()

            choice = payload["choices"][0]
            message = choice["message"]
            content = message.get("content")
            if content:
                send_chunk({"role": "assistant", "content": content})
            for position, call in enumerate(message.get("tool_calls") or []):
                send_chunk(
                    {
                        "role": "assistant",
                        "tool_calls": [
                            {
                                "index": position,
                                "id": call.get("id"),
                                "type": "function",
                                "function": {
                                    "name": call.get("function", {}).get("name"),
                                    "arguments": call.get("function", {}).get("arguments", ""),
                                },
                            }
                        ],
                    }
                )
            send_chunk(
                {},
                finish_reason=choice.get("finish_reason") or "stop",
                usage=payload.get("usage"),
            )
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
            self.close_connection = True
            return

        data = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
server.daemon_threads = True
with open(PORT_FILE, "w", encoding="utf-8") as handle:
    handle.write(str(server.server_address[1]))
server.serve_forever()
PY

cat > "$RUN_DIR/check.py" <<'PY'
import json
import os
import re
import sys

UI_TOOLS = {"list", "click", "type", "scroll", "drag", "screenshot"}
BANANA_TOOLS = UI_TOOLS | {"clevis.discover", "clevis.describe", "clevis.invoke"}


class CheckFailure(Exception):
    def __init__(self, label, details):
        super().__init__(label)
        self.label = label
        self.details = details


def require(condition, label, details):
    if not condition:
        raise CheckFailure(label, details)


def load_json(path):
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


def load_capture(path):
    requests = []
    with open(path, encoding="utf-8") as handle:
        for lineno, line in enumerate(handle, 1):
            line = line.strip()
            if not line:
                continue
            try:
                requests.append(json.loads(line))
            except Exception as error:
                raise CheckFailure(
                    f"captured line {lineno} is not JSON",
                    {"error": str(error), "line": line[:500]},
                )
    return requests


def system_content(request):
    parts = []
    for message in request.get("messages") or []:
        if message.get("role") == "system":
            parts.append(str(message.get("content") or ""))
    return "\n".join(parts)


def request_session(request):
    match = re.search(r"Session:\s*(\S+)", system_content(request))
    return match.group(1) if match else None


def request_preset(request):
    match = re.search(r"Preset:\s*(\S+)", system_content(request))
    return match.group(1) if match else None


def request_tool_names(request):
    names = set()
    for tool in request.get("tools") or []:
        function = tool.get("function") or {}
        name = function.get("name")
        if name:
            names.add(name)
    return names


def by_session(requests, session):
    return [request for request in requests if request_session(request) == session]


def roles(history):
    return [entry.get("role") for entry in history.get("entries") or []]


def entry_content_json(entry):
    return json.loads(entry.get("content") or "")


def cmd_payload():
    response = json.load(sys.stdin)
    if not response.get("ok"):
        print(json.dumps(response, ensure_ascii=False, indent=2), file=sys.stderr)
        sys.exit(1)
    sys.stdout.write(response.get("payload", ""))


def check_multi(res, captured):
    run = load_json(os.path.join(res, "run-multi.json"))
    history = load_json(os.path.join(res, "hist-multi.json"))
    audit = load_json(os.path.join(res, "audit-multi.json"))
    banana = load_json(os.path.join(res, "banana-multi.json"))
    requests = by_session(captured, "sess-multi")
    bundle = {
        "run": run,
        "history": history,
        "audit": audit,
        "banana": banana,
        "captured": requests,
    }
    require(run.get("status") == "completed", "multi status completed", bundle)
    require(run.get("answer") == "clicked banana.button", "multi answer", bundle)
    require(run.get("steps") == 2, "multi steps 2", bundle)
    require(run.get("error") is None, "multi error empty", bundle)
    require(run.get("resumable") is False, "multi resumable false", bundle)
    require(run.get("preset") == "normal", "multi preset normal", bundle)
    actions = run.get("actions") or []
    require(
        any(
            action.get("kind") == "click" and action.get("target") == "banana.button"
            for action in actions
        ),
        "multi actions contain click banana.button",
        bundle,
    )
    events = run.get("events") or []
    event_types = [event.get("type") for event in events]
    for required_type in ("thinking", "flying", "acting", "idle"):
        require(required_type in event_types, f"multi events contain {required_type}", bundle)
    require(
        all(
            event.get("session_id") == "sess-multi" and event.get("preset") == "normal"
            for event in events
        ),
        "multi event scope metadata",
        bundle,
    )
    entries = history.get("entries") or []
    require(
        [entry.get("role") for entry in entries] == ["user", "assistant", "tool", "assistant"],
        "multi history roles",
        bundle,
    )
    require(
        all(entry.get("preset") == "normal" for entry in entries),
        "multi history preset normal",
        bundle,
    )
    assistant = entries[1]
    calls = assistant.get("tool_calls") or []
    require(
        len(calls) == 1
        and calls[0].get("id") == "call_click_1"
        and calls[0].get("name") == "click",
        "multi assistant tool_calls",
        bundle,
    )
    tool = entries[2]
    require(
        tool.get("tool_call_id") == "call_click_1"
        and tool.get("name") == "click"
        and tool.get("is_error") is False,
        "multi tool entry metadata",
        bundle,
    )
    parsed_tool = entry_content_json(tool)
    require(parsed_tool.get("ok") is True, "multi tool content ok true", bundle)
    require(entries[3].get("content") == "clicked banana.button", "multi final content", bundle)
    audit_events = audit.get("events") or []
    require(
        any(
            event.get("tool") == "click"
            and event.get("outcome") == "ok"
            and event.get("preset") == "normal"
            and event.get("error_code") is None
            for event in audit_events
        ),
        "multi audit click ok",
        bundle,
    )
    require(
        banana.get("state") == "idle"
        and banana.get("session_id") == "sess-multi"
        and banana.get("preset") == "normal",
        "multi banana status",
        bundle,
    )
    require(len(requests) == 2, "multi captured exactly 2 model requests", bundle)
    for request in requests:
        content = system_content(request)
        require(
            "Session: sess-multi" in content and "Preset: normal" in content,
            "multi captured system session/preset",
            bundle,
        )
        names = request_tool_names(request)
        require(names == UI_TOOLS, "multi captured tools are 6 UI tools", bundle)
        require(
            not any(name.startswith("clevis.") for name in names),
            "multi captured tools exclude clevis.*",
            bundle,
        )
    second_messages = requests[1].get("messages") or []
    require(
        any(
            message.get("role") == "assistant"
            and any(
                call.get("id") == "call_click_1"
                for call in (message.get("tool_calls") or [])
            )
            for message in second_messages
        ),
        "multi second request replays assistant tool_calls",
        bundle,
    )
    require(
        any(
            message.get("role") == "tool" and message.get("tool_call_id") == "call_click_1"
            for message in second_messages
        ),
        "multi second request includes tool result",
        bundle,
    )


def check_confirm(res, _captured):
    run = load_json(os.path.join(res, "run-confirm-pause.json"))
    history = load_json(os.path.join(res, "hist-confirm-pause.json"))
    audit = load_json(os.path.join(res, "audit-confirm-pause.json"))
    bundle = {"run": run, "history": history, "audit": audit}
    require(run.get("status") == "awaiting_confirmation", "confirm pause status", bundle)
    error = run.get("error") or {}
    require(error.get("code") == "CONFIRMATION_REQUIRED", "confirm pause error code", bundle)
    require(error.get("tool") == "type", "confirm pause error tool", bundle)
    pending = run.get("pending_confirmation") or []
    require(
        len(pending) == 1
        and pending[0].get("id") == "call_type_1"
        and pending[0].get("name") == "type",
        "confirm pause pending_confirmation",
        bundle,
    )
    require(run.get("resumable") is True, "confirm pause resumable", bundle)
    require(run.get("steps") == 1, "confirm pause steps 1", bundle)
    entries = history.get("entries") or []
    require(
        [entry.get("role") for entry in entries] == ["user", "assistant"],
        "confirm pause history roles",
        bundle,
    )
    calls = entries[1].get("tool_calls") or []
    require(
        any(call.get("id") == "call_type_1" and call.get("name") == "type" for call in calls),
        "confirm pause assistant tool_calls",
        bundle,
    )
    audit_events = audit.get("events") or []
    require(
        any(
            event.get("tool") == "type"
            and event.get("outcome") == "needs_confirmation"
            and event.get("error_code") == "CONFIRMATION_REQUIRED"
            and event.get("preset") == "normal"
            for event in audit_events
        ),
        "confirm pause audit needs_confirmation",
        bundle,
    )

    run2 = load_json(os.path.join(res, "run-confirm-resume.json"))
    history2 = load_json(os.path.join(res, "hist-confirm-resume.json"))
    audit2 = load_json(os.path.join(res, "audit-confirm-resume.json"))
    bundle2 = {"run": run2, "history": history2, "audit": audit2}
    require(run2.get("status") == "completed", "confirm resume status", bundle2)
    require(run2.get("answer") == "typed ok", "confirm resume answer", bundle2)
    require(run2.get("steps") == 1, "confirm resume steps 1", bundle2)
    require(
        (run2.get("pending_confirmation") or []) == [],
        "confirm resume pending_confirmation empty",
        bundle2,
    )
    entries2 = history2.get("entries") or []
    require(
        [entry.get("role") for entry in entries2] == ["user", "assistant", "tool", "assistant"],
        "confirm resume history roles",
        bundle2,
    )
    tool = entries2[2]
    require(tool.get("tool_call_id") == "call_type_1", "confirm resume tool id", bundle2)
    parsed_tool = entry_content_json(tool)
    require(parsed_tool.get("ok") is True, "confirm resume tool ok true", bundle2)
    require(entries2[3].get("content") == "typed ok", "confirm resume final content", bundle2)
    audit2_events = audit2.get("events") or []
    require(
        any(
            event.get("tool") == "type"
            and event.get("outcome") == "ok"
            and event.get("confirmed") is True
            and event.get("preset") == "normal"
            and event.get("error_code") is None
            for event in audit2_events
        ),
        "confirm resume audit ok confirmed",
        bundle2,
    )


def check_gateway_normal(res, captured):
    run = load_json(os.path.join(res, "run-gateway-normal.json"))
    history = load_json(os.path.join(res, "hist-gateway-normal.json"))
    audit = load_json(os.path.join(res, "audit-gateway-normal.json"))
    requests = by_session(captured, "sess-normal-gateway")
    bundle = {
        "run": run,
        "history": history,
        "audit": audit,
        "captured": requests,
    }
    require(run.get("status") == "denied", "gateway normal status denied", bundle)
    error = run.get("error") or {}
    require(error.get("code") == "TOOL_NOT_ALLOWED", "gateway normal error code", bundle)
    require(error.get("tool") == "clevis.discover", "gateway normal error tool", bundle)
    require(run.get("resumable") is True, "gateway normal resumable", bundle)
    entries = history.get("entries") or []
    require(
        [entry.get("role") for entry in entries] == ["user", "assistant", "tool"],
        "gateway normal history roles",
        bundle,
    )
    tool = entries[2]
    require(tool.get("is_error") is True, "gateway normal tool is_error", bundle)
    parsed_tool = entry_content_json(tool)
    require(
        (parsed_tool.get("error") or {}).get("code") == "TOOL_NOT_ALLOWED",
        "gateway normal tool error code",
        bundle,
    )
    audit_events = audit.get("events") or []
    require(
        any(
            event.get("tool") == "clevis.discover"
            and event.get("outcome") == "denied"
            and event.get("error_code") == "TOOL_NOT_ALLOWED"
            and event.get("preset") == "normal"
            for event in audit_events
        ),
        "gateway normal audit denied",
        bundle,
    )
    require(len(requests) == 1, "gateway normal captured one request", bundle)
    names = request_tool_names(requests[0])
    require(names == UI_TOOLS, "gateway normal tools 6 UI tools", bundle)
    require(
        not any(name.startswith("clevis.") for name in names),
        "gateway normal tools exclude clevis.*",
        bundle,
    )


def check_not_singleton(res, captured):
    run = load_json(os.path.join(res, "run-not-singleton.json"))
    history = load_json(os.path.join(res, "hist-not-singleton.json"))
    matching = [
        request
        for request in captured
        if "Session: sess-not-singleton" in system_content(request)
        or request_session(request) == "sess-not-singleton"
    ]
    bundle = {"run": run, "history": history, "captured": matching}
    require(run.get("status") == "denied", "not-singleton status denied", bundle)
    error = run.get("error") or {}
    require(error.get("code") == "TOOL_NOT_ALLOWED", "not-singleton error code", bundle)
    require(run.get("resumable") is False, "not-singleton resumable false", bundle)
    require((history.get("entries") or []) == [], "not-singleton history empty", bundle)
    require(not matching, "not-singleton never reaches mock model", bundle)


def check_banana(res, captured):
    run = load_json(os.path.join(res, "run-banana.json"))
    history = load_json(os.path.join(res, "hist-banana.json"))
    audit = load_json(os.path.join(res, "audit-banana.json"))
    requests = by_session(captured, "banana-singleton")
    bundle = {
        "run": run,
        "history": history,
        "audit": audit,
        "captured": requests,
    }
    require(run.get("status") == "error", "banana status error", bundle)
    error = run.get("error") or {}
    require(error.get("code") == "GATEWAY_UNAVAILABLE", "banana error code", bundle)
    require(error.get("tool") == "clevis.discover", "banana error tool", bundle)
    require(run.get("preset") == "banana", "banana response preset", bundle)
    require(run.get("resumable") is True, "banana resumable", bundle)
    events = run.get("events") or []
    require(events, "banana events non-empty", bundle)
    require(
        all(
            event.get("session_id") == "banana-singleton" and event.get("preset") == "banana"
            for event in events
        ),
        "banana event scope metadata",
        bundle,
    )
    entries = history.get("entries") or []
    require(entries, "banana history non-empty", bundle)
    require(
        all(entry.get("preset") == "banana" for entry in entries),
        "banana history preset banana",
        bundle,
    )
    require(
        [entry.get("role") for entry in entries] == ["user", "assistant", "tool"],
        "banana history roles",
        bundle,
    )
    parsed_tool = entry_content_json(entries[2])
    require(
        (parsed_tool.get("error") or {}).get("code") == "GATEWAY_UNAVAILABLE",
        "banana tool error code",
        bundle,
    )
    audit_events = audit.get("events") or []
    require(
        any(
            event.get("preset") == "banana"
            and event.get("error_code") == "GATEWAY_UNAVAILABLE"
            for event in audit_events
        ),
        "banana audit gateway unavailable",
        bundle,
    )
    require(len(requests) == 1, "banana captured one request", bundle)
    request = requests[0]
    content = system_content(request)
    require(
        "Session: banana-singleton" in content and "Preset: banana" in content,
        "banana system session/preset",
        bundle,
    )
    message = str(error.get("message") or "")
    require(
        "missing dependency" in message and "/common/clevis-gateway" in message,
        "banana missing dependency error message",
        bundle,
    )
    names = request_tool_names(request)
    require(names == UI_TOOLS, "banana captured tools 6 UI-only while gateway missing", bundle)
    require(
        not any(name.startswith("clevis.") for name in names),
        "banana captured withholds clevis.* until gateway is available",
        bundle,
    )


def check_deny(res, captured):
    run = load_json(os.path.join(res, "run-deny.json"))
    history = load_json(os.path.join(res, "hist-deny.json"))
    audit = load_json(os.path.join(res, "audit-deny.json"))
    bundle = {"run": run, "history": history, "audit": audit, "captured": captured}
    require(run.get("status") == "denied", "deny status denied", bundle)
    error = run.get("error") or {}
    require(error.get("code") == "DENIED", "deny error code", bundle)
    require(error.get("tool") == "click", "deny error tool", bundle)
    require(run.get("resumable") is True, "deny resumable", bundle)
    entries = history.get("entries") or []
    require(
        [entry.get("role") for entry in entries] == ["user", "assistant", "tool"],
        "deny history roles",
        bundle,
    )
    tool = entries[2]
    require(tool.get("is_error") is True, "deny tool is_error", bundle)
    parsed_tool = entry_content_json(tool)
    require(
        (parsed_tool.get("error") or {}).get("code") == "DENIED",
        "deny tool error code",
        bundle,
    )
    audit_events = audit.get("events") or []
    require(
        any(
            event.get("tool") == "click"
            and event.get("outcome") == "denied"
            and event.get("error_code") == "DENIED"
            for event in audit_events
        ),
        "deny audit denied",
        bundle,
    )


def check_isolation(res, captured):
    run = load_json(os.path.join(res, "run-isolation.json"))
    history = load_json(os.path.join(res, "hist-isolation.json"))
    baseline = load_json(os.path.join(res, "hist-multi.json"))
    again = load_json(os.path.join(res, "hist-multi-again.json"))
    requests = by_session(captured, "sess-isolation")
    bundle = {
        "run": run,
        "history": history,
        "baseline_multi": baseline,
        "again_multi": again,
        "captured": requests,
    }
    require(run.get("status") == "completed", "isolation status completed", bundle)
    require(run.get("answer") == "isolation ok", "isolation answer", bundle)
    entries = history.get("entries") or []
    require(len(entries) == 2, "isolation history has 2 entries", bundle)
    require(
        [entry.get("role") for entry in entries] == ["user", "assistant"],
        "isolation history roles",
        bundle,
    )
    history_text = json.dumps(entries, ensure_ascii=False)
    for needle in (
        "clicked banana.button",
        "E2E click banana.button",
        "sess-multi",
    ):
        require(needle not in history_text, f"isolation history excludes {needle}", bundle)
    require(requests, "isolation captured requests present", bundle)
    for request in requests:
        messages_text = json.dumps(request.get("messages") or [], ensure_ascii=False)
        for needle in (
            "clicked banana.button",
            "E2E click banana.button",
            "sess-multi",
        ):
            require(
                needle not in messages_text,
                f"isolation request excludes {needle}",
                bundle,
            )
    baseline_entries = baseline.get("entries") or []
    again_entries = again.get("entries") or []
    require(len(baseline_entries) == 4, "isolation baseline multi history 4", bundle)
    require(again_entries == baseline_entries, "isolation multi history unchanged", bundle)


def check_retry(res, captured):
    run = load_json(os.path.join(res, "run-retry.json"))
    requests = by_session(captured, "sess-retry")
    bundle = {"run": run, "captured": requests}
    require(run.get("status") == "completed", "retry status completed", bundle)
    require(run.get("answer") == "retry ok", "retry answer", bundle)
    require(len(requests) == 2, "retry captured exactly 2 requests", bundle)


def check_timeout(res, _captured):
    run = load_json(os.path.join(res, "run-timeout.json"))
    history = load_json(os.path.join(res, "hist-timeout.json"))
    bundle = {"run": run, "history": history}
    require(run.get("status") == "timeout", "timeout status", bundle)
    error = run.get("error") or {}
    require(error.get("code") == "TIMEOUT", "timeout error code", bundle)
    require(run.get("resumable") is True, "timeout resumable", bundle)
    entries = history.get("entries") or []
    require(len(entries) == 1, "timeout history only user entry", bundle)
    require(entries[0].get("role") == "user", "timeout history user role", bundle)


def check_cancel(res, _captured):
    run = load_json(os.path.join(res, "run-cancel.json"))
    history = load_json(os.path.join(res, "hist-cancel.json"))
    bundle = {"run": run, "history": history}
    require(run.get("status") == "cancelled", "cancel status", bundle)
    error = run.get("error") or {}
    require(error.get("code") == "CANCELLED", "cancel error code", bundle)
    require(run.get("resumable") is True, "cancel resumable", bundle)
    require(run.get("steps") == 1, "cancel steps 1", bundle)
    entries = history.get("entries") or []
    require(len(entries) == 1, "cancel history only user entry", bundle)
    require(entries[0].get("role") == "user", "cancel history user role", bundle)


def check_restart(res, captured):
    baseline = load_json(os.path.join(res, "hist-multi.json"))
    restarted = load_json(os.path.join(res, "hist-multi-restart.json"))
    run = load_json(os.path.join(res, "run-after-restart.json"))
    requests = by_session(captured, "sess-after-restart")
    bundle = {
        "baseline_multi": baseline,
        "restarted_multi": restarted,
        "run": run,
        "captured": requests,
    }
    baseline_entries = baseline.get("entries") or []
    restarted_entries = restarted.get("entries") or []
    require(len(baseline_entries) == 4, "restart baseline history 4", bundle)
    require(restarted_entries == baseline_entries, "restart history identical", bundle)
    require(run.get("status") == "completed", "after-restart status", bundle)
    require(run.get("answer") == "restarted ok", "after-restart answer", bundle)
    require(requests, "after-restart captured request present", bundle)
    for request in requests:
        content = system_content(request)
        require(
            "Session: sess-after-restart" in content and "Preset: normal" in content,
            "after-restart system session/preset",
            bundle,
        )


CHECKS = {
    "multi": check_multi,
    "confirm": check_confirm,
    "gateway-normal": check_gateway_normal,
    "not-singleton": check_not_singleton,
    "banana": check_banana,
    "deny": check_deny,
    "isolation": check_isolation,
    "retry": check_retry,
    "timeout": check_timeout,
    "cancel": check_cancel,
    "restart": check_restart,
}


def main():
    if len(sys.argv) >= 2 and sys.argv[1] == "payload":
        cmd_payload()
        return
    if len(sys.argv) < 4:
        print("usage: check.py payload | check.py <scenario> <res-dir> <capture>", file=sys.stderr)
        sys.exit(2)
    scenario = sys.argv[1]
    res_dir = sys.argv[2]
    capture_path = sys.argv[3]
    try:
        captured = load_capture(capture_path)
        CHECKS[scenario](res_dir, captured)
    except CheckFailure as failure:
        print(f"ASSERT FAILED [{scenario}]: {failure.label}", file=sys.stderr)
        print(
            json.dumps(failure.details, ensure_ascii=False, indent=2, default=str),
            file=sys.stderr,
        )
        sys.exit(1)
    except Exception as error:
        print(f"CHECK ERROR [{scenario}]: {error}", file=sys.stderr)
        import traceback

        traceback.print_exc()
        sys.exit(1)
    print(f"ok: {scenario}")


main()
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

call_payload() {
  local service="$1" method="$2" payload="$3" out="$4"
  local raw="$RUN_DIR/.raw.json"
  local err="$RUN_DIR/.call.err"
  if ! "$CLEVIS" call "$service" "$method" --payload "$payload" --socket "$SOCK" \
      > "$raw" 2> "$err"; then
    echo "CLEVIS call failed: $service $method payload=$payload" >&2
    cat "$raw" >&2 || true
    cat "$err" >&2 || true
    exit 1
  fi
  if ! python3 "$RUN_DIR/check.py" payload < "$raw" > "$out"; then
    echo "payload extraction failed: $service $method" >&2
    cat "$raw" >&2
    exit 1
  fi
}

run_runtime() {
  local payload="$1" out="$2"
  call_payload /agent/runtime run "$payload" "$out"
}

context_history() {
  local session="$1" out="$2"
  call_payload /agent/context history "{\"session_id\":\"$session\"}" "$out"
}

tools_audit() {
  local session="$1" out="$2"
  call_payload /agent/tools audit "{\"session_id\":\"$session\"}" "$out"
}

check_scenario() {
  local name="$1"
  python3 "$RUN_DIR/check.py" "$name" "$RES" "$CAPTURE"
}

python3 "$RUN_DIR/mock_server.py" "$RUN_DIR/http.port" "$CAPTURE" \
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

cat > "$RUN_DIR/ui-config.json" <<'EOF'
{"adapter":"memory"}
EOF

cat > "$RUN_DIR/model-config.json" <<EOF
{
  "kind": "openai_chat_completions",
  "base_url": "http://127.0.0.1:$PORT/v1",
  "api_key": "e2e-test-key",
  "model": "gpt-test",
  "retry": {"max_retries": 1, "initial_backoff_ms": 1, "max_backoff_ms": 5},
  "timeout_ms": 10000
}
EOF

grant_all() {
  "$CLEVIS" grant ui-bridge /ui --socket "$SOCK" >/dev/null
  "$CLEVIS" grant cli /agent --socket "$SOCK" >/dev/null
  "$CLEVIS" grant cli /ui --socket "$SOCK" >/dev/null
  for pair in \
    "agent-context:/common/storage" \
    "agent-workspace:/common/storage" \
    "agent-tools:/agent/ui" \
    "agent-tools:/common/clevis-gateway" \
    "agent-ui:/ui/render/r-gpui" \
    "agent-runtime:/agent/context" \
    "agent-runtime:/agent/model" \
    "agent-runtime:/agent/tools" \
    "agent-runtime:/ui/agent-banana-state" \
    "agent-runtime:/agent/runtime" \
    "agent-banana:/agent/runtime" \
    "agent-banana:/agent/context" \
    "agent-banana:/agent/workspace" \
    "agent-banana:/ui/agent-banana-state" \
    "agent-banana:/ui/bridge" \
    \
    "agent-banana:/common/storage" \
    "agent-model:/common/storage" \
    "agent-model:/ui/agent-banana-state"; do
    local plugin="${pair%%:*}"
    local target="${pair#*:}"
    local grant
    grant="$("$CLEVIS" grant "$plugin" "$target" --socket "$SOCK")"
    assert_contains "$grant" '"effective":true' "grant $plugin $target"
  done
}

start_host

echo "== runtime e2e 0: load plugins, grants and configure adapters =="
SNAP="$("$CLEVIS" snapshot --socket "$SOCK")"
for plugin in nexusdb cli-control storage ui-bridge agent-context agent-model \
              agent-ui agent-tools agent-runtime agent-workspace agent-banana-state \
              agent-banana; do
  assert_contains "$SNAP" "\"plugin_id\":\"$plugin\"" "snapshot plugin $plugin"
done

grant_all

UI_SET="$("$CLEVIS" config set agent-ui --file "$RUN_DIR/ui-config.json" --socket "$SOCK")"
assert_contains "$UI_SET" '"saved":true' "agent-ui config saved"
assert_contains "$UI_SET" '"applied":true' "agent-ui config applied"
assert_contains "$UI_SET" '"status":"committed"' "agent-ui reload committed"

MODEL_SET="$("$CLEVIS" config set agent-model --file "$RUN_DIR/model-config.json" --socket "$SOCK")"
assert_contains "$MODEL_SET" '"saved":true' "agent-model config saved"
assert_contains "$MODEL_SET" '"applied":true' "agent-model config applied"
assert_contains "$MODEL_SET" '"status":"committed"' "agent-model reload committed"

echo "== runtime e2e A: multi-turn tool loop (sess-multi) =="
run_runtime '{"session_id":"sess-multi","goal":"E2E click banana.button","confirmed":false}' \
  "$RES/run-multi.json"
context_history sess-multi "$RES/hist-multi.json"
tools_audit sess-multi "$RES/audit-multi.json"
call_payload /ui/agent-banana status '{}' "$RES/banana-multi.json"
check_scenario multi

echo "== runtime e2e B: confirmation pause/resume (sess-confirm) =="
run_runtime '{"session_id":"sess-confirm","goal":"E2E type into banana.input","confirmed":false}' \
  "$RES/run-confirm-pause.json"
context_history sess-confirm "$RES/hist-confirm-pause.json"
tools_audit sess-confirm "$RES/audit-confirm-pause.json"
run_runtime '{"session_id":"sess-confirm","resume":true,"confirmed":true}' \
  "$RES/run-confirm-resume.json"
context_history sess-confirm "$RES/hist-confirm-resume.json"
tools_audit sess-confirm "$RES/audit-confirm-resume.json"
check_scenario confirm

echo "== runtime e2e C: normal preset rejects clevis.* (sess-normal-gateway) =="
run_runtime '{"session_id":"sess-normal-gateway","goal":"E2E gateway attempt","confirmed":false}' \
  "$RES/run-gateway-normal.json"
context_history sess-normal-gateway "$RES/hist-gateway-normal.json"
tools_audit sess-normal-gateway "$RES/audit-gateway-normal.json"
check_scenario gateway-normal

echo "== runtime e2e D: non-singleton session cannot use banana preset =="
set +e
"$CLEVIS" call /agent/runtime run --socket "$SOCK" \
  --payload '{"session_id":"sess-not-singleton","goal":"E2E should reject","confirmed":false,"preset":"banana"}' \
  > "$RUN_DIR/.raw.json" 2> "$RUN_DIR/.call.err"
NOT_SINGLETON_RC=$?
set -e
if [ "$NOT_SINGLETON_RC" -ne 0 ]; then
  echo "run for sess-not-singleton returned an RPC error instead of a denied response" >&2
  cat "$RUN_DIR/.raw.json" >&2 || true
  cat "$RUN_DIR/.call.err" >&2 || true
  exit 1
fi
python3 "$RUN_DIR/check.py" payload < "$RUN_DIR/.raw.json" > "$RES/run-not-singleton.json"
context_history sess-not-singleton "$RES/hist-not-singleton.json"
check_scenario not-singleton

echo "== runtime e2e E: banana singleton scope and GATEWAY_UNAVAILABLE =="
run_runtime '{"session_id":"banana-singleton","goal":"E2E banana discover","confirmed":false,"preset":"banana"}' \
  "$RES/run-banana.json"
context_history banana-singleton "$RES/hist-banana.json"
tools_audit banana-singleton "$RES/audit-banana.json"
check_scenario banana

echo "== runtime e2e F: tool denial propagates into context (sess-deny) =="
run_runtime '{"session_id":"sess-deny","goal":"E2E click missing","confirmed":false}' \
  "$RES/run-deny.json"
context_history sess-deny "$RES/hist-deny.json"
tools_audit sess-deny "$RES/audit-deny.json"
check_scenario deny

echo "== runtime e2e G: session isolation (sess-isolation) =="
run_runtime '{"session_id":"sess-isolation","goal":"E2E isolation","confirmed":false}' \
  "$RES/run-isolation.json"
context_history sess-isolation "$RES/hist-isolation.json"
context_history sess-multi "$RES/hist-multi-again.json"
check_scenario isolation

echo "== runtime e2e H: provider retry (sess-retry) =="
run_runtime '{"session_id":"sess-retry","goal":"E2E retry","confirmed":false}' \
  "$RES/run-retry.json"
check_scenario retry

echo "== runtime e2e I: runtime deadline timeout (sess-timeout) =="
run_runtime '{"session_id":"sess-timeout","goal":"E2E timeout","confirmed":false,"timeout_ms":150}' \
  "$RES/run-timeout.json"
context_history sess-timeout "$RES/hist-timeout.json"
check_scenario timeout

echo "== runtime e2e J: cancel while model call is in flight (sess-cancel) =="
# The Clevis host control loop accepts one connection at a time, so a blocking
# `run` call would occupy the host thread and prevent a second `cancel` call
# from ever reaching the runtime plugin pool. Start the same run through the
# runtime plugin's `run_async` host-task entry (host.invoke_async), which keeps
# the control loop free so `/agent/runtime cancel` can be delivered to the
# second pool instance while the first is blocked in the model HTTP call.
call_payload /agent/runtime run_async \
  '{"session_id":"sess-cancel","goal":"E2E cancel","confirmed":false,"timeout_ms":10000}' \
  "$RES/cancel-start.json"
TASK_ID="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["task_id"])' "$RES/cancel-start.json")"

cancel_fired=0
for _ in $(seq 1 30); do
  if "$CLEVIS" call /agent/runtime cancel --payload '{"session_id":"sess-cancel"}' --socket "$SOCK" \
      > "$RES/cancel-poll.json" 2> "$RES/cancel-poll.err"; then
    if python3 "$RUN_DIR/check.py" payload < "$RES/cancel-poll.json" \
        > "$RES/cancel-poll-payload.json" 2>/dev/null \
        && python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); sys.exit(0 if d.get("cancelled") is True else 1)' \
          "$RES/cancel-poll-payload.json"; then
      cancel_fired=1
      break
    fi
  fi
  sleep 0.1
done

if [ "$cancel_fired" -ne 1 ]; then
  echo "ASSERT FAILED [cancel]: /agent/runtime cancel did not report cancelled=true within 3s" >&2
  echo "--- cancel start ---" >&2
  cat "$RES/cancel-start.json" 2>/dev/null >&2 || true
  echo "--- cancel poll output ---" >&2
  cat "$RES/cancel-poll-payload.json" 2>/dev/null >&2 || true
  cat "$RES/cancel-poll.json" 2>/dev/null >&2 || true
  cat "$RES/cancel-poll.err" 2>/dev/null >&2 || true
  if "$CLEVIS" call /agent/runtime await_run --payload "{\"task_id\":$TASK_ID}" --socket "$SOCK" \
      > "$RES/cancel-raw.json" 2> "$RES/cancel-run.err"; then
    python3 "$RUN_DIR/check.py" payload < "$RES/cancel-raw.json" > "$RES/run-cancel.json" 2>/dev/null || true
    echo "--- run response ---" >&2
    cat "$RES/run-cancel.json" 2>/dev/null >&2 || true
  fi
  exit 1
fi

# Collect the background run response into a file, then wait for it.
"$CLEVIS" call /agent/runtime await_run --payload "{\"task_id\":$TASK_ID}" --socket "$SOCK" \
  > "$RES/cancel-raw.json" 2> "$RES/cancel-run.err" &
CANCEL_BG_PID=$!
wait "$CANCEL_BG_PID"
CANCEL_BG_PID=""
if ! python3 "$RUN_DIR/check.py" payload < "$RES/cancel-raw.json" > "$RES/run-cancel.json"; then
  echo "background await_run failed" >&2
  cat "$RES/cancel-raw.json" >&2 || true
  cat "$RES/cancel-run.err" >&2 || true
  exit 1
fi
context_history sess-cancel "$RES/hist-cancel.json"
check_scenario cancel

echo "== runtime e2e K: history persists across host restart =="
stop_host
start_host
# Internal caller grants (cli) are runtime-only in Clevis; plugin grants and
# plugin configs are persisted and should be restored by the host.
"$CLEVIS" grant cli /agent --socket "$SOCK" >/dev/null
"$CLEVIS" grant cli /ui --socket "$SOCK" >/dev/null
context_history sess-multi "$RES/hist-multi-restart.json"
run_runtime '{"session_id":"sess-after-restart","goal":"E2E after restart","confirmed":false}' \
  "$RES/run-after-restart.json"
check_scenario restart

stop_host
echo "e2e-runtime: ok"