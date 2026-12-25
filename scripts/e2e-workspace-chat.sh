#!/usr/bin/env bash
# Real-host acceptance for workspace/session persistence and the Banana chat entry.
#
# Requires Clevis release artifacts under CLEVIS_ROOT,
# X11 DISPLAY and built release binaries from this worktree.
# Covers /agent/workspace persistence across plugin reload and host restart,
# normal/banana preset boundaries, the fixed banana-singleton session, chat submit,
# CONFIRMATION_REQUIRED pause with confirm/cancel, context history restore and
# /common/storage records under /agent/workspace.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

CLEVIS_ROOT="${CLEVIS_ROOT:?CLEVIS_ROOT must point at a Clevis checkout with release binaries}"
OUT_DIR="${OUT_DIR:-$ROOT/artifacts/workspace-chat}"
RUN_DIR="${RUN_DIR:-$ROOT/.clevis-wc-e2e}"
SETTLE="${SETTLE:-1.0}"

CLEVIS="$CLEVIS_ROOT/target/release/clevis"
HOST="$CLEVIS_ROOT/target/release/clevis-host"

if [ ! -x "$CLEVIS" ] || [ ! -x "$HOST" ]; then
  echo "missing Clevis binaries under $CLEVIS_ROOT/target/release" >&2
  exit 1
fi
if [ -z "${DISPLAY:-}" ]; then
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
  if [ -z "${CLEVIS_WORKSPACE_CHAT_KEEP:-}" ]; then
    rm -rf "$RUN_DIR"
  else
    echo "kept run dir: $RUN_DIR" >&2
  fi
}
trap cleanup EXIT

python3 - "$CLEVIS" "$HOST" "$RUN_DIR" "$OUT_DIR" <<'PY'
import json
import os
import subprocess
import sys
import time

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


def call_raw(service, method, payload=None, args=None):
    cmd = [CLEVIS, "call", service, method, "--socket", SOCK]
    if payload is not None:
        cmd += ["--payload", json.dumps(payload, ensure_ascii=False, separators=(",", ":"))]
    if args:
        cmd += list(args)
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


def call_err(service, method, payload=None, must_contain=None):
    result = call_raw(service, method, payload)
    text = (result.stdout or "") + (result.stderr or "")
    if result.returncode == 0:
        try:
            outer = json.loads(result.stdout)
            if outer.get("ok") is True:
                raise AssertionError(f"expected error from {service} {method}: {text}")
        except json.JSONDecodeError:
            pass
    if must_contain and must_contain not in text:
        raise AssertionError(f"expected {must_contain} in error output, got: {text}")
    return text


