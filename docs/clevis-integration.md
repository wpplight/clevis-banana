# Clevis host and UI bridge integration

## Versions and loading

This repository pins Clevis commit `898ec5e21a6a597823301d363df19fce586c5ce6`: ABI v6, HostApi v8, RPC v1, control protocol v1. Six cdylibs are built under `plugins/agent/*`. Manifest mounts are five `/agent/*` services plus Banana at `/ui/agent-banana` (to match `/ui/bridge` callbacks); `/agent/ui` declares an optional import of `/ui/render/r-gpui`, `/agent/tools` declares an optional import of `/common/clevis-gateway` for banana-preset `clevis.*` tools, and `/agent/model` declares an optional import of `/common/storage` for its egress hash registry. `/agent/runtime` (manifest `concurrency 2`) imports `/agent/context` (`append`/`history`), `/agent/model` (`complete`/`run`), `/agent/tools` (`list`/`execute`) and `/ui/agent-banana` (`event`), and provides `run`/`status`/`cancel`.

The pinned commit includes the GPUI shell that puts management panels behind the gear orb (`admin.settings.toggle`) and only mounts `window: settings` surfaces while it is open; it also adds the optional settings surface `category` (default `core`), a category sidebar and a shell open/close animation. No local Cargo override is needed.

`/agent/context` imports `/common/storage 1`, and `/agent/model` optionally imports it for egress redaction, so the host must load `/system/nexusdb` and `plugins/common/storage` (providing `/common/storage`) alongside the six plugins.

Install each manifest and artifact under:

```text
<plugin_dir>/agent/context/plugin.clevis
<plugin_dir>/agent/model/plugin.clevis
<plugin_dir>/agent/ui/plugin.clevis
<plugin_dir>/agent/tools/plugin.clevis
<plugin_dir>/agent/runtime/plugin.clevis
<plugin_dir>/agent/banana/plugin.clevis
```

The host validates descriptor size, ABI/API range, ID/version, interface hash, state schema, artifact hash, capabilities and mount policy before activation.

## Grants and reload

```bash
clevis grant agent-context /common/storage --socket <authenticated-control.sock>
clevis grant agent-model /common/storage --socket <authenticated-control.sock> # optional; required only when model egress is enabled
clevis grant agent-tools /agent/ui --socket <authenticated-control.sock>
# Optional until a /common/clevis-gateway provider exists; required for banana preset clevis.* tools.
clevis grant agent-tools /common/clevis-gateway --socket <authenticated-control.sock>
clevis grant agent-ui /ui/render/r-gpui --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/context --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/model --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/tools --socket <authenticated-control.sock>
clevis grant agent-runtime /ui/agent-banana --socket <authenticated-control.sock>
clevis grant agent-banana /ui/bridge --socket <authenticated-control.sock>
```

Reload after granting. Required runtime imports fail closed if a dependency is absent; `/agent/context` needs the `/common/storage` grant to persist. All grants remain service-level: runtime's `/agent/model` import now declares both `complete` and `run`, but both are methods of the same `/agent/model 1` service, so the existing `clevis grant agent-runtime /agent/model` covers them and no new grant path is introduced. Context manifest state schema is 3: legacy host-state schemas 1 and 2 are staged by `migrate_state` and then moved into `/common/storage` at plugin startup. Banana's bridge import, `/agent/ui`'s renderer import, `/agent/tools`' Clevis gateway import and `/agent/model`'s storage import are optional so the plugins can load before the grant/provider exists, with adapter/gateway calls returning typed `UNAVAILABLE`/`GATEWAY_UNAVAILABLE` until they exist; when model egress is enabled without `/common/storage` access, requests fail explicitly with `EGRESS_FAILED`. Without the gateway grant the host returns `PERMISSION_DENIED`, which tools preserves.

## Callback path fix

`ui-bridge` routes UI actions to `/ui/<owner>` (owner = contributor plugin id) and documents contributor callbacks at `/ui/<plugin-id>`. Banana previously mounted `/agent/banana`, so the bridge invoked `/ui/agent-banana` and returned `ACTION_UNAVAILABLE`. Minimal clevis-banana fix: Banana now mounts/provides `/ui/agent-banana` (plugin id remains `agent-banana`), Runtime imports `/ui/agent-banana`, and generated RPC/scripts use the new path. If preserving `/agent/banana` becomes required, the upstream minimal change is a validated callback path/alias in `ui-bridge`/host routing; no Clevis files were modified here.

