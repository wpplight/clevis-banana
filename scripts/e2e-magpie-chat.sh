#!/usr/bin/env bash
# Real-model e2e through the local magpie gateway (isolated Clevis host config).
#
# Requires Clevis release artifacts under CLEVIS_ROOT,
# X11 DISPLAY, release plugin binaries from this worktree and a reachable local
# magpie OpenAI-compatible gateway (default http://127.0.0.1:3425/v1).
#
# This script never prints, saves or asks for credentials: the local magpie
# gateway is used without an Authorization header. It only reads /v1/models and
# sends chat completions through the isolated agent-model plugin configuration
# stored in the temporary host data dir. Nothing outside RUN_DIR/OUT_DIR is
# modified. Override MAGPIE_URL / MAGPIE_MODEL / OUT_DIR / RUN_DIR as needed.
set -eo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if [ -z "$CLEVIS_ROOT" ]; then
  echo "CLEVIS_ROOT is not set; point it at a Clevis checkout with release binaries" >&2
  exit 1
fi
if [ -z "$MAGPIE_URL" ]; then
  MAGPIE_URL=http://127.0.0.1:3425/v1
fi
if [ -z "$OUT_DIR" ]; then
  OUT_DIR="$ROOT/artifacts/magpie-chat"
fi
if [ -z "$RUN_DIR" ]; then
  RUN_DIR="$ROOT/.clevis-magpie-e2e"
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
  if [ -z "$CLEVIS_MAGPIE_E2E_KEEP" ]; then
    rm -rf "$RUN_DIR"
  else
    echo "kept run dir: $RUN_DIR" >&2
  fi
}
trap cleanup EXIT

python3 - "$CLEVIS" "$HOST" "$RUN_DIR" "$OUT_DIR" "$MAGPIE_URL" "$MAGPIE_MODEL" <<'PY'
import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.request

from PIL import Image

CLEVIS, HOST, RUN_DIR, OUT_DIR, MAGPIE_URL, MAGPIE_MODEL = sys.argv[1:7]
MAGPIE_URL = MAGPIE_URL.rstrip("/")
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


def http_json(method, url, payload=None, timeout=30):
    data = None
    headers = {}
    if payload is not None:
        data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        headers["content-type"] = "application/json"
    request = urllib.request.Request(url, data=data, headers=headers, method=method)
    with urllib.request.urlopen(request, timeout=timeout) as response:
        return response.status, json.load(response)


def probe_magpie():
    try:
        status, models = http_json("GET", MAGPIE_URL + "/models", timeout=8)
    except Exception as error:
        save_json(
            "magpie-unavailable.json",
            {"url": MAGPIE_URL + "/models", "error": f"{type(error).__name__}: {error}"},
        )
        raise AssertionError(
            f"local magpie gateway unavailable at {MAGPIE_URL}: {type(error).__name__}: {error}"
        )
    entries = models.get("data") or []
    tool_models = [
        entry.get("id")
        for entry in entries
        if entry.get("id") and entry.get("tool_call") is True
    ]
    tool_capable = {entry.get("id"): entry.get("tool_call") for entry in entries}
    candidate = MAGPIE_MODEL.strip() if MAGPIE_MODEL and MAGPIE_MODEL.strip() else None
    if candidate is None:
        preferred = "opencode-go/deepseek-v4.1-flash-free"
        if preferred in tool_capable and tool_capable[preferred] is True:
            candidate = preferred
        elif tool_models:
            candidate = tool_models[0]
    if candidate is None:
        raise AssertionError("magpie exposes no tool-capable model")
    if candidate not in tool_capable:
        raise AssertionError(
            f"configured MAGPIE_MODEL {candidate!r} is not listed by {MAGPIE_URL}/models"
        )
    if tool_capable.get(candidate) is not True:
        raise AssertionError(f"model {candidate!r} does not advertise tool_call support")
    evidence = {
        "url": MAGPIE_URL,
        "http_status": status,
        "model_count": len(entries),
        "selected_model": candidate,
        "selected_tool_call": True,
        "tool_capable_models": tool_models,
        "models": [
            {"id": entry.get("id"), "tool_call": entry.get("tool_call")}
            for entry in entries
        ],
    }
    save_json("magpie-models.json", evidence)
    return candidate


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


def start_host():
    global host
    for path in [SOCK, SOCK + ".token"]:
        try:
            os.unlink(path)
        except FileNotFoundError:
            pass
    # Local magpie needs no authentication, but the OpenAI Chat Completions
    # adapter requires an auth header. Use a non-sensitive placeholder in an
    # isolated host environment; the value is never written to artifacts or
    # printed. No real credential is read or used.
    env = os.environ.copy()
    env["CLEVIS_LOCAL_MAGPIE_KEY"] = "local-magpie-placeholder"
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
    ]:
        grant(plugin, target)


