#!/usr/bin/env bash
# Real-host acceptance for the redesigned Super Banana home UI.
#
# Requires Clevis release artifacts under CLEVIS_ROOT, X11 DISPLAY, xdotool and
# release binaries built from this worktree.
#
# Covers: Codex-style three-column home surfaces (sidebar/chat/context) with
# approved banana.svg + banana.png media, a window-resident draggable Super
# Banana overlay whose click expands a polished follow-along chat overlay near
# the banana, real X11 dragging/clamping/keep-out around the Settings orb,
# real keyboard typing + Send/Enter + Esc/outside dismiss preserving the
# conversation, normal-project-session vs banana-singleton isolation, a clean
# settings page with every home/Banana contribution hidden, General appearance
# (theme mode + accent) applying immediately and surviving a host restart, and
# the settings/home round-trip restoring banana position and expansion.
set -eo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if [ -z "$CLEVIS_ROOT" ]; then
  echo "CLEVIS_ROOT is not set; point it at a Clevis checkout with release binaries" >&2
  exit 1
fi
if [ -z "$OUT_DIR" ]; then
  OUT_DIR="$ROOT/artifacts/home-chat"
fi
if [ -z "$RUN_DIR" ]; then
  RUN_DIR="$ROOT/.clevis-home-e2e"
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
if ! command -v xdotool >/dev/null 2>&1; then
  echo "xdotool is required for real keyboard/mouse input" >&2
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
  if [ -z "$CLEVIS_HOME_CHAT_KEEP" ]; then
    rm -rf "$RUN_DIR"
  else
    echo "kept run dir: $RUN_DIR" >&2
  fi
}
trap cleanup EXIT

python3 - "$CLEVIS" "$HOST" "$RUN_DIR" "$OUT_DIR" "$ROOT" <<'PY'
import base64
import json
import os
import subprocess
import sys
import time

from PIL import Image, ImageChops, ImageStat

CLEVIS, HOST, RUN_DIR, OUT_DIR, ROOT = sys.argv[1:6]
SOCK = os.path.join(RUN_DIR, "control.sock")
CONF = os.path.join(RUN_DIR, "clevis.conf")
LOG = os.path.join(OUT_DIR, "host.log")
PID_FILE = os.path.join(RUN_DIR, "host.pid")
host = None
screenshots = {}

SIDEBAR = "banana.home.sidebar"
CHAT = "banana.home"
CONTEXT = "banana.home.context"
AGENT = "banana.agent"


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


def renderer_info():
    return call("/ui/render/r-gpui", "info", {})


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


def ui_config():
    result = subprocess.run(
        [CLEVIS, "config", "get", "ui-renderer", "--socket", SOCK],
        text=True,
        capture_output=True,
    )
    assert result.returncode == 0, (result.stdout, result.stderr)
    outer = json.loads(result.stdout)
    value = outer
    if isinstance(outer, dict) and "config" not in outer and "payload" in outer:
        value = outer["payload"]
    if isinstance(value, str):
        try:
            value = json.loads(value)
        except json.JSONDecodeError:
            pass
    if isinstance(value, dict) and isinstance(value.get("config"), str):
        return json.loads(value["config"])
    return value


def wait_config(predicate, timeout=10, desc="ui-renderer config"):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            current = ui_config()
            last = current
            if predicate(current):
                return current
        except Exception as error:
            last = str(error)
        time.sleep(0.1)
    raise AssertionError(f"timed out waiting for {desc}; last={last}")


def sync_bridge():
    return call("/ui/bridge", "sync", {})


def find_surface(sync, surface_id, owner="agent-banana"):
    for surface in sync.get("surfaces", []):
        contribution = surface.get("contribution") or {}
        if surface.get("owner") == owner and contribution.get("surface_id") == surface_id:
            return surface
    return None


def require_surface(sync, surface_id):
    surface = find_surface(sync, surface_id)
    if surface is None:
        ids = [
            (s.get("owner"), (s.get("contribution") or {}).get("surface_id"))
            for s in sync.get("surfaces", [])
        ]
        raise AssertionError(f"surface {surface_id} missing; have {ids}")
    return surface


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
        ids = [n.get("id") for n in walk_nodes(surface["contribution"]["root"])]
        raise AssertionError(
            f"node {node_id} missing in {surface['contribution']['surface_id']}: {ids}"
        )
    return node.get(field)


def visible_text(surface):
    parts = []
    for node in walk_nodes(surface["contribution"]["root"]):
        kind = node.get("type")
        if kind == "text":
            parts.append(node.get("text", ""))
        elif kind == "button":
            parts.append(node.get("label", ""))
        elif kind == "list_item":
            parts.append(f"{node.get('title', '')} {node.get('subtitle', '')}")
        elif kind == "key_value":
            parts.append(f"{node.get('label', '')} {node.get('value', '')}")
        elif kind == "text_input":
            parts.append(f"{node.get('label') or ''} {node.get('placeholder') or ''}")
        elif kind == "badge":
            parts.append(node.get("text", ""))
        elif kind == "icon_button":
            parts.append(node.get("label", ""))
        elif kind == "list_row":
            parts.append(
                f"{node.get('title', '')} {node.get('subtitle') or ''} {node.get('trailing') or ''}"
            )
        elif kind == "section_header":
            parts.append(f"{node.get('title', '')} {node.get('trailing') or ''}")
        elif kind == "card":
            parts.append(f"{node.get('title') or ''} {node.get('subtitle') or ''}")
        elif kind == "tool_call_card":
            parts.append(f"{node.get('name', '')} {node.get('summary', '')}")
        elif kind == "empty_state":
            parts.append(f"{node.get('title', '')} {node.get('description') or ''}")
        elif kind == "composer":
            parts.append(f"{node.get('model') or ''} {node.get('hint') or ''}")
        elif kind == "tabs":
            parts.append(" ".join(tab.get("label", "") for tab in node.get("tabs", [])))
    return "\n".join(parts).lower()


def payload_text(surface):
    return json.dumps(surface["contribution"], ensure_ascii=False)


def tab_selected(surface, tab_id):
    tabs = find_node(surface, "banana.context.tabs")
    if tabs is None:
        return False
    return any(
        tab.get("id") == tab_id and tab.get("selected") is True
        for tab in tabs.get("tabs", [])
    )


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
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {desc}; last={str(last)[:2000]}")


def status():
    return call("/ui/agent-banana", "status", {})


def wait_status(predicate, timeout=12, desc="status condition"):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        current = status()
        last = current
        if predicate(current):
            return current
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {desc}; last={json.dumps(last, ensure_ascii=False)[:2000]}")


def wait_banana_chat(predicate, timeout=15, desc="banana chat condition"):
    def check(current):
        return predicate(current, current.get("chat", {}))

    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        current = status()
        last = current.get("chat", {})
        if check(current):
            return current
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {desc}; last={json.dumps(last, ensure_ascii=False)[:2000]}")


def wait_active_chat(predicate, timeout=15, desc="active chat condition"):
    def check(current):
        return predicate(current, current.get("active_chat") or {})

    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        current = status()
        last = current.get("active_chat")
        if check(current):
            return current
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {desc}; last={json.dumps(last, ensure_ascii=False)[:2000]}")