## Runtime calls and mock run

`/agent/runtime` runs a real synchronous multi-turn Agent loop: it reads/writes session history through `/agent/context`, lists scoped tools and UI elements from `/agent/tools`, calls `/agent/model run` with a `ChatRequest` (native `tool_calls`; the typed `complete` plan contract remains available for compatibility), executes tool calls in order and emits scoped events to `/ui/agent-banana`. With empty model plugin config the deterministic `MockProvider` drives the loop (one tool call from the goal text, then `mock: completed`).

```bash
clevis call /agent/runtime run --socket <authenticated-control.sock> \
  --payload '{"session_id":"demo","goal":"click banana.button","confirmed":false}'
```

`RunRequest` fields: `session_id` (required), `goal` (default empty; required unless `resume=true`), `confirmed` (default `false`), `preset` (`normal` default | `banana`), optional `max_steps`/`timeout_ms` (override plugin config; defaults 8 and 120000), `resume` (default `false`). `RunResponse` keeps `session_id`/`goal`/`rationale`/`actions`/`events` and adds `preset`, `status` (`completed|awaiting_confirmation|denied|error|max_steps|timeout|cancelled`), `answer`, `steps`, `pending_confirmation`, `error` (`{code,message,tool?,retryable}`) and `resumable`. Validation failures return `status=error` with `INVALID_CONFIG`/`BAD_REQUEST`; `preset=banana` is only accepted when `session_id == "banana-singleton"` (otherwise `denied`/`TOOL_NOT_ALLOWED`), and a desktop singleton session registry/UI is not implemented yet.

Confirmation pauses rather than auto-confirming. For example, a type tool call without confirmation returns `status=awaiting_confirmation`, `pending_confirmation` and `resumable=true` (the assistant tool-call entry stays in context, no tool result is written); resume on the same session with confirmation:

```bash
clevis call /agent/runtime run --socket <authenticated-control.sock> \
  --payload '{"session_id":"demo","resume":true,"confirmed":true}'
```

Sending `resume=true` with `confirmed=false` pauses again; a new non-resume goal abandons old pending calls with `CONFIRMATION_CANCELLED`. Status and cooperative cancellation:

```bash
clevis call /agent/runtime status --socket <authenticated-control.sock>
# -> {plugin:"agent-runtime", mode:"agent_loop", last_goal, max_steps, timeout_ms}
clevis call /agent/runtime cancel --socket <authenticated-control.sock> \
  --payload '{"session_id":"demo"}'
# empty payload or no session_id cancels all active runs in this process
# -> {cancelled, session_id?, active_runs}
```

Cancellation/timeout is checked before/after blocking model and tool RPCs and between tool calls; in-flight synchronous HTTP/tool calls are not preempted. A concurrent `run` for the same session returns structured `CONFLICT` (`resumable=true`). Every event carries optional `session_id`/`preset`; Banana's worker status reports the last event's scope. Context entries persist optional `preset`/`name`/`tool_call_id`/`tool_calls`/`is_error` metadata so the loop can replay native tool calls and errors.

Runtime passes `session_id`/`preset` to tools; a normal session cannot execute `clevis.*` (`TOOL_NOT_ALLOWED`), and `banana-singleton` banana scope adds the three gateway tools (still `GATEWAY_UNAVAILABLE` without a controlled gateway). Direct tool calls:

```bash
clevis call /agent/tools list --socket <authenticated-control.sock> \
  --payload '{"session_id":"banana-singleton","preset":"banana"}'
clevis call /agent/tools execute --socket <authenticated-control.sock> \
  --payload '{"name":"click","arguments":{"target":"banana.demo_fly"},"confirmed":false,"session_id":"demo","preset":"normal"}'
clevis call /agent/tools audit --socket <authenticated-control.sock> --payload '{"limit":50}'
```

## Model provider config

`/agent/model` reads its plugin config as JSON. Empty config keeps the deterministic mock provider. To select a real provider, configure a single provider object or a `{default, providers}` registry with `api_key_env`/`api_key`, model, base URL, headers, timeouts, retry and defaults; provider routes may omit `model` and call `discover` first to list models and capabilities, then set `model` (or pass `ChatRequest.model`) for inference. See [Model providers](model-providers.md). API keys are resolved from environment variables or config at request time and are never logged by the plugin; discovery errors/warnings also redact keys and sensitive header values.

