#!/usr/bin/env bash
# Real-host acceptance for dependency-tree gated capabilities.
#
# Phase 1 stages the complete plugin set WITHOUT /common/clevis-gateway and
# with a demo plugin that has a missing required import (isolated run/data
# directory, never touching the live preview):
#   - snapshot shows agent-tools optional_missing /common/clevis-gateway and
#     pending-demo pending/pending_missing;
#   - banana tool list withholds clevis.discover/describe/invoke and reports
#     them unavailable while normal UI tools remain exposed and executable;
#   - a direct clevis.discover call returns a typed missing-dependency error;
#   - the settings dependency graph shows red required-missing / pending nodes
#     and yellow optional-missing nodes;
#   - the Banana direct chat shows a red MISSING DEPENDENCY / Gateway
#     unavailable banner.
# Phase 2 restarts the same data directory with the canonical staging (with
# /common/clevis-gateway): the warning disappears, the dependency graph is
# clean, the tools return, and clevis.discover returns 23 services.
#
# Requires CLEVIS_ROOT pointing at a Clevis worktree built in release mode,
# release artifacts from this worktree, an X11 DISPLAY (use xvfb-run -a) and
# xdotool.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

CLEVIS_ROOT="${CLEVIS_ROOT:?CLEVIS_ROOT must point at a Clevis checkout with release binaries}"
OUT_DIR="${OUT_DIR:-$ROOT/artifacts/missing-gateway}"
RUN_DIR="${RUN_DIR:-$ROOT/.cdeps}"
CLEVIS="$CLEVIS_ROOT/target/release/clevis"
HOST="$CLEVIS_ROOT/target/release/clevis-host"

if [ ! -x "$CLEVIS" ] || [ ! -x "$HOST" ]; then
  echo "missing Clevis binaries under $CLEVIS_ROOT/target/release" >&2
  exit 1
fi
if [ -z "${DISPLAY:-}" ]; then
  echo "DISPLAY is not set; run under xvfb-run -a for an isolated display" >&2
  exit 1
fi
if ! command -v python3 >/dev/null 2>&1; then
  echo "python3 is required" >&2
  exit 1
fi

unset WAYLAND_DISPLAY
rm -rf "$RUN_DIR" "$OUT_DIR"
mkdir -p "$OUT_DIR/phase1" "$OUT_DIR/phase2" "$RUN_DIR/data"

python3 - "$CLEVIS" "$HOST" "$ROOT" "$RUN_DIR" "$OUT_DIR" <<'PY'
import atexit
import json
import os
import shutil
import subprocess
import sys
import time

CLEVIS, HOST, ROOT, RUN_DIR, OUT_DIR = sys.argv[1:6]
PLUGIN_DIR = os.path.join(RUN_DIR, "plugins")
SOCK = os.path.join(RUN_DIR, "control.sock")
CONF = os.path.join(RUN_DIR, "clevis.conf")
LOG = os.path.join(OUT_DIR, "host.log")
STAGE = os.path.join(ROOT, "scripts", "stage-preview-plugins.sh")
host = None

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

RELOADS = ["context", "model", "ui", "tools", "runtime", "workspace", "banana-state", "banana"]


def save_json(relative, value):
    path = os.path.join(OUT_DIR, relative)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(value, handle, ensure_ascii=False, indent=2)
    return path


def run_path(relative):
    return os.path.join(OUT_DIR, relative)


def call_raw(service, method, payload=None):
    cmd = [CLEVIS, "call", service, method, "--socket", SOCK]
    if payload is not None:
        cmd += ["--payload", json.dumps(payload, ensure_ascii=False, separators=(",", ":"))]
    return subprocess.run(cmd, text=True, capture_output=True)


def parse_call(result):
    if result.returncode != 0:
        raise AssertionError(f"clevis call failed ({result.returncode}): {result.stdout} {result.stderr}")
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


def snapshot_current():
    result = subprocess.run(
        [CLEVIS, "snapshot", "--socket", SOCK], text=True, capture_output=True
    )
    assert result.returncode == 0, (result.stdout, result.stderr)
    return json.loads(result.stdout)


def stage(*args):
    if os.path.exists(PLUGIN_DIR):
        shutil.rmtree(PLUGIN_DIR)
    env = dict(os.environ)
    env["CLEVIS_ROOT"] = os.path.dirname(os.path.dirname(os.path.dirname(HOST)))
    result = subprocess.run(
        [STAGE, PLUGIN_DIR, *args], text=True, capture_output=True, env=env
    )
    assert result.returncode == 0, (result.stdout, result.stderr)
    return result.stdout.strip()


