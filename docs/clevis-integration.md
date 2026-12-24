# Clevis host and UI bridge integration

## Versions and loading

This repository previously pinned Clevis commit `bfe8f5d3e67781023437909b46c7f195d9a904d2` (ABI v6, HostApi v9, RPC v1, control protocol v1); for the redesigned home UI it pins `clevis-plugin-sdk`/`clevis-rpc`/`clevis-ui` to the Clevis main revision `71f25cd1857eb10cc6e1a68dc7ae8826356259dc` (image/svg/overlay/scroll nodes, `chrome: plain`, `text_input.autofocus`, change-action commit before button clicks, `type_text` input and the General appearance category). Eight cdylibs are built under `plugins/agent/*` and listed in the root `bundle.clevis` (`bundle clevis-banana 0.1.0`; `clevis rpc check .` checks the bundle). Manifest mounts are six `/agent/*` services (`context`, `model`, `ui`, `tools`, `runtime`, `workspace`) plus Banana's state service at `/ui/agent-banana-state` (no imports) and Banana's coordinator/UI contributor at `/ui/agent-banana` (plugin id `agent-banana`, aligned with `/ui/bridge` callbacks). `/agent/ui` declares an optional import of `/ui/render/r-gpui`, `/agent/tools` declares an optional import of `/common/clevis-gateway` for banana-preset `clevis.*` tools, `/agent/model` declares an optional import of `/common/storage` for its egress hash registry, and `/agent/context` and `/agent/workspace` import `/common/storage`. `/agent/runtime` (manifest `concurrency 2`, `state 1`) imports `/agent/context` (`append`/`history`), `/agent/model` (`complete`/`run`), `/agent/tools` (`list`/`execute`) and `/ui/agent-banana-state` (`event`), and provides `run`/`status`/`cancel`. The `/ui/agent-banana` coordinator (`concurrency 1`) imports `/agent/runtime` (`run`/`cancel`), `/agent/context` (`history`), `/agent/workspace` (`workspace_list`/`session_list`/`session_create`/`singleton_register`), `/ui/agent-banana-state` (`status`/`event`/`fly_to`/`cancel`) and optional `/ui/bridge`; `/ui/agent-banana-state` (`concurrency 1`) has no imports, so the dependency graph is acyclic.

The pinned commit includes the GPUI shell that puts management panels behind the gear orb (`admin.settings.toggle`): the home canvas mounts `window: home|main` surfaces and the settings page mounts `window: settings` surfaces while it is open; it also adds the optional settings surface `category` (default `core`), a category sidebar and a shell open/close animation, backward-compatible `text_input` nodes with GPUI keyboard/IME input and the r-gpui `type_text` RPC, plus the trusted `/common/clevis-gateway` plugin backed by HostApi v9 interface discovery/gateway/audit callbacks. No local Cargo override is needed.

`/agent/context` and `/agent/workspace` import `/common/storage 1`, and `/agent/model` optionally imports it for egress redaction, so the host must load `/system/nexusdb` and `plugins/common/storage` (providing `/common/storage`) alongside the eight plugins. When banana-preset `clevis.*` tools should reach the controlled gateway, also load `plugins/common/clevis-gateway` from the pinned Clevis checkout and grant `agent-tools /common/clevis-gateway`.

Install each manifest and artifact under (or load the root `bundle.clevis`):

```text
<plugin_dir>/agent/context/plugin.clevis
<plugin_dir>/agent/model/plugin.clevis
<plugin_dir>/agent/ui/plugin.clevis
<plugin_dir>/agent/tools/plugin.clevis
<plugin_dir>/agent/runtime/plugin.clevis
<plugin_dir>/agent/workspace/plugin.clevis
<plugin_dir>/agent/banana-state/plugin.clevis
<plugin_dir>/agent/banana/plugin.clevis
```

The host validates descriptor size, ABI/API range, ID/version, interface hash, state schema, artifact hash, capabilities and mount policy before activation.

## Grants and reload

