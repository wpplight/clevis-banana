#!/usr/bin/env bash
# Deterministic streaming/reasoning/tool-trajectory e2e with a local mock
# OpenAI-compatible SSE server plus the real Clevis host and GPUI renderer.
#
# Requires CLEVIS_ROOT with release binaries, X11 DISPLAY, python3 and release
# plugin binaries built from this worktree.
#
# Covers: immediate optimistic user echo + Working indicator timing, multiple
# incrementally growing streaming reasoning/text frames, in-flight tool call
# trajectory (name/arguments/status/duration/result), persisted reasoning and
# tool trajectory in /agent/context and restored UI history, failure placeholder
# cleanup + error card, and cancellation placeholder cleanup.
set -eo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if [ -z "$CLEVIS_ROOT" ]; then
  echo "CLEVIS_ROOT is not set; point it at a Clevis checkout with release binaries" >&2
  exit 1
fi
if [ -z "$OUT_DIR" ]; then
  OUT_DIR="$ROOT/artifacts/chat-stream"
fi
if [ -z "$RUN_DIR" ]; then
  RUN_DIR="$ROOT/.clevis-chat-stream-e2e"
fi

CLEVIS="$CLEVIS_ROOT/target/release/clevis"
HOST="$CLEVIS_ROOT/target/release/clevis-host"

if [ ! -x "$CLEVIS" ] || [ ! -x "$HOST" ]; then
  echo "missing Clevis binaries under $CLEVIS_ROOT/target/release" >&2
  exit 1
fi
if [ -z "$DISPLAY" ]; then
  echo "DISPLAY is not set; the r-gpui renderer needs X11" >&2
  exit 1
fi
if ! command -v python3 >/dev/null 2>&1; then
  echo "python3 is required" >&2
  exit 1
fi

unset WAYLAND_DISPLAY
rm -rf "$RUN_DIR" "$OUT_DIR"
mkdir -p "$OUT_DIR" "$RUN_DIR/plugins/ui/ui-bridge" \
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
  ln -sf "$ROOT/target/release/libclevis_agent_$name.so" "$RUN_DIR/plugins/agent/$name/"
done
mkdir -p "$RUN_DIR/plugins/agent/banana-state"
cp "plugins/agent/banana-state/plugin.clevis" "$RUN_DIR/plugins/agent/banana-state/"
ln -sf "$ROOT/target/release/libclevis_agent_banana_state.so" "$RUN_DIR/plugins/agent/banana-state/"

cat > "$RUN_DIR/clevis.conf" <<EOF
plugin_dir $RUN_DIR/plugins
data_dir $RUN_DIR/data
control_socket $RUN_DIR/control.sock
db_shards 1
retire_delay_ms 400
drain_timeout_ms 2000
EOF

cleanup() {
  if [ -f "$RUN_DIR/host.pid" ]; then
    kill "$(cat "$RUN_DIR/host.pid")" 2>/dev/null || true
    wait "$(cat "$RUN_DIR/host.pid")" 2>/dev/null || true
  fi
  if [ -z "$CLEVIS_CHAT_STREAM_E2E_KEEP" ]; then
    rm -rf "$RUN_DIR"
  else
    echo "kept run dir: $RUN_DIR" >&2
  fi
}
trap cleanup EXIT

python3 - "$CLEVIS" "$HOST" "$RUN_DIR" "$OUT_DIR" <<'PY'
import json
import os
import shutil
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from PIL import Image, ImageChops

CLEVIS, HOST, RUN_DIR, OUT_DIR = sys.argv[1:5]
SOCK = os.path.join(RUN_DIR, "control.sock")
CONF = os.path.join(RUN_DIR, "clevis.conf")
LOG = os.path.join(OUT_DIR, "host.log")
PID_FILE = os.path.join(RUN_DIR, "host.pid")
host = None


def save_json(name, value):
    path = os.path.join(OUT_DIR, name)
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(value, handle, ensure_ascii=False, indent=2)
    return path


def call_raw(service, method, payload=None):
    cmd = [CLEVIS, "call", service, method, "--socket", SOCK]
    if payload is not None:
        cmd += ["--payload", json.dumps(payload, ensure_ascii=False, separators=(",", ":"))]
    return subprocess.run(cmd, text=True, capture_output=True)


def parse_call(result):
    if result.returncode != 0:
        raise AssertionError(
            f"clevis call failed ({result.returncode}): {result.stdout} {result.stderr}"
        )
    outer = json.loads(result.stdout)
    assert outer.get("ok") is True, outer
    payload = outer.get("payload", "")
    if isinstance(payload, str):
        if payload == "":
            return None
        try:
            return json.loads(payload)
        except json.JSONDecodeError:
            return payload
    return payload