def write_conf():
    with open(CONF, "w", encoding="utf-8") as handle:
        handle.write(
            "\n".join(
                [
                    f"plugin_dir {PLUGIN_DIR}",
                    f"data_dir {os.path.join(RUN_DIR, 'data')}",
                    f"control_socket {SOCK}",
                    "db_shards 1",
                    "retire_delay_ms 400",
                    "drain_timeout_ms 2000",
                ]
            )
            + "\n"
        )


def start_host():
    global host
    for path in [SOCK, SOCK + ".token"]:
        try:
            os.unlink(path)
        except FileNotFoundError:
            pass
    log = open(LOG, "ab")
    host = subprocess.Popen([HOST, "serve", "--config", CONF], stdout=log, stderr=subprocess.STDOUT)
    deadline = time.time() + 20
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


atexit.register(stop_host)


def grant_all():
    for plugin, target in GRANTS:
        result = subprocess.run(
            [CLEVIS, "grant", plugin, target, "--socket", SOCK],
            text=True,
            capture_output=True,
        )
        assert result.returncode == 0, (plugin, target, result.stdout, result.stderr)


def reload_plugins():
    for name in RELOADS:
        result = subprocess.run(
            [CLEVIS, "plugin", "reload", f"agent-{name}", "--socket", SOCK],
            text=True,
            capture_output=True,
        )
        assert result.returncode == 0, (name, result.stdout, result.stderr)


def wait_renderer_ready():
    deadline = time.time() + 25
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


def prepare_host(allow_gateway):
    # Grants are enforced dynamically; reloading banana while an older
    # auto-loaded instance is still in its startup heartbeat can race surface
    # removal. Its coordinator retries initialization after grants arrive.
    grant_all()
    call_raw("/ui/render/r-gpui", "activate", {})
    wait_renderer_ready()
    call("/agent/workspace", "singleton_register", {})
    try:
        call(
            "/agent/workspace",
            "workspace_register",
            {"id": "ws-deps", "name": "Dependency Project", "dir_path": "/tmp/deps-project"},
        )
    except AssertionError as error:
        if "CONFLICT" not in str(error):
            raise
    try:
        call(
            "/agent/workspace",
            "session_create",
            {
                "workspace_id": "ws-deps",
                "session_id": "ws-deps-s1",
                "name": "Dependency Session",
                "preset": "normal",
            },
        )
    except AssertionError as error:
        if "CONFLICT" not in str(error):
            raise
    call("/ui/render/r-gpui", "activate", {})
    wait_renderer_ready()
    wait_status(
        lambda s: (s.get("chat") or {}).get("initialized") is True,
        timeout=20,
        desc="banana coordinator initialized",
    )
    deadline = time.time() + 15
    last_sync = None
    while time.time() < deadline:
        last_sync = sync_bridge()
        owners = {
            (surface.get("owner"), (surface.get("contribution") or {}).get("surface_id"))
            for surface in last_sync.get("surfaces", [])
        }
        if ("agent-banana", "banana.home.sidebar") in owners and (
            "agent-banana",
            "banana.home",
        ) in owners:
            break
        time.sleep(0.05)
    else:
        raise AssertionError(f"banana surfaces not published; sync={last_sync}")


def sync_bridge():
    return call("/ui/bridge", "sync", {})


def find_surface(sync, surface_id, owner="agent-banana"):
    for surface in sync.get("surfaces", []):
        contribution = surface.get("contribution") or {}
        if surface.get("owner") == owner and contribution.get("surface_id") == surface_id:
            return surface
    return None


def walk_nodes(node):
    yield node
    for child in node.get("children", []) or []:
        yield from walk_nodes(child)


def find_node(surface, node_id):
    for node in walk_nodes(surface["contribution"]["root"]):
        if node.get("id") == node_id:
            return node
    return None


def wait_surface(surface_id, predicate, timeout=20, desc="surface condition"):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            surface = find_surface(sync_bridge(), surface_id)
            assert surface is not None, f"surface {surface_id} missing"
            last = surface
            if predicate(surface):
                return surface
        except AssertionError as error:
            last = str(error)
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {desc}; last={str(last)[:2000]}")


def status():
    return call("/ui/agent-banana", "status", {})


def wait_status(predicate, timeout=15, desc="status condition"):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        current = status()
        last = current
        if predicate(current):
            return current
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {desc}; last={json.dumps(last, ensure_ascii=False)[:2000]}")