```bash
clevis grant agent-context /common/storage --socket <authenticated-control.sock>
clevis grant agent-workspace /common/storage --socket <authenticated-control.sock>
clevis grant agent-model /common/storage --socket <authenticated-control.sock> # optional; required only when model egress is enabled
clevis grant agent-tools /agent/ui --socket <authenticated-control.sock>
# Required for banana-preset clevis.* tools; load plugins/common/clevis-gateway (included in pinned Clevis main) and grant it.
clevis grant agent-tools /common/clevis-gateway --socket <authenticated-control.sock>
clevis grant agent-ui /ui/render/r-gpui --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/context --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/model --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/tools --socket <authenticated-control.sock>
clevis grant agent-runtime /ui/agent-banana-state --socket <authenticated-control.sock>
clevis grant agent-banana /agent/runtime --socket <authenticated-control.sock>
clevis grant agent-banana /agent/context --socket <authenticated-control.sock>
clevis grant agent-banana /agent/workspace --socket <authenticated-control.sock>
clevis grant agent-banana /ui/agent-banana-state --socket <authenticated-control.sock>
clevis grant agent-banana /ui/bridge --socket <authenticated-control.sock>
```

Reload after granting. Required runtime imports fail closed if a dependency is absent; `/agent/context` and `/agent/workspace` need the `/common/storage` grant to persist. All grants remain service-level: runtime's `/agent/model` import now declares both `complete` and `run`, but both are methods of the same `/agent/model 1` service, so the existing `clevis grant agent-runtime /agent/model` covers them and no new grant path is introduced. Context manifest state schema is 3: legacy host-state schemas 1 and 2 are staged by `migrate_state` and then moved into `/common/storage` at plugin startup. Workspace manifest state schema is 1 with `concurrency 1`; the coordinator and state plugins use `concurrency 1`. Banana's bridge import, `/agent/ui`'s renderer import, `/agent/tools`' Clevis gateway import and `/agent/model`'s storage import are optional so the plugins can load before the grant/provider exists, with adapter/gateway calls returning typed `UNAVAILABLE`/`GATEWAY_UNAVAILABLE` until they exist; when model egress is enabled without `/common/storage` access, requests fail explicitly with `EGRESS_FAILED`. Pinned Clevis ships the trusted `/common/clevis-gateway` provider; load `plugins/common/clevis-gateway` and grant it to enable banana-preset `clevis.*` calls, otherwise tools preserves the gateway's `GATEWAY_UNAVAILABLE`/`PERMISSION_DENIED` errors.

## Callback path fix

`ui-bridge` routes UI actions to `/ui/<owner>` (owner = contributor plugin id) and documents contributor callbacks at `/ui/<plugin-id>`. Banana previously mounted `/agent/banana`, so the bridge invoked `/ui/agent-banana` and returned `ACTION_UNAVAILABLE`. Minimal clevis-banana fix: Banana now mounts/provides `/ui/agent-banana` (plugin id remains `agent-banana`), generated RPC/scripts use the new path, and the callback path `/ui/agent-banana::ui_action` plus element ids `remote:agent-banana/banana.panel:*` are unchanged. After the plugin split, `/ui/agent-banana` is the coordinator/chat entry and `/ui/agent-banana-state` is the mascot state service; `/agent/runtime` imports `/ui/agent-banana-state` for events (not `/ui/agent-banana`) to avoid a runtime↔banana cycle. If preserving `/agent/banana` becomes required, the upstream minimal change is a validated callback path/alias in `ui-bridge`/host routing; no Clevis files were modified here.

## Runtime calls and mock run

`/agent/runtime` runs a real synchronous multi-turn Agent loop: it reads/writes session history through `/agent/context`, lists scoped tools and UI elements from `/agent/tools`, calls `/agent/model run` with a `ChatRequest` (native `tool_calls`; the typed `complete` plan contract remains available for compatibility), executes tool calls in order and emits scoped events to `/ui/agent-banana-state`. With empty model plugin config the deterministic `MockProvider` drives the loop (one tool call from the goal text, then `mock: completed`).

```bash
clevis call /agent/runtime run --socket <authenticated-control.sock> \
  --payload '{"session_id":"demo","goal":"click banana.button","confirmed":false}'
```