def start_host():
    global host
    for path in [SOCK, SOCK + ".token"]:
        try:
            os.unlink(path)
        except FileNotFoundError:
            pass
    with open(LOG, "ab") as log:
        host = subprocess.Popen(
            [HOST, "serve", "--config", CONF],
            stdout=log,
            stderr=subprocess.STDOUT,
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


def grant_all():
    grant("ui-bridge", "/ui")
    grant("cli", "/agent")
    grant("cli", "/ui")
    for plugin, target in [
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
    ]:
        grant(plugin, target)


def reload_plugins():
    for name in ["context", "model", "ui", "tools", "runtime", "workspace", "banana-state", "banana"]:
        result = subprocess.run(
            [CLEVIS, "plugin", "reload", f"agent-{name}", "--socket", SOCK],
            text=True,
            capture_output=True,
        )
        assert result.returncode == 0, (name, result.stdout, result.stderr)


def configure_test_model():
    config = {"kind": "mock", "allow_mock_test": True}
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
    return config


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


def open_banana_chat():
    call("/ui/render/r-gpui", "activate", {})
    time.sleep(0.3)
    deadline = time.time() + 12
    last = None
    last_action = 0.0
    while time.time() < deadline:
        try:
            current = status()
        except AssertionError as error:
            last = str(error)
            time.sleep(0.05)
            continue
        if current.get("published") is True and current.get("active_session_id") == "banana-singleton":
            try:
                sync = call("/ui/bridge", "sync", {})
                surface = next(
                    (
                        candidate
                        for candidate in sync.get("surfaces", [])
                        if candidate.get("owner") == "agent-banana"
                        and (candidate.get("contribution") or {}).get("surface_id") == "banana.home"
                    ),
                    None,
                )
                if surface is not None:
                    ids = {node.get("id") for node in walk_nodes(surface["contribution"]["root"])}
                    if "banana.input" in ids and "banana.messages" in ids:
                        time.sleep(0.3)
                        return
            except AssertionError as error:
                last = str(error)
        if time.time() - last_action > 0.5:
            try:
                sync = call("/ui/bridge", "sync", {})
                sidebar = next(
                    (
                        candidate
                        for candidate in sync.get("surfaces", [])
                        if candidate.get("owner") == "agent-banana"
                        and (candidate.get("contribution") or {}).get("surface_id") == "banana.home.sidebar"
                    ),
                    None,
                )
                if sidebar is not None:
                    payload = {
                        "bridge_id": sync["bridge_id"],
                        "owner": "agent-banana",
                        "surface_id": "banana.home.sidebar",
                        "seq": sidebar["seq"],
                        "node_id": "banana.sidebar.banana",
                        "action": "session.banana",
                    }
                    result = call_raw("/ui/bridge", "action", payload)
                    last_action = time.time()
                    last = (result.returncode, result.stdout[:300], result.stderr[:200])
            except AssertionError as error:
                last = str(error)
        time.sleep(0.05)
    raise AssertionError(f"banana direct chat never opened; last={last}; see {LOG}")


def bridge_state():
    sync = call("/ui/bridge", "sync", {})
    for surface in sync.get("surfaces", []):
        contribution = surface.get("contribution") or {}
        if surface.get("owner") == "agent-banana" and contribution.get("surface_id") == "banana.home":
            return sync, surface
    raise AssertionError(f"banana.home surface missing: {sync}")


def wait_surface(predicate, timeout=10, desc="surface condition"):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            sync, surface = bridge_state()
            last = surface
            if predicate(surface):
                return sync, surface
        except AssertionError as error:
            last = str(error)
        time.sleep(0.05)
    extra = ""
    try:
        extra = f" status={json.dumps(status(), default=str)[:1500]}"
    except Exception as error:
        extra = f" status_error={error}"
    raise AssertionError(f"timed out waiting for {desc}; last={str(last)[:2000]}{extra}")


def bridge_action(node_id, action, value=None, include_value=False):
    last = None
    for _ in range(20):
        sync, surface = bridge_state()
        payload = {
            "bridge_id": sync["bridge_id"],
            "owner": "agent-banana",
            "surface_id": "banana.home",
            "seq": surface["seq"],
            "node_id": node_id,
            "action": action,
        }
        if include_value:
            payload["value"] = value
        try:
            return call("/ui/bridge", "action", payload)
        except AssertionError as error:
            last = str(error)
            if "STALE_SURFACE" in last or "STALE_BRIDGE" in last:
                time.sleep(0.05)
                continue
            raise
    raise AssertionError(f"bridge action kept failing: {last}")


def status():
    return call("/ui/agent-banana", "status", {})


def wait_banana_active(timeout=10):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        current = status()
        last = current
        if current.get("active_session_id") == "banana-singleton":
            try:
                elements = r_gpui_elements()
            except AssertionError:
                elements = {"elements": []}
            if any(
                element.get("node_id") == "banana.input"
                and element.get("surface_id") == "banana.home"
                for element in elements.get("elements", [])
            ):
                return current
        time.sleep(0.05)
    raise AssertionError(f"banana direct chat never became active; last={json.dumps(last, default=str)[:1500]}")


def wait_chat(predicate, timeout=12, desc="chat condition"):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            current = status()
            chat = current.get("chat", {})
            last = chat
            if predicate(current, chat):
                return current
        except AssertionError as error:
            last = str(error)
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {desc}; last={json.dumps(last, default=str)[:2000]}")


def walk_nodes(node):
    yield node
    for child in node.get("children", []) or []:
        yield from walk_nodes(child)


def surface_nodes(surface):
    return list(walk_nodes(surface["contribution"]["root"]))


def find_node(surface, node_id):
    for node in surface_nodes(surface):
        if node.get("id") == node_id:
            return node
    return None


def history(session_id="banana-singleton"):
    return call("/agent/context", "history", {"session_id": session_id})


def r_gpui_elements():
    return call("/ui/render/r-gpui", "elements", {})


def gpui_input_value(elements, node_id="banana.input"):
    for element in elements.get("elements", []):
        if element.get("node_id") == node_id:
            return element.get("value")
    raise AssertionError(f"missing r-gpui element {node_id}")


def payload_text(surface):
    return json.dumps(surface["contribution"], ensure_ascii=False)


try:
    start_host()
    grant_all()
    configure_test_model()
    reload_plugins()
    wait_renderer_ready()
    open_banana_chat()

    print("== workspace e2e 1: workspace and session registry boundaries ==")
    assert call("/agent/workspace", "workspace_list", {})["workspaces"] == []
    workspace = call(
        "/agent/workspace",
        "workspace_register",
        {"id": "ws-demo", "name": "Demo Project", "dir_path": "/tmp/clevis-demo-project"},
    )["workspace"]
    assert workspace == {
        "id": "ws-demo",
        "name": "Demo Project",
        "dir_path": "/tmp/clevis-demo-project",
    }, workspace
    again = call(
        "/agent/workspace",
        "workspace_register",
        {"id": "ws-demo", "name": "Demo Project", "dir_path": "/tmp/clevis-demo-project"},
    )["workspace"]
    assert again == workspace
    call_err(
        "/agent/workspace",
        "workspace_register",
        {"id": "ws-demo", "name": "Renamed", "dir_path": "/tmp/clevis-demo-project"},
        must_contain="CONFLICT",
    )
    assert call("/agent/workspace", "workspace_list", {})["workspaces"] == [workspace]
    assert call("/agent/workspace", "workspace_get", {"id": "ws-demo"})["workspace"] == workspace
    call_err("/agent/workspace", "workspace_get", {"id": "ws-missing"}, must_contain="NOT_FOUND")

    first = call(
        "/agent/workspace",
        "session_create",
        {"workspace_id": "ws-demo", "session_id": "ws-demo-s1", "name": "First"},
    )["session"]
    assert first == {
        "id": "ws-demo-s1",
        "workspace_id": "ws-demo",
        "preset": "normal",
        "name": "First",
    }, first
    second = call(
        "/agent/workspace",
        "session_create",
        {"workspace_id": "ws-demo", "session_id": "ws-demo-s2", "preset": "normal"},
    )["session"]
    assert second["preset"] == "normal" and second["workspace_id"] == "ws-demo"
    call_err(
        "/agent/workspace",
        "session_create",
        {"workspace_id": "ws-demo", "session_id": "ws-demo-s3", "preset": "banana"},
        must_contain="PRESET_NOT_ALLOWED",
    )
    call_err(
        "/agent/workspace",
        "session_create",
        {"workspace_id": "ws-demo", "session_id": "banana-singleton", "preset": "normal"},
        must_contain="RESERVED_SESSION_ID",
    )
    call_err(
        "/agent/workspace",
        "session_create",
        {"workspace_id": "ws-demo", "session_id": "ws-demo-s1"},
        must_contain="CONFLICT",
    )
    call_err(
        "/agent/workspace",
        "session_create",
        {"workspace_id": "ws-missing", "session_id": "ws-demo-s9"},
        must_contain="NOT_FOUND",
    )
    sessions = call("/agent/workspace", "session_list", {"workspace_id": "ws-demo"})["sessions"]
    assert [session["id"] for session in sessions] == ["ws-demo-s1", "ws-demo-s2"], sessions
    assert call("/agent/workspace", "session_get", {"session_id": "ws-demo-s2"})["session"] == second

    initial_status = wait_chat(lambda _s, c: c.get("initialized") is True and c.get("status") == "ready", desc="initial chat")
    singleton = call("/agent/workspace", "singleton_get", {})["session"]
    assert singleton == {
        "id": "banana-singleton",
        "preset": "banana",
    }, singleton
    singleton_again = call("/agent/workspace", "singleton_register", {})["session"]
    assert singleton_again == singleton
    all_sessions = call("/agent/workspace", "session_list", {})["sessions"]
    assert {s["id"] for s in all_sessions} == {"banana-singleton", "ws-demo-s1", "ws-demo-s2"}
    assert history("ws-demo-s1")["entries"] == [], "normal session history must not leak banana chat"

    print("workspace registry: register/list/get, normal sessions, preset boundaries and singleton ok")

    wait_banana_active()
    print("== workspace e2e 2: chat submit via UI callback -> runtime -> context ==")
    _, surface = wait_surface(
        lambda s: find_node(s, "banana.input") is not None,
        desc="initial banana panel with text input",
    )
    input_node = find_node(surface, "banana.input")
    assert input_node["type"] == "text_input", input_node
    assert input_node["action"] == "chat.send", input_node
    deadline = time.time() + 5
    raw = None
    while time.time() < deadline:
        raw = r_gpui_elements()
        element = next((e for e in raw["elements"] if e.get("node_id") == "banana.input"), None)
        if element is not None:
            break
        time.sleep(0.05)
    assert element is not None, raw
    assert element.get("kind") == "text_input", element
    save_json("elements-initial.json", raw)

    submit1 = bridge_action("banana.input", "chat.send", "hello from chat", include_value=True)
    assert submit1["result"] == {"submitted": True}, submit1
    done1 = wait_chat(
        lambda _s, c: c.get("status") == "completed" and c.get("error") is None and c.get("pending_confirmation") == [],
        desc="first chat completion",
    )
    chat = done1["chat"]
    assert {
        "role": "user",
        "text": "hello from chat",
    } in chat["messages"], chat["messages"]
    assert {
        "role": "assistant",
        "text": "mock: completed",
    } in chat["messages"], chat["messages"]
    assert chat["last_answer"] == "mock: completed", chat
    entries = history()["entries"]
    assert [e["role"] for e in entries] == ["user", "assistant", "tool", "assistant"], entries
    assert entries[0]["content"] == "hello from chat"
    assert entries[1]["tool_calls"][0]["name"] == "list"
    assert json.loads(entries[2]["content"])["ok"] is True
    assert entries[2]["is_error"] is False
    assert entries[3]["content"] == "mock: completed"
    assert all(e.get("preset") == "banana" for e in entries)
    _, surface_done = wait_surface(
        lambda s: "hello from chat" in payload_text(s)
        and "mock: completed" in payload_text(s)
        and str((find_node(s, "banana.chat.status_text") or {}).get("text", "")).startswith(
            ("Completed", "Worked for")
        ),
        desc="surface showing first chat messages and completed status",
    )
    panel_input = find_node(surface_done, "banana.input")
    assert panel_input is not None and panel_input.get("value") in ("", None), panel_input
    done_status_text = find_node(surface_done, "banana.chat.status_text")["text"]
    assert done_status_text == "Completed" or done_status_text.startswith("Worked for"), done_status_text
    save_json("status-after-submit.json", done1)
    save_json("history-after-submit.json", entries)
    save_json("surface-after-submit.json", surface_done)
    print("chat submit: mock provider tool loop completed and surface/history updated")

    print("== workspace e2e 3: CONFIRMATION_REQUIRED pause -> confirm -> resume ==")
    submit2 = bridge_action("banana.input", "chat.send", "type hello", include_value=True)
    assert submit2["result"] == {"submitted": True}
    paused = wait_chat(
        lambda _s, c: c.get("status") == "awaiting_confirmation" and len(c.get("pending_confirmation") or []) == 1,
        desc="confirmation pause",
    )
    chat = paused["chat"]
    pending = chat["pending_confirmation"][0]
    assert pending["name"] == "type", pending
    assert pending["arguments"] == {"target": "banana.input", "text": "hello from Banana"}, pending
    assert chat["error"]["code"] == "CONFIRMATION_REQUIRED", chat["error"]
    entries = history()["entries"]
    assert entries[-1]["role"] == "assistant" and entries[-1].get("tool_calls"), entries[-1]
    assert [e["role"] for e in entries].count("tool") == 1, entries
    _, surface_paused = wait_surface(
        lambda s: find_node(s, "banana.chat.confirm") is not None
        and find_node(s, "banana.chat.cancel") is not None,
        desc="confirm/cancel controls on paused panel",
    )
    assert find_node(surface_paused, "banana.chat.status_text")["text"] == "Needs approval", surface_paused
    save_json("status-awaiting-confirmation.json", paused)
    save_json("surface-awaiting-confirmation.json", surface_paused)
    # Wait until GPUI has synced the paused surface (confirm button visible)
    # and the post-submit input clear, so type_text is not racing a stale clear.
    deadline = time.time() + 3
    synced_paused = False
    while time.time() < deadline:
        raw_now = r_gpui_elements()
        has_confirm = any(e.get("node_id") == "banana.chat.confirm" for e in raw_now.get("elements", []))
        if has_confirm and gpui_input_value(raw_now) in ("", None):
            synced_paused = True
            break
        time.sleep(0.05)
    assert synced_paused, "r-gpui never exposed banana.chat.confirm and cleared input"
    save_json("elements-awaiting-confirmation.json", raw_now)
    confirm = bridge_action("banana.chat.confirm", "chat.confirm")
    assert confirm["result"] == {"confirming": True}, confirm
    resumed = wait_chat(
        lambda _s, c: c.get("status") == "completed" and c.get("error") is None and c.get("pending_confirmation") == [],
        desc="confirm resume completion",
    )
    chat = resumed["chat"]
    assert chat["last_answer"] == "mock: completed", chat
    assert any(
        m["role"] == "assistant" and m["text"] == "mock: completed" for m in chat["messages"]
    ), chat["messages"]
    entries = history()["entries"]
    assert [e["role"] for e in entries] == [
        "user",
        "assistant",
        "tool",
        "assistant",
        "user",
        "assistant",
        "tool",
        "assistant",
    ], entries
    confirmed_tool = entries[6]
    assert confirmed_tool["tool_call_id"] == "mock_call_1", confirmed_tool
    assert confirmed_tool["name"] == "type" and confirmed_tool["is_error"] is False, confirmed_tool
    assert json.loads(confirmed_tool["content"])["ok"] is True
    assert entries[7]["content"] == "mock: completed"
    deadline = time.time() + 3
    typed_value = None
    while time.time() < deadline:
        typed_value = gpui_input_value(r_gpui_elements(), "banana.input")
        if typed_value == "hello from Banana":
            break
        time.sleep(0.05)
    assert typed_value == "hello from Banana", typed_value
    audit = call("/agent/tools", "audit", {"session_id": "banana-singleton", "limit": 100})
    events = audit["events"]
    assert any(
        e["tool"] == "type" and e["outcome"] == "needs_confirmation" and e["error_code"] == "CONFIRMATION_REQUIRED"
        for e in events
    ), events
    assert any(
        e["tool"] == "type" and e["outcome"] == "ok" and e["confirmed"] is True and e["error_code"] is None
        for e in events
    ), events
    save_json("status-after-confirm.json", resumed)
    save_json("history-after-confirm.json", entries)
    save_json("audit-after-confirm.json", audit)
    save_json("elements-after-confirm-type.json", r_gpui_elements())
    print("confirmation: paused without auto-confirm, confirm resumed through real /agent/ui type_text, r-gpui value updated")

    print("== workspace e2e 4: cancel pending confirmation -> resume conversation ==")
    submit3 = bridge_action("banana.input", "chat.send", "type again", include_value=True)
    assert submit3["result"] == {"submitted": True}
    wait_chat(
        lambda _s, c: c.get("status") == "awaiting_confirmation" and len(c.get("pending_confirmation") or []) == 1,
        desc="second confirmation pause",
    )
    _, surface_paused2 = wait_surface(
        lambda s: find_node(s, "banana.chat.cancel") is not None,
        desc="cancel control on second pause",
    )
    cancel = bridge_action("banana.chat.cancel", "chat.cancel")
    assert cancel["result"] == {"cancelling": True}, cancel
    cancelled = wait_chat(
        lambda _s, c: c.get("status") == "cancelled" and c.get("pending_confirmation") == [],
        desc="cancel pending confirmation",
    )
    chat = cancelled["chat"]
    assert chat["error"]["code"] == "CANCELLED", chat
    entries = history()["entries"]
    last = entries[-1]
    assert last["role"] == "tool" and last["is_error"] is True, last
    cancelled_error = json.loads(last["content"])["error"]
    assert cancelled_error["code"] == "CONFIRMATION_CANCELLED", cancelled_error
    _, surface_cancelled = wait_surface(
        lambda s: find_node(s, "banana.chat.confirm") is None
        and find_node(s, "banana.chat.cancel") is None
        and find_node(s, "banana.chat.status_text")["text"] == "Stopped",
        desc="cancelled panel without confirm controls",
    )
    assert find_node(surface_cancelled, "banana.input") is not None, surface_cancelled
    save_json("status-after-cancel.json", cancelled)
    save_json("surface-after-cancel.json", surface_cancelled)
    save_json("history-after-cancel.json", entries)

    submit4 = bridge_action("banana.input", "chat.send", "hello after cancel", include_value=True)
    assert submit4["result"] == {"submitted": True}
    after_cancel = wait_chat(
        lambda _s, c: c.get("status") == "completed" and c.get("error") is None and c.get("pending_confirmation") == [],
        desc="conversation after cancel",
    )
    assert any(m["text"] == "hello after cancel" for m in after_cancel["chat"]["messages"]), after_cancel["chat"]
    save_json("status-after-cancel-chat.json", after_cancel)

    print("== workspace e2e 5: persisted records survive workspace reload and host restart ==")
    reload_result = subprocess.run(
        [CLEVIS, "plugin", "reload", "agent-workspace", "--socket", SOCK],
        text=True,
        capture_output=True,
    )
    assert reload_result.returncode == 0, (reload_result.stdout, reload_result.stderr)
    assert call("/agent/workspace", "workspace_list", {})["workspaces"] == [workspace]
    assert [s["id"] for s in call("/agent/workspace", "session_list", {"workspace_id": "ws-demo"})["sessions"]] == [
        "ws-demo-s1",
        "ws-demo-s2",
    ]
    assert call("/agent/workspace", "singleton_get", {})["session"] == singleton
    save_json("history-before-restart.json", history()["entries"])

    # capture a chat screenshot and final status before restart
    shot = call("/ui/render/r-gpui", "screenshot", {"out": os.path.join(OUT_DIR, "banana-chat.png")})
    assert shot.get("ok") is True, shot
    save_json("status-before-restart.json", status())

    stop_host()
    start_host()
    grant("cli", "/agent")
    grant("cli", "/ui")
    wait_renderer_ready()
    open_banana_chat()
    wait_banana_active()
    restarted = wait_chat(
        lambda _s, c: c.get("initialized") is True and len(c.get("messages") or []) >= 4,
        desc="history restored after restart",
    )
    chat = restarted["chat"]
    texts = [(m["role"], m["text"]) for m in chat["messages"]]
    assert ("user", "hello from chat") in texts, texts
    assert ("assistant", "mock: completed") in texts, texts
    assert ("user", "hello after cancel") in texts, texts
    assert chat["status"] == "ready", chat
    assert call("/agent/workspace", "workspace_list", {})["workspaces"] == [workspace]
    assert [s["id"] for s in call("/agent/workspace", "session_list", {"workspace_id": "ws-demo"})["sessions"]] == [
        "ws-demo-s1",
        "ws-demo-s2",
    ]
    assert call("/agent/workspace", "singleton_get", {})["session"] == singleton
    entries = history()["entries"]
    assert any(e["role"] == "user" and e["content"] == "hello from chat" for e in entries), entries
    assert any(e["role"] == "assistant" and e["content"] == "mock: completed" for e in entries), entries
    _, surface_restarted = wait_surface(
        lambda s: "type hello" in payload_text(s) and "hello after cancel" in payload_text(s),
        desc="surface history restored after restart",
    )
    assert find_node(surface_restarted, "banana.input") is not None
    save_json("status-after-restart.json", restarted)
    save_json("surface-after-restart.json", surface_restarted)
    save_json("history-after-restart.json", entries)
    shot2 = call("/ui/render/r-gpui", "screenshot", {"out": os.path.join(OUT_DIR, "banana-chat-restart.png")})
    assert shot2.get("ok") is True, shot2
    for session_id in ["ws-demo-s1", "ws-demo-s2"]:
        assert history(session_id)["entries"] == [], session_id
    print("restart: workspace/sessions/singleton and Banana chat history restored from /common/storage and /agent/context")

    print("== workspace e2e 6: awaiting confirmation is restored across host restart ==")
    submit_pending = bridge_action("banana.input", "chat.send", "type after restart", include_value=True)
    assert submit_pending["result"] == {"submitted": True}, submit_pending
    pending_before = wait_chat(
        lambda _s, c: c.get("status") == "awaiting_confirmation" and len(c.get("pending_confirmation") or []) == 1,
        desc="pending confirmation before second restart",
    )
    save_json("status-pending-before-restart.json", pending_before)

    stop_host()
    start_host()
    grant("cli", "/agent")
    grant("cli", "/ui")
    wait_renderer_ready()
    open_banana_chat()
    wait_banana_active()
    pending_after = wait_chat(
        lambda _s, c: c.get("initialized") is True
        and c.get("status") == "awaiting_confirmation"
        and len(c.get("pending_confirmation") or []) == 1,
        desc="pending confirmation restored after restart",
    )
    restored_pending = pending_after["chat"]["pending_confirmation"][0]
    assert restored_pending["name"] == "type", restored_pending
    assert restored_pending["arguments"] == {"target": "banana.input", "text": "hello from Banana"}, restored_pending
    assert pending_after["chat"]["error"]["code"] == "CONFIRMATION_REQUIRED", pending_after["chat"]
    _, surface_pending_after = wait_surface(
        lambda s: find_node(s, "banana.chat.confirm") is not None
        and find_node(s, "banana.chat.cancel") is not None,
        desc="confirm controls restored after restart",
    )
    save_json("status-pending-after-restart.json", pending_after)
    save_json("surface-pending-after-restart.json", surface_pending_after)
    confirm_after = bridge_action("banana.chat.confirm", "chat.confirm")
    assert confirm_after["result"] == {"confirming": True}, confirm_after
    done_after = wait_chat(
        lambda _s, c: c.get("status") == "completed" and c.get("error") is None and c.get("pending_confirmation") == [],
        desc="resume after restart completion",
    )
    assert any(m["text"] == "type after restart" for m in done_after["chat"]["messages"]), done_after
    assert done_after["chat"]["last_answer"] == "mock: completed", done_after["chat"]
    entries = history()["entries"]
    assert any(
        e["role"] == "tool" and e.get("name") == "type" and e.get("is_error") is False
        for e in entries
    ), entries
    save_json("status-resumed-after-restart.json", done_after)
    save_json("history-resumed-after-restart.json", entries)
    print("restart pending: confirmation controls and pending call restored from context, confirm resumed successfully")

    print("workspace-chat e2e: ok")
finally:
    stop_host()
PY

echo "workspace-chat acceptance artifacts in $OUT_DIR"
ls -1 "$OUT_DIR"