def elements():
    return call("/ui/render/r-gpui", "elements", {})["elements"]


def element_by_node(elements_list, node_id):
    for element in elements_list:
        if element.get("node_id") == node_id:
            return element
    return None


def wait_element(node_id, timeout=12, desc=None):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        current = elements()
        last = current
        element = element_by_node(current, node_id)
        if element is not None:
            return element
        time.sleep(0.05)
    raise AssertionError(
        f"timed out waiting for element {node_id or desc}; have {sorted({e.get('node_id') for e in last})[:80]}"
    )


def click_element(element):
    result = call_raw("/ui/render/r-gpui", "click", {"id": element["id"]})
    assert result.returncode == 0, (result.stdout, result.stderr)
    outer = json.loads(result.stdout)
    assert outer.get("ok") is True, outer


def wait_surface_synced(surface_id, node_id, timeout=10):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        surface = find_surface(sync_bridge(), surface_id)
        element = element_by_node(elements(), node_id)
        last = (surface.get("seq") if surface else None, element is not None)
        if surface is not None and element is not None and element.get("seq") == surface.get("seq"):
            return element
        time.sleep(0.05)
    raise AssertionError(f"r-gpui did not sync {surface_id}:{node_id}; last={last}")


def click_surface_node(surface_id, node_id):
    full = f"remote:agent-banana/{surface_id}:{node_id}"
    deadline = time.time() + 12
    last = None
    while time.time() < deadline:
        wait_surface_synced(surface_id, node_id)
        result = call_raw("/ui/render/r-gpui", "click", {"id": full})
        if result.returncode == 0:
            outer = json.loads(result.stdout)
            if outer.get("ok") is True:
                return parse_call(result)
        last = (result.stdout, result.stderr)
        time.sleep(0.15)
    raise AssertionError(f"click {full} failed: {last}")


def screenshot(relative):
    path = run_path(relative)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    result = call("/ui/render/r-gpui", "screenshot", {"out": path})
    assert result.get("ok") is True, result
    return path


def select_banana_direct():
    deadline = time.time() + 15
    last = None
    while time.time() < deadline:
        try:
            click_surface_node("banana.home.sidebar", "banana.sidebar.banana")
            wait_status(
                lambda s: s.get("active_session_id") == "banana-singleton"
                and (s.get("active_chat") or {}).get("preset") == "banana",
                timeout=3,
                desc="banana direct session selected",
            )
            wait_surface(
                "banana.home",
                lambda surface: (find_node(surface, "banana.chat.scope") or {}).get("text")
                == "Full Clevis control"
                and find_node(surface, "banana.input") is not None,
                timeout=4,
                desc="banana direct chat surface",
            )
            wait_surface_synced("banana.home", "banana.input", timeout=6)
            return
        except AssertionError as error:
            try:
                sync = sync_bridge()
                last = (
                    f"{error}; sync surfaces="
                    + str(
                        [
                            (s.get("owner"), (s.get("contribution") or {}).get("surface_id"))
                            for s in sync.get("surfaces", [])
                        ]
                    )
                    + f"; seq={sync.get('seq')} bridge={sync.get('bridge_id')}"
                )
            except Exception as sync_error:
                last = f"{error}; sync_error={sync_error}"
            time.sleep(0.2)
    raise AssertionError(f"could not select banana direct chat: {last}")


def open_settings_map():
    orb = wait_element("shell.settings.orb")
    click_element(orb)
    wait_element("admin.map.node.agent-tools", timeout=12, desc="settings graph")
    wait_element("admin.map.node.agent-banana", timeout=12)
    time.sleep(0.8)
    return elements()


# ---------------------------------------------------------------------------
# Phase 1: gateway missing + required-missing pending demo plugin
# ---------------------------------------------------------------------------
print("staging missing-gateway scenario:", stage("--without-gateway", "--with-pending-demo"))
write_conf()
start_host()
prepare_host(False)