`RunRequest` fields: `session_id` (required), `goal` (default empty; required unless `resume=true`), `confirmed` (default `false`), `preset` (`normal` default | `banana`), optional `max_steps`/`timeout_ms` (override plugin config; defaults 8 and 120000), `resume` (default `false`), `cancel_pending` (default `false`; requires `resume=true`). `RunResponse` keeps `session_id`/`goal`/`rationale`/`actions`/`events` and adds `preset`, `status` (`completed|awaiting_confirmation|denied|error|max_steps|timeout|cancelled`), `answer`, `steps`, `pending_confirmation`, `error` (`{code,message,tool?,retryable}`) and `resumable`. Validation failures return `status=error` with `INVALID_CONFIG`/`BAD_REQUEST` (`retryable=false`, `resumable=false`, empty events, no port call; includes `cancel_pending=true` without `resume=true`); `preset=banana` is only accepted when `session_id == "banana-singleton"` (otherwise `denied`/`TOOL_NOT_ALLOWED`). The fixed `banana-singleton` is persisted by `/agent/workspace` (`singleton_register`, called by the `/ui/agent-banana` coordinator on startup/reload); the Super Banana entry and chat columns render inside the current Clevis single window (`banana.home.sidebar`/`banana.home`/`banana.home.context` + `banana.agent` overlay on home, `banana.panel` in settings), no OS-level floating window is implemented, and the approved `banana.svg`/`banana.png` artwork renders inline through the Clevis UI capability nodes.

Confirmation pauses rather than auto-confirming. For example, a type tool call without confirmation returns `status=awaiting_confirmation`, `pending_confirmation` and `resumable=true` (the assistant tool-call entry stays in context, no tool result is written); resume on the same session with confirmation:

```bash
clevis call /agent/runtime run --socket <authenticated-control.sock> \
  --payload '{"session_id":"demo","resume":true,"confirmed":true}'
```

Sending `resume=true` with `confirmed=false` pauses again; `{"resume":true,"confirmed":false,"cancel_pending":true}` cancels pending calls without executing tools: runtime appends a `CONFIRMATION_CANCELLED` (`is_error=true`) `Tool` entry for each pending call, returns `status=cancelled` with `error { code:"CANCELLED", message:"confirmation cancelled by user", retryable:true }`, `resumable=true`, `pending_confirmation:null`, and emits `Failed` (no `Thinking`); the session can continue with a new message afterward, and with no pending calls the call returns `INVALID_RESUME`. A new non-resume goal also abandons old pending calls with `CONFIRMATION_CANCELLED`. Status and cooperative cancellation:

```bash
clevis call /agent/runtime status --socket <authenticated-control.sock>
# -> {plugin:"agent-runtime", mode:"agent_loop", last_goal, max_steps, timeout_ms}
clevis call /agent/runtime cancel --socket <authenticated-control.sock> \
  --payload '{"session_id":"demo"}'
# empty payload or no session_id cancels all active runs in this process
# -> {cancelled, session_id?, active_runs}
```

Cancellation/timeout is checked before/after blocking model and tool RPCs and between tool calls; in-flight synchronous HTTP/tool calls are not preempted. A concurrent `run` for the same session returns structured `CONFLICT` (`resumable=true`). Every event carries optional `session_id`/`preset` and is dispatched to `/ui/agent-banana-state` (the `/ui/agent-banana` coordinator forwards its own `event` RPC); the state plugin's status reports the last event's scope. Context entries persist optional `preset`/`name`/`tool_call_id`/`tool_calls`/`is_error` metadata so the loop can replay native tool calls and errors.

Runtime passes `session_id`/`preset` to tools; a normal session cannot execute `clevis.*` (`TOOL_NOT_ALLOWED`), and `banana-singleton` banana scope adds the three gateway tools (with `/common/clevis-gateway` loaded and granted they use HostApi v9 gateway forwarding; without a provider they return `GATEWAY_UNAVAILABLE`). Direct tool calls:

```bash
clevis call /agent/tools list --socket <authenticated-control.sock> \
  --payload '{"session_id":"banana-singleton","preset":"banana"}'
clevis call /agent/tools execute --socket <authenticated-control.sock> \
  --payload '{"name":"click","arguments":{"target":"banana.agent.entry"},"confirmed":false,"session_id":"demo","preset":"normal"}'
clevis call /agent/tools audit --socket <authenticated-control.sock> --payload '{"limit":50}'
```

## Workspace and session registry

`/agent/workspace` persists project workspaces and sessions through `/common/storage` at path `/agent/workspace` (key prefixes `workspace/v1/<hex(id bytes)>` and `session/v1/<hex(id bytes)>`, JSON records with `format_version: 1`, strict validation). RPC methods:

| Method | Request | Response |
| --- | --- | --- |
| `workspace_register` | `{id, name, dir_path}` (`path` accepted as serde alias) | `{workspace}` |
| `workspace_list` | `{}` | `{workspaces}` sorted by id |
| `workspace_get` | `{id}` | `{workspace}` |
| `session_create` | `{workspace_id, session_id, name?, preset?}` (preset defaults to `normal`) | `{session}` |
| `session_list` | `{workspace_id?}` | `{sessions}` |
| `session_get` | `{session_id}` | `{session}` |
| `singleton_register` | `{}` (empty payload equivalent) | `{session}` |
| `singleton_get` | `{}` | `{session}` |

Records: `Workspace {id, name, dir_path}` and `Session {id, workspace_id? (omitted when None), preset: normal|banana, name? (omitted when None)}`. `workspace_register` is idempotent for identical records and returns `CONFLICT` otherwise; workspace ids are 1..=128 bytes starting with an ASCII alphanumeric followed by `[A-Za-z0-9._-]` and unchanged by trim; names/paths are trimmed non-empty ≤256/4096 bytes without control characters; workspace ids are sorted in list responses. Normal sessions must belong to an existing workspace and use `preset: normal` (`preset: banana` returns `PRESET_NOT_ALLOWED`); `session_id = "banana-singleton"` is reserved on `session_create` (`RESERVED_SESSION_ID`); session ids are globally unique including across workspaces (`CONFLICT`); unknown workspace/session returns `NOT_FOUND`. `singleton_register` idempotently creates/returns the fixed `Session {id: "banana-singleton", preset: "banana"}` with `workspace_id`/`name` omitted; `singleton_get` validates that stored record's boundary (`STATE_CORRUPT` if tampered). Storage errors map to `STATE_UNAVAILABLE`, `PERMISSION_DENIED`, `STATE_ERROR` or `ENCODE`; corrupted JSON/unknown fields/id-key mismatch/preset boundary mismatch map to `STATE_CORRUPT`, and unsupported versions to `STATE_VERSION`. Workspace registration stores only the directory path string and never accesses or validates the filesystem. Session data in `/agent/context` stays isolated by `session_id`, so normal sessions start with empty history and never see banana history.

```bash
clevis call /agent/workspace workspace_register --socket <authenticated-control.sock> \
  --payload '{"id":"ws-demo","name":"Demo","dir_path":"/tmp/demo"}'
clevis call /agent/workspace session_create --socket <authenticated-control.sock> \
  --payload '{"workspace_id":"ws-demo","session_id":"ws-demo-s1"}'
clevis call /agent/workspace singleton_register --socket <authenticated-control.sock> --payload '{}'
```

## Banana chat entry

The `/ui/agent-banana` coordinator (plugin id `agent-banana`) publishes four surfaces (three design-system home columns + window-root banana overlay, no settings surface) and handles `/ui/bridge` action callbacks at `/ui/agent-banana::ui_action`:

- `banana.home.sidebar` (`window: "home"`, `slot: left`, order 10, `chrome: plain`): approved PNG avatar (`banana.sidebar.avatar`, action `session.banana`), Super Banana direct-chat `ListItem` (`banana.sidebar.banana`, action `session.banana` payload `session_id: banana-singleton`), `SectionHeader` projects count, workspace rows with `FolderOpen` icon and `IconButton` `New chat` (`session.new` payload `workspace_id`), `ListRow` normal sessions with icon/selected state/trailing status, empty-state placeholders, and a gear `ListRow` (`banana.sidebar.settings`, action `shell.settings.open`). Uses `assets/banana/banana-512.png` (lossless 512px derivative of approved `banana.png` for the 96 KiB inline PNG cap).
- `banana.home` (`window: "home"`, `slot: center`, order 10, `chrome: plain`): active conversation header (`Avatar initials`, `banana.chat.title`/`preset`/`status`, `New chat` `IconButton`), human-readable scope/history row (`UI actions`, message count), error/pending `Card`s with `banana.chat.confirm`/`banana.chat.cancel` and a `ToolCallCard`, vertical `scroll` `banana.messages` with `Card` message bubbles (latest 30, 2000 bytes rendered) or an `EmptyState`, a status line (`banana.chat.status_line`), and a rounded `Composer` (`banana.composer`, model pill `Clevis agent`, hint `Enter to send`) containing `banana.input` (`TextInput`, `autofocus: true`, `change_action: chat.draft`, Enter action `chat.send`, declared value alternating `None`/`Some("")` to clear GPUI), toolbar icons and a circular `IconButton` `banana.send` (`shape: circle`, `icon: send`, action `chat.send`, payload `{"submit":"button"}`).
- `banana.home.context` (`window: "home"`, `slot: right`, order 10, `chrome: plain`): `Tabs` `banana.context.tabs` with `banana.context.tab.session`/`.context`/`.tools` (each action `context.tab`, payload `{"tab":"session|context|tools"}`, selected from `UiState.context_tab`) switching between: a session `Card` (active session id/preset/workspace/status/history source, capabilities badge `UI actions` and scope text), a runtime `Card` (agent state/position/latest thought) and a tools `Card` (UI action list and gateway scope); plus pending/error `Card`s, a Super Banana `Card` with `banana.context.banana.open` and runtime/bridge errors.
- `banana.agent` (`window: "home"`, `slot: center`, order 99, `chrome: plain`): root Column `banana.agent.root` with draggable `Overlay` `banana.agent.entry` anchored `bottom_left` (x=96, y=10, 120x102, z=50, animation 260 ms, approved `assets/banana/banana.svg` 78x78 `banana.agent.art`, action `session.banana`) and, when expanded, follow-along `Overlay` `banana.agent.chat` (380x392, `follow: banana.agent.entry`, `dismiss_action: agent.collapse`, animation 220 ms) containing elevated `Panel` `banana.agent.chat.panel` with header (`Avatar` PNG, title, `Super agent · banana-singleton`, status badge, close `IconButton`), message `Card` bubbles/`EmptyState`, pending approval `ToolCallCard`/Confirm/Cancel, error card, and rounded `Composer` with `banana.agent.input` (`autofocus`, `escape_action: agent.collapse`) and circular `banana.agent.send` `IconButton`. It is a window-resident super-agent entry, not a pet or click counter.

Action handling: `chat.draft` stores the active-session draft and returns `updated: null` (bridge seq unchanged so a following Send click succeeds); `chat.send` (from `banana.input` value or `banana.send` draft) trims non-empty `<=8192` bytes, sets status `running`, clears error/pending/draft, flips the declared input value to clear GPUI and queues `RunRequest` for the active session with `preset` from the session id (`banana` only for `banana-singleton`, `normal` otherwise). `chat.confirm`/`chat.cancel` require pending calls and queue `resume=true` with `confirmed=true`/`cancel_pending=true`. `session.select` validates the session (singleton is ensured via `singleton_register`), loads `/agent/context` history, switches the active session, clears the composer and returns updated surface; `session.banana` toggles/selects the singleton; `session.new` creates a normal session via `/agent/workspace session_create` then selects it; `context.tab` validates `{"tab":"session|context|tools"}`, updates `UiState.context_tab` and returns the context surface with the selected tab. The callback waits for this plugin generation to finish its initial four-surface publish (so a retiring generation cannot remove a surface mid-action), bumps a generation counter, rebuilds all four contributions, validates them, returns only the initiating `surface_id` contribution and marks changed siblings unpublished for asynchronous worker publish; callbacks never re-enter `/ui/bridge`. The worker tracks per-instance surface coverage, polls banana-state status (~150 ms), refreshes workspaces/sessions (~750 ms), loads per-session history, republishes fresh contributions if an action lands mid-publish, publishes only when a contribution changes, plus a bounded startup heartbeat (300 ms interval for up to 1200 ms, stopped after the first UI action; identical contributions do not advance bridge seq), and reports `published: true` only after all four surfaces are covered by the current instance token. `/ui/agent-banana status` merges real-time state fields (`state`, `position`, `thought`, `last_error`, `session_id`, `preset`) from `/ui/agent-banana-state` with `published`, `renderer`, `transport`, `plugin`, `active_session_id`, `workspaces`, `sessions`, `home_surface`, `sidebar_surface`, `context_surface`, `agent_surface`, `surfaces` and a `chat` object (`session_id`, `preset`, `status`, `messages`, `pending_confirmation`, `error`, `last_answer`, `last_run_ms`, `initialized`, `history_source: "/agent/context"`). On startup/reload/restart it loads the active session history; trailing uncompleted `tool_calls` restore `status=awaiting_confirmation` with confirm/cancel buttons. Deactivation removes all four surfaces.

