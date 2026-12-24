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
        ("agent-banana", "/agent/model"),
        ("agent-model", "/common/storage"),
        ("agent-model", "/ui/agent-banana-state"),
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
    wait_renderer_ready()
    call("/ui/render/r-gpui", "activate", {})
    time.sleep(0.8)

    print("== magpie e2e 0: unconfigured host must not pretend a mock reply succeeded ==")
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
    unconfigured_submit = bridge_action(
        "banana.home", "banana.input", "chat.send", "hello without a configured model", True
    )
    unconfigured_result = unconfigured_submit.get("result") or {}
    assert unconfigured_result.get("submitted") is False, unconfigured_submit
    assert (unconfigured_result.get("error") or {}).get("code") == "MODEL_NOT_CONFIGURED", unconfigured_submit
    _, unconfigured_surface = wait_surface(
        "banana.home",
        lambda s: "MODEL_NOT_CONFIGURED" in payload_text(s)
        and find_node(s, "banana.chat.error_panel") is not None,
        desc="unconfigured error visible in the conversation",
    )
    unconfigured_status = banana_status()
    assert unconfigured_status.get("chat", {}).get("status") == "error", unconfigured_status
    assert unconfigured_status.get("chat", {}).get("error", {}).get("code") == "MODEL_NOT_CONFIGURED", unconfigured_status
    assert "mock: completed" not in payload_text(unconfigured_surface)
    save_json("status-unconfigured.json", unconfigured_status)
    save_json("surface-unconfigured.json", unconfigured_surface)
    print("unconfigured: visible MODEL_NOT_CONFIGURED feedback, no mock reply")

    print("== magpie e2e 1: configure provider/model/effort/headers from the home model panel ==")
    bridge_action("banana.home", "banana.model.selector", "model.menu.toggle")
    wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.model.menu") is not None
        and find_node(s, "banana.model.panel.open") is not None,
        desc="model selector dropdown menu",
    )
    bridge_action("banana.home", "banana.model.panel.open", "model.panel.open")
    wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.model.config_panel") is not None
        and find_node(s, "banana.model.field.base_url") is not None
        and find_node(s, "banana.messages") is None,
        desc="model settings panel",
    )
    bridge_action("banana.home", "banana.model.provider.new", "model.edit.new")
    for node_id, value in [
        ("banana.model.field.name", "magpie"),
        ("banana.model.field.base_url", MAGPIE_URL),
        ("banana.model.field.api_key_env", "CLEVIS_LOCAL_MAGPIE_KEY"),
        ("banana.model.field.model", model),
        ("banana.model.field.headers", '{"X-Magpie-Test":"1"}'),
    ]:
        bridge_action("banana.home", node_id, "model.draft", value, True)
    kind_button = wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.model.kind.openai_chat_completions") is not None,
        desc="protocol buttons on model panel",
    )[1]
    assert find_node(kind_button, "banana.model.kind.openai_chat_completions").get("selected") is True, kind_button
    bridge_action("banana.home", "banana.model.draft.effort.3", "model.draft.effort")
    discover = bridge_action("banana.home", "banana.model.discover", "model.discover")
    discover_result = discover.get("result") or {}
    assert discover_result.get("ok") is True and discover_result.get("count", 0) > 0, discover
    _, discovered_surface = wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.model.discovered.0") is not None
        and "Discovered models" in payload_text(s),
        desc="provider model discovery results in panel",
    )
    assert model in payload_text(discovered_surface), model
    save_provider = bridge_action("banana.home", "banana.model.save", "model.save")
    save_result = save_provider.get("result") or {}
    assert save_result.get("ok") is True, save_provider
    providers = call("/agent/model", "providers", {})
    save_json("providers.json", providers)
    summary = next(
        (
            entry
            for entry in providers.get("providers", [])
            if entry.get("name") == "magpie"
        ),
        None,
    )
    assert summary is not None, providers
    assert summary.get("base_url") == MAGPIE_URL and summary.get("model") == model, summary
    assert summary.get("api_key_source") == "env:CLEVIS_LOCAL_MAGPIE_KEY", summary
    assert summary.get("has_api_key") is True, summary
    assert summary.get("name") == providers.get("default_provider"), providers
    config_get = call("/agent/model", "config_get", {})
    save_json("config-get.json", config_get)
    magpie_config = config_get["config"]["providers"]["magpie"]
    assert magpie_config["headers"]["X-Magpie-Test"] == "1", magpie_config
    assert "api_key" not in magpie_config, magpie_config
    assert magpie_config.get("defaults", {}).get("reasoning", {}).get("effort") == "max", magpie_config
    serialized_config = json.dumps(config_get, ensure_ascii=False)
    serialized_status = json.dumps(banana_status(), ensure_ascii=False)
    assert "local-magpie-placeholder" not in serialized_config, "API key placeholder leaked into config API"
    assert "local-magpie-placeholder" not in serialized_status, "API key placeholder leaked into UI status"
    assert config_get.get("persisted") is True and config_get.get("source") == "storage", config_get
    saved_status = banana_status()
    assert saved_status.get("model", {}).get("source") == "storage", saved_status.get("model")
    assert saved_status.get("model", {}).get("persisted") is True, saved_status.get("model")
    assert saved_status.get("active_model_selection") == {
        "provider": "magpie",
        "model": model,
        "effort": "max",
    }, saved_status.get("active_model_selection")
    print("config UI: saved provider/base URL/api key env/model/effort/headers to host storage without leaking key")
    bridge_action("banana.home", "banana.model.panel.close", "model.panel.close")
    wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.model.config_panel") is None
        and find_node(s, "banana.messages") is not None
        and find_node(s, "banana.model.selector") is not None,
        desc="model panel closed back to chat",
    )

    print("== magpie e2e 1a: API key field saves to host storage without echoing the key ==")
    test_secret = "ui-test-secret-value"
    bridge_action("banana.home", "banana.model.selector", "model.menu.toggle")
    wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.model.menu") is not None
        and find_node(s, "banana.model.panel.open") is not None,
        desc="model menu reopened for API key test",
    )
    bridge_action("banana.home", "banana.model.panel.open", "model.panel.open")
    wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.model.config_panel") is not None
        and find_node(s, "banana.model.provider.new") is not None,
        desc="model panel reopened for API key test",
    )
    bridge_action("banana.home", "banana.model.provider.new", "model.edit.new")
    for node_id, value in [
        ("banana.model.field.name", "keytest"),
        ("banana.model.field.base_url", "http://127.0.0.1:9/v1"),
        ("banana.model.field.model", "dummy-model"),
        ("banana.model.field.api_key", test_secret),
    ]:
        bridge_action("banana.home", node_id, "model.draft", value, True)
    key_save = bridge_action("banana.home", "banana.model.save", "model.save")
    assert (key_save.get("result") or {}).get("ok") is True, key_save
    providers_key = call("/agent/model", "providers", {})
    key_summary = next(
        (entry for entry in providers_key.get("providers", []) if entry.get("name") == "keytest"),
        None,
    )
    assert key_summary is not None, providers_key
    assert key_summary.get("has_api_key") is True, key_summary
    assert key_summary.get("api_key_source") == "config", key_summary
    config_key = call("/agent/model", "config_get", {})
    serialized_key_config = json.dumps(config_key, ensure_ascii=False)
    serialized_key_status = json.dumps(banana_status(), ensure_ascii=False)
    assert test_secret not in serialized_key_config, "api_key leaked into config_get response"
    assert test_secret not in serialized_key_status, "api_key leaked into UI status"
    assert "api_key" not in config_key["config"]["providers"]["keytest"], config_key
    save_json("config-get-with-keytest.json", config_key)
    # Restore magpie as the default route after exercising the API key field.
    panel_surface = wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.model.config_panel") is not None
        and any(
            node.get("action") == "model.edit.provider" and node.get("label") == "magpie"
            for node in walk_nodes(s["contribution"]["root"])
        ),
        desc="provider buttons after saving keytest",
    )[1]
    magpie_button = next(
        node
        for node in walk_nodes(panel_surface["contribution"]["root"])
        if node.get("action") == "model.edit.provider" and node.get("label") == "magpie"
    )
    bridge_action("banana.home", magpie_button["id"], "model.edit.provider")
    restore_save = bridge_action("banana.home", "banana.model.save", "model.save")
    assert (restore_save.get("result") or {}).get("ok") is True, restore_save
    providers = call("/agent/model", "providers", {})
    assert providers.get("default_provider") == "magpie", providers
    print("api key field: stored (redacted in API/UI), magpie restored as default")
    bridge_action("banana.home", "banana.model.panel.close", "model.panel.close")
    wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.model.config_panel") is None
        and find_node(s, "banana.model.selector") is not None,
        desc="model panel closed after API key test",
    )

    print("== magpie e2e 1b: model selector really switches provider/model/effort ==")
    bridge_action("banana.home", "banana.model.selector", "model.menu.toggle")
    _, menu_surface = wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.model.menu") is not None
        and any(
            node.get("action") == "model.select_provider" and node.get("label") == "magpie"
            for node in walk_nodes(s["contribution"]["root"])
        ),
        desc="model menu lists the saved provider",
    )
    assert any(
        node.get("action") == "model.select_provider"
        and node.get("label") == "magpie"
        and node.get("selected") is True
        for node in walk_nodes(menu_surface["contribution"]["root"])
    ), menu_surface
    assert any(
        node.get("action") == "model.select_model" and model.split("/")[-1] in str(node.get("label"))
        for node in walk_nodes(menu_surface["contribution"]["root"])
    ), menu_surface
    high_node = next(
        node
        for node in walk_nodes(menu_surface["contribution"]["root"])
        if node.get("action") == "model.select_effort" and node.get("label") == "high"
    )
    bridge_action("banana.home", high_node["id"], "model.select_effort")
    wait_surface(
        "banana.home",
        lambda s: all(
            node.get("id") != "banana.model.selector" or "high" in str(node.get("label"))
            for node in walk_nodes(s["contribution"]["root"])
        )
        and "high" in (banana_status().get("model_selection_label") or ""),
        desc="effort switched to high",
    )
    bridge_action("banana.home", "banana.model.selector", "model.menu.toggle")
    _, menu_surface = wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.model.menu") is not None,
        desc="model menu reopened for effort switch",
    )
    max_node = next(
        node
        for node in walk_nodes(menu_surface["contribution"]["root"])
        if node.get("action") == "model.select_effort" and node.get("label") == "max"
    )
    bridge_action("banana.home", max_node["id"], "model.select_effort")
    wait_surface(
        "banana.home",
        lambda s: all(
            node.get("id") != "banana.model.selector" or "max" in str(node.get("label"))
            for node in walk_nodes(s["contribution"]["root"])
        )
        and (banana_status().get("model_selection_label") or "").startswith("magpie · "),
        desc="effort switched to max and selector shows magpie · model max",
    )
    selector_label = banana_status().get("model_selection_label")
    print(f"selector: {selector_label}")
    save_json("selector-switch.json", {"label": selector_label, "selection": banana_status().get("active_model_selection")})

    print("== magpie e2e 2: real model chat through home surface with tool loop ==")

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

    print(f"real final answer: {final_answer!r}")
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
    final_status = final_status or banana_status()
    stream = final_status.get("chat", {}).get("model_stream") or {}
    assert stream.get("phase") == "completed", stream
    assert stream.get("provider") == "magpie", stream
    assert stream.get("model") == model, stream
    assert stream.get("effort") == "max", stream
    assert stream.get("ttft_ms") is not None and stream["ttft_ms"] >= 0, stream
    assert stream.get("tokens_per_second") and stream["tokens_per_second"] > 0, stream
    assert stream.get("usage", {}).get("output_tokens", 0) > 0, stream
    assert stream.get("total_tokens", 0) > 0, stream
    selector_node = find_node(home_surface, "banana.model.selector")
    assert selector_node is not None and "max" in str(selector_node.get("label")), selector_node
    assert model.split("/")[-1] in str(selector_node.get("label")), selector_node
    for required in [
        "banana.model.selector",
        "banana.model.ttft",
        "banana.model.speed",
        "banana.model.tokens",
        "banana.chat.disclaimer",
    ]:
        assert find_node(home_surface, required) is not None, f"missing {required} on final chat surface"
    assert find_node(home_surface, "banana.composer.attach") is None
    assert find_node(home_surface, "banana.composer.plus") is None
    assert "local-magpie-placeholder" not in payload_text(home_surface)
    saved_final_status = final_status
    final_status = saved_final_status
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
            "selector_label": selector_label,
            "model_stream": stream,
            "screenshot": screenshot_stats,
        },
    )
    print("== magpie e2e 3: normal project session uses the real model under normal preset ==")
    call(
        "/agent/workspace",
        "workspace_register",
        {"id": "ws-magpie", "name": "Magpie Project", "dir_path": "/tmp/magpie-project"},
    )
    call(
        "/agent/workspace",
        "session_create",
        {
            "workspace_id": "ws-magpie",
            "session_id": "magpie-s1",
            "name": "Normal real chat",
            "preset": "normal",
        },
    )
    _, sidebar_surface = wait_surface(
        "banana.home.sidebar",
        lambda s: any(
            node.get("payload") == {"session_id": "magpie-s1"}
            for node in walk_nodes(s["contribution"]["root"])
        ),
        desc="sidebar lists the new normal magpie session",
    )
    session_node = next(
        node
        for node in walk_nodes(sidebar_surface["contribution"]["root"])
        if node.get("payload") == {"session_id": "magpie-s1"}
    )
    bridge_action("banana.home.sidebar", session_node["id"], session_node.get("action") or "session.select")
    wait_surface(
        "banana.home",
        lambda s: node_field(s, "banana.chat.title") == "Normal real chat"
        and node_field(s, "banana.chat.preset") == "normal"
        and node_field(s, "banana.chat.scope") == "UI actions",
        desc="normal project session selected",
    )
    normal_goal = "Reply with the single word OK. Do not call any tools."
    normal_submit = bridge_action("banana.home", "banana.input", "chat.send", normal_goal, True)
    assert normal_submit["result"] == {"submitted": True}, normal_submit
    normal_deadline = time.time() + 90
    normal_final = None
    last_normal = None
    while time.time() < normal_deadline:
        current = banana_status()
        last_normal = current
        active = current.get("active_chat") or {}
        status = active.get("status")
        if status in ("error", "denied", "timeout", "max_steps", "cancelled"):
            raise AssertionError(
                "normal real model run failed: "
                + json.dumps({"status": status, "error": active.get("error")}, ensure_ascii=False)
            )
        if active.get("session_id") == "magpie-s1" and status == "completed" and active.get("error") is None:
            normal_entries_now = history("magpie-s1")["entries"]
            if any(
                entry.get("role") == "assistant"
                and (entry.get("content") or "").strip()
                and not entry.get("tool_calls")
                for entry in normal_entries_now
            ):
                normal_final = current
                break
        time.sleep(0.15)
    if normal_final is None:
        raise AssertionError(
            "timed out waiting for normal real model chat; last="
            + json.dumps(last_normal, ensure_ascii=False)[:2000]
        )
    normal_entries = history("magpie-s1")["entries"]
    assert normal_entries and normal_entries[0]["content"] == normal_goal, normal_entries[:2]
    assert all(entry.get("preset") == "normal" for entry in normal_entries), normal_entries
    normal_answer = next(
        entry["content"].strip()
        for entry in reversed(normal_entries)
        if entry.get("role") == "assistant"
        and (entry.get("content") or "").strip()
        and not entry.get("tool_calls")
    )
    assert normal_answer and "mock: completed" not in normal_answer, normal_answer
    normal_stream = (normal_final.get("active_chat") or {}).get("model_stream") or {}
    assert normal_stream.get("provider") == "magpie", normal_stream
    assert normal_stream.get("model") == model, normal_stream
    assert normal_stream.get("effort") == "max", normal_stream
    assert normal_stream.get("usage", {}).get("output_tokens", 0) > 0, normal_stream
    save_json("status-normal-real.json", normal_final)
    save_json("history-normal-real.json", normal_entries)
    print(f"normal session: real magpie reply under normal preset ({normal_answer[:60]})")

    print("== magpie e2e 4: model config persists across model reload and host restart ==")
    reload_model = subprocess.run(
        [CLEVIS, "plugin", "reload", "agent-model", "--socket", SOCK],
        text=True,
        capture_output=True,
    )
    assert reload_model.returncode == 0, (reload_model.stdout, reload_model.stderr)
    providers_reload = call("/agent/model", "providers", {})
    reload_summary = next(
        (entry for entry in providers_reload.get("providers", []) if entry.get("name") == "magpie"),
        None,
    )
    assert reload_summary is not None, providers_reload
    assert reload_summary.get("base_url") == MAGPIE_URL and reload_summary.get("model") == model, reload_summary
    assert reload_summary.get("api_key_source") == "env:CLEVIS_LOCAL_MAGPIE_KEY", reload_summary
    stop_host()
    start_host()
    grant_all()
    wait_renderer_ready()
    call("/ui/render/r-gpui", "activate", {})
    time.sleep(0.8)
    providers_restart = call("/agent/model", "providers", {})
    restart_summary = next(
        (entry for entry in providers_restart.get("providers", []) if entry.get("name") == "magpie"),
        None,
    )
    assert restart_summary is not None, providers_restart
    assert restart_summary.get("base_url") == MAGPIE_URL and restart_summary.get("model") == model, restart_summary
    assert restart_summary.get("name") == providers_restart.get("default_provider"), providers_restart
    wait_surface(
        "banana.home.sidebar",
        lambda s: find_node(s, "banana.sidebar.banana") is not None,
        timeout=20,
        desc="sidebar after host restart",
    )
    bridge_action("banana.home.sidebar", "banana.sidebar.banana", "session.banana")
    _, restart_surface = wait_surface(
        "banana.home",
        lambda s: find_node(s, "banana.model.selector") is not None
        and "magpie" in str(find_node(s, "banana.model.selector").get("label"))
        and "max" in str(find_node(s, "banana.model.selector").get("label")),
        timeout=20,
        desc="persisted provider/model/effort in selector after host restart",
    )
    restart_status = banana_status()
    assert restart_status.get("model", {}).get("source") == "storage", restart_status.get("model")
    assert restart_status.get("model", {}).get("persisted") is True, restart_status.get("model")
    config_after_restart = call("/agent/model", "config_get", {})
    assert config_after_restart.get("persisted") is True, config_after_restart
    serialized_after = json.dumps(config_after_restart, ensure_ascii=False)
    assert "local-magpie-placeholder" not in serialized_after
    save_json("providers-after-restart.json", providers_restart)
    save_json("config-get-after-restart.json", config_after_restart)
    save_json("status-after-restart.json", restart_status)
    save_json("surface-after-restart.json", restart_surface)
    print("restart: provider/base URL/model/effort persisted via /common/storage without key leakage")

    print("magpie real-model e2e: ok")
    print("tool loop: list -> tool ok -> final answer; home surface and audit updated")

finally:
    stop_host()
PY

echo "magpie-chat acceptance artifacts in $OUT_DIR"
ls -1 "$OUT_DIR"