phase1 = {}
snapshot = snapshot_current()
save_json("phase1/snapshot.json", snapshot)
plugins = {plugin["plugin_id"]: plugin for plugin in snapshot["plugins"]}
agent_tools = plugins["agent-tools"]
gateway_import = next(
    item for item in agent_tools["dependencies"]["imports"]
    if item["path"] == "/common/clevis-gateway"
)
assert agent_tools["state"] == "accepting", agent_tools["state"]
assert agent_tools["dependencies"]["status"] == "optional_missing", agent_tools["dependencies"]
assert gateway_import["optional"] is True
assert gateway_import["status"] == "optional_missing"
assert "clevis-gateway" in gateway_import["reason"]
assert gateway_import["provider"] is None
pending_demo = plugins["pending-demo"]
assert pending_demo["state"] == "pending", pending_demo["state"]
assert pending_demo["dependencies"]["status"] == "pending_missing"
assert pending_demo["dependencies"]["imports"][0]["path"] == "/missing/required"
assert pending_demo["dependencies"]["imports"][0]["status"] == "pending_missing"
assert "no provider" in pending_demo["dependencies"]["reason"]
phase1["snapshot"] = {
    "agent_tools_import_status": gateway_import["status"],
    "agent_tools_reason": gateway_import["reason"],
    "pending_demo_state": pending_demo["state"],
    "pending_demo_status": pending_demo["dependencies"]["status"],
    "pending_demo_reason": pending_demo["dependencies"]["reason"],
}

normal_tools = call(
    "/agent/tools", "list", {"session_id": "ws-deps-s1", "preset": "normal"}
)
banana_tools = call(
    "/agent/tools", "list", {"session_id": "banana-singleton", "preset": "banana"}
)
save_json("phase1/tools-normal.json", normal_tools)
save_json("phase1/tools-banana.json", banana_tools)
ui_names = {"click", "drag", "list", "screenshot", "scroll", "type"}
normal_names = {tool["name"] for tool in normal_tools["tools"]}
banana_names = {tool["name"] for tool in banana_tools["tools"]}
assert normal_names == ui_names, normal_names
assert normal_names | {"clevis.discover", "clevis.describe", "clevis.invoke"} >= banana_names
assert banana_names == ui_names, banana_names
assert normal_tools.get("unavailable", []) == []
unavailable = {tool["name"]: tool for tool in banana_tools.get("unavailable", [])}
assert set(unavailable) == {"clevis.discover", "clevis.describe", "clevis.invoke"}, unavailable
for entry in unavailable.values():
    assert entry["code"] == "GATEWAY_UNAVAILABLE", entry
    assert entry["dependency"] == "/common/clevis-gateway", entry
    assert "missing dependency" in entry["reason"], entry
phase1["tools"] = {
    "normal": sorted(normal_names),
    "banana": sorted(banana_names),
    "unavailable": sorted(unavailable),
}

ui_tool = call(
    "/agent/tools",
    "execute",
    {
        "name": "list",
        "arguments": {},
        "session_id": "banana-singleton",
        "preset": "banana",
    },
)
save_json("phase1/tool-list-execute.json", ui_tool)
assert ui_tool["ok"] is True and ui_tool["output"]["count"] > 0, ui_tool

missing_call = call_raw(
    "/agent/tools",
    "execute",
    {
        "name": "clevis.discover",
        "arguments": {},
        "session_id": "banana-singleton",
        "preset": "banana",
    },
)
save_json(
    "phase1/tool-discover-missing.json",
    {
        "returncode": missing_call.returncode,
        "stdout": missing_call.stdout,
        "stderr": missing_call.stderr,
    },
)
assert missing_call.returncode != 0, missing_call.stdout
combined = (missing_call.stdout + missing_call.stderr)
assert "GATEWAY_UNAVAILABLE" in combined, combined
assert "missing dependency" in combined and "/common/clevis-gateway" in combined, combined

audit = call("/agent/tools", "audit", {"session_id": "banana-singleton", "limit": 100})
save_json("phase1/audit.json", audit)
events = audit["events"]
assert any(
    event["tool"] == "clevis.discover"
    and event["outcome"] == "error"
    and event["error_code"] == "GATEWAY_UNAVAILABLE"
    and "missing dependency" in (event.get("error") or "")
    for event in events
), events
assert any(
    event["tool"] == "list" and event["outcome"] == "ok" for event in events
), events
phase1["audit"] = {
    "clevis_discover_error": next(
        event for event in events if event["tool"] == "clevis.discover"
    ),
    "ui_list_ok": any(event["tool"] == "list" and event["outcome"] == "ok" for event in events),
}

wait_status(
    lambda s: (s.get("dependencies") or {}).get("gateway_available") is False
    and "/common/clevis-gateway" in ((s.get("dependencies") or {}).get("missing") or []),
    desc="banana status reports missing gateway",
)
banana_status_missing = status()
save_json("phase1/banana-status.json", banana_status_missing)
phase1["banana_status"] = banana_status_missing.get("dependencies")