def reload_plugins():
    for name in [
        "context",
        "model",
        "ui",
        "tools",
        "runtime",
        "workspace",
        "banana-state",
        "banana",
    ]:
        result = subprocess.run(
            [CLEVIS, "plugin", "reload", f"agent-{name}", "--socket", SOCK],
            text=True,
            capture_output=True,
        )
        assert result.returncode == 0, (name, result.stdout, result.stderr)


def configure_model(model):
    config = {
        "kind": "openai_chat_completions",
        "base_url": MAGPIE_URL,
        "model": model,
        "api_key_env": "CLEVIS_LOCAL_MAGPIE_KEY",
        "timeout_ms": 120000,
        "connect_timeout_ms": 5000,
        "retry": {"max_retries": 0},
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
    for _ in range(12):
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
        if "STALE_SURFACE" in text or "STALE_BRIDGE" in text:
            time.sleep(0.05)
            continue
        raise AssertionError(f"bridge action failed: {text}")
    raise AssertionError(f"bridge action kept failing: {last}")


def banana_status():
    return call("/ui/agent-banana", "status", {})


def history(session_id="banana-singleton"):
    return call("/agent/context", "history", {"session_id": session_id})


def r_gpui_elements():
    return call("/ui/render/r-gpui", "elements", {})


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
        time.sleep(0.1)
    raise AssertionError(f"timed out waiting for {desc}; last={str(last)[:2000]}")


def wait_element_synced(surface_id, node_id, timeout=5):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            sync = sync_bridge()
            surface = require_surface(sync, surface_id)
            elements = r_gpui_elements()
            element = next(
                (
                    e
                    for e in elements.get("elements", [])
                    if e.get("surface_id") == surface_id and e.get("node_id") == node_id
                ),
                None,
            )
            last = (element, surface.get("seq"))
            if element is not None and element.get("seq") == surface.get("seq"):
                return elements
        except AssertionError as error:
            last = str(error)
        time.sleep(0.1)
    raise AssertionError(f"r-gpui did not sync {surface_id}:{node_id}; last={last}")


def screenshot_non_black(name):
    path = os.path.join(OUT_DIR, name)
    result = call("/ui/render/r-gpui", "screenshot", {"out": path})
    assert result.get("ok") is True, result
    image = Image.open(path).convert("RGB")
    original = image.size
    image.thumbnail((512, 512))
    pixels = (
        list(image.get_flattened_data())
        if hasattr(image, "get_flattened_data")
        else list(image.getdata())
    )
    total = len(pixels)
    non_black = sum(1 for r, g, b in pixels if max(r, g, b) >= 24)
    bright = sum(1 for r, g, b in pixels if max(r, g, b) >= 120)
    stats = {
        "path": path,
        "width": original[0],
        "height": original[1],
        "non_black_ratio": round(non_black / total, 4),
        "bright_ratio": round(bright / total, 4),
        "distinct_colors": len(set(pixels)),
    }
    assert stats["non_black_ratio"] >= 0.05, stats
    assert stats["bright_ratio"] >= 0.002, stats
    assert stats["distinct_colors"] >= 8, stats
    save_json("screenshots.json", {name: stats})
    return stats


try:
    model = probe_magpie()
    print(f"magpie probe: {MAGPIE_URL} model={model} tool_call=true")
    start_host()
    grant_all()
    reload_plugins()
    configure_model(model)
    reload_plugins()
    wait_renderer_ready()
    call("/ui/render/r-gpui", "activate", {})
    time.sleep(0.8)

    print("== magpie e2e 1: isolated /agent/model configuration and providers ==")
    providers = call("/agent/model", "providers", {})
    save_json("providers.json", providers)
    summary = next(
        (
            entry
            for entry in providers.get("providers", [])
            if entry.get("base_url") == MAGPIE_URL and entry.get("model") == model
        ),
        None,
    )
    assert summary is not None, providers
    # Only the environment variable name is reported; its placeholder value
    # stays in the host process and is never printed or saved.
    assert summary.get("api_key_source") == "env:CLEVIS_LOCAL_MAGPIE_KEY", summary
    assert summary.get("has_api_key") is True, summary
    assert summary.get("name") == providers.get("default_provider"), providers
    print(
        "providers: default route uses isolated openai_chat_completions config with placeholder env only"
    )

    print("== magpie e2e 2: real model chat through home surface with tool loop ==")
    initial = banana_status()
    deadline = time.time() + 12
    while time.time() < deadline:
        chat = initial.get("chat", {})
        if chat.get("initialized") is True and chat.get("status") == "ready":
            break
        time.sleep(0.1)
        initial = banana_status()
    assert initial.get("chat", {}).get("status") == "ready", initial.get("chat")
    wait_surface(
        "banana.home.sidebar",
        lambda s: find_node(s, "banana.sidebar.banana") is not None
        and find_node(s, "banana.agent.entry") is None,
        desc="home sidebar with Banana chat entry and hidden overlay",
    )
    bridge_action("banana.home.sidebar", "banana.sidebar.banana", "session.banana")
    wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.input") is not None
        and node_field(s, "banana.chat.title") == "Super Banana"
        and node_field(s, "banana.chat.preset") == "banana",
        desc="Banana direct chat opened in the main column",
    )
    wait_element_synced("banana.home", "banana.input")

    goal = (
        "You must call the list tool exactly once to inspect the visible Clevis UI elements, "
        "then answer in one short sentence stating how many elements it returned and naming one "
        "element id. Do not call any other tool."
    )
    submit = bridge_action("banana.home", "banana.input", "chat.send", goal, True)
    assert submit["result"] == {"submitted": True}, submit

    deadline = time.time() + 150
    last_status = None
    final_status = None
    while time.time() < deadline:
        current = banana_status()
        last_status = current
        chat = current.get("chat", {})
        status = chat.get("status")
        if status in ("error", "denied", "timeout", "max_steps", "cancelled"):
            raise AssertionError(
                "real model run failed: "
                + json.dumps(
                    {"status": status, "error": chat.get("error")}, ensure_ascii=False
                )
            )
        messages = chat.get("messages") or []
        tool_calls = [
            call
            for message in messages
            for call in (message.get("tool_calls") or [])
        ]
        if (
            status == "completed"
            and chat.get("error") is None
            and chat.get("pending_confirmation") == []
        ):
            entries_now = history()["entries"]
            has_tool_success = any(
                entry.get("role") == "tool"
                and entry.get("is_error") is False
                and entry.get("name") == "list"
                for entry in entries_now
            )
            assistant_finals = [
                entry
                for entry in entries_now
                if entry.get("role") == "assistant"
                and (entry.get("content") or "").strip()
                and not entry.get("tool_calls")
            ]
            if has_tool_success and assistant_finals:
                final_status = current
                break
        time.sleep(0.2)
    if final_status is None:
        raise AssertionError(
            "timed out waiting for real model tool loop; last chat="
            + json.dumps(last_status.get("chat", {}) if last_status else None, ensure_ascii=False)[:2500]
        )
    print("real model chat completed; validating history, audit, surface and screenshot")

    entries = history()["entries"]
    assert entries and entries[0]["role"] == "user" and entries[0]["content"] == goal, entries[:1]
    assistant_calls = [
        entry
        for entry in entries
        if entry.get("role") == "assistant" and entry.get("tool_calls")
    ]
    assert assistant_calls, entries
    tool_entries = [
        entry for entry in entries if entry.get("role") == "tool" and entry.get("name") == "list"
    ]
    assert tool_entries, entries
    tool_entry = tool_entries[0]
    assert tool_entry.get("is_error") is False, tool_entry
    tool_payload = json.loads(tool_entry["content"])
    assert tool_payload.get("ok") is True, tool_payload
    output = tool_payload.get("output") or {}
    assert output.get("count", 0) >= 1, output
    final_answer = next(
        entry["content"].strip()
        for entry in reversed(entries)
        if entry.get("role") == "assistant"
        and (entry.get("content") or "").strip()
        and not entry.get("tool_calls")
    )
    assert final_answer and "mock: completed" not in final_answer, final_answer
    assert all(entry.get("preset") == "banana" for entry in entries), entries

    audit = call("/agent/tools", "audit", {"session_id": "banana-singleton", "limit": 100})
    events = audit.get("events") or []
    assert any(
        event.get("tool") == "list"
        and event.get("outcome") == "ok"
        and event.get("error_code") is None
        and event.get("caller_id") == "agent-runtime"
        for event in events
    ), events

    _, home_surface = wait_surface(
        "banana.home",
        lambda s: node_field(s, "banana.chat.status") == "Completed"
        and "You" in payload_text(s)
        and final_answer[:80] in payload_text(s),
        desc="main Banana chat surface with real model answer",
    )
    elements = wait_element_synced("banana.home", "banana.input")
    input_element = next(
        e
        for e in elements.get("elements", [])
        if e.get("surface_id") == "banana.home" and e.get("node_id") == "banana.input"
    )
    assert input_element.get("value") in ("", None), input_element
    screenshot_stats = screenshot_non_black("magpie-home-chat.png")

    save_json("status-initial.json", initial)
    save_json("status-final.json", final_status)
    save_json("history-final.json", entries)
    save_json("audit-final.json", audit)
    save_json("surface-agent-final.json", home_surface)
    save_json("elements-final.json", elements)
    save_json(
        "model-tool-evidence.json",
        {
            "model": model,
            "base_url": MAGPIE_URL,
            "goal": goal,
            "tool_call": assistant_calls[0]["tool_calls"][0],
            "tool_result_ok": tool_payload.get("ok"),
            "tool_result_count": output.get("count"),
            "final_answer": final_answer,
            "provider": summary,
            "screenshot": screenshot_stats,
        },
    )
    print("magpie real-model e2e: ok")
    print("tool loop: list -> tool ok -> final answer; home surface and audit updated")
finally:
    stop_host()
PY

echo "magpie-chat acceptance artifacts in $OUT_DIR"
ls -1 "$OUT_DIR"