## Model provider config

`/agent/model` reads its plugin config as JSON. Empty config keeps the deterministic mock provider. To select a real provider, configure a single provider object or a `{default, providers}` registry with `api_key_env`/`api_key`, model, base URL, headers, timeouts, retry and defaults; provider routes may omit `model` and call `discover` first to list models and capabilities, then set `model` (or pass `ChatRequest.model`) for inference. See [Model providers](model-providers.md). API keys are resolved from environment variables or config at request time and are never logged by the plugin; discovery errors/warnings also redact keys and sensitive header values.

The model plugin also declares an optional `import /common/storage 1 optional` for its outbound egress hash registry. The host must load `/system/nexusdb` and `plugins/common/storage`, and grant `clevis grant agent-model /common/storage` when `egress.enabled` is true. The plugin writes only under storage path `/agent/model` (keys `egress/v1/...`) and stores salted fingerprints, placeholders, kinds, policy/scope metadata and salt; it never persists plaintext secrets or headers. With egress disabled no storage service or grant is required. When enabled, the registry is initialized lazily on the first outbound request (or `ensure_ready`); if storage is unavailable or unauthorized, that request fails explicitly with `egress_failed` (`EGRESS_FAILED` at the plugin RPC boundary) instead of falling back to a temporary mapping.

## Rendering

