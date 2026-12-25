#!/usr/bin/env bash
# Real-host acceptance for the redesigned Super Banana home UI.
#
# Requires Clevis release artifacts under CLEVIS_ROOT, X11 DISPLAY, xdotool and
# release binaries built from this worktree.
#
# Covers: full-bleed two-column home surfaces (sidebar/chat) with approved
# banana.png sidebar avatar, the banana.agent overlay hidden for this round
# (no banana pixels in the overlay keep-out), sidebar list scroll + Settings
# keep-out above the gear orb, composer pinned to the bottom of the chat
# column, real keyboard typing + Send in a normal session,
# normal-project-session vs banana-singleton tool isolation, a clean settings
# page with every home/Banana contribution hidden, General appearance (theme
# mode + accent) applying immediately and surviving a host restart, and the
# settings/home round-trip.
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
         "$RUN_DIR/plugins/common/clevis-gateway" "$RUN_DIR/plugins/agent" "$RUN_DIR/data"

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
cp "$CLEVIS_ROOT/plugins/common/clevis-gateway/plugin.clevis" "$RUN_DIR/plugins/common/clevis-gateway/"
ln -sf "$CLEVIS_ROOT/target/release/libclevis_common_gateway.so" "$RUN_DIR/plugins/common/clevis-gateway/"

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
        ("agent-banana", "/agent/model"),
        ("agent-banana", "/common/storage"),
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


def configure_test_model():
    # Isolated deterministic UI test: explicitly opt into the mock provider
    # instead of letting an unconfigured host pretend a mock reply is real.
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



def warm_overlay_pixels(image, win_w, win_h):
    """Warm/banana-colored pixels in the bottom-left overlay keep-out area."""
    sx = image.size[0] / win_w
    sy = image.size[1] / win_h
    crop = image.crop((0, int((win_h - 260) * sy), int(320 * sx), image.size[1]))
    count = 0
    crop_w, crop_h = crop.size
    for index, (r, g, b) in enumerate(crop.getdata()):
        x = index % crop_w
        y = index // crop_w
        # The shell's own bottom-left Settings orb gear glyph is rendered with
        # a warm emoji font inside this crop; it is not a Banana overlay pixel.
        if x < int(150 * sx) and y >= crop_h - int(150 * sy):
            continue
        if r > 185 and g > 150 and r - b >= 10 and g - b >= 5 and b < 253 and r >= g - 4:
            count += 1
    return count