select_banana_direct()
warning_surface = wait_surface(
    "banana.home",
    lambda surface: find_node(surface, "banana.chat.dependency_warning") is not None,
    desc="banana chat missing dependency banner",
)
save_json("phase1/banana-chat-surface.json", warning_surface)
warning_node = find_node(warning_surface, "banana.chat.dependency_warning")
warning_text = find_node(warning_surface, "banana.chat.dependency_warning.text")["text"]
assert warning_node.get("tone") == "danger", warning_node
assert "Gateway unavailable" in warning_text, warning_text
assert "missing dependency /common/clevis-gateway" in warning_text, warning_text
phase1["banana_warning"] = {
    "node_id": warning_node["id"],
    "tone": warning_node.get("tone"),
    "text": warning_text,
}
screenshot("phase1/banana-chat-warning.png")

settings_elements = open_settings_map()
save_json("phase1/settings-elements.json", settings_elements)
node_ids = {element.get("node_id") for element in settings_elements}
missing_nodes = sorted(
    node_id for node_id in node_ids if node_id and node_id.startswith("admin.map.missing.")
)
assert "admin.map.node.pending-demo" in node_ids, sorted(node_ids)
assert "admin.map.node.agent-tools" in node_ids, sorted(node_ids)
pending_missing_id = next(
    (node_id for node_id in missing_nodes if node_id.startswith("admin.map.missing.pending-demo.")),
    None,
)
optional_missing_id = next(
    (node_id for node_id in missing_nodes if node_id.startswith("admin.map.missing.agent-tools.")),
    None,
)
assert pending_missing_id is not None, missing_nodes
assert optional_missing_id is not None, missing_nodes
assert not any(node_id.startswith("admin.map.missing.ui-bridge.") for node_id in missing_nodes), missing_nodes
phase1["graph_elements"] = {
    "pending_plugin": "admin.map.node.pending-demo",
    "pending_missing": pending_missing_id,
    "optional_plugin": "admin.map.node.agent-tools",
    "optional_missing": optional_missing_id,
    "missing_nodes": missing_nodes,
}
screenshot("phase1/dependency-graph.png")

def open_plugin_detail(node_id, desc):
    settings_elements = elements()
    click_element(element_by_node(settings_elements, node_id))
    click_element(wait_element("admin.inspector.action", timeout=12, desc=f"{desc} inspector action"))
    wait_element("admin.detail.back_map", timeout=12, desc=desc)


# Pending required-missing plugin detail (red).
open_plugin_detail("admin.map.node.pending-demo", "pending plugin detail")
screenshot("phase1/plugin-pending-detail.png")
click_element(wait_element("admin.detail.back_map"))
wait_element("admin.map.node.agent-tools", timeout=12)

# Loaded plugin with optional missing gateway import detail (yellow).
open_plugin_detail("admin.map.node.agent-tools", "agent-tools detail")
screenshot("phase1/plugin-agent-tools-detail.png")
click_element(wait_element("admin.detail.back_map"))
wait_element("admin.map.node.pending-demo", timeout=12)

# Close settings before stopping the host.
click_element(wait_element("shell.settings.orb"))
wait_element("banana.input", timeout=12, desc="home restored")
save_json("phase1/summary.json", phase1)
stop_host()

# ---------------------------------------------------------------------------
# Phase 2: restart the same data dir with canonical staging (gateway present)
# ---------------------------------------------------------------------------
print("staging restored scenario:", stage())
write_conf()
start_host()
prepare_host(True)

phase2 = {}
snapshot = snapshot_current()
save_json("phase2/snapshot.json", snapshot)
plugins = {plugin["plugin_id"]: plugin for plugin in snapshot["plugins"]}
assert "pending-demo" not in plugins, sorted(plugins)
assert "clevis-gateway" in plugins, sorted(plugins)
agent_tools = plugins["agent-tools"]
assert agent_tools["state"] == "accepting"
assert agent_tools["dependencies"]["status"] == "active", agent_tools["dependencies"]
gateway_import = next(
    item for item in agent_tools["dependencies"]["imports"]
    if item["path"] == "/common/clevis-gateway"
)
assert gateway_import["status"] == "active", gateway_import
assert gateway_import["provider"]["plugin_id"] == "clevis-gateway", gateway_import
assert gateway_import["provider"]["version"] == 1, gateway_import
assert gateway_import["provider"]["state"] == "active", gateway_import
phase2["snapshot"] = {
    "agent_tools_import_status": gateway_import["status"],
    "provider": gateway_import["provider"],
    "pending_plugins": [pid for pid, plugin in plugins.items() if plugin["state"] == "pending"],
}