- Surfaces: `banana.home.sidebar` (`window: home`, `slot: left`, order 10), `banana.home` (`window: home`, `slot: center`, order 10), `banana.home.context` (`window: home`, `slot: right`, order 10) and `banana.agent` (`window: home`, `slot: center`, order 99, root overlay); all use `chrome: plain`. There is no settings-window Banana surface; r-gpui mounts `home`/`main` surfaces on the home canvas and hides them while the gear settings page is open, so the settings page stays completely clean.
- Approved artwork: the home columns use `assets/banana/banana-512.png` (a lossless 512px derivative of approved `assets/banana/banana.png`, 61757 bytes, same artwork/colors, fitting clevis-ui's 96 KiB inline PNG cap) and the window-root overlay uses approved `assets/banana/banana.svg` inline. No magenta placeholder, pet label or click counter is rendered. Rendering relies on the unmerged Clevis UI capability worktree nodes (`image`/`svg`/`overlay`/`scroll`, `chrome: plain`) plus local protocol additions `TextInput.autofocus` and change-action commit before button clicks; after that work merges, switch the Cargo path deps back to the merged public rev.
- Renderer capability dependency: the pinned Clevis `feat-ui-design-system` revision (`217f08dd2b544bd6da0f7db96fe8f9989a3a1406`) adds semantic tokens and design-system renderers (`components.rs`/`semantics.rs`: icons, avatars, section headers, list rows, toolbars, tabs, cards, code blocks, tool-call cards, empty states, spinners, rounded composer) plus the renderer-level `shell.settings.open` action; the earlier overlay/scroll/media/autofocus/change-action commit behavior is kept.
- Shell gating: the home canvas starts with the three columns + banana overlay (no blank screen); opening the gear shows local management panels plus `window: settings` surfaces (`banana.panel`) while hiding home surfaces.
- Renderer: existing `/ui/render/r-gpui`; no new GPUI binary or renderer plugin is added here.
- Banana state: `/ui/agent-banana-state` advances the tween by real elapsed time and serves real-time `status`/`event`/`fly_to`/`cancel` with no imports; runtime events drive `thinking`/`flying`/`acting`/`idle`/`failed` and its state/thought feed the context panel; overlay motion is renderer-side and never republishes surfaces.
- Renderer syncs bridge snapshots and sends actions back through `/ui/bridge action` to `/ui/agent-banana::ui_action`; the coordinator handles `chat.send`, `chat.draft`, `chat.confirm`, `chat.cancel`, `session.select`, `session.banana` and `session.new`.
- `/agent/ui` defaults to the real r-gpui adapter (`elements` -> snapshot, `click`, `type_text` with `{"id":"<full renderer id>","text":"<text>"}`, `screenshot` via temp PNG) and keeps `MemoryUiAdapter` selectable via plugin config `{"adapter":"memory"}`. `type_text` resolves the selector and validates enabled before the RPC, preserves `ELEMENT_NOT_EDITABLE` (`ElementNotEditable`) and returns `{"ok":true}`; `scroll`/`drag` validate the target then return typed `UNSUPPORTED` errors (scroll/drag/bounds absent upstream). Details are in [agent-ui-r-gpui.md](agent-ui-r-gpui.md).
- Real-host checks build nothing themselves: run `cargo build --release --workspace`, then point `CLEVIS_ROOT` at the Clevis checkout with built release host/renderer binaries (use the Clevis checkout whose UI capability branch built those binaries). `scripts/e2e-settings.sh` verifies the three-column home + banana overlay and not `banana.panel`, the gear shows `banana.panel` while hiding home, and closing restores home, writing `artifacts/settings-page/banana-settings.png`. `scripts/e2e-home-chat.sh` verifies the three-column layout, approved SVG/PNG assets (yellow pixels, no magenta/pet/click counter), real X11 click on the banana overlay switching/focusing `banana-singleton`, real keyboard input + Send button, normal vs banana preset/tool-scope isolation and settings round-trip, writing screenshots and JSON evidence under `artifacts/home-chat/`. `scripts/e2e-magpie-chat.sh` configures `/agent/model` only in an isolated host run dir to use a local magpie OpenAI-compatible gateway (no credential value stored/printed), requires a real `list` tool call plus non-mock final answer, and saves evidence under `artifacts/magpie-chat/`. `scripts/e2e-agent-ui.sh` verifies `/agent/ui` snapshot/missing-target `ELEMENT_NOT_FOUND`/overlay `ELEMENT_NOT_EDITABLE`/`banana.input` `type_text` updating the r-gpui value to `"hello via ui"`, normal 6 vs banana 9 tool lists, click `banana.agent.entry` through `/agent/ui` and `/ui/bridge` callback, `CONFIRMATION_REQUIRED`, confirmed type success, `UNSUPPORTED` passthrough, screenshot metadata, gateway/unavailable paths, audit records, full renderer id selector selection and a decoded r-gpui screenshot under `artifacts/agent-ui/`. `scripts/e2e-runtime.sh` runs the real Clevis host with a mock HTTP model provider through multi-turn tool calls, confirmation pause/resume, preset filtering, session isolation, provider retry, timeout, cancellation and history persistence across restart. `scripts/e2e-workspace-chat.sh` runs the real host with a deterministic mock provider and verifies workspace/session persistence and boundaries, chat submit, confirmation confirm/cancel (`CONFIRMATION_CANCELLED`), context history and reload/restart recovery.


## ClevisGateway integration status

Pinned Clevis `bfe8f5d` provides HostApi v9 (read-only interface catalogue plus gateway invoke/audit callbacks) and ships the trusted `/common/clevis-gateway 1` plugin (`discover`/`describe`/`invoke`). The gateway checks the real caller identity/mount, enforces caller grants and manifest imports for each target, rejects `/system/**` system-boundary targets, supports typed/optional/bytes unary calls with timeout/cancellation, and records metadata-only audit events (no argument/result payloads). `/agent/tools` already declares the optional `/common/clevis-gateway 1` import and needs no code change: load `plugins/common/clevis-gateway`, grant `agent-tools /common/clevis-gateway`, and banana-preset `clevis.*` calls use it; without a loaded provider tools maps the error to explicit `GATEWAY_UNAVAILABLE`, and grant refusal stays `PERMISSION_DENIED`. Existing e2e suites that intentionally omit the gateway provider verify the `GATEWAY_UNAVAILABLE` path. Contract details are in [agent-tools.md](agent-tools.md) and Clevis `doc/clevis-gateway.md`.
## Host boundaries

- The control socket uses a startup token, `0600` permissions and peer UID checks.
- Ordinary plugins cannot mount or receive grants under `/system/**` or `/common/**`.
- The host does not link NexusDB; only the storage plugin links it. Context persists per-session records through `/common/storage` at path `/agent/context` with keys `agent.context.v2.session.<hex>`, and the workspace registry persists records at path `/agent/workspace` with keys `workspace/v1/<hex>` and `session/v1/<hex>`, so `/common/storage` enforces caller mount path isolation. Host state (`agent.context.v1` and schema 2 per-session keys) is read only for one-time compatibility migration into `/common/storage` via the state schema 3 staging handoff; tools audit remains host-state persistence. Workspace records store directory path strings only and never access the filesystem.
- Native plugins are trusted code; UI document validation is not a sandbox.