try:
    start_host()
    grant_all()
    configure_test_model()
    reload_plugins()
    info_initial = wait_renderer_ready()
    assert info_initial.get("theme_mode") == "dark", info_initial
    assert info_initial.get("accent") == "blue", info_initial
    assert info_initial.get("theme") == "black", info_initial
    save_json("renderer-info-initial.json", info_initial)

    print("== home e2e 1: register workspace + normal session and verify two full-bleed columns ==")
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
    _, chat_surface = wait_surface(
        CHAT,
        lambda s: find_node(s, "banana.messages") is not None
        and find_node(s, "banana.input") is not None,
        desc="chat surface with the normal session composer",
    )
    assert find_surface(sync0, "banana.home.context") is None, "right context column must be removed"
    assert find_surface(sync0, AGENT) is None, "banana.agent overlay must be hidden this round"
    assert find_surface(sync0, "banana.panel") is None, "banana.panel should be gone"

    for surface, slot in [
        (sidebar, "left"),
        (chat_surface, "center"),
    ]:
        contribution = surface["contribution"]
        assert contribution["window"] == "home", contribution["surface_id"]
        assert contribution["slot"] == slot, (contribution["surface_id"], contribution["slot"])
        assert contribution.get("chrome") == "bleed", contribution
        root = contribution["root"]
        assert root["type"] == "pane", root.get("type")
        assert root.get("grow") is True, root
        text = visible_text(surface)
        for banned in ["mascot", "pet", "clicks:"]:
            assert banned not in text, (contribution["surface_id"], banned, text[:500])

    expected_png = data_uri(os.path.join(ROOT, "assets/banana/banana-512.png"), "image/png")
    expected_svg = data_uri(os.path.join(ROOT, "assets/banana/banana.svg"), "image/svg+xml")
    avatar = find_node(sidebar, "banana.sidebar.avatar")
    assert avatar["type"] == "image" and avatar["src"] == expected_png, avatar.get("type")
    banana_entry = find_node(sidebar, "banana.sidebar.banana")
    assert banana_entry["action"] == "session.banana"
    assert banana_entry["payload"] == {"session_id": "banana-singleton"}
    assert banana_entry["title"] == "Banana chat", banana_entry
    assert banana_entry["subtitle"] == "Direct Super Banana session", banana_entry
    sidebar_visible = visible_text(sidebar).lower()
    for stale in ["drag the banana", "esc closes", "floating chat", "floating banana"]:
        assert stale not in sidebar_visible, f"stale sidebar copy: {stale}"
    assert find_node(sidebar, "banana.sidebar.footer") is None, "stale banana drag footer must be removed"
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
    assert input_node.get("placeholder") == "问任何问题", input_node
    composer = find_node(chat_surface, "banana.composer")
    assert composer["type"] == "composer" and composer.get("model") is None and composer.get("hint") is None, composer
    assert find_node(chat_surface, "banana.composer.toolbar")["type"] == "toolbar"
    selector = find_node(chat_surface, "banana.model.selector")
    assert selector["type"] == "select" and selector["action"] == "model.menu.toggle", selector
    assert selector.get("max_width") == 280 and selector.get("label"), selector
    assert find_node(chat_surface, "banana.chat.preset") is None
    assert find_node(chat_surface, "banana.chat.status") is None
    assert find_node(chat_surface, "banana.chat.new_session") is None
    new_chat = find_node(chat_surface, "banana.composer.new_chat")
    assert new_chat["type"] == "icon_button" and new_chat["action"] == "chat.new", new_chat
    assert find_node(chat_surface, "banana.composer.attach") is None
    assert find_node(chat_surface, "banana.composer.plus") is None
    assert "Paperclip" not in payload_text(chat_surface)
    assert "mic" not in visible_text(chat_surface).lower()
    assert find_node(chat_surface, "banana.messages.col")["type"] == "column"
    assert find_node(chat_surface, "banana.chat.status_line") is not None
    assert find_node(chat_surface, "banana.chat.disclaimer") is not None
    sidebar_root = sidebar["contribution"]["root"]
    assert sidebar_root.get("padding_bottom", 0) >= 84, sidebar_root
    sidebar_scroll = find_node(sidebar, "banana.sidebar.scroll")
    assert sidebar_scroll["type"] == "scroll" and sidebar_scroll.get("grow") is True, sidebar_scroll
    scroll_ids = {node.get("id") for node in walk_nodes(sidebar_scroll)}
    assert "banana.sidebar.ws.0.session.0" in scroll_ids
    assert "banana.sidebar.settings" not in scroll_ids
    chat_children = chat_surface["contribution"]["root"].get("children", [])
    assert chat_children and chat_children[-1].get("id") == "banana.model.status_line", chat_children[-1]
    assert chat_children[-2].get("id") == "banana.composer", chat_children[-2]
    # The shell's gear orb is the single settings entry; the Banana sidebar
    # must not duplicate a Settings row or its subtitle.
    assert find_node(sidebar, "banana.sidebar.settings") is None
    assert "Appearance, grants and plugins" not in payload_text(sidebar)
    assert find_node(sidebar, "banana.sidebar.projects.header")["type"] == "section_header"
    assert find_node(sidebar, "banana.sidebar.ws.0.new")["type"] == "icon_button"
    assert find_node(sidebar, "banana.sidebar.ws.0.path") is None
    assert "/tmp/demo" not in payload_text(sidebar)
    assert node_field(sidebar, "banana.sidebar.ws.0.name") == "Demo Project"
    assert "Project session" in node_field(chat_surface, "banana.chat.subtitle")
    assert "Release checklist" in payload_text(chat_surface)
    assert "banana.agent.input" not in payload_text(chat_surface), "banana floating input leaked into center"
    assert "UI tools only" not in payload_text(chat_surface)
    assert "UI actions" in payload_text(chat_surface)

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
    assert sorted(initial_status.get("surfaces", [])) == sorted([SIDEBAR, CHAT, "banana.models"])
    save_json("status-initial.json", initial_status)
    save_json("surface-sidebar-initial.json", sidebar)
    save_json("surface-home-initial.json", chat_surface)

    elements_initial = wait_elements(
        lambda elements: element_for(elements, SIDEBAR, "banana.sidebar.avatar") is not None
        and element_for(elements, SIDEBAR, "banana.sidebar.ws.0.session.0") is not None
        and element_for(elements, CHAT, "banana.input") is not None
        and element_for(elements, CHAT, "banana.send") is not None
        and not any(str(e.get("node_id", "")).startswith("banana.agent") for e in elements),
        desc="initial home interactive elements",
    )
    assert element_for(elements_initial, CHAT, "banana.input")["kind"] == "text_input"
    save_json("elements-initial.json", {"elements": elements_initial})
    wait_surface_synced(CHAT, "banana.input")
    window, win_w, win_h = find_window()
    run("xdotool", "windowfocus", "--sync", window, delay=0.2)

    # Trigger a hover repaint so any asynchronously decoded SVG media paints.
    run("xdotool", "mousemove", "--window", window, int(win_w * 0.5), int(win_h * 0.5), delay=0.1)
    run("xdotool", "mousemove", "--window", window, int(win_w - 423), 213, delay=0.5)
    time.sleep(0.3)
    image_initial, stats_initial = screenshot("01-home-initial.png")
    assert stats_initial["width"] >= 800 and stats_initial["height"] >= 500, stats_initial
    assert stats_initial["non_black"] > 20000, stats_initial
    overlay_warm = warm_overlay_pixels(image_initial, win_w, win_h)
    assert overlay_warm < 40, f"banana overlay should be hidden: {overlay_warm}"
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
    print(
        f"home initial: two full-bleed columns, banana overlay hidden (warm={overlay_warm}); "
        f"corner={corner_sum} accent_px={accent_pixels}"
    )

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
    message_bubbles = {}
    for node in walk_nodes(chat_normal_done["contribution"]["root"]):
        nid = str(node.get("id", ""))
        if nid.startswith("banana.chat.message.") and nid.count(".") == 3:
            message_bubbles[nid] = node.get("type")
    assert "card" in message_bubbles.values(), message_bubbles
    assistant_ids = [nid for nid, kind in message_bubbles.items() if kind == "pane"]
    assert assistant_ids, message_bubbles
    assert any(
        find_node(chat_normal_done, f"{nid}.markdown") is not None
        for nid in assistant_ids
    ), message_bubbles
    time.sleep(0.25)
    image_after_normal, _ = screenshot("02-normal-chat.png")

    print("== home e2e 2b: Banana chat sidebar entry opens the direct banana-singleton chat ==")
    click_element(SIDEBAR, "banana.sidebar.banana")
    wait_status(
        lambda s: s.get("active_session_id") == "banana-singleton"
        and (s.get("active_chat") or {}).get("session_id") == "banana-singleton"
        and (s.get("active_chat") or {}).get("preset") == "banana",
        desc="banana direct chat selected in the main column",
    )
    _, banana_chat_surface = wait_surface(
        CHAT,
        lambda s: node_field(s, "banana.chat.title") == "Super Banana"
        and "Direct session" in node_field(s, "banana.chat.subtitle")
        and node_field(s, "banana.chat.scope") == "Full Clevis control"
        and find_node(s, "banana.input") is not None,
        desc="main chat column shows the Super Banana direct session",
    )
    save_json("surface-chat-banana-direct.json", banana_chat_surface)
    wait_elements(
        lambda elements: element_for(elements, CHAT, "banana.input") is not None,
        desc="banana direct composer ready",
    )
    x_type("hello banana direct")
    wait_elements(
        lambda elements: element_for(elements, CHAT, "banana.input") is not None
        and element_for(elements, CHAT, "banana.input").get("value") == "hello banana direct",
        desc="banana direct composer received real keyboard input",
    )
    click_element(CHAT, "banana.send")
    banana_direct_done = wait_active_chat(
        lambda current, chat: current.get("active_session_id") == "banana-singleton"
        and chat.get("session_id") == "banana-singleton"
        and chat.get("preset") == "banana"
        and chat.get("status") == "completed"
        and any(m.get("role") == "user" and m.get("text") == "hello banana direct" for m in chat.get("messages", []))
        and any(m.get("role") == "assistant" and m.get("text") == "mock: completed" for m in chat.get("messages", [])),
        desc="banana direct chat Send completion",
    )
    direct_history = call("/agent/context", "history", {"session_id": "banana-singleton"})["entries"]
    assert any(e["content"] == "hello banana direct" for e in direct_history), direct_history
    normal_history_after = call("/agent/context", "history", {"session_id": "ws-demo-s1"})["entries"]
    assert all(e["content"] != "hello banana direct" for e in normal_history_after), normal_history_after
    save_json("status-banana-direct-done.json", banana_direct_done)
    save_json("history-banana-direct.json", direct_history)
    time.sleep(0.25)
    screenshot("02b-banana-direct-chat.png")
    click_element(SIDEBAR, "banana.sidebar.ws.0.session.0")
    wait_status(
        lambda s: s.get("active_session_id") == "ws-demo-s1"
        and (s.get("active_chat") or {}).get("preset") == "normal",
        desc="normal project session restored after banana direct chat",
    )
    wait_surface(
        CHAT,
        lambda s: "Project session" in node_field(s, "banana.chat.subtitle")
        and "Release checklist" in payload_text(s),
        desc="normal project session chat restored",
    )

    print("== home e2e 3: settings page opened from the gear orb is clean")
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
        if element.get("surface_id") in {SIDEBAR, CHAT, AGENT}
        or str(element.get("node_id", "")).startswith("banana.")
        or "super banana" in str(element.get("label", "")).lower()
    ]
    assert home_like == [], home_like[:5]
    assert element_node(settings_elements, "shell.settings.orb") is not None
    assert element_node(settings_elements, "banana.agent.entry") is None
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

    print("== home e2e 9: closing settings restores the light home without any banana overlay ==")
    click_window(window, 44, win_h - 44)
    returned_elements = wait_elements(
        lambda elements: element_for(elements, CHAT, "banana.input") is not None
        and element_node(elements, "clevis.general.preview.button") is None,
        desc="home restored after closing settings",
    )
    assert not any(
        element.get("surface_id") == AGENT
        or str(element.get("node_id", "")).startswith("banana.agent")
        for element in returned_elements
    ), "banana overlay must stay hidden"
    save_json("elements-home-returned.json", {"elements": returned_elements})
    wait_surface_synced(CHAT, "banana.input")
    time.sleep(0.3)
    image_returned, stats_returned = screenshot("16-home-returned-light.png")
    assert stats_returned["magenta_pixels"] <= 5, stats_returned
    assert stats_returned["mean_luma"] > stats_settings_dark["mean_luma"] + 40, stats_returned
    # Light-theme text uses subpixel antialiasing, so only the surface/element
    # checks (plus dark-theme pixel checks) assert the hidden overlay here.
    assert find_surface(sync_bridge(), AGENT) is None
    save_json(
        "returned-state.json",
        {"overlay_surface_present": False, "theme": renderer_info()},
    )
    print("settings round-trip: clean settings page, home restored in light theme, banana overlay hidden")

    print("== home e2e 10: host restart keeps General appearance; direct settings launch is clean ==")
    stop_host()
    time.sleep(0.3)
    start_host()
    grant_all()
    configure_test_model()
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
        if element.get("surface_id") in {SIDEBAR, CHAT, AGENT}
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
        lambda elements: element_for(elements, CHAT, "banana.input") is not None
        and element_node(elements, "clevis.general.preview.button") is None
        and not any(str(e.get("node_id", "")).startswith("banana.agent") for e in elements),
        desc="home restored after restart settings",
    )
    wait_status(
        lambda s: s.get("published") is True
        and any(w.get("id") == "ws-demo" for w in s.get("workspaces", [])),
        desc="workspace persisted after restart",
    )
    run("xdotool", "mousemove", "--window", window, int(win_w * 0.5), int(win_h * 0.5), delay=0.1)
    run("xdotool", "mousemove", "--window", window, int(win_w - 423), 213, delay=0.5)
    time.sleep(0.3)
    restart_home_image, restart_home_stats = screenshot("20-restart-home-light.png")
    assert find_surface(sync_bridge(), AGENT) is None
    assert restart_home_stats["magenta_pixels"] <= 5, restart_home_stats
    assert restart_home_stats["mean_luma"] > stats_settings_dark["mean_luma"] + 40, restart_home_stats
    print(
        f"restart: persisted light+violet; home luma={restart_home_stats['mean_luma']} "
        f"banana overlay hidden; direct-settings clean"
    )

    save_json("screenshots.json", screenshots)
    print("home-chat e2e: ok")
finally:
    stop_host()
PY

echo "home-chat acceptance artifacts in $OUT_DIR"
ls -1 "$OUT_DIR"
