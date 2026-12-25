# clevis-banana

Banana is the first product in the Clevis Agent series. This repository is a **Clevis plugin repository** with eight native plugins under `plugins/agent/*`: six `/agent/**` services (`context`, `model`, `ui`, `tools`, `runtime`, `workspace`) plus Banana's state service at `/ui/agent-banana-state` and Banana's coordinator/UI contributor at `/ui/agent-banana`; it is not a standalone application or a new renderer.

The root `bundle.clevis` (`bundle clevis-banana 0.1.0`) explicitly lists all eight plugin directories and passes `clevis rpc check .` (each plugin's `generated/rpc/mod.rs` is checked).

Banana UI is a declarative contributor to the existing `/ui/bridge`; `/ui/render/r-gpui` remains the only renderer. Agent orchestration, model, tool and workspace plugins do not depend on GPUI. The dependency graph is acyclic: `/agent/runtime` sends events to `/ui/agent-banana-state` (no imports), while the `/ui/agent-banana` coordinator imports runtime/context/workspace/banana-state to drive the chat entry and keeps its original plugin id and callback path.

## Plugins

| Plugin (id) | Mount | Responsibility |
| --- | --- | --- |
| context (`agent-context`) | `/agent/context` | Persistent per-session history over `/common/storage`, traceable extractive compaction, idempotent append and clear/reset |
| model (`agent-model`) | `/agent/model` | Provider registry, OpenAI-compatible/OpenAI Responses/Anthropic/Gemini adapters, typed completion, chat run/stream, model discovery and optional persistent outbound egress redaction |
| ui (`agent-ui`) | `/agent/ui` | Provider-neutral UI automation adapter and semantic snapshots; maps r-gpui `elements`/`click`/`type_text`/`screenshot` |
| tools (`agent-tools`) | `/agent/tools` | Closed tool registry with preset/session scope, schema validation, allowlist/confirmation, audit and ClevisGateway port |
| runtime (`agent-runtime`) | `/agent/runtime` | Synchronous multi-turn Agent loop over context/model/tools with session/preset scope, confirmation pause/resume/cancel (`cancel_pending`), structured status, cooperative cancellation and Banana state events; `concurrency 2`, `state 1` |
| workspace (`agent-workspace`) | `/agent/workspace` | Persistent project workspace and session registry over `/common/storage`: workspace records, normal sessions, banana preset boundary and the fixed `banana-singleton`; `concurrency 1`, `state 1` |
| banana-state (`agent-banana-state`) | `/ui/agent-banana-state` | Mascot state machine, cubic tween, runtime events and `status`/`event`/`fly_to`/`cancel`; no imports, no bridge or GPUI dependency; `concurrency 1` |
| banana (`agent-banana`) | `/ui/agent-banana` | Chat entry coordinator and declarative panel: workspace singleton binding, chat status/actions, runtime/context/state coordination and bridge publish/deactivation; `concurrency 1` |

Dependency flow:

```text
/agent/tools -> /agent/ui -> /ui/render/r-gpui
/agent/tools . . . . . . . . > /common/clevis-gateway (optional; banana preset only; provider in pinned Clevis main, load and grant to enable)
/agent/runtime -> /agent/context (append/history)
/agent/runtime -> /agent/model (complete/run)
/agent/runtime -> /agent/tools (list/execute)
/agent/runtime -> /ui/agent-banana-state (event)
/agent/context -> /common/storage -> /system/nexusdb/record
/agent/workspace -> /common/storage -> /system/nexusdb/record
/agent/model . . . . . . . . . > /common/storage (optional; egress hash registry)
/ui/agent-banana-state -> (no imports; mascot tween/state/events)
/ui/agent-banana -> /agent/runtime (run/cancel), /agent/context (history), /agent/workspace (workspace_list/session_list/session_create/singleton_register), /ui/agent-banana-state (status/event/fly_to/cancel)
/ui/agent-banana -> /ui/bridge (optional) -> /ui/render/r-gpui
```

## What is included

- `bundle.clevis` and eight Clevis manifests with generated RPC v1 bindings under `plugins/agent/*`.
- Shared serializable contracts in `crates/agent-contracts` and pure-Rust cores including `crates/agent-workspace` (no Clevis or GPUI dependency).
- Real `/agent/runtime` multi-turn Agent loop: `run` validates scope/budget, replays session history, loops `/agent/model run` (`ChatRequest` with native tool calls) → `/agent/tools execute` → context entries, pauses on `CONFIRMATION_REQUIRED` without auto-confirming, resumes pending calls with `resume=true, confirmed=true`, and returns structured `RunResponse` statuses (`completed`, `awaiting_confirmation`, `denied`, `error`, `max_steps`, `timeout`, `cancelled`). `run` also accepts `cancel_pending=true` together with `resume=true`: each pending call gets a `CONFIRMATION_CANCELLED` (`is_error=true`) context entry without executing tools, and the response is `status=cancelled`, error `CANCELLED` (`confirmation cancelled by user`, `retryable=true`), `resumable=true`, `pending_confirmation=null`, emitting `Failed` (no `Thinking`). `cancel_pending=true` without `resume=true` is `BAD_REQUEST`; with no pending calls it is `INVALID_RESUME`. `status` reports `mode: agent_loop`, config budget and last goal; `cancel` cooperatively flags active runs. Preset/session scope is forwarded to tools (only `session_id == "banana-singleton"` may request `preset: banana`), events carry `session_id`/`preset`, and context entries persist optional tool-call/error metadata.
- Persistent `/agent/workspace` registry over `/common/storage` at path `/agent/workspace` with keys `workspace/v1/<hex(id bytes)>` and `session/v1/<hex(id bytes)>`, `format_version: 1` records and strict validation (`STATE_CORRUPT`/`STATE_VERSION`/`STATE_UNAVAILABLE`/`PERMISSION_DENIED`/`STATE_ERROR`/`ENCODE`). `workspace_register` is idempotent for identical records and `CONFLICT` otherwise; normal sessions must belong to an existing workspace with `preset: normal` (`banana` preset returns `PRESET_NOT_ALLOWED`); session ids are globally unique (`CONFLICT`), `banana-singleton` is reserved (`RESERVED_SESSION_ID`), and `singleton_register`/`singleton_get` manage the fixed banana singleton (`id: "banana-singleton"`, `preset: "banana"`, no workspace/name). Workspace records only store the directory path string and never access or validate the filesystem.
- Persistent `/agent/context` history through `/common/storage` under its own mount path `/agent/context`, with per-session records, legacy host-state migration, idempotent append, entry metadata and deterministic extractive compaction. Session data is isolated by `session_id`; normal sessions start with empty history and never see `banana-singleton` history.
- Real `/agent/tools` pipeline: closed tool catalog, JSON schema validation, `normal`/`banana` preset scope filtering, allowlist/confirmation policy, stable error codes, timeout/cancel checks and bounded persistent audit (`/agent/tools audit`).
- Real model provider layer in `crates/agent-model`: OpenAI-compatible Chat Completions, OpenAI Responses, Anthropic Messages and Google Gemini adapters, config/env API keys, blocking run/stream, retry/timeout/cancellation, structured output and tool calls. Empty plugin config still defaults to the deterministic `MockProvider`.
- Bounded model discovery (`/agent/model discover`) with OpenAI/Anthropic/Gemini/Responses model-list probing, pagination, offline capability catalog, unified capability metadata, manual overrides and secret redaction; provider routes can load without a selected model and discover first.
- Optional pre-send egress gateway in `agent-model` shared by all four protocols and retry/stream paths: deterministic rule-based redaction (built-ins, external literal terms, custom regex rules, allowlist, replacement format and explicit case/normalization options), stable HMAC placeholders with policy fingerprint diagnostics, and a persistent hash registry over Clevis `/common/storage` (optional manifest import, path `/agent/model`). Disabled by default; enabled without storage fails explicitly instead of using temporary mappings.
- `/agent/tools` delegates UI operations to `/agent/ui` over its declared import. A banana-only `ClevisGateway` port (`clevis.discover`/`describe`/`invoke`) is declared over the optional `/common/clevis-gateway` import; pinned Clevis provides the trusted `/common/clevis-gateway` provider backed by HostApi v9, so load `plugins/common/clevis-gateway` and grant `agent-tools /common/clevis-gateway` to enable it, otherwise calls fail explicitly with `GATEWAY_UNAVAILABLE`.
- Real `/agent/ui` adapter over `/ui/render/r-gpui` (`elements`/`click`/`type_text`/`screenshot`) with typed errors and selector resolution; `type_text` resolves the selector, checks the element is enabled, and calls r-gpui `type_text` with `{"id":"<full renderer id>","text":"<text>"}` (r-gpui also accepts `element` as a serde alias for `id`, the adapter sends `id`). `ELEMENT_NOT_FOUND`/`ELEMENT_DISABLED`/`ELEMENT_NOT_EDITABLE`/`AMBIGUOUS_ELEMENT`/`BAD_REQUEST`/`PERMISSION_DENIED`/`TIMEOUT`/`UNAVAILABLE`/`UNSUPPORTED` are mapped to typed errors and preserved by `/agent/tools`. `scroll`/`drag` still validate the target then return `UNSUPPORTED` (no scroll/drag/bounds RPC upstream). `MemoryUiAdapter` is retained for tests/fallback via plugin config.
- Banana state machine and cubic flight tween in `crates/banana-core`, hosted by `/ui/agent-banana-state` which advances the tween by real elapsed time and exposes real-time `status`/`event`/`fly_to`/`cancel`.
- Banana home + floating agent surfaces in `/ui/agent-banana` (plugin id `agent-banana`): publishes two `/ui/bridge` surfaces this round (`banana.home.sidebar`, `banana.home`) and no settings surface; the `banana.agent` floating overlay builder and action handlers remain in code but the overlay surface is hidden (`BANANA_OVERLAY_ENABLED = false`) until re-enabled later. The home is a full-bleed, two-column `window: "home"`, `chrome: "bleed"` app shell rebuilt with the Clevis design-system component nodes: `banana.home.sidebar` (`slot: left`, order 10) uses the approved PNG avatar, a `ListItem` floating-chat entry, `SectionHeader` projects count, workspace rows with `FolderOpen` icon and `IconButton` new-chat action, `ListRow` sessions with icons/selection/trailing status, an empty-state placeholder and a gear `ListRow` (`banana.sidebar.settings`, action `shell.settings.open`); `banana.home` (`slot: center`, order 10) serves only the active normal project session with an initials `Avatar`, header badges, `EmptyState`, `Card` message bubbles, `ToolCallCard` pending confirmations, human-readable status/history labels (no bare `UI tools only`/`0 messages` strings), a status line, and a rounded `Composer` (`banana.composer`) containing `banana.input` (`autofocus`, `change_action: chat.draft`, Enter submit), decorative toolbar icons, a `Clevis agent` model pill and a circular `IconButton` `banana.send` (`shape: circle`, `icon: send`, action `chat.send`, payload `{"submit":"button"}`); `banana.agent` (`slot: center`, order 99) contains a draggable window-resident `overlay` `banana.agent.entry` (96x10 insets, 120x102, bottom-left anchor, inline approved `assets/banana/banana.svg` 78x78, action `session.banana`) and, when expanded, a follow-along elevated chat overlay `banana.agent.chat` (380x392, `follow: banana.agent.entry`, `dismiss_action: agent.collapse`) anchored beside the banana's current dragged position with an identity header, status badge, `Card` bubbles, `EmptyState`, `Composer` with `banana.agent.input` (`autofocus`, `escape_action: agent.collapse`), circular `banana.agent.send` `IconButton`, pending approval `ToolCallCard`/Confirm/Cancel and error cards. Clicking the banana toggles the chat, dragging moves it within the window without triggering the click action, and the renderer keeps the banana clear of the 84x84 bottom-left Settings orb. The overview is a super-agent entry, not a pet or click counter. Sidebar/agent use a lossless 512px derivative `assets/banana/banana-512.png` of the approved `banana.png` to stay within clevis-ui's 96 KiB inline PNG limit. Sessions come from `/agent/workspace`; normal sessions run with `preset: normal` and UI-only tools, while `banana-singleton` runs with `preset: banana` and the floating chat always targets `banana-singleton`; history is restored per session from `/agent/context`. `/ui/agent-banana status` merges real-time state with `published`/`renderer`/`transport`/`plugin`, `active_session_id`, `active_chat`, `agent_expanded`, `workspaces`, `sessions`, surface ids and a `chat` object for `banana-singleton`.
- Project Skill: `.minimax/skills/clevis-plugin-rules/SKILL.md`.

## Quick start

Prerequisites: Rust 1.100.1 and an existing Clevis CLI. For the new home UI this worktree pins `clevis-plugin-sdk`/`clevis-rpc`/`clevis-ui` to the Clevis `feat-ui-design-system` revision `217f08dd2b544bd6da0f7db96fe8f9989a3a1406` (semantic tokens and design-system nodes: `Icon`/`IconButton`/`Avatar`/`SectionHeader`/`ListRow`/`Toolbar`/`Tabs`/`Card`/`CodeBlock`/`ToolCallCard`/`EmptyState`/`Spinner`/`Composer`, dark default palette and `shell.settings.open` shell action).

```bash
cargo fmt --check
cargo check --workspace
cargo test --workspace
cargo build --release --workspace
```

Real-host egress/storage verification (loads `/system/nexusdb`, `/common/storage` and `agent-model`; requires Clevis release binaries at `CLEVIS_REPO`):

```bash
./scripts/verify-model-egress.sh
```

Regenerate and validate all plugin contracts and the repository bundle:

```bash
for p in context model ui tools workspace banana-state banana runtime; do
  clevis rpc generate "plugins/agent/$p"
  clevis rpc check "plugins/agent/$p"
done
clevis rpc check .
```

Build all native plugins:

```bash
cargo build --workspace
```

Real-host context verification (loads `/system/nexusdb`, `/common/storage` and `agent-context`; requires Clevis release binaries at `CLEVIS_REPO`):

```bash
./scripts/verify-context.sh
```

Runtime end-to-end verification (real Clevis host + mock HTTP model provider; covers multi-turn tool calls, confirmation pause/resume, preset filtering, session isolation, provider retry, timeout, cancellation and history persistence across restart; no real external LLM API):

```bash
./scripts/e2e-runtime.sh
```

Workspace/chat end-to-end verification (real Clevis host + mock deterministic provider + r-gpui; covers `/agent/workspace` persistence and boundaries, chat submit, confirmation confirm/cancel, context restore and reload/restart recovery):

```bash
./scripts/e2e-workspace-chat.sh
```

Home UI end-to-end verification (real Clevis host + r-gpui; covers full-bleed two-column sidebar/chat surfaces, approved watercolor SVG/PNG assets with no magenta placeholder/pet labels/click counter, real X11 drag of the banana with clamp/keep-out around Settings, click at the new position expanding the follow-along floating chat with autofocus + real keyboard Enter/Send, outside-click/Esc collapse preserving the conversation, normal session vs banana-singleton isolation, clean settings page with every Banana/home contribution hidden, General theme mode + accent immediate application and host-restart persistence, and settings round-trip restoring position/expansion):

```bash
./scripts/e2e-home-chat.sh
```

Local magpie real-model end-to-end verification (isolated Clevis host + `/agent/model` pointing at a local OpenAI-compatible magpie gateway; real tool call + final answer; requires a reachable `MAGPIE_URL`, default `http://127.0.0.1:3425/v1`; no credentials are read, printed or stored):

```bash
./scripts/e2e-magpie-chat.sh
```

`scripts/verify.sh` runs `cargo fmt --check`, `clevis rpc check` for all eight plugins and `clevis rpc check .`, `cargo check/test --workspace`, `verify-context.sh` and `e2e-runtime.sh` when Clevis host artifacts are available.

## Running in Clevis

Install each `plugin.clevis` plus matching `.so` under `<plugin_dir>/agent/<name>/` (or load the root `bundle.clevis`). The host must also load `/system/nexusdb` and all `plugins/common/**` providers: `/common/storage` (required by `agent-context`, `agent-workspace` and `/common/registry`), `/common/registry`, and the trusted `/common/clevis-gateway` (required for banana-preset `clevis.discover/describe/invoke`). For local preview or restart stacks, stage the complete set with:
```bash
CLEVIS_ROOT=<clevis checkout> ./scripts/stage-preview-plugins.sh <plugin_dir>
```
This copies every manifest and links matching release `.so` files, including `common/registry` and `common/clevis-gateway`. `/agent/context` uses manifest state schema 3; legacy host-state schemas 1 and 2 are staged through `migrate_state` and moved into `/common/storage`. `/agent/workspace` uses state schema 1 with `concurrency 1`. Grant the declared imports, for example:

```bash
clevis grant agent-context /common/storage --socket <authenticated-control.sock>
clevis grant agent-workspace /common/storage --socket <authenticated-control.sock>
clevis grant agent-model /common/storage --socket <authenticated-control.sock> # required only when egress is enabled
clevis grant registry /common/storage --socket <authenticated-control.sock>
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

Reload the plugins after granting, then run:

```bash
clevis call /agent/runtime run --socket <authenticated-control.sock> \
  --payload '{"session_id":"demo","goal":"click banana.button","confirmed":false}'
clevis call /agent/runtime status --socket <authenticated-control.sock>
clevis call /agent/runtime cancel --socket <authenticated-control.sock> \
  --payload '{"session_id":"demo"}'
```

`RunResponse` reports `status` (`completed|awaiting_confirmation|denied|error|max_steps|timeout|cancelled`), `preset`, `answer`, `steps`, `pending_confirmation`, `error { code, message, tool, retryable }` and `resumable` alongside `session_id`/`goal`/`rationale`/`actions`/`events`. `awaiting_confirmation` leaves the tool call pending without writing a result or auto-confirming; resume on the same session with `--payload '{"session_id":"demo","resume":true,"confirmed":true}'` (goal may be empty). Sending `{"resume":true,"confirmed":false}` pauses again; `{"resume":true,"confirmed":false,"cancel_pending":true}` cancels pending calls without executing them (`CONFIRMATION_CANCELLED` tool entries, `status=cancelled`, `error.code=CANCELLED`, `resumable=true`). Only `session_id == "banana-singleton"` may request `preset: banana`; other sessions are denied with `TOOL_NOT_ALLOWED`. Default budget is 8 model steps and 120000 ms, overridable by plugin config or per-request fields.

Workspace/session registry example:

```bash
clevis call /agent/workspace workspace_register --socket <authenticated-control.sock> \
  --payload '{"id":"ws-demo","name":"Demo","dir_path":"/tmp/demo"}'
clevis call /agent/workspace session_create --socket <authenticated-control.sock> \
  --payload '{"workspace_id":"ws-demo","session_id":"ws-demo-s1"}'
clevis call /agent/workspace singleton_register --socket <authenticated-control.sock> --payload '{}'
```

The Banana surfaces render in the existing GPUI renderer without creating a window or renderer. On the default home canvas (gear closed), r-gpui mounts two `chrome: bleed` columns built from the design-system nodes: `banana.home.sidebar` in the left slot (approved PNG avatar, floating-chat entry, `SectionHeader`/`ListRow` projects/sessions, gear settings row), `banana.home` in the center slot (active normal session conversation with `Card` bubbles, `ToolCallCard`, `EmptyState`, status line, rounded `Composer` with model pill and circular `IconButton` Send); `banana.agent` adds a draggable window-root overlay with the approved `assets/banana/banana.svg` watercolor banana and a rounded `Composer` in its expanded chat. Real pointer dragging uses a 4 px threshold, clamps to the window, keeps clear of the bottom-left Settings orb, suppresses the click for the drag gesture, and stores the position in the current window session; clicking expands an elevated floating chat panel anchored beside the banana's current position (following it while dragged), with autofocus, Enter/Send, Esc/outside-click dismiss, and retained conversation in `banana-singleton`. Opening the gear orb hides ALL Banana/home overlays and surfaces (settings owns the full area), while closing restores the home columns, banana position and expanded state. Submitting a message routes to `/agent/runtime run` with the active session id and per-session preset (`banana` only for `banana-singleton`, `normal` otherwise); `Confirm` queues `resume=true, confirmed=true`; `Cancel` queues `resume=true, confirmed=false, cancel_pending=true`. The Clevis UI capability worktree adds the overlay drag/follow/dismiss protocol extensions, General appearance settings (Dark/Light/System + Blue/Violet/Emerald/Amber/Rose accent persisted through `ui-renderer` config), Panel style options and fixes SDK/host plugin invoke buffer retries that could re-run side-effecting actions when a response exceeded the initial buffer; after it merges, point the three Clevis dependencies back to the merged public rev.

## Settings-page acceptance

`scripts/e2e-settings.sh` launches a real Clevis host with `/ui/bridge` and `/ui/render/r-gpui` from `CLEVIS_ROOT`, grants and reloads the plugins, registers a normal project session, verifies the home canvas (two full-bleed columns + banana entry + center composer), clicks the gear orb, verifies the settings page is completely clean (Core + General categories, zero Banana/home surfaces or elements, no banana pixels in the screenshot), opens the General category and verifies theme (dark/light/system), all five accent options and the live preview panel, then closes the gear and verifies home elements/overlay are restored. Build release artifacts first:

```bash
cargo build --release --workspace
CLEVIS_ROOT=/path/to/clevis ./scripts/e2e-settings.sh
```

It needs an X11 `DISPLAY`; artifacts land in `artifacts/settings-page/`.

## Home surface acceptance

`scripts/e2e-home-chat.sh` launches the real Clevis host with `/ui/bridge`, `/ui/render/r-gpui`, `/system/nexusdb`, `/common/storage` and all eight plugins (deterministic mock model provider) and verifies:

- Full-bleed home: `banana.home.sidebar` (`left`) and `banana.home` (`center`) are `window: home` with `chrome: bleed` and growing `pane` roots (no card border/background, no outer canvas padding and no column gap; only a 1px divider separates the columns); the center surface belongs to the active normal project session and has a growing `scroll` message list, a rounded `Composer` wrapping `banana.input` (`text_input`, `autofocus`, action `chat.send`, `change_action: chat.draft`) with model pill and circular `banana.send` `IconButton`; the center surface keeps the scoped `UI actions` badge and its `scroll` message list absorbs the remaining height so the `Composer` is pinned to the bottom of the window; the dark canvas and blue accent pixels are asserted; no visible text contains pet/mascot labels, click counters or bare `UI tools only`/`0 messages` strings.
- Approved assets: sidebar/context embed `assets/banana/banana-512.png` (lossless 512px derivative of `banana.png`) and `banana.agent` embeds `assets/banana/banana.svg`; screenshots contain the watercolor banana cluster and no magenta placeholder pixels.
- Draggable banana + floating chat: real X11 pointer drag moves the banana by the requested delta without toggling the chat, clamps inside the window and keeps clear of the bottom-left Settings orb; clicking at the dragged position expands the elevated follow-along chat beside the banana, autofocuses `banana.agent.input`, receives real `xdotool` keyboard input, and sends to `banana-singleton` with Enter and Send; dragging while expanded keeps it open and the panel follows; outside click and Esc collapse while the transcript stays in `banana-singleton`.
- Session isolation: the normal session submits via real keyboard input + the Send button with `preset: normal`, UI-only tools, `normal` audit entries and separate `/agent/context` history; the banana direct chat runs with `preset: banana`, history entries marked `banana`, and `/agent/tools list` exposes `clevis.discover/describe/invoke` only in banana scope.
- Settings round-trip + General: opening settings hides every Banana/home overlay and surface; General (dark/light/system + accent palette) applies immediately to the shell and banana surfaces, persists through `ui-renderer` config across host restart, and the settings page stays clean both after navigation and when opened directly after startup; closing restores the banana position, expanded conversation and themed home.

Build release artifacts first, then run with X11 `DISPLAY`; artifacts (screenshots `01-home-initial.png` ... `20-restart-home-light.png`, drag/follow/keepout/expand JSON, statuses, histories, elements, config snapshots and `screenshots.json`) land in `artifacts/home-chat/`.

## Local magpie real-model debugging

A local magpie gateway (default `http://127.0.0.1:3425/v1`) can act as the `/agent/model` OpenAI Chat Completions provider for isolated debugging without changing global config. Probe the gateway without credentials:

```bash
curl -s http://127.0.0.1:3425/v1/models | python3 -m json.tool | head -40
```

`scripts/e2e-magpie-chat.sh` probes `/models`, selects `MAGPIE_MODEL` (default `opencode-go/deepseek-v4.1-flash-free`, verifying `tool_call=true`), starts an isolated host under `.clevis-magpie-e2e`, and stores a temporary `agent-model` config only in that run data dir via `clevis config set agent-model --json ...`:

```json
{"kind":"openai_chat_completions","base_url":"http://127.0.0.1:3425/v1","model":"opencode-go/deepseek-v4.1-flash-free","api_key_env":"CLEVIS_LOCAL_MAGPIE_KEY","timeout_ms":120000,"connect_timeout_ms":5000,"retry":{"max_retries":0}}
```

Local magpie accepts requests without authentication, but the OpenAI adapter requires an auth header; the script injects only a non-sensitive placeholder into that isolated host process `CLEVIS_LOCAL_MAGPIE_KEY` environment. It never prints, saves or reads real credentials, and nothing outside `RUN_DIR`/`OUT_DIR` is changed. It submits the home chat prompt (`list` tool required once), waits up to 150 s for a real tool loop, asserts a `list` tool call/result, a non-mock final assistant answer, `/agent/tools audit` ok event, home surface messages and a non-black screenshot, then saves `magpie-models.json`, `providers.json`, `model-config.json` (env variable name only), `history-final.json`, `audit-final.json`, `status-final.json`, `surface-home-final.json`, `elements-final.json`, `model-tool-evidence.json` and `magpie-home-chat.png` under `artifacts/magpie-chat/`. Override `MAGPIE_URL`, `MAGPIE_MODEL`, `OUT_DIR` or `RUN_DIR`; if the gateway is unreachable the script writes `magpie-unavailable.json` and fails with the actual probe error. For manual debugging, set the same JSON on a disposable host (`clevis config set agent-model --file <isolated.json> --socket <temp.sock>`), check `/agent/model providers` (returns route summaries without key values), then chat from the home surface. Do not modify the global magpie/Clevis configuration or commit any local credentials.
## Workspace and chat acceptance

`scripts/e2e-workspace-chat.sh` launches a real Clevis host with `/ui/bridge`, `/ui/render/r-gpui`, `/system/nexusdb`, `/common/storage` and all eight plugins, using a deterministic mock model provider. It verifies:

- `/agent/workspace`: `workspace_register`/`workspace_list`/`workspace_get`, multiple normal sessions under a workspace, `PRESET_NOT_ALLOWED` for `preset: banana`, `RESERVED_SESSION_ID` for `banana-singleton` on `session_create`, `CONFLICT` on duplicates, `NOT_FOUND` for unknown workspace/session, `singleton_register`/`singleton_get` fixed to `banana-singleton` with `preset: banana`, and empty history for normal sessions (no banana history leak).
- Chat submit: a `/ui/bridge action` equivalent to pressing Enter in `banana.input` sends `"hello from chat"`; `/agent/runtime` calls `list`, the mock provider completes, the surface shows the message and `completed` status, and `/agent/context` stores user/assistant/tool/assistant entries; the input value is cleared after submit.
- Confirmation: `"type hello"` pauses with `CONFIRMATION_REQUIRED`/`awaiting_confirmation` and one pending call; the surface renders `banana.chat.confirm`/`banana.chat.cancel`; `Confirm` resumes through `/agent/runtime -> /agent/tools type -> /agent/ui -> r-gpui type_text`, updates `banana.input`'s value to `"hello from Banana"`, records an ok tool entry and completes with `mock: completed`.
- Cancel: `"type again"` pauses, then `Cancel` calls runtime with `resume=true, confirmed=false, cancel_pending=true`; runtime returns `status=cancelled`/`CANCELLED` and records a `CONFIRMATION_CANCELLED` tool entry; the surface hides confirm/cancel; a later `"hello after cancel"` completes normally.
- Persistence: after workspace plugin reload and full host restart, workspaces, sessions, singleton, context history and panel message history are restored from `/common/storage` and `/agent/context`.

Build release artifacts first, then run with X11 `DISPLAY`; artifacts (screenshots `01-home-initial.png` ... `20-restart-home-light.png`, drag/follow/keepout/expand JSON, statuses, histories, elements, config snapshots and `screenshots.json`) land in `artifacts/home-chat/`.

## Safety model

The model returns typed data or closed tool calls, not code. The closed tool catalog is `list/click/type/scroll/drag/screenshot` for `normal` sessions; only the `banana` preset additionally sees `clevis.discover`, `clevis.describe` and `clevis.invoke`, and runtime accepts `preset: banana` only for `session_id == "banana-singleton"` (registered persistently by `/agent/workspace` as the fixed desktop singleton; the Super Banana entry and chat columns live inside the current Clevis single window and no OS-level floating window is implemented; the approved watercolor banana SVG/PNG assets render inline). Runtime forwards `session_id`/`preset` to every tool list/execute call; a normal session asking for `clevis.*` gets `TOOL_NOT_ALLOWED` and runtime status `denied`. UI targets must validate against the latest snapshot and match the `banana.`/`demo.` allowlist. Typing and risky click IDs require `confirmed=true`; on `CONFIRMATION_REQUIRED` runtime pauses with `awaiting_confirmation` instead of auto-confirming and resumes only when the caller explicitly sends `resume=true, confirmed=true`; `resume=true, confirmed=false, cancel_pending=true` cancels pending calls via `CONFIRMATION_CANCELLED` without executing tools; denials are never bypassed by confirmation. The Banana chat entry only accepts trimmed non-empty messages up to 8192 bytes (`BAD_REQUEST` otherwise), requires pending confirmations for confirm/cancel, and queues runtime work asynchronously instead of blocking the UI callback. `clevis.invoke` always requires `confirmed=true` plus Clevis grant approval enforced by the controlled gateway and is audited. Read-only discover/describe execute within the same pipeline; with `/common/clevis-gateway` loaded and granted they run through its real-caller grant/import/system-boundary checks and audit, and without a provider or grant they fail explicitly with `GATEWAY_UNAVAILABLE`/`PERMISSION_DENIED`. Workspace registration stores directory path strings only and never reads or writes those directories. Cancellation and timeouts are cooperative between blocking calls. There is no shell tool or arbitrary script evaluation. Native Clevis plugins remain trusted in-process code; this policy is an application boundary, not a sandbox.

## Documentation

- [Architecture](docs/architecture.md)
- [Model providers](docs/model-providers.md)
- [Architecture options and research](docs/architecture-options.md)
- [Agent loop](docs/agent-loop.md)
- [Agent tools](docs/agent-tools.md)
- [Context persistence and compaction](docs/context-persistence.md)
- [UI automation safety](docs/ui-automation-safety.md)
- [Animation and state machine](docs/animation-state-machine.md)
- [Clevis integration](docs/clevis-integration.md)
- [r-gpui UI adapter](docs/agent-ui-r-gpui.md)

## Agent UI acceptance

`scripts/e2e-agent-ui.sh` launches a real Clevis host with `/ui/render/r-gpui` and checks the real `/agent/ui` adapter plus `/agent/tools`: `snapshot` lists `banana.agent.entry`, the center `banana.input` and `banana.send` with `bounds: null` (after registering a normal project session), missing targets return `ELEMENT_NOT_FOUND`, overlay `type_text` returns `ELEMENT_NOT_EDITABLE`, typing into `banana.input` updates r-gpui elements, tool scopes stay UI-only vs banana extras, `/agent/tools execute` clicks `banana.agent.entry` and expands the floating chat while the normal session remains active, confirmations/unsupported/audit behave as before, and the full renderer id selector toggles the floating chat.

## Status

`/agent/model` ships a real provider layer alongside the deterministic `MockProvider` (empty plugin config still defaults to the mock). Real providers are configured with JSON (`api_key_env` or `api_key`, never hardcoded) and support OpenAI-compatible Chat Completions, OpenAI Responses, Anthropic Messages and Google Gemini over blocking HTTP with SSE streaming, retry/timeout/cancellation, usage/error mapping, structured output and tool calls; `/agent/model discover` performs bounded model-list probing (no inference calls), merges list fields with an offline capability catalog, supports manual capability overrides, marks unknown capabilities explicitly, and redacts API keys and sensitive headers from errors and responses. The optional egress gateway redacts outbound JSON request bodies before HTTP send, derives deterministic placeholders scoped by policy fingerprint and session, and persists only salted digests/placeholder metadata through `/common/storage` at path `/agent/model`; it does not rehydrate placeholders or rewrite local history. No API key is stored in the repository.

`/agent/runtime` now runs a real synchronous multi-turn Agent loop (`run`/`status`/`cancel`) over `/agent/context`, `/agent/model run` (native `ChatRequest`/`tool_calls`; typed `complete` Plan contract retained for compatibility), `/agent/tools` and `/ui/agent-banana-state` (events; the `/ui/agent-banana` coordinator forwards its own event RPC). It propagates `session_id`/`preset` scope, enforces the `banana-singleton` preset rule, pauses on confirmation without auto-confirming, resumes pending calls or cancels them with `cancel_pending=true`, returns structured statuses/errors (`completed`, `awaiting_confirmation`, `denied`, `error`, `max_steps`, `timeout`, `cancelled`) with `resumable`, persists tool-call/error/preset metadata in context entries, scopes events with `session_id`/`preset`, and shares a process-local active-run/cancel registry (`concurrency 2`; same-session concurrent runs return `CONFLICT`). `scripts/e2e-runtime.sh` exercises it on a real Clevis host with a mock HTTP model provider.

`/agent/workspace` persists workspaces, sessions and the fixed `banana-singleton` over `/common/storage`; `agent-banana` publishes the full-bleed two-column home UI, the draggable Super Banana overlay and its follow-along chat panel, restores per-session history from `/agent/context` (including pending confirmations), and routes normal vs banana sessions with per-session presets. `scripts/e2e-home-chat.sh` covers the full home/floating/settings/General acceptance; `scripts/e2e-magpie-chat.sh` verifies a real tool call and final answer through a local magpie gateway on an isolated host config (no credentials stored/printed).

Prefix consistency: the new workspace/coordinator code does not inject dynamic data into the model system prompt and never rewrites existing history; chat submission only goes through the existing runtime `RunRequest` and appends new user/assistant/tool entries at the context tail, while the tool catalog remains an immutable registry with stable per-preset filtering (`normal` 6, `banana` 9). The existing runtime still includes the current UI elements snapshot and tool names in the system prompt each turn (existing layout; this round did not add a prefix epoch or stable serialization refactor), so the runtime does not yet strictly guarantee a frozen prefix; a follow-up should freeze system+tools per session/epoch, append dynamic context only at the tail, and add `prefix_hash` tests. This round's chat/workspace work introduces no new prefix-breaking design.

The UI side has a real r-gpui `/agent/ui` adapter for `elements`/`click`/`type_text`/`screenshot` with memory adapter for tests/fallback, a real `/agent/tools` registry/policy/audit pipeline with `normal`/`banana` preset scoping, and durable per-session `/agent/context` history through `/common/storage` with deterministic extractive compaction. `type_text` resolves selectors through a fresh `elements` snapshot, validates the target is enabled, calls r-gpui `type_text` and returns `{"ok":true}` (its typed count is not forwarded), mapping `ELEMENT_NOT_EDITABLE` alongside the other errors; upstream still has no scroll/drag/bounds RPCs, so those remain explicit `UNSUPPORTED`. The banana-only `clevis.discover`/`describe`/`invoke` tools are declared over optional `/common/clevis-gateway`; pinned Clevis provides the trusted gateway plugin, so load it and grant `agent-tools /common/clevis-gateway` to enable them, otherwise calls fail explicitly with `GATEWAY_UNAVAILABLE`/`PERMISSION_DENIED`.

Remaining limits: the local Clevis UI capability worktree (not merged) supplies the new UI protocol/overlay/General appearance capabilities and plugin response buffer fixes; until it merges, `Cargo.toml` points at that worktree path and must be switched back to the merged Clevis rev. `/agent/ui` `scroll`/`drag` tools still return `UNSUPPORTED`; there is no OS-level floating window outside the current Clevis single window; the banana is a window-resident super-agent entry, not a desktop pet or click counter; dragging state lives for the current window session (General appearance alone persists across host restarts); chat history displays the latest 30 messages and truncates each UI message to 2000 bytes; runtime is synchronous/non-streaming with cooperative cancellation; same-session concurrent runs return `CONFLICT`; `clevis.*` gateway tools require loading `plugins/common/clevis-gateway`; mock-host e2e uses deterministic providers while `e2e-magpie-chat.sh` requires a reachable local magpie gateway and never calls a cloud LLM API; workspace registration stores path strings; `/agent/tools` audit remains host-state persistence; multimodal inputs, per-call approval binding and strict prompt-prefix freezing remain follow-up work.