def r_gpui_elements():
    return call("/ui/render/r-gpui", "elements", {})["elements"]


def element_node(elements, node_id):
    for element in elements:
        if element.get("node_id") == node_id:
            return element
    return None


def element_for(elements, surface_id, node_id):
    for element in elements:
        if element.get("surface_id") == surface_id and element.get("node_id") == node_id:
            return element
    return None


def wait_elements(predicate, timeout=10, desc="r-gpui elements condition"):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        elements = r_gpui_elements()
        last = elements
        if predicate(elements):
            return elements
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {desc}; last={json.dumps(last, ensure_ascii=False)[:2000]}")


def wait_surface_synced(surface_id, node_id, timeout=8):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        elements = r_gpui_elements()
        element = element_for(elements, surface_id, node_id)
        try:
            surface = require_surface(sync_bridge(), surface_id)
        except AssertionError as error:
            last = str(error)
            time.sleep(0.05)
            continue
        last = (element, surface.get("seq"))
        if element is not None and element.get("seq") == surface.get("seq"):
            return elements
        time.sleep(0.05)
    raise AssertionError(f"r-gpui did not sync {surface_id}:{node_id}; last={last}")


def click_element(surface_id, node_id, timeout=8):
    full = f"remote:agent-banana/{surface_id}:{node_id}"
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        wait_surface_synced(surface_id, node_id)
        result = call_raw("/ui/render/r-gpui", "click", {"id": full})
        if result.returncode == 0:
            try:
                outer = json.loads(result.stdout)
                if outer.get("ok") is True:
                    return parse_call(result)
            except Exception as error:
                last = str(error)
        else:
            last = (result.stdout, result.stderr)
        time.sleep(0.15)
    raise AssertionError(f"click {full} failed: {last}")


def click_node(node_id, timeout=8):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        elements = r_gpui_elements()
        element = element_node(elements, node_id)
        if element is not None:
            result = call_raw("/ui/render/r-gpui", "click", {"id": element["id"]})
            if result.returncode == 0:
                try:
                    outer = json.loads(result.stdout)
                    if outer.get("ok") is True:
                        return parse_call(result)
                except Exception as error:
                    last = str(error)
            else:
                last = (result.stdout, result.stderr)
        time.sleep(0.12)
    raise AssertionError(f"click node {node_id} failed: {last}")