banana_tools = call(
    "/agent/tools", "list", {"session_id": "banana-singleton", "preset": "banana"}
)
normal_tools = call(
    "/agent/tools", "list", {"session_id": "ws-deps-s1", "preset": "normal"}
)
save_json("phase2/tools-banana.json", banana_tools)
save_json("phase2/tools-normal.json", normal_tools)
banana_names = {tool["name"] for tool in banana_tools["tools"]}
assert banana_names == ui_names | {"clevis.discover", "clevis.describe", "clevis.invoke"}, banana_names
assert banana_tools.get("unavailable", []) == [], banana_tools.get("unavailable")
assert {tool["name"] for tool in normal_tools["tools"]} == ui_names
phase2["tools"] = {
    "banana": sorted(banana_names),
    "unavailable": [],
}

discovered = call(
    "/agent/tools",
    "execute",
    {
        "name": "clevis.discover",
        "arguments": {},
        "session_id": "banana-singleton",
        "preset": "banana",
    },
)
save_json("phase2/tool-discover.json", discovered)
assert discovered["ok"] is True, discovered
count = discovered["output"]["count"]
assert count == 23, (count, discovered["output"])
phase2["discover"] = {
    "count": count,
    "services": discovered["output"]["services"],
}

ui_tool = call(
    "/agent/tools",
    "execute",
    {
        "name": "list",
        "arguments": {},
        "session_id": "banana-singleton",
        "preset": "banana",
    },
)
assert ui_tool["ok"] is True and ui_tool["output"]["count"] > 0, ui_tool

wait_status(
    lambda s: (s.get("dependencies") or {}).get("gateway_available") is True
    and ((s.get("dependencies") or {}).get("missing") or []) == [],
    desc="banana status reports gateway available",
)
banana_status_ok = status()
save_json("phase2/banana-status.json", banana_status_ok)
phase2["banana_status"] = banana_status_ok.get("dependencies")

select_banana_direct()
clean_surface = wait_surface(
    "banana.home",
    lambda surface: (find_node(surface, "banana.chat.scope") or {}).get("text")
    == "Full Clevis control"
    and find_node(surface, "banana.input") is not None
    and find_node(surface, "banana.chat.dependency_warning") is None,
    desc="banana direct chat without warning",
)
save_json("phase2/banana-chat-surface.json", clean_surface)
assert find_node(clean_surface, "banana.chat.dependency_warning") is None
phase2["banana_warning_present"] = False
screenshot("phase2/banana-chat-clean.png")

settings_elements = open_settings_map()
save_json("phase2/settings-elements.json", settings_elements)
node_ids = {element.get("node_id") for element in settings_elements}
assert "admin.map.node.agent-tools" in node_ids, sorted(node_ids)
assert "admin.map.node.clevis-gateway" in node_ids, sorted(node_ids)
assert not any(node_id and node_id.startswith("admin.map.missing.") for node_id in node_ids), sorted(node_ids)
assert "admin.map.missing.agent-tools.0" not in node_ids
assert "admin.map.missing.pending-demo.0" not in node_ids
phase2["graph_elements"] = {
    "agent_tools": "admin.map.node.agent-tools",
    "gateway": "admin.map.node.clevis-gateway",
    "missing_nodes": 0,
}
screenshot("phase2/dependency-graph-restored.png")
click_element(wait_element("shell.settings.orb"))
wait_element("banana.input", timeout=12, desc="home restored")
save_json("phase2/summary.json", phase2)
stop_host()

summary = {
    "phase1": phase1,
    "phase2": phase2,
    "artifacts": {
        "phase1_graph": run_path("phase1/dependency-graph.png"),
        "phase1_pending_detail": run_path("phase1/plugin-pending-detail.png"),
        "phase1_agent_tools_detail": run_path("phase1/plugin-agent-tools-detail.png"),
        "phase1_banana_warning": run_path("phase1/banana-chat-warning.png"),
        "phase2_graph": run_path("phase2/dependency-graph-restored.png"),
        "phase2_banana_clean": run_path("phase2/banana-chat-clean.png"),
    },
}
save_json("summary.json", summary)
print(json.dumps(summary, ensure_ascii=False, indent=2))
PY

echo "missing-gateway acceptance artifacts in $OUT_DIR"
ls -1 "$OUT_DIR" "$OUT_DIR/phase1" "$OUT_DIR/phase2"