def call(service, method, payload=None):
    return parse_call(call_raw(service, method, payload))


# --- mock OpenAI-compatible SSE server ------------------------------------

TOOL_REASONING = "I will inspect the visible UI elements first. "
TOOL_REASONING_MORE = "Calling the list tool now."
FINAL_REASONING = "Now I have the element list. "
FINAL_REASONING_MORE = "Writing the final answer."
FINAL_PARTS = ["Mock streaming ", "answer grows ", "frame by frame."]
CANCEL_REASONING = ["Slow reasoning one. ", "Slow reasoning two. ", "Slow reasoning three."]


def chunk(delta, finish=None, usage=None):
    obj = {
        "id": "mock-chat-1",
        "object": "chat.completion.chunk",
        "model": "mock-sse",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    }
    if usage is not None:
        obj["usage"] = usage
    return obj


class MockHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_args):
        return

    def do_POST(self):
        length = int(self.headers.get("content-length", "0"))
        body = json.loads(self.rfile.read(length) or b"{}")
        messages = body.get("messages") or []
        user_goals = [
            str(message.get("content") or "")
            for message in messages
            if message.get("role") == "user"
        ]
        goal = user_goals[-1] if user_goals else ""
        has_tool_result = any(message.get("role") == "tool" for message in messages)
        if "FAIL_CASE" in goal:
            payload = json.dumps(
                {
                    "error": {
                        "message": "mock provider rejected the request",
                        "type": "invalid_request_error",
                        "code": "mock_failed",
                    }
                }
            ).encode()
            self.send_response(400)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        if "CANCEL_CASE" in goal:
            self.send_sse(
                [(0.0, chunk({"reasoning_content": CANCEL_REASONING[0]})),
                 (0.8, chunk({"reasoning_content": CANCEL_REASONING[1]})),
                 (0.8, chunk({"reasoning_content": CANCEL_REASONING[2]})),
                 (0.8, chunk({"content": "late answer"}))]
                + [(0.2, chunk({}, "stop", {"prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8}))]
            )
            return
        if "STREAM_CASE" in goal and not has_tool_result:
            self.send_sse(
                [(0.0, chunk({"reasoning_content": TOOL_REASONING})),
                 (0.28, chunk({"reasoning_content": TOOL_REASONING_MORE})),
                 (
                     0.28,
                     chunk(
                         {
                             "tool_calls": [
                                 {
                                     "index": 0,
                                     "id": "call_mock_1",
                                     "type": "function",
                                     "function": {"name": "list", "arguments": "{}"},
                                 }
                             ]
                         }
                     ),
                 ),
                 (0.2, chunk({}, "tool_calls", {"prompt_tokens": 11, "completion_tokens": 4, "total_tokens": 15}))]
            )
            return
        chunks = [
            (0.0, chunk({"reasoning_content": FINAL_REASONING})),
            (0.28, chunk({"reasoning_content": FINAL_REASONING_MORE})),
        ]
        for index, part in enumerate(FINAL_PARTS):
            chunks.append((0.3 if index == 0 else 0.24, chunk({"content": part})))
        chunks.append(
            (
                0.2,
                chunk({}, "stop", {"prompt_tokens": 20, "completion_tokens": 9, "total_tokens": 29}),
            )
        )
        self.send_sse(chunks)

    def send_sse(self, chunks):
        self.send_response(200)
        self.send_header("content-type", "text/event-stream; charset=utf-8")
        self.send_header("connection", "close")
        self.end_headers()
        for delay, obj in chunks:
            if delay:
                time.sleep(delay)
            try:
                self.wfile.write(b"data: " + json.dumps(obj, separators=(",", ":")).encode() + b"\n\n")
                self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError):
                return
        try:
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            pass
        self.close_connection = True


mock_server = ThreadingHTTPServer(("127.0.0.1", 0), MockHandler)
mock_port = mock_server.server_address[1]
mock_thread = threading.Thread(target=mock_server.serve_forever, daemon=True)
mock_thread.start()


# --- host helpers ---------------------------------------------------------

def start_host():
    global host
    for path in [SOCK, SOCK + ".token"]:
        try:
            os.unlink(path)
        except FileNotFoundError:
            pass
    env = os.environ.copy()
    env["CLEVIS_MOCK_SSE_KEY"] = "local-mock-placeholder"
    env["DISPLAY"] = os.environ.get("DISPLAY", ":0")
    env.pop("WAYLAND_DISPLAY", None)
    with open(LOG, "ab") as log:
        host = subprocess.Popen(
            [HOST, "serve", "--config", CONF],
            stdout=log,
            stderr=subprocess.STDOUT,
            env=env,
        )
    with open(PID_FILE, "w", encoding="utf-8") as handle:
        handle.write(str(host.pid))
    deadline = time.time() + 15
    while time.time() < deadline:
        if os.path.exists(SOCK):
            return
        if host.poll() is not None:
            raise AssertionError(f"host exited early; see {LOG}")
        time.sleep(0.1)
    raise AssertionError(f"host did not open {SOCK}; see {LOG}")


def stop_host():
    global host
    if host is None:
        return
    if host.poll() is None:
        host.terminate()
        try:
            host.wait(timeout=5)
        except subprocess.TimeoutExpired:
            host.kill()
            host.wait(timeout=5)
    host = None


def grant(plugin, target):
    result = subprocess.run(
        [CLEVIS, "grant", plugin, target, "--socket", SOCK],
        text=True,
        capture_output=True,
    )
    assert result.returncode == 0 and '"effective":true' in result.stdout, (
        plugin,
        target,
        result.stdout,
        result.stderr,
    )


GRANTS = [
    ("ui-bridge", "/ui"),
    ("cli", "/agent"),
    ("cli", "/ui"),
    ("agent-tools", "/agent/ui"),
    ("agent-ui", "/ui/render/r-gpui"),
    ("agent-tools", "/common/clevis-gateway"),
    ("agent-context", "/common/storage"),
    ("agent-workspace", "/common/storage"),
    ("agent-runtime", "/agent/context"),
    ("agent-runtime", "/agent/model"),
    ("agent-runtime", "/agent/tools"),
    ("agent-runtime", "/ui/agent-banana-state"),
    ("agent-banana", "/agent/runtime"),
    ("agent-banana", "/agent/context"),
    ("agent-banana", "/agent/workspace"),
    ("agent-banana", "/ui/agent-banana-state"),
    ("agent-banana", "/ui/bridge"),
    ("agent-banana", "/agent/model"),
    ("agent-banana", "/common/storage"),
    ("agent-model", "/common/storage"),
    ("agent-model", "/ui/agent-banana-state"),
]


def grant_all():
    for plugin, target in GRANTS:
        grant(plugin, target)


def reload_agent_plugins():
    for name in ["context", "model", "ui", "tools", "runtime", "workspace", "banana-state", "banana"]:
        result = subprocess.run(
            [CLEVIS, "plugin", "reload", f"agent-{name}", "--socket", SOCK],
            text=True,
            capture_output=True,
        )
        assert result.returncode == 0, (name, result.stdout, result.stderr)


def configure_model():
    config = {
        "kind": "openai_chat_completions",
        "base_url": f"http://127.0.0.1:{mock_port}/v1",
        "model": "mock-sse",
        "api_key_env": "CLEVIS_MOCK_SSE_KEY",
        "timeout_ms": 30000,
        "connect_timeout_ms": 3000,
        "retry": {"max_retries": 0},
        "defaults": {"reasoning": {"effort": "max"}},
    }
    save_json("model-config.json", config)
    result = subprocess.run(
        [
            CLEVIS,
            "config",
            "set",
            "agent-model",
            "--json",
            json.dumps(config, separators=(",", ":")),
            "--socket",
            SOCK,
        ],
        text=True,
        capture_output=True,
    )
    assert result.returncode == 0, (result.stdout, result.stderr)


def wait_renderer_ready():
    deadline = time.time() + 20
    while time.time() < deadline:
        result = call_raw("/ui/render/r-gpui", "info")
        if result.returncode == 0:
            try:
                info = parse_call(result)
                if info.get("ui_running") is True:
                    return info
            except Exception:
                pass
        time.sleep(0.1)
    raise AssertionError(f"r-gpui never became ready; see {LOG}")


def sync_bridge():
    return call("/ui/bridge", "sync", {})


def require_surface(sync, surface_id, owner="agent-banana"):
    for surface in sync.get("surfaces", []):
        contribution = surface.get("contribution") or {}
        if surface.get("owner") == owner and contribution.get("surface_id") == surface_id:
            return surface
    raise AssertionError(f"surface {surface_id} missing")


def walk_nodes(node):
    yield node
    for child in node.get("children", []) or []:
        yield from walk_nodes(child)


def find_node(surface, node_id):
    for node in walk_nodes(surface["contribution"]["root"]):
        if node.get("id") == node_id:
            return node
    return None


def node_field(surface, node_id, field="text"):
    node = find_node(surface, node_id)
    if node is None:
        raise AssertionError(f"node {node_id} missing in {surface['contribution']['surface_id']}")
    return node.get(field)


def payload_text(surface):
    return json.dumps(surface["contribution"], ensure_ascii=False)


def bridge_action(surface_id, node_id, action, value=None, include_value=False):
    last = None
    for _ in range(30):
        sync = sync_bridge()
        surface = require_surface(sync, surface_id)
        payload = {
            "bridge_id": sync["bridge_id"],
            "owner": "agent-banana",
            "surface_id": surface_id,
            "seq": surface["seq"],
            "node_id": node_id,
            "action": action,
        }
        if include_value:
            payload["value"] = value
        result = call_raw("/ui/bridge", "action", payload)
        if result.returncode == 0:
            return parse_call(result)
        text = (result.stdout or "") + (result.stderr or "")
        last = text
        if "STALE_SURFACE" in text or "STALE_BRIDGE" in text or "not an actionable" in text:
            time.sleep(0.05)
            continue
        raise AssertionError(f"bridge action failed: {text}")
    raise AssertionError(f"bridge action kept failing: {last}")


def banana_status():
    return call("/ui/agent-banana", "status", {})


def history(session_id="banana-singleton"):
    return call("/agent/context", "history", {"session_id": session_id})["entries"]


def wait_renderer_synced(surface_id, min_seq, timeout=3):
    deadline = time.time() + timeout
    while time.time() < deadline:
        result = call_raw("/ui/render/r-gpui", "elements")
        if result.returncode == 0:
            try:
                elements = parse_call(result).get("elements", [])
                if any(
                    element.get("surface_id") == surface_id
                    and int(element.get("seq") or 0) >= min_seq
                    for element in elements
                ):
                    return True
            except Exception:
                pass
        time.sleep(0.03)
    return False


def screenshot_synced(surface_id, min_seq, out_path):
    wait_renderer_synced(surface_id, min_seq)
    time.sleep(0.15)
    shot = call("/ui/render/r-gpui", "screenshot", {"out": out_path})
    assert shot.get("ok") is True, shot
    return out_path


def wait_surface(surface_id, predicate, timeout=15, desc="surface condition"):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            sync = sync_bridge()
            surface = require_surface(sync, surface_id)
            last = surface
            if predicate(surface):
                return sync, surface
        except AssertionError as error:
            last = str(error)
        time.sleep(0.08)
    raise AssertionError(f"timed out waiting for {desc}; last={str(last)[:2000]}")


def open_banana_chat():
    bridge_action("banana.home.sidebar", "banana.sidebar.banana", "session.banana")
    wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.input") is not None
        and node_field(s, "banana.chat.title") == "Super Banana",
        desc="Banana direct chat opened",
    )


def surface_frame(surface):
    nodes = list(walk_nodes(surface["contribution"]["root"]))
    by_id = {node.get("id"): node for node in nodes}
    streaming = by_id.get("banana.chat.streaming.markdown")
    tool_cards = []
    for node in nodes:
        if node.get("type") == "tool_call_card":
            tool_cards.append(
                {
                    "id": node.get("id"),
                    "name": node.get("name"),
                    "summary": node.get("summary"),
                    "status": node.get("status"),
                    "duration_ms": node.get("duration_ms"),
                    "detail": (node.get("detail") or "")[:160],
                }
            )
    user_cards = [
        node
        for node in nodes
        if str(node.get("id", "")).startswith("banana.chat.message.")
        and node.get("type") == "card"
    ]
    return {
        "seq": surface.get("seq"),
        "streaming_reasoning_len": len((streaming or {}).get("reasoning") or ""),
        "streaming_text_len": len((streaming or {}).get("text") or ""),
        "streaming_reasoning": (streaming or {}).get("reasoning"),
        "streaming_text": (streaming or {}).get("text"),
        "working": by_id.get("banana.chat.working") is not None,
        "user_cards": len(user_cards),
        "tool_cards": tool_cards,
    }


try:
    start_host()
    time.sleep(0.8)
    grant_all()
    reload_agent_plugins()
    time.sleep(1.5)
    grant_all()
    configure_model()
    grant_all()
    wait_renderer_ready()
    call("/ui/render/r-gpui", "activate", {})
    time.sleep(0.5)

    deadline = time.time() + 15
    initial = None
    while time.time() < deadline:
        initial = banana_status()
        chat = initial.get("chat", {})
        if chat.get("initialized") is True and chat.get("status") == "ready":
            break
        time.sleep(0.1)
    assert initial and initial["chat"]["status"] == "ready", initial
    wait_surface(
        "banana.home.sidebar",
        lambda s: find_node(s, "banana.sidebar.banana") is not None,
        desc="sidebar ready",
    )
    open_banana_chat()

    print("== chat stream e2e 1: optimistic echo, Working, streaming reasoning/text, tool trajectory ==")
    goal = "STREAM_CASE inspect the interface and answer briefly"
    t0 = time.time()
    submit = bridge_action("banana.home", "banana.input", "chat.send", goal, True)
    send_returned_ms = round((time.time() - t0) * 1000)
    assert submit["result"] == {"submitted": True}, submit
    echo_deadline = time.time() + 5
    echo_ms = None
    echo_surface = None
    while time.time() < echo_deadline:
        sync = sync_bridge()
        surface = require_surface(sync, "banana.home")
        frame = surface_frame(surface)
        if (
            frame["user_cards"] >= 1
            and frame["working"]
            and goal in payload_text(surface)
        ):
            echo_ms = round((time.time() - t0) * 1000)
            echo_surface = surface
            break
        time.sleep(0.02)
    assert echo_surface is not None, "optimistic user echo + Working never appeared"
    assert echo_ms is not None and echo_ms < 1000, f"echo took {echo_ms}ms"
    assert banana_status()["chat"]["status"] == "running"
    save_json(
        "echo-timing.json",
        {
            "send_action_returned_ms": send_returned_ms,
            "echo_visible_ms": echo_ms,
            "goal_in_surface": goal in payload_text(echo_surface),
            "working": surface_frame(echo_surface)["working"],
            "user_cards": surface_frame(echo_surface)["user_cards"],
        },
    )
    print(f"echo visible in {echo_ms}ms (send action returned in {send_returned_ms}ms)")

    frames = []
    last_signature = None
    inflight_tool_card = None
    streaming_screenshot = None
    final_status = None
    final_surface = None
    deadline = time.time() + 30
    while time.time() < deadline:
        status = banana_status()
        chat = status.get("chat", {})
        sync = sync_bridge()
        surface = require_surface(sync, "banana.home")
        frame = surface_frame(surface)
        frame["t_ms"] = round((time.time() - t0) * 1000)
        frame["status"] = chat.get("status")
        signature = (
            frame["seq"],
            frame["streaming_reasoning_len"],
            frame["streaming_text_len"],
            frame["working"],
            tuple((card["id"], card["status"], card["duration_ms"]) for card in frame["tool_cards"]),
            chat.get("status"),
        )
        if signature != last_signature:
            last_signature = signature
            frames.append(frame)
            if (
                chat.get("status") == "running"
                and any(card["name"] == "list" and card["status"] == "success" for card in frame["tool_cards"])
                and inflight_tool_card is None
            ):
                inflight_tool_card = frame
            if (
                streaming_screenshot is None
                and chat.get("status") == "running"
                and frame["streaming_text_len"] > 0
                and frame["streaming_reasoning_len"] > 0
            ):
                shot_path = os.path.join(OUT_DIR, "streaming-live.png")
                streaming_screenshot = screenshot_synced(
                    "banana.home", int(surface.get("seq") or 0), shot_path
                )
        if chat.get("status") in ("completed", "error", "cancelled", "denied", "timeout", "max_steps"):
            if chat.get("status") == "completed":
                # Wait for the final surface publish to catch up with status.
                try:
                    _, done_surface = wait_surface(
                        "banana.home",
                        lambda s: find_node(s, "banana.chat.working") is None
                        and find_node(s, "banana.chat.streaming") is None
                        and FINAL_PARTS[-1] in payload_text(s),
                        timeout=4,
                        desc="final completed surface",
                    )
                    final_status = status
                    final_surface = done_surface
                    break
                except AssertionError:
                    pass
            else:
                final_status = status
                final_surface = surface
                break
        time.sleep(0.03)
    assert final_status is not None and final_surface is not None, "run did not finish"
    save_json("frames.json", frames)
    reasoning_lengths = sorted(
        {frame["streaming_reasoning_len"] for frame in frames if frame["streaming_reasoning_len"] > 0}
    )
    text_lengths = sorted(
        {frame["streaming_text_len"] for frame in frames if frame["streaming_text_len"] > 0}
    )
    assert len(reasoning_lengths) >= 2, f"expected growing reasoning frames: {reasoning_lengths}"
    assert reasoning_lengths[-1] > reasoning_lengths[0], reasoning_lengths
    assert len(text_lengths) >= 2, f"expected growing text frames: {text_lengths}"
    assert text_lengths[-1] > text_lengths[0], text_lengths
    assert any(
        frame["streaming_reasoning_len"] > 0
        and TOOL_REASONING.strip() in (frame["streaming_reasoning"] or "")
        for frame in frames
    ), "streaming reasoning content missing"
    assert any(
        any(part in (frame["streaming_text"] or "") for part in FINAL_PARTS[:-1])
        for frame in frames
    ), "streaming text content missing"
    assert inflight_tool_card is not None, "no in-flight tool call card while running"
    assert any(
        card["name"] == "list" and card["status"] == "success" and card["detail"]
        for card in inflight_tool_card["tool_cards"]
    ), inflight_tool_card
    print(
        "stream frames:",
        len(frames),
        "reasoning lengths",
        reasoning_lengths,
        "text lengths",
        text_lengths,
        "inflight tool",
        inflight_tool_card["tool_cards"],
    )

    chat = final_status["chat"]
    assert chat["status"] == "completed" and chat.get("error") is None, chat
    messages = chat["messages"]
    assert messages[0]["role"] == "user" and messages[0]["text"] == goal, messages
    assert len(messages) == 3, messages
    tool_message = messages[1]
    assert tool_message["role"] == "assistant", tool_message
    assert tool_message.get("text", "") == "", tool_message
    assert tool_message.get("reasoning") == TOOL_REASONING + TOOL_REASONING_MORE, tool_message
    assert len(tool_message.get("tool_calls") or []) == 1, tool_message
    call_view = tool_message["tool_calls"][0]
    assert call_view["name"] == "list", call_view
    assert call_view["arguments"] == {}, call_view
    assert call_view["status"] == "completed", call_view
    assert isinstance(call_view.get("duration_ms"), int), call_view
    assert '"ok":true' in (call_view.get("result") or ""), call_view
    final_message = messages[2]
    assert final_message["role"] == "assistant", final_message
    assert final_message["reasoning"] == FINAL_REASONING + FINAL_REASONING_MORE, final_message
    final_text = "".join(FINAL_PARTS)
    assert final_message["text"] == final_text, final_message
    assert FINAL_REASONING.strip() not in final_message["text"]

    # History render: reasoning stays separate from the answer, tool card shows
    # name/arguments summary/status/duration/result on the completed surface.
    reasoning_node = find_node(final_surface, "banana.chat.message.2.markdown")
    assert reasoning_node is not None, payload_text(final_surface)[:1500]
    assert reasoning_node["reasoning"] == TOOL_REASONING + TOOL_REASONING_MORE, reasoning_node
    assert reasoning_node["text"] == "", reasoning_node
    tool_node = find_node(final_surface, "banana.chat.message.2.tool.0")
    assert tool_node is not None, "completed history missing tool call card"
    assert tool_node["name"] == "list", tool_node
    assert tool_node["summary"] == "no arguments", tool_node
    assert tool_node["status"] == "success", tool_node
    assert isinstance(tool_node.get("duration_ms"), int), tool_node
    assert '"ok":true' in (tool_node.get("detail") or ""), tool_node
    final_node = find_node(final_surface, "banana.chat.message.3.markdown")
    assert final_node is not None, "final assistant markdown missing"
    assert final_node["reasoning"] == FINAL_REASONING + FINAL_REASONING_MORE, final_node
    assert final_node["text"] == final_text, final_node
    save_json("status-final.json", final_status)
    save_json("surface-final.json", final_surface)

    entries = history("banana-singleton")
    assert [entry["role"] for entry in entries] == ["user", "assistant", "tool", "assistant"], entries
    assert entries[0]["content"] == goal and "reasoning" not in entries[0], entries[0]
    assert entries[1]["reasoning"] == TOOL_REASONING + TOOL_REASONING_MORE, entries[1]
    assert entries[1]["content"] == "", entries[1]
    assert entries[1]["tool_calls"][0]["name"] == "list", entries[1]
    assert entries[2]["tool_call_id"] == "call_mock_1", entries[2]
    assert entries[2]["is_error"] is False, entries[2]
    assert isinstance(entries[2]["duration_ms"], int), entries[2]
    assert entries[3]["reasoning"] == FINAL_REASONING + FINAL_REASONING_MORE, entries[3]
    assert entries[3]["content"] == final_text, entries[3]
    save_json("history-final.json", entries)
    if streaming_screenshot is None:
        shot_path = os.path.join(OUT_DIR, "streaming-live.png")
        streaming_screenshot = screenshot_synced(
            "banana.home", int(final_surface.get("seq") or 0), shot_path
        )
    done_shot = os.path.join(OUT_DIR, "completed-history.png")
    latest_sync = sync_bridge()
    latest_surface = require_surface(latest_sync, "banana.home")
    screenshot_synced(
        "banana.home", int(latest_surface.get("seq") or 0), done_shot
    )

    if shutil.which("xdotool"):
        found = subprocess.run(
            ["xdotool", "search", "--onlyvisible", "--pid", str(host.pid)],
            text=True,
            capture_output=True,
        ).stdout.split()
        if found:
            geometry = subprocess.run(
                ["xdotool", "getwindowgeometry", "--shell", found[0]],
                text=True,
                capture_output=True,
            ).stdout
            values = dict(line.split("=", 1) for line in geometry.strip().splitlines())
            win_w, win_h = int(values["WIDTH"]), int(values["HEIGHT"])
            # The deterministic Xvfb window layout puts the first Thinking
            # header at (330, 185); clicking it must collapse and re-expand
            # real reasoning text without touching the backend surface.
            if (win_w, win_h) == (1640, 920):
                subprocess.run(
                    ["xdotool", "windowfocus", "--sync", found[0]], check=True
                )
                time.sleep(0.2)

                def click_thinking_header():
                    subprocess.run(
                        ["xdotool", "mousemove", "--window", found[0], "324", "179"],
                        check=True,
                    )
                    time.sleep(0.15)
                    subprocess.run(
                        ["xdotool", "mousemove", "--window", found[0], "330", "185"],
                        check=True,
                    )
                    time.sleep(0.2)
                    subprocess.run(["xdotool", "click", "1"], check=True)
                    time.sleep(0.5)

                def grab(name):
                    path = os.path.join(OUT_DIR, name)
                    shot = call("/ui/render/r-gpui", "screenshot", {"out": path})
                    assert shot.get("ok") is True, shot
                    return Image.open(path).convert("RGB")

                def region_diff(left, right):
                    diff = ImageChops.difference(left, right).convert("L")
                    mask = diff.point(lambda value: 255 if value > 16 else 0)
                    return mask.crop((300, 172, 760, 235)).histogram()[255]

                before_toggle = Image.open(done_shot).convert("RGB")
                click_thinking_header()
                collapsed_image = grab("reasoning-collapsed.png")
                collapsed_diff = region_diff(before_toggle, collapsed_image)
                assert collapsed_diff > 100, (
                    f"thinking block did not collapse on click: diff={collapsed_diff}"
                )
                click_thinking_header()
                expanded_image = grab("reasoning-expanded.png")
                expanded_diff = region_diff(collapsed_image, expanded_image)
                assert expanded_diff > 100, (
                    f"thinking block did not re-expand on click: diff={expanded_diff}"
                )
                save_json(
                    "reasoning-toggle.json",
                    {
                        "window": [win_w, win_h],
                        "click": [330, 185],
                        "region": [300, 172, 760, 235],
                        "collapsed_diff": collapsed_diff,
                        "expanded_diff": expanded_diff,
                    },
                )
                print(
                    "thinking block toggle: collapsed diff",
                    collapsed_diff,
                    "re-expanded diff",
                    expanded_diff,
                )

    print("== chat stream e2e 2: history restore after banana plugin reload ==")
    result = subprocess.run(
        [CLEVIS, "plugin", "reload", "agent-banana", "--socket", SOCK],
        text=True,
        capture_output=True,
    )
    assert result.returncode == 0, (result.stdout, result.stderr)
    deadline = time.time() + 15
    restored = None
    while time.time() < deadline:
        restored = banana_status()
        if restored.get("chat", {}).get("initialized") is True:
            break
        time.sleep(0.15)
    assert restored is not None and restored["chat"]["initialized"] is True, restored
    open_banana_chat()
    _, restored_surface = wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.chat.message.2.tool.0") is not None
        and find_node(s, "banana.chat.message.3.markdown") is not None
        and final_text in payload_text(s),
        desc="restored history with reasoning and tool trajectory",
    )
    restored_reasoning = find_node(restored_surface, "banana.chat.message.2.markdown")
    assert restored_reasoning["reasoning"] == TOOL_REASONING + TOOL_REASONING_MORE
    restored_tool = find_node(restored_surface, "banana.chat.message.2.tool.0")
    assert restored_tool["status"] == "success" and restored_tool["detail"]
    restored_final = find_node(restored_surface, "banana.chat.message.3.markdown")
    assert restored_final["reasoning"] == FINAL_REASONING + FINAL_REASONING_MORE
    save_json("status-restored.json", restored)
    save_json("surface-restored.json", restored_surface)
    print("restored history keeps reasoning and tool trajectory")

    print("== chat stream e2e 3: failure cleans placeholder and shows error ==")
    fail_goal = "FAIL_CASE please fail"
    submit = bridge_action("banana.home", "banana.input", "chat.send", fail_goal, True)
    assert submit["result"] == {"submitted": True}, submit
    failed_deadline = time.time() + 12
    failed_status = None
    while time.time() < failed_deadline:
        status = banana_status()
        if status["chat"]["status"] == "error":
            failed_status = status
            break
        time.sleep(0.05)
    assert failed_status is not None, "failure case did not reach error"
    failed_chat = failed_status["chat"]
    assert failed_chat["error"] is not None, failed_chat
    assert any(m["role"] == "user" and m["text"] == fail_goal for m in failed_chat["messages"]), failed_chat["messages"]
    assert sum(1 for m in failed_chat["messages"] if m.get("text") == fail_goal) == 1, failed_chat["messages"]
    assert failed_chat["messages"][-1]["role"] == "user", failed_chat["messages"]
    assert failed_chat["messages"][-1]["text"] == fail_goal, failed_chat["messages"]
    _, failed_surface = wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.chat.error") is not None
        and find_node(s, "banana.chat.working") is None
        and find_node(s, "banana.chat.streaming") is None
        and fail_goal in payload_text(s),
        desc="failure surface with error card and no placeholder",
    )
    assert "mock provider rejected" in payload_text(failed_surface)
    save_json("status-error.json", failed_status)
    save_json("surface-error.json", failed_surface)

    print("== chat stream e2e 4: stop cleans placeholder and shows cancelled error ==")
    cancel_goal = "CANCEL_CASE slow run to stop"
    submit = bridge_action("banana.home", "banana.input", "chat.send", cancel_goal, True)
    assert submit["result"] == {"submitted": True}, submit
    wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.chat.working") is not None and cancel_goal in payload_text(s),
        desc="cancel case running placeholder",
    )
    stream_deadline = time.time() + 8
    stream_started = False
    while time.time() < stream_deadline:
        status = banana_status()
        stream = status["chat"].get("model_stream") or {}
        if stream.get("phase") == "streaming":
            stream_started = True
            break
        time.sleep(0.02)
    assert stream_started, "cancel case model stream never started before stop"
    stop = bridge_action("banana.home", "banana.send", "chat.stop")
    assert stop.get("result", {}).get("stopping") is True, stop
    cancelled_deadline = time.time() + 12
    cancelled_status = None
    while time.time() < cancelled_deadline:
        status = banana_status()
        if status["chat"]["status"] == "cancelled":
            cancelled_status = status
            break
        time.sleep(0.05)
    assert cancelled_status is not None, "cancel case did not reach cancelled"
    cancelled_chat = cancelled_status["chat"]
    assert cancelled_chat["error"] is not None, cancelled_chat
    assert cancelled_chat["error"]["code"] == "CANCELLED", cancelled_chat
    assert any(m["role"] == "user" and m["text"] == cancel_goal for m in cancelled_chat["messages"]), cancelled_chat["messages"]
    assert sum(1 for m in cancelled_chat["messages"] if m.get("text") == cancel_goal) == 1, cancelled_chat["messages"]
    assert cancelled_chat["messages"][-1]["role"] == "user", cancelled_chat["messages"]
    assert cancelled_chat["messages"][-1]["text"] == cancel_goal, cancelled_chat["messages"]
    _, cancelled_surface = wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.chat.working") is None
        and find_node(s, "banana.chat.streaming") is None
        and find_node(s, "banana.chat.error") is not None
        and cancel_goal in payload_text(s),
        desc="cancelled surface with error card and no placeholder",
    )
    assert "CANCELLED" in payload_text(cancelled_surface)
    save_json("status-cancel.json", cancelled_status)
    save_json("surface-cancel.json", cancelled_surface)
    print("chat stream e2e: ok")
finally:
    stop_host()
    mock_server.shutdown()
    mock_server.server_close()
PY