def banana_metrics(image):
    """Find the largest connected warm/cream blob (the banana art)."""
    width, height = image.size
    pixels = image.load()
    warm = set()
    for y in range(height):
        for x in range(width):
            r, g, b = pixels[x, y]
            if r > 185 and g > 150 and r - b >= 10 and g - b >= 5 and b < 253 and r >= g - 4:
                warm.add((x, y))
    best = None
    visited = set()
    for point in list(warm):
        if point in visited:
            continue
        stack = [point]
        visited.add(point)
        min_x = max_x = point[0]
        min_y = max_y = point[1]
        count = 0
        while stack:
            x, y = stack.pop()
            count += 1
            if x < min_x:
                min_x = x
            if x > max_x:
                max_x = x
            if y < min_y:
                min_y = y
            if y > max_y:
                max_y = y
            for dx, dy in ((1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (-1, -1), (1, -1), (-1, 1)):
                neighbor = (x + dx, y + dy)
                if neighbor in warm and neighbor not in visited:
                    visited.add(neighbor)
                    stack.append(neighbor)
        if best is None or count > best["count"]:
            best = {
                "count": count,
                "left": min_x,
                "top": min_y,
                "right": max_x,
                "bottom": max_y,
                "center_x": (min_x + max_x) / 2.0,
                "center_y": (min_y + max_y) / 2.0,
            }
    if best is None:
        return {
            "count": 0,
            "left": 0,
            "top": 0,
            "right": 0,
            "bottom": 0,
            "center_x": 0.0,
            "center_y": 0.0,
        }
    return best


def screenshot(name):
    path = os.path.join(OUT_DIR, name)
    result = call("/ui/render/r-gpui", "screenshot", {"out": path})
    assert result.get("ok") is True, result
    image = Image.open(path).convert("RGB")
    width, height = image.size
    pixels = list(image.getdata())
    non_black = sum(1 for r, g, b in pixels if r + g + b > 30)
    magenta = sum(1 for r, g, b in pixels if r > 200 and g < 110 and b > 170)
    luma = ImageStat.Stat(image.convert("L")).mean[0]
    yellow = banana_metrics(image)["count"]
    stats = {
        "file": name,
        "width": width,
        "height": height,
        "non_black": non_black,
        "yellow_banana_pixels": yellow,
        "magenta_pixels": magenta,
        "mean_luma": round(luma, 2),
    }
    screenshots[name] = stats
    return image, stats


def banana_bbox(image):
    metrics = banana_metrics(image)
    if metrics["count"] < 100:
        raise AssertionError(f"banana not found in screenshot: {metrics}")
    return metrics


def diff_stats(before, after, threshold=16):
    diff = ImageChops.difference(before, after).convert("L")
    mask = diff.point(lambda value: 255 if value > threshold else 0)
    histogram = mask.histogram()
    count = histogram[255]
    return {"count": count, "bbox": mask.getbbox()}, mask


def region_diff(mask, box):
    return mask.crop(box).histogram()[255]


def find_window():
    found = subprocess.run(
        ["xdotool", "search", "--onlyvisible", "--pid", str(host.pid)],
        check=True,
        text=True,
        capture_output=True,
    ).stdout.split()
    best = None
    for wid in found:
        geometry = subprocess.run(
            ["xdotool", "getwindowgeometry", "--shell", wid],
            check=True,
            text=True,
            capture_output=True,
        ).stdout
        values = dict(line.split("=", 1) for line in geometry.strip().splitlines())
        width, height = int(values["WIDTH"]), int(values["HEIGHT"])
        if width > 0 and height > 0 and (best is None or width * height > best[0]):
            best = (width * height, wid, width, height)
    if best is None or best[2] < 800 or best[3] < 500:
        raise AssertionError(f"GPUI window not found: {best}")
    return best[1], best[2], best[3]


def run(cmd, *args, delay=0.1):
    subprocess.run([cmd, *[str(arg) for arg in args]], check=True)
    if delay:
        time.sleep(delay)


def x_type(text):
    run("xdotool", "type", "--delay", "30", "--", text, delay=0.15)


def x_key(name):
    run("xdotool", "key", name, delay=0.15)


def click_window(window, x, y):
    # Move away and back so GPUI's hover hit-testing settles on the latest
    # layout (e.g. an overlay that just moved under the cursor).
    run("xdotool", "mousemove", "--window", window, int(round(x)) - 6, int(round(y)) - 6, delay=0.08)
    run("xdotool", "mousemove", "--window", window, int(round(x)), int(round(y)), delay=0.18)
    run("xdotool", "click", "1", delay=0.2)


def drag_window(window, start_x, start_y, end_x, end_y, steps=24):
    run("xdotool", "mousemove", "--window", window, int(round(start_x)), int(round(start_y)), delay=0.12)
    run("xdotool", "mousedown", "1", delay=0.12)
    for step in range(1, steps + 1):
        t = step / steps
        x = start_x + (end_x - start_x) * t
        y = start_y + (end_y - start_y) * t
        subprocess.run(
            ["xdotool", "mousemove", "--window", window, str(int(round(x))), str(int(round(y)))],
            check=True,
        )
        time.sleep(0.025)
    run("xdotool", "mouseup", "1", delay=0.15)


def to_window(point, image, win_w, win_h):
    width, height = image.size
    return (point[0] * win_w / width, point[1] * win_h / height)


def data_uri(path, mime):
    with open(path, "rb") as handle:
        raw = handle.read()
    return f"data:{mime};base64," + base64.b64encode(raw).decode("ascii")


try:
    start_host()
    grant_all()
    reload_plugins()
    info_initial = wait_renderer_ready()
    assert info_initial.get("theme_mode") == "dark", info_initial
    assert info_initial.get("accent") == "blue", info_initial
    assert info_initial.get("theme") == "black", info_initial
    save_json("renderer-info-initial.json", info_initial)

    print("== home e2e 1: register workspace + normal session and verify three columns ==")
    workspace = call(
        "/agent/workspace",
        "workspace_register",
        {"id": "ws-demo", "name": "Demo Project", "dir_path": "/tmp/demo"},
    )["workspace"]
    normal = call(
        "/agent/workspace",
        "session_create",
        {
            "workspace_id": "ws-demo",
            "session_id": "ws-demo-s1",
            "name": "Release checklist",
            "preset": "normal",
        },
    )["session"]
    assert normal["preset"] == "normal" and normal["workspace_id"] == "ws-demo", normal

    sync0, sidebar = wait_surface(
        SIDEBAR,
        lambda s: find_node(s, "banana.sidebar.ws.0.session.0") is not None
        and "Release checklist" in payload_text(s),
        desc="sidebar with registered workspace and session",
    )
    chat_surface = require_surface(sync0, CHAT)
    context_surface = require_surface(sync0, CONTEXT)
    agent_surface = require_surface(sync0, AGENT)
    assert find_surface(sync0, "banana.panel") is None, "banana.panel should be gone"

    for surface, slot in [
        (sidebar, "left"),
        (chat_surface, "center"),
        (context_surface, "right"),
    ]:
        contribution = surface["contribution"]
        assert contribution["window"] == "home", contribution["surface_id"]
        assert contribution["slot"] == slot, (contribution["surface_id"], contribution["slot"])
        assert contribution.get("chrome") == "plain", contribution
        text = visible_text(surface)
        for banned in ["mascot", "pet", "clicks:"]:
            assert banned not in text, (contribution["surface_id"], banned, text[:500])

    expected_png = data_uri(os.path.join(ROOT, "assets/banana/banana-512.png"), "image/png")
    expected_svg = data_uri(os.path.join(ROOT, "assets/banana/banana.svg"), "image/svg+xml")
    avatar = find_node(sidebar, "banana.sidebar.avatar")
    assert avatar["type"] == "image" and avatar["src"] == expected_png, avatar.get("type")
    assert find_node(sidebar, "banana.sidebar.banana")["action"] == "session.banana"
    assert find_node(sidebar, "banana.sidebar.banana")["payload"] == {
        "session_id": "banana-singleton"
    }
    assert find_node(sidebar, "banana.sidebar.ws.0.session.0")["payload"] == {
        "session_id": "ws-demo-s1"
    }

    scroll = find_node(chat_surface, "banana.messages")
    assert scroll["type"] == "scroll" and scroll.get("grow") is True, scroll
    input_node = find_node(chat_surface, "banana.input")
    assert input_node["type"] == "text_input", input_node
    assert input_node["action"] == "chat.send", input_node
    assert input_node["change_action"] == "chat.draft", input_node
    assert input_node.get("autofocus") is True, input_node
    send_node = find_node(chat_surface, "banana.send")
    assert send_node["type"] == "icon_button" and send_node["action"] == "chat.send", send_node
    assert send_node.get("shape") == "circle" and send_node.get("icon") == "send", send_node
    composer = find_node(chat_surface, "banana.composer")
    assert composer["type"] == "composer" and composer.get("model") == "Clevis agent", composer
    assert find_node(chat_surface, "banana.composer.toolbar")["type"] == "toolbar"
    assert find_node(chat_surface, "banana.messages.col")["type"] == "column"
    assert find_node(chat_surface, "banana.chat.status_line") is not None
    sidebar_body = find_node(sidebar, "banana.sidebar.body")
    assert sidebar_body["type"] == "pane" and sidebar_body.get("grow") is True, sidebar_body
    assert sidebar_body.get("padding_bottom", 0) >= 40, sidebar_body
    sidebar_scroll = find_node(sidebar, "banana.sidebar.scroll")
    assert sidebar_scroll["type"] == "scroll" and sidebar_scroll.get("grow") is True, sidebar_scroll
    scroll_ids = {node.get("id") for node in walk_nodes(sidebar_scroll)}
    assert "banana.sidebar.ws.0.session.0" in scroll_ids
    assert "banana.sidebar.settings" not in scroll_ids, "settings row must stay pinned above the orb keep-out"
    assert "banana.sidebar.footer" not in scroll_ids, "footer must stay pinned above the orb keep-out"
    settings_row = find_node(sidebar, "banana.sidebar.settings")
    assert settings_row["type"] == "list_row" and settings_row["action"] == "shell.settings.open", settings_row
    assert find_node(sidebar, "banana.sidebar.projects.header")["type"] == "section_header"
    assert find_node(sidebar, "banana.sidebar.ws.0.new")["type"] == "icon_button"
    tabs = find_node(context_surface, "banana.context.tabs")
    assert tabs["type"] == "tabs" and len(tabs.get("tabs", [])) == 3, tabs
    assert [tab["id"] for tab in tabs["tabs"]] == [
        "banana.context.tab.session",
        "banana.context.tab.context",
        "banana.context.tab.tools",
    ]
    assert tabs["tabs"][0].get("selected") is True
    assert "UI tools only" not in payload_text(context_surface)
    assert "UI actions" in payload_text(context_surface)
    assert node_field(chat_surface, "banana.chat.preset") == "normal"
    assert "Release checklist" in payload_text(chat_surface)
    assert "banana.agent.input" not in payload_text(chat_surface), "banana floating input leaked into center"
    assert "banana-singleton" in payload_text(context_surface)
    assert "Super Banana" in payload_text(context_surface)

    agent_root = agent_surface["contribution"]["root"]
    assert agent_root["type"] == "column" and agent_root["id"] == "banana.agent.root", agent_root
    entry = find_node(agent_surface, "banana.agent.entry")
    assert entry["type"] == "overlay", entry.get("type")
    assert entry["action"] == "session.banana", entry
    assert entry["anchor"] == "bottom_left", entry
    assert (entry["x"], entry["y"], entry["width"], entry["height"]) == (96, 10, 120, 102), entry
    assert entry.get("follow") is None and entry.get("dismiss_action") is None, entry
    art = find_node(agent_surface, "banana.agent.art")
    assert art["type"] == "svg" and art["src"] == expected_svg, art.get("type")
    assert "super banana" in visible_text(agent_surface)
    for banned in ["mascot", "pet", "clicks"]:
        assert banned not in visible_text(agent_surface), banned
    assert find_node(agent_surface, "banana.agent.chat") is None, "chat overlay should start collapsed"
    assert find_node(agent_surface, "banana.agent.input") is None

    initial_status = wait_status(
        lambda s: s.get("published") is True
        and s.get("active_session_id") == "ws-demo-s1"
        and (s.get("active_chat") or {}).get("session_id") == "ws-demo-s1"
        and (s.get("active_chat") or {}).get("preset") == "normal"
        and s.get("chat", {}).get("session_id") == "banana-singleton"
        and s.get("chat", {}).get("preset") == "banana"
        and s.get("agent_expanded") is False
        and any(w.get("id") == "ws-demo" for w in s.get("workspaces", []))
        and any(x.get("id") == "ws-demo-s1" for x in s.get("sessions", [])),
        desc="published status with normal active session and collapsed banana",
    )
    assert sorted(initial_status.get("surfaces", [])) == sorted([SIDEBAR, CHAT, CONTEXT, AGENT])
    save_json("status-initial.json", initial_status)
    save_json("surface-sidebar-initial.json", sidebar)
    save_json("surface-home-initial.json", chat_surface)
    save_json("surface-context-initial.json", context_surface)
    save_json("surface-agent-initial.json", agent_surface)

    elements_initial = wait_elements(
        lambda elements: element_for(elements, SIDEBAR, "banana.sidebar.avatar") is not None
        and element_for(elements, SIDEBAR, "banana.sidebar.ws.0.session.0") is not None
        and element_for(elements, AGENT, "banana.agent.entry") is not None
        and element_for(elements, CHAT, "banana.input") is not None
        and element_for(elements, CHAT, "banana.send") is not None,
        desc="initial home interactive elements",
    )
    assert element_for(elements_initial, AGENT, "banana.agent.entry")["kind"] == "overlay"
    assert element_for(elements_initial, CHAT, "banana.input")["kind"] == "text_input"
    save_json("elements-initial.json", {"elements": elements_initial})
    wait_surface_synced(CHAT, "banana.input")
    wait_surface_synced(AGENT, "banana.agent.entry")
    window, win_w, win_h = find_window()
    run("xdotool", "windowfocus", "--sync", window, delay=0.2)

    # Trigger a hover repaint so any asynchronously decoded SVG media paints.
    run("xdotool", "mousemove", "--window", window, int(win_w * 0.5), int(win_h * 0.5), delay=0.1)
    run("xdotool", "mousemove", "--window", window, int(win_w - 423), 213, delay=0.5)
    deadline = time.time() + 6
    while time.time() < deadline:
        image_initial, stats_initial = screenshot("01-home-initial.png")
        if stats_initial["yellow_banana_pixels"] > 600:
            break
        time.sleep(0.15)
    assert stats_initial["width"] >= 800 and stats_initial["height"] >= 500, stats_initial
    assert stats_initial["non_black"] > 20000, stats_initial
    assert stats_initial["yellow_banana_pixels"] > 600, stats_initial
    assert stats_initial["magenta_pixels"] <= 5, stats_initial
    corner_sum = sum(image_initial.getpixel((2, 2)))
    accent_pixels = sum(
        1
        for r, g, b in image_initial.getdata()
        if abs(r - 0x8E) <= 20 and abs(g - 0xA2) <= 20 and abs(b - 0xFF) <= 20
    )
    assert corner_sum < 90, f"home canvas should be dark: corner={corner_sum}"
    assert stats_initial["mean_luma"] < 90, stats_initial
    assert accent_pixels > 150, f"home should show blue accent pixels: {accent_pixels}"
    bbox_initial = banana_bbox(image_initial)
    initial_center = to_window(
        (bbox_initial["center_x"], bbox_initial["center_y"]),
        image_initial,
        win_w,
        win_h,
    )
    print(
        f"home initial: three columns; banana pixels={stats_initial['yellow_banana_pixels']} "
        f"bbox={bbox_initial} center_window=({initial_center[0]:.0f},{initial_center[1]:.0f}) "
        f"corner={corner_sum} accent_px={accent_pixels}"
    )

    print("== home e2e 1b: context tabs switch with real renderer clicks ==")
    wait_surface_synced(CONTEXT, "banana.context.tab.session")
    click_node("banana.context.tab.tools")
    wait_surface(
        CONTEXT,
        lambda s: find_node(s, "banana.context.tools.panel") is not None
        and tab_selected(s, "banana.context.tab.tools"),
        desc="context tools tab selected",
    )
    wait_surface_synced(CONTEXT, "banana.context.tab.tools")
    click_node("banana.context.tab.context")
    wait_surface(
        CONTEXT,
        lambda s: find_node(s, "banana.context.details.panel") is not None
        and tab_selected(s, "banana.context.tab.context"),
        desc="context runtime tab selected",
    )
    wait_surface_synced(CONTEXT, "banana.context.tab.context")
    click_node("banana.context.tab.session")
    wait_surface(
        CONTEXT,
        lambda s: find_node(s, "banana.context.session.panel") is not None
        and tab_selected(s, "banana.context.tab.session"),
        desc="context session tab restored",
    )
    wait_surface_synced(CONTEXT, "banana.context.tab.session")
    print("context tabs: Session/Context/Tools switch via real renderer clicks")

    print("== home e2e 2: normal session center composer with real keyboard + Send ==")
    wait_elements(
        lambda elements: element_for(elements, CHAT, "banana.input") is not None
        and element_for(elements, CHAT, "banana.input").get("value") in ("", None),
        desc="normal composer ready and focused",
    )
    x_type("hello project session")
    wait_elements(
        lambda elements: element_for(elements, CHAT, "banana.input") is not None
        and element_for(elements, CHAT, "banana.input").get("value") == "hello project session",
        desc="normal composer received real keyboard input",
    )
    click_element(CHAT, "banana.send")
    normal_done = wait_active_chat(
        lambda current, chat: current.get("active_session_id") == "ws-demo-s1"
        and chat.get("session_id") == "ws-demo-s1"
        and chat.get("preset") == "normal"
        and chat.get("status") == "completed"
        and chat.get("error") is None
        and any(m.get("role") == "user" and m.get("text") == "hello project session" for m in chat.get("messages", []))
        and any(m.get("role") == "assistant" and m.get("text") == "mock: completed" for m in chat.get("messages", [])),
        desc="normal session Send chat completion",
    )
    normal_entries = call("/agent/context", "history", {"session_id": "ws-demo-s1"})["entries"]
    assert normal_entries[0]["content"] == "hello project session", normal_entries
    assert all(e.get("preset") == "normal" for e in normal_entries), normal_entries
    banana_entries = call("/agent/context", "history", {"session_id": "banana-singleton"})["entries"]
    assert all(e.get("content") != "hello project session" for e in banana_entries), banana_entries
    tools_normal = call(
        "/agent/tools", "list", {"session_id": "ws-demo-s1", "preset": "normal"}
    )["tools"]
    normal_names = [tool["name"] for tool in tools_normal]
    assert not any(name.startswith("clevis.") for name in normal_names), normal_names
    tools_banana = call(
        "/agent/tools", "list", {"session_id": "banana-singleton", "preset": "banana"}
    )["tools"]
    banana_names = [tool["name"] for tool in tools_banana]
    for required in ["clevis.discover", "clevis.describe", "clevis.invoke"]:
        assert required in banana_names, banana_names
    save_json("status-normal-done.json", normal_done)
    save_json("history-normal.json", normal_entries)
    save_json("tools-normal.json", tools_normal)
    save_json("tools-banana.json", tools_banana)
    _, chat_normal_done = wait_surface(
        CHAT,
        lambda s: "hello project session" in payload_text(s)
        and "mock: completed" in payload_text(s),
        desc="normal chat surface with messages",
    )
    save_json("surface-chat-normal-done.json", chat_normal_done)
    time.sleep(0.25)
    image_after_normal, _ = screenshot("02-normal-chat.png")

    print("== home e2e 3: real X11 drag moves banana without triggering a click ==")
    image_before_drag, _ = screenshot("03-before-drag.png")
    bbox_before_drag = banana_bbox(image_before_drag)
    start_center = to_window(
        (bbox_before_drag["center_x"], bbox_before_drag["center_y"]),
        image_before_drag,
        win_w,
        win_h,
    )
    drag_dx, drag_dy = 330, -230
    drag_window(
        window,
        start_center[0],
        start_center[1],
        start_center[0] + drag_dx,
        start_center[1] + drag_dy,
    )
    time.sleep(0.7)
    assert status().get("agent_expanded") is False, "drag must not toggle banana chat"
    assert element_node(r_gpui_elements(), "banana.agent.input") is None
    image_after_drag, stats_after_drag = screenshot("04-after-drag.png")
    bbox_after_drag = banana_bbox(image_after_drag)
    moved_x = bbox_after_drag["center_x"] - bbox_before_drag["center_x"]
    moved_y = bbox_after_drag["center_y"] - bbox_before_drag["center_y"]
    scale_x = win_w / image_after_drag.size[0]
    scale_y = win_h / image_after_drag.size[1]
    assert moved_x * scale_x > 150, (moved_x, scale_x)
    assert abs(moved_x * scale_x - drag_dx) < 70, (moved_x * scale_x, drag_dx)
    assert abs(moved_y * scale_y - drag_dy) < 70, (moved_y * scale_y, drag_dy)
    save_json(
        "drag-1.json",
        {
            "before_bbox": bbox_before_drag,
            "after_bbox": bbox_after_drag,
            "delta_window": [moved_x * scale_x, moved_y * scale_y],
        },
    )
    print(f"drag 1: moved window delta=({moved_x * scale_x:.0f},{moved_y * scale_y:.0f}), chat stayed collapsed")

    print("== home e2e 4: click at new position expands chat beside banana, autofocus + Enter send ==")
    click_center = to_window(
        (bbox_after_drag["center_x"], bbox_after_drag["center_y"]),
        image_after_drag,
        win_w,
        win_h,
    )
    click_window(window, click_center[0], click_center[1])
    expanded_status = wait_status(
        lambda s: s.get("agent_expanded") is True
        and s.get("active_session_id") == "ws-demo-s1"
        and s.get("chat", {}).get("session_id") == "banana-singleton"
        and s.get("chat", {}).get("preset") == "banana",
        desc="banana click expanded floating chat while normal session stays active",
    )
    sync_agent, agent_expanded = wait_surface(
        AGENT,
        lambda s: find_node(s, "banana.agent.chat") is not None
        and find_node(s, "banana.agent.input") is not None,
        desc="agent surface with follow chat overlay",
    )
    chat_overlay = find_node(agent_expanded, "banana.agent.chat")
    assert chat_overlay["type"] == "overlay", chat_overlay
    assert chat_overlay.get("follow") == "banana.agent.entry", chat_overlay
    assert chat_overlay.get("dismiss_action") == "agent.collapse", chat_overlay
    assert chat_overlay.get("action") is None, chat_overlay
    assert (chat_overlay["width"], chat_overlay["height"]) == (380, 392), chat_overlay
    agent_input = find_node(agent_expanded, "banana.agent.input")
    assert agent_input["action"] == "agent.send", agent_input
    assert agent_input["change_action"] == "agent.draft", agent_input
    assert agent_input.get("autofocus") is True, agent_input
    assert agent_input.get("escape_action") == "agent.collapse", agent_input
    assert find_node(agent_expanded, "banana.agent.chat.panel").get("elevated") is True
    save_json("status-expanded.json", expanded_status)
    save_json("surface-agent-expanded.json", agent_expanded)

    wait_elements(
        lambda elements: element_for(elements, AGENT, "banana.agent.input") is not None
        and element_for(elements, AGENT, "banana.agent.input").get("value") in ("", None),
        desc="floating chat input present and focused",
    )
    x_type("hello floating banana")
    wait_elements(
        lambda elements: element_for(elements, AGENT, "banana.agent.input") is not None
        and element_for(elements, AGENT, "banana.agent.input").get("value") == "hello floating banana",
        desc="floating chat input received real keyboard input via autofocus",
    )
    image_expanded, stats_expanded = screenshot("05-expanded-near-banana.png")
    assert stats_expanded["yellow_banana_pixels"] > 600, stats_expanded
    bbox_expanded = banana_bbox(image_expanded)
    assert abs(bbox_expanded["center_x"] - bbox_after_drag["center_x"]) < 8, (
        bbox_expanded,
        bbox_after_drag,
    )
    diff_expanded, mask_expanded = diff_stats(image_after_drag, image_expanded)
    assert diff_expanded["count"] > 1500, diff_expanded
    near_banana_box = (
        max(0, int(bbox_expanded["right"])),
        max(0, int(bbox_expanded["top"] - 420)),
        min(image_expanded.size[0], int(bbox_expanded["right"] + 430)),
        min(image_expanded.size[1], int(bbox_expanded["bottom"] + 80)),
    )
    near_count = region_diff(mask_expanded, near_banana_box)
    assert near_count > 1200, (near_count, near_banana_box, diff_expanded)
    old_box = (
        0,
        max(0, image_expanded.size[1] - 230),
        90,
        image_expanded.size[1],
    )
    old_count = region_diff(mask_expanded, old_box)
    assert old_count < 300, (old_count, old_box)
    save_json(
        "expand-near-banana.json",
        {
            "diff": diff_expanded,
            "near_box": near_banana_box,
            "near_count": near_count,
            "old_count": old_count,
        },
    )
    x_key("Return")
    banana_done = wait_banana_chat(
        lambda current, chat: chat.get("status") == "completed"
        and chat.get("error") is None
        and chat.get("pending_confirmation") == []
        and any(m.get("role") == "user" and m.get("text") == "hello floating banana" for m in chat.get("messages", []))
        and any(m.get("role") == "assistant" and m.get("text") == "mock: completed" for m in chat.get("messages", [])),
        desc="floating banana chat Enter send completion",
    )
    assert banana_done.get("active_session_id") == "ws-demo-s1", banana_done
    banana_entries2 = call("/agent/context", "history", {"session_id": "banana-singleton"})["entries"]
    assert any(e["role"] == "user" and e["content"] == "hello floating banana" for e in banana_entries2), banana_entries2
    assert all(e.get("preset") == "banana" for e in banana_entries2), banana_entries2
    assert all(e.get("content") != "hello project session" for e in banana_entries2), banana_entries2
    normal_entries2 = call("/agent/context", "history", {"session_id": "ws-demo-s1"})["entries"]
    assert all(e.get("content") != "hello floating banana" for e in normal_entries2), normal_entries2
    _, agent_with_reply = wait_surface(
        AGENT,
        lambda s: "hello floating banana" in payload_text(s)
        and "mock: completed" in payload_text(s)
        and node_field(s, "banana.agent.status") == "Completed",
        desc="floating chat surface with reply and friendly status",
    )
    save_json("status-banana-done.json", banana_done)
    save_json("history-banana.json", banana_entries2)
    save_json("history-normal-after-banana.json", normal_entries2)
    save_json("surface-agent-with-reply.json", agent_with_reply)
    time.sleep(0.25)
    image_with_reply, _ = screenshot("06-banana-reply.png")
    print("floating chat: expanded beside dragged banana, autofocused, Enter sent to banana-singleton")

    print("== home e2e 5: dragging expanded banana keeps chat open and follows ==")
    bbox_before_follow = banana_bbox(image_with_reply)
    follow_start = to_window(
        (bbox_before_follow["center_x"], bbox_before_follow["center_y"]),
        image_with_reply,
        win_w,
        win_h,
    )
    follow_dx, follow_dy = -150, -60
    drag_window(
        window,
        follow_start[0],
        follow_start[1],
        follow_start[0] + follow_dx,
        follow_start[1] + follow_dy,
    )
    time.sleep(0.7)
    follow_status = wait_status(
        lambda s: s.get("agent_expanded") is True,
        desc="expanded state preserved while dragging banana",
    )
    image_followed, _ = screenshot("07-followed-chat.png")
    bbox_followed = banana_bbox(image_followed)
    follow_moved_x = (
        bbox_followed["center_x"] - bbox_before_follow["center_x"]
    ) * win_w / image_followed.size[0]
    follow_moved_y = (
        bbox_followed["center_y"] - bbox_before_follow["center_y"]
    ) * win_h / image_followed.size[1]
    assert abs(follow_moved_x - follow_dx) < 70, (follow_moved_x, follow_dx)
    assert abs(follow_moved_y - follow_dy) < 70, (follow_moved_y, follow_dy)
    wait_elements(
        lambda elements: element_for(elements, AGENT, "banana.agent.input") is not None,
        desc="floating chat input still present after follow drag",
    )
    # Input focus stays on the floating composer; use the Send button path too.
    x_type("after drag")
    wait_elements(
        lambda elements: element_for(elements, AGENT, "banana.agent.input") is not None
        and element_for(elements, AGENT, "banana.agent.input").get("value") == "after drag",
        desc="floating input still receives keyboard after follow drag",
    )
    click_element(AGENT, "banana.agent.send")
    banana_after_drag = wait_banana_chat(
        lambda current, chat: chat.get("status") == "completed"
        and any(m.get("role") == "user" and m.get("text") == "after drag" for m in chat.get("messages", []))
        and any(m.get("role") == "assistant" and m.get("text") == "mock: completed" for m in chat.get("messages", [])),
        desc="floating chat Send button sent drafted text after drag",
    )
    assert banana_after_drag.get("active_session_id") == "ws-demo-s1"
    save_json("status-after-follow-drag.json", banana_after_drag)
    save_json(
        "follow-drag.json",
        {
            "delta_window": [follow_moved_x, follow_moved_y],
            "status": follow_status.get("agent_expanded"),
            "before_bbox": bbox_before_follow,
            "after_bbox": bbox_followed,
        },
    )
    print(f"follow drag: delta=({follow_moved_x:.0f},{follow_moved_y:.0f}), chat stayed open and followed")

    print("== home e2e 6: outside click and Esc collapse while conversation is retained ==")
    # Click well outside the chat/banana (center of the main column header area).
    outside_x = win_w * 0.55
    outside_y = 110
    click_window(window, outside_x, outside_y)
    wait_status(lambda s: s.get("agent_expanded") is False, desc="outside click collapsed banana chat")
    wait_elements(
        lambda elements: element_for(elements, AGENT, "banana.agent.input") is None
        and element_for(elements, AGENT, "banana.agent.entry") is not None,
        desc="floating chat input hidden after outside click",
    )
    collapsed_messages = status()["chat"].get("messages", [])
    assert any(m.get("text") == "hello floating banana" for m in collapsed_messages), collapsed_messages
    assert any(m.get("text") == "after drag" for m in collapsed_messages), collapsed_messages
    image_collapsed, _ = screenshot("08-collapsed-retained.png")

    bbox_collapsed = banana_bbox(image_collapsed)
    reopen_center = to_window(
        (bbox_collapsed["center_x"], bbox_collapsed["center_y"]),
        image_collapsed,
        win_w,
        win_h,
    )
    click_window(window, reopen_center[0], reopen_center[1])
    wait_status(lambda s: s.get("agent_expanded") is True, desc="banana click reopened retained chat")
    _, reopened = wait_surface(
        AGENT,
        lambda s: find_node(s, "banana.agent.input") is not None
        and "hello floating banana" in payload_text(s)
        and "after drag" in payload_text(s),
        desc="reopened floating chat retains conversation",
    )
    wait_elements(
        lambda elements: element_for(elements, AGENT, "banana.agent.input") is not None
        and element_for(elements, AGENT, "banana.agent.input").get("value") in ("", None),
        desc="reopened floating input focused",
    )
    x_type("draft only")
    wait_elements(
        lambda elements: element_for(elements, AGENT, "banana.agent.input") is not None
        and element_for(elements, AGENT, "banana.agent.input").get("value") == "draft only",
        desc="draft typed before Esc",
    )
    x_key("Escape")
    wait_status(lambda s: s.get("agent_expanded") is False, desc="Esc collapsed floating chat")
    wait_elements(
        lambda elements: element_for(elements, AGENT, "banana.agent.input") is None,
        desc="floating input hidden after Esc",
    )
    escaped_chat = status()["chat"]
    assert all(m.get("role") != "user" or m.get("text") != "draft only" for m in escaped_chat.get("messages", [])), escaped_chat
    print("collapse: outside click + Esc hide the overlay while transcript stays in banana-singleton")

    print("== home e2e 7: keep-out/bounds around Settings orb and clean settings page ==")
    image_before_keepout, _ = screenshot("09-before-keepout.png")
    bbox_before_keepout = banana_bbox(image_before_keepout)
    keep_start = to_window(
        (bbox_before_keepout["center_x"], bbox_before_keepout["center_y"]),
        image_before_keepout,
        win_w,
        win_h,
    )
    # Drag far past the bottom-left corner; renderer clamps inside the window and
    # keeps clear of the bottom-left Settings orb (84x84 keep-out).
    drag_window(window, keep_start[0], keep_start[1], 8, win_h - 8)
    time.sleep(0.7)
    image_keepout, stats_keepout = screenshot("10-keepout-clamped.png")
    bbox_keepout = banana_bbox(image_keepout)
    keep_left = bbox_keepout["left"] * win_w / image_keepout.size[0]
    keep_bottom = bbox_keepout["bottom"] * win_h / image_keepout.size[1]
    assert keep_left >= 75, (keep_left, bbox_keepout)
    assert keep_bottom >= win_h - 80, (keep_bottom, win_h, bbox_keepout)
    assert keep_left < 280, (keep_left, bbox_keepout)
    save_json(
        "keepout.json",
        {
            "bbox": bbox_keepout,
            "left_window": keep_left,
            "bottom_window": keep_bottom,
        },
    )
    # Reopen the floating chat before opening settings so the round-trip proves
    # both the dragged position and the expanded conversation are restored.
    click_window(window, 84 + 60, win_h - 51)
    wait_status(lambda s: s.get("agent_expanded") is True, desc="floating chat reopened at keep-out position")
    wait_elements(
        lambda elements: element_for(elements, AGENT, "banana.agent.input") is not None,
        desc="floating chat input present before settings",
    )
    time.sleep(0.2)
    screenshot("10b-keepout-expanded.png")
    # The gear at (44, win_h-44) must stay clickable with real X11 input.
    click_window(window, 44, win_h - 44)
    settings_elements = wait_elements(
        lambda elements: element_node(elements, "shell.settings.category.general") is not None
        and element_node(elements, "shell.settings.category.core") is not None
        and element_node(elements, "admin.settings.toggle") is not None,
        desc="settings page opened from real X11 gear click",
    )
    home_like = [
        element
        for element in settings_elements
        if element.get("surface_id") in {SIDEBAR, CHAT, CONTEXT, AGENT}
        or str(element.get("node_id", "")).startswith("banana.")
        or "super banana" in str(element.get("label", "")).lower()
    ]
    assert home_like == [], home_like[:5]
    assert element_node(settings_elements, "shell.settings.orb") is not None
    save_json("elements-settings-clean.json", {"elements": settings_elements})
    time.sleep(0.3)
    image_settings_dark, stats_settings_dark = screenshot("11-settings-clean-dark.png")
    assert stats_settings_dark["yellow_banana_pixels"] < 120, stats_settings_dark
    assert stats_settings_dark["magenta_pixels"] <= 5, stats_settings_dark
    assert stats_settings_dark["non_black"] > 20000, stats_settings_dark
    print(
        f"settings clean: no banana elements, yellow={stats_settings_dark['yellow_banana_pixels']} "
        f"luma={stats_settings_dark['mean_luma']}"
    )

    print("== home e2e 8: General settings apply theme/accent and persist ==")
    click_node("shell.settings.category.general")
    general_elements = wait_elements(
        lambda elements: element_node(elements, "clevis.general.theme.dark") is not None
        and element_node(elements, "clevis.general.theme.light") is not None
        and element_node(elements, "clevis.general.theme.system") is not None
        and element_node(elements, "clevis.general.accent.violet") is not None
        and element_node(elements, "clevis.general.preview.button") is not None,
        desc="General category exposed theme and accent controls",
    )
    assert element_node(general_elements, "clevis.general.theme.dark")["selected"] is True
    assert element_node(general_elements, "clevis.general.accent.blue")["selected"] is True
    assert element_node(general_elements, "clevis.general.theme.light")["selected"] is False
    save_json("elements-general-dark.json", {"elements": general_elements})
    time.sleep(0.25)
    image_general_dark, stats_general_dark = screenshot("12-general-dark.png")

    click_node("clevis.general.theme.light")
    wait_elements(
        lambda elements: element_node(elements, "clevis.general.theme.light") is not None
        and element_node(elements, "clevis.general.theme.light")["selected"] is True
        and element_node(elements, "clevis.general.theme.dark")["selected"] is False,
        desc="Light theme selected in General",
    )
    light_info = None
    deadline = time.time() + 8
    while time.time() < deadline:
        current_info = renderer_info()
        if current_info.get("theme_mode") == "light" and current_info.get("theme") == "white":
            light_info = current_info
            break
        time.sleep(0.1)
    else:
        raise AssertionError(f"light theme not applied: {renderer_info()}")
    wait_config(
        lambda config: config.get("theme_mode") == "light" and config.get("accent") == "blue",
        desc="light theme saved to ui-renderer config",
    )
    time.sleep(0.25)
    image_light, stats_light = screenshot("13-general-light.png")
    assert stats_light["mean_luma"] > stats_general_dark["mean_luma"] + 40, (
        stats_light["mean_luma"],
        stats_general_dark["mean_luma"],
    )
    save_json("renderer-info-light.json", renderer_info())
    save_json("ui-config-light.json", ui_config())

    click_node("clevis.general.accent.violet")
    wait_elements(
        lambda elements: element_node(elements, "clevis.general.accent.violet") is not None
        and element_node(elements, "clevis.general.accent.violet")["selected"] is True
        and element_node(elements, "clevis.general.accent.blue")["selected"] is False,
        desc="Violet accent selected in General",
    )
    deadline = time.time() + 8
    while time.time() < deadline:
        current_info = renderer_info()
        if current_info.get("accent") == "violet":
            break
        time.sleep(0.1)
    else:
        raise AssertionError(f"violet accent not applied: {renderer_info()}")
    wait_config(
        lambda config: config.get("theme_mode") == "light" and config.get("accent") == "violet",
        desc="violet accent saved to ui-renderer config",
    )
    time.sleep(0.25)
    image_violet, stats_violet = screenshot("14-general-light-violet.png")
    diff_violet, _ = diff_stats(image_light, image_violet)
    assert diff_violet["count"] > 80, diff_violet
    save_json("renderer-info-light-violet.json", renderer_info())
    save_json("ui-config-light-violet.json", ui_config())

    click_node("clevis.general.theme.system")
    wait_elements(
        lambda elements: element_node(elements, "clevis.general.theme.system") is not None
        and element_node(elements, "clevis.general.theme.system")["selected"] is True,
        desc="System theme selected in General",
    )
    deadline = time.time() + 8
    while time.time() < deadline:
        current_info = renderer_info()
        if current_info.get("theme_mode") == "system":
            break
        time.sleep(0.1)
    else:
        raise AssertionError(f"system mode not applied: {renderer_info()}")
    wait_config(lambda config: config.get("theme_mode") == "system", desc="system mode saved")
    time.sleep(0.2)
    screenshot("15-general-system.png")
    save_json("renderer-info-system.json", renderer_info())
    save_json("ui-config-system.json", ui_config())

    click_node("clevis.general.theme.light")
    wait_elements(
        lambda elements: element_node(elements, "clevis.general.theme.light") is not None
        and element_node(elements, "clevis.general.theme.light")["selected"] is True,
        desc="Light theme restored for final state",
    )
    deadline = time.time() + 8
    while time.time() < deadline:
        current_info = renderer_info()
        if current_info.get("theme_mode") == "light" and current_info.get("accent") == "violet":
            break
        time.sleep(0.1)
    else:
        raise AssertionError(f"final light+violet not applied: {renderer_info()}")
    wait_config(
        lambda config: config.get("theme_mode") == "light" and config.get("accent") == "violet",
        desc="final light+violet saved",
    )
    save_json("elements-general-final.json", {"elements": r_gpui_elements()})
    print("general: dark/light/system + accent violet applied immediately and saved to ui-renderer config")

    print("== home e2e 9: close settings restores home banana position/expansion and light theme ==")
    click_window(window, 44, win_h - 44)
    returned_elements = wait_elements(
        lambda elements: element_for(elements, AGENT, "banana.agent.entry") is not None
        and element_for(elements, AGENT, "banana.agent.input") is not None
        and element_for(elements, CHAT, "banana.input") is not None
        and element_node(elements, "clevis.general.preview.button") is None,
        desc="home restored after closing settings",
    )
    assert status().get("agent_expanded") is True, "expanded chat restored after settings"
    save_json("elements-home-returned.json", {"elements": returned_elements})
    wait_surface_synced(AGENT, "banana.agent.entry")
    time.sleep(0.3)
    image_returned, stats_returned = screenshot("16-home-returned-light.png")
    assert stats_returned["yellow_banana_pixels"] > 600, stats_returned
    assert stats_returned["magenta_pixels"] <= 5, stats_returned
    assert stats_returned["mean_luma"] > stats_settings_dark["mean_luma"] + 40, stats_returned
    bbox_returned = banana_bbox(image_returned)
    returned_left = bbox_returned["left"] * win_w / image_returned.size[0]
    returned_bottom = bbox_returned["bottom"] * win_h / image_returned.size[1]
    assert abs(returned_left - keep_left) < 20, (returned_left, keep_left)
    assert abs(returned_bottom - keep_bottom) < 20, (returned_bottom, keep_bottom)
    _, agent_returned = wait_surface(
        AGENT,
        lambda s: "hello floating banana" in payload_text(s) and "after drag" in payload_text(s),
        desc="floating conversation preserved through settings round-trip",
    )
    save_json("surface-agent-returned.json", agent_returned)
    # Still draggable after returning home.
    returned_center = to_window(
        (bbox_returned["center_x"], bbox_returned["center_y"]),
        image_returned,
        win_w,
        win_h,
    )
    drag_window(window, returned_center[0], returned_center[1], returned_center[0] + 90, returned_center[1] - 70)
    time.sleep(0.7)
    image_returned_drag, _ = screenshot("17-home-returned-dragged.png")
    bbox_returned_drag = banana_bbox(image_returned_drag)
    returned_move_x = (
        bbox_returned_drag["center_x"] - bbox_returned["center_x"]
    ) * win_w / image_returned_drag.size[0]
    assert returned_move_x > 40, (returned_move_x, bbox_returned_drag, bbox_returned)
    assert status().get("agent_expanded") is True
    save_json(
        "returned-state.json",
        {
            "bbox_keepout": bbox_keepout,
            "bbox_returned": bbox_returned,
            "bbox_after_drag": bbox_returned_drag,
            "theme": renderer_info(),
        },
    )
    print("settings round-trip: clean settings page, home restored with banana position/chat+light theme, still draggable")

    print("== home e2e 10: host restart keeps General appearance; direct settings launch is clean ==")
    stop_host()
    time.sleep(0.3)
    start_host()
    grant_all()
    reload_plugins()
    restarted_info = wait_renderer_ready()
    assert restarted_info.get("theme_mode") == "light", restarted_info
    assert restarted_info.get("accent") == "violet", restarted_info
    assert restarted_info.get("theme") == "white", restarted_info
    restarted_config = wait_config(
        lambda config: config.get("theme_mode") == "light" and config.get("accent") == "violet",
        desc="persisted light+violet config after host restart",
    )
    save_json("renderer-info-restarted.json", restarted_info)
    save_json("ui-config-restarted.json", restarted_config)
    wait_status(
        lambda s: s.get("published") is True,
        desc="banana published after restart",
    )
    # Directly open settings right after startup (before viewing home) to prove
    # the settings page is clean without any home/Banana overlay present.
    wait_elements(
        lambda elements: element_node(elements, "shell.settings.orb") is not None,
        desc="settings orb available after restart",
    )
    click_node("shell.settings.orb")
    restart_settings_elements = wait_elements(
        lambda elements: element_node(elements, "shell.settings.category.general") is not None
        and element_node(elements, "shell.settings.orb") is not None
        and element_node(elements, "admin.settings.toggle") is not None,
        desc="settings open after restart",
    )
    restart_banana_like = [
        element
        for element in restart_settings_elements
        if element.get("surface_id") in {SIDEBAR, CHAT, CONTEXT, AGENT}
        or str(element.get("node_id", "")).startswith("banana.")
    ]
    assert restart_banana_like == [], restart_banana_like[:5]
    time.sleep(0.3)
    restart_settings_image, restart_settings_stats = screenshot("18-restart-settings-clean.png")
    assert restart_settings_stats["yellow_banana_pixels"] < 120, restart_settings_stats
    assert restart_settings_stats["mean_luma"] > stats_settings_dark["mean_luma"] + 40, restart_settings_stats
    save_json("elements-restart-settings.json", {"elements": restart_settings_elements})
    click_node("shell.settings.category.general")
    restart_general = wait_elements(
        lambda elements: element_node(elements, "clevis.general.theme.light") is not None
        and element_node(elements, "clevis.general.theme.light")["selected"] is True
        and element_node(elements, "clevis.general.accent.violet") is not None
        and element_node(elements, "clevis.general.accent.violet")["selected"] is True,
        desc="General shows persisted light+violet selection after restart",
    )
    save_json("elements-restart-general.json", {"elements": restart_general})
    time.sleep(0.25)
    screenshot("19-restart-general-light-violet.png")
    click_window(window, 44, win_h - 44)
    wait_elements(
        lambda elements: element_for(elements, AGENT, "banana.agent.entry") is not None
        and element_for(elements, CHAT, "banana.input") is not None,
        desc="home restored after restart settings",
    )
    wait_status(
        lambda s: s.get("published") is True
        and any(w.get("id") == "ws-demo" for w in s.get("workspaces", [])),
        desc="workspace persisted after restart",
    )
    run("xdotool", "mousemove", "--window", window, int(win_w * 0.5), int(win_h * 0.5), delay=0.1)
    run("xdotool", "mousemove", "--window", window, int(win_w - 423), 213, delay=0.5)
    deadline = time.time() + 6
    while time.time() < deadline:
        restart_home_image, restart_home_stats = screenshot("20-restart-home-light.png")
        if restart_home_stats["yellow_banana_pixels"] > 600:
            break
        time.sleep(0.15)
    assert restart_home_stats["yellow_banana_pixels"] > 600, restart_home_stats
    assert restart_home_stats["magenta_pixels"] <= 5, restart_home_stats
    assert restart_home_stats["mean_luma"] > stats_settings_dark["mean_luma"] + 40, restart_home_stats
    print(
        f"restart: persisted light+violet; home luma={restart_home_stats['mean_luma']} "
        f"banana={restart_home_stats['yellow_banana_pixels']}; direct-settings clean"
    )

    save_json("screenshots.json", screenshots)
    print("home-chat e2e: ok")
finally:
    stop_host()
PY

echo "home-chat acceptance artifacts in $OUT_DIR"
ls -1 "$OUT_DIR"