The model plugin also declares an optional `import /common/storage 1 optional` for its outbound egress hash registry. The host must load `/system/nexusdb` and `plugins/common/storage`, and grant `clevis grant agent-model /common/storage` when `egress.enabled` is true. The plugin writes only under storage path `/agent/model` (keys `egress/v1/...`) and stores salted fingerprints, placeholders, kinds, policy/scope metadata and salt; it never persists plaintext secrets or headers. With egress disabled no storage service or grant is required. When enabled, the registry is initialized lazily on the first outbound request (or `ensure_ready`); if storage is unavailable or unauthorized, that request fails explicitly with `egress_failed` (`EGRESS_FAILED` at the plugin RPC boundary) instead of falling back to a temporary mapping.

## Rendering

- Banana surface: `window: settings`, `slot: center`, `surface_id: banana.panel`; the root panel sets `grow: true` and uses a two-column facts grid so it fills the management page's main area instead of the 340px right sidebar.
- Shell gating: the newer GPUI shell starts on a blank home canvas with the gear orb; opening the gear shows local management panels plus remote `window: settings` surfaces (`home`/`main` remain for the home canvas).
- Renderer: existing `/ui/render/r-gpui`; no new GPUI binary or renderer plugin is added here.
- Banana's worker publishes state/position updates at about 30 Hz during flight.
- Renderer syncs bridge snapshots and sends actions back through `/ui/bridge action` to `/ui/agent-banana::ui_action`.
- `/agent/ui` defaults to the real r-gpui adapter (`elements` -> snapshot, `click`, `screenshot` via temp PNG) and keeps `MemoryUiAdapter` selectable via plugin config `{"adapter":"memory"}`. r-gpui v1 has no type/scroll/drag RPC or element bounds; those calls return typed `UNSUPPORTED` errors. Details and minimal upstream extension are in [agent-ui-r-gpui.md](agent-ui-r-gpui.md).
- Real-host checks build nothing themselves: run `cargo build --release --workspace`, then point `CLEVIS_ROOT` at the Clevis checkout with built release host/renderer binaries. `scripts/e2e-settings.sh` verifies the gear toggles the `window: settings` surface on/off and writes `artifacts/settings-page/banana-settings.png`. `scripts/e2e-agent-ui.sh` verifies `/agent/ui` snapshot/missing-target error/UNSUPPORTED type_text; `/agent/tools` normal (6 UI) vs banana (9) tool lists; click through `/agent/ui` and `/ui/bridge` callback (Banana reaches 600,178); `CONFIRMATION_REQUIRED` for unconfirmed type/clevis.invoke; `UNSUPPORTED` passthrough for type/scroll/drag; tools screenshot metadata; `TOOL_NOT_ALLOWED` for normal-scope clevis tools; `GATEWAY_UNAVAILABLE` for banana discover without a provider; `/agent/tools audit` caller/tool/target/outcome/error records; selector cancel; and a decoded r-gpui screenshot under `artifacts/agent-ui/`. `scripts/e2e-runtime.sh` runs the real Clevis host with a mock HTTP model provider through multi-turn tool calls, confirmation pause/resume, preset filtering, session isolation, provider retry, timeout, cancellation and history persistence across restart.

## ClevisGateway interface status

Current Clevis `898ec5e` has no interface-discovery HostApi and ordinary plugins cannot call undeclared services. `/agent/tools` therefore declares an optional `/common/clevis-gateway 1` import (`discover/describe/invoke`) and maps a missing provider to explicit `GATEWAY_UNAVAILABLE`. Minimal upstream plan and contract shapes are documented in [agent-tools.md](agent-tools.md). No Clevis files were modified for this task.

## Host boundaries

- The control socket uses a startup token, `0600` permissions and peer UID checks.
- Ordinary plugins cannot mount or receive grants under `/system/**` or `/common/**`.
- The host does not link NexusDB; only the storage plugin links it. Context persists per-session records through `/common/storage` at path `/agent/context` with keys `agent.context.v2.session.<hex>`, so `/common/storage` enforces caller mount path isolation. Host state (`agent.context.v1` and schema 2 per-session keys) is read only for one-time compatibility migration into `/common/storage` via the state schema 3 staging handoff.
- Native plugins are trusted code; UI document validation is not a sandbox.
