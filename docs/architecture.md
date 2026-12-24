# Repository and plugin architecture

## Dependency graph

The repository has eight native plugins under `plugins/agent/*`, listed explicitly in the root `bundle.clevis` (`bundle clevis-banana 0.1.0`; `clevis rpc check .` checks the bundle):

```text
/agent/tools -> /agent/ui -> /ui/render/r-gpui
/agent/tools . . . . . . . . > /common/clevis-gateway (optional; banana preset; provider in pinned Clevis main, load and grant to enable)
/agent/runtime -> /agent/context (append/history)
/agent/runtime -> /agent/model (complete/run)
/agent/runtime -> /agent/tools (list/execute)
/agent/runtime -> /ui/agent-banana-state (event)
/agent/context -> /common/storage -> /system/nexusdb/record
/agent/workspace -> /common/storage -> /system/nexusdb/record
/agent/model . . . . . . . . . > /common/storage (optional; egress hash registry)
/ui/agent-banana-state -> (no imports)
/ui/agent-banana -> /agent/runtime (run/cancel), /agent/context (history), /agent/workspace (singleton_register), /ui/agent-banana-state (status/event/fly_to/cancel), /ui/bridge (optional)
/ui/agent-banana -> /ui/bridge -> /ui/render/r-gpui
```

Arrows are Clevis manifest imports/RPC calls, not direct links to another plugin implementation. The graph is acyclic: `/agent/runtime` does not import `/ui/agent-banana`; it emits events to `/ui/agent-banana-state`, which has no imports. This avoids a runtime↔banana cycle and synchronous callback deadlock, while the coordinator keeps plugin id `agent-banana` and the `/ui/agent-banana::ui_action` callback path unchanged; it publishes the three-column home (`banana.home.sidebar` left, `banana.home` center, `banana.home.context` right, `chrome: plain`), the window-root `banana.agent` overlay (approved watercolor banana, action `session.banana`, not a pet/counter) and `banana.panel` (settings) with remote ids `remote:agent-banana/banana.home.sidebar:*`, `remote:agent-banana/banana.home:*`, `remote:agent-banana/banana.home.context:*`, `remote:agent-banana/banana.agent:*` and `remote:agent-banana/banana.panel:*`.

## Plugin responsibilities

| Plugin | Owns | Does not own |
| --- | --- | --- |
| context (`/agent/context`) | Persistent per-session history with entry metadata, traceable extractive compaction, idempotent append, clear/reset | Model SDKs, UI, Agent orchestration |
| model (`/agent/model`) | Provider registry, OpenAI-compatible/OpenAI Responses/Anthropic/Gemini adapters, complete/stream/run, model discovery/capability metadata, optional pre-send egress gateway with `/common/storage` hash registry, retry/timeout/cancellation | Tools, rendering |
| ui (`/agent/ui`) | Semantic snapshots and real r-gpui adapter (`elements`/`click`/`type_text`/`screenshot`; `scroll`/`drag` explicit `UNSUPPORTED`) | Tool permissions, agent loop, GPUI linkage |
| tools (`/agent/tools`) | Closed catalog, preset/session scope, schema validation, allowlist/confirmation, timeout/cancel, audit, ClevisGateway port | Provider calls, rendering, calling undeclared interfaces |
| runtime (`/agent/runtime`) | Synchronous multi-turn Agent loop over context/model/tools, session/preset scope, confirmation pause/resume/cancel (`cancel_pending`), structured status, cooperative cancellation and event dispatch to `/ui/agent-banana-state` | Domain implementations, session storage, provider SDKs, tool policy |
| workspace (`/agent/workspace`) | Persistent workspace/session registry over `/common/storage`, normal vs banana session boundaries, fixed `banana-singleton` (`singleton_register`/`singleton_get`) | Context history, filesystem access/validation, model calls, UI |
| banana-state (`/ui/agent-banana-state`) | Mascot state machine, cubic tween, runtime events, `status`/`event`/`fly_to`/`cancel`, no imports | Bridge publishing, chat entry, runtime orchestration, GPUI |
| banana (`/ui/agent-banana`) | Design-system three-column home (`banana.home.sidebar`/`banana.home`/`banana.home.context` with composer, cards and context tabs), window-root `banana.agent` banana overlay, workspace/session listing + normal-session creation, per-session preset routing, runtime/context/state coordination, UI action routing, bridge publish/remove | GPUI, image decoding/rendering, model providers, tool policy |

## Crate layering

- `agent-contracts`: shared serializable types only (including `RunRequest`/`RunResponse`/`RunStatus`/`RuntimeStatus`, context entry metadata and scoped `AgentEvent`).
- `agent-context`, `agent-model`, `agent-ui`, `agent-tools`, `agent-workspace`, `banana-core`, `agent-runtime`: pure Rust cores. `agent-runtime` owns the loop state machine over `ContextPort`/`ModelPort`/`ToolsPort`/`BananaPort` traits; `agent-workspace` owns workspace/session validation and the persistent registry over a `WorkspaceStorage` trait without importing Clevis or GPUI; `agent-model` owns provider configuration, blocking HTTP/SSE transport, wire adapters, deterministic egress policy/placeholder derivation and the `EgressStore` abstraction without importing Clevis or GPUI; only the `/agent/model` plugin adapter maps `EgressStore` to `/common/storage`.
- `plugins/agent/*`: cdylib adapters that translate RPC bytes to core types. `agent-runtime` maps its ports to `/agent/context`, `/agent/model`, `/agent/tools` and `/ui/agent-banana-state`; `agent-workspace` maps `WorkspaceStorage` to `/common/storage`; `agent-banana` coordinates `/agent/runtime`, `/agent/context`, `/agent/workspace`, `/ui/agent-banana-state` and optional `/ui/bridge`; `agent-banana-state` hosts the mascot state machine/tween worker with no imports; `agent-ui`'s wrapper implements `UiRendererTransport` over its declared `/ui/render/r-gpui` import; `agent-tools`' wrapper implements `UiAutomationAdapter` over `/agent/ui`, `ClevisGateway` over optional `/common/clevis-gateway`, and host-state audit persistence; `agent-model`'s wrapper maps `EgressStore` to the optional `/common/storage` import.
- No workspace crate links GPUI. Rendering stays in Clevis `/ui/render/r-gpui`.

## UI automation adapter

- `crates/agent-ui` defines `UiAutomationAdapter`, typed `AdapterError`, `RpcUiAdapter<T: UiRendererTransport>` and `MemoryUiAdapter`.
- `/agent/ui` defaults to the real r-gpui adapter; plugin config `{"adapter":"memory"}` keeps the memory double for tests/fallback.
- r-gpui maps `snapshot` -> `elements`, `click` -> `click`, `type_text` -> resolve selector, validate enabled, then `type_text` with `{"id":"<full renderer id>","text":"<text>"}` (returns `{"ok":true}`, preserving `ELEMENT_NOT_FOUND`/`ELEMENT_DISABLED`/`ELEMENT_NOT_EDITABLE`/`AMBIGUOUS_ELEMENT`/etc.), `screenshot` -> `screenshot`; `scroll`/`drag` validate the target then return `Unsupported` (scroll/drag and element bounds are still absent upstream). See [agent-ui-r-gpui.md](agent-ui-r-gpui.md).
- Element ids in the contract use semantic `node_id`; selectors accept full renderer id (`#id`/`id:`), `node:`, `label:` and bare node ids.

## Data flow

1. A `RunRequest` enters `/agent/runtime` and is validated (session id, goal/resume, budget, `banana-singleton` preset rule, `cancel_pending` requires `resume`).
2. Runtime reads session history (including any synthetic compaction summary entry) from `/agent/context`; on a new non-resume goal it first records `CONFIRMATION_CANCELLED` for abandoned pending calls and appends the user goal with `preset` metadata; it emits `Thinking` to `/ui/agent-banana-state`.
3. On `resume=true` with pending tool calls, runtime executes those calls first using the request's `confirmed` flag; with `confirmed=false` it pauses again, and with `cancel_pending=true` it appends `CONFIRMATION_CANCELLED` entries without executing tools and returns `cancelled`/`CANCELLED` (`Failed` event, no `Thinking`); otherwise it enters the model loop.
4. Each turn lists scoped tools and UI elements from `/agent/tools`, reads history from `/agent/context`, and calls `/agent/model run` with a `ChatRequest` (native messages, `tool_calls`, tool definitions, `session_id`/`preset` metadata and a system prompt with session/preset/tool/element snapshot).
5. If the model returns `tool_calls` (or JSON `Plan` text as fallback), runtime appends the assistant tool-call entry and executes calls in order through `/agent/tools execute` with `session_id`, `preset`, `confirmed` and the remaining timeout. Tools validates scope/schema/allowlist/confirmation, audits, then delegates UI operations to `/agent/ui` (which calls `/ui/render/r-gpui`) or banana-preset `clevis.*` tools to the controlled `ClevisGateway`.
6. Success results are appended as `Tool` context entries (`is_error=false`); failures are appended as structured error JSON (`is_error=true`) and stop the run with `denied`/`cancelled`/`timeout`/`error`. `CONFIRMATION_REQUIRED` pauses immediately (`awaiting_confirmation`) without auto-confirming or writing a tool result, keeping the assistant `tool_calls` entry for resume.
7. Tool results feed the next model turn; a final non-empty assistant text is appended and returned as `completed` with `answer`, after emitting `Idle`.
8. `/ui/agent-banana-state` advances the tween by real time and serves real-time status; the `/ui/agent-banana` coordinator binds the fixed `banana-singleton` through `/agent/workspace`, lists project workspaces/normal sessions, derives per-session chat history from `/agent/context`, queues chat submissions/confirm/cancel as runtime calls on an async executor with `preset` from the session id, and publishes each surface only when its contribution changes plus a bounded startup heartbeat (300 ms interval for up to 1200 ms, stopped after the first UI action; identical contributions do not advance the bridge sequence). Bridge action callbacks to `/ui/agent-banana::ui_action` handle `chat.send`, `chat.draft`, `chat.confirm`, `chat.cancel`, `session.select`, `session.banana` and `session.new`; they return only the updated contribution for the initiating surface and let the worker publish changed siblings. Unknown node/action returns `BAD_REQUEST`. Events carry optional `session_id`/`preset` scope. Approved `assets/banana/banana.svg` and the lossless 512px derivative `banana-512.png` of `banana.png` render inline through the unmerged Clevis UI capability nodes (`image`/`svg`/`overlay`/`scroll`, `chrome: plain`, `text_input.autofocus`, change-action commit before button clicks).

Steps are bounded by `max_steps` (default 8 model requests) and a run deadline (`timeout_ms`, default 120000, checked before/after blocking calls and between tool calls). `cancel` sets a cooperative flag inspected at the same points and cannot preempt an in-flight synchronous model or tool call. Same-session concurrent runs return structured `CONFLICT`; the runtime manifest is `concurrency 2` with a process-local shared active-run/cancel registry.

Prefix consistency: the workspace/coordinator code injects no dynamic data into the model system prompt and never modifies existing history; a chat submission only goes through the same runtime `RunRequest` and appends new user/assistant/tool entries at the context tail, while the tool catalog remains an immutable registry with stable per-preset filtering (`normal` 6 / `banana` 9). The existing runtime system prompt still includes the current UI elements snapshot and tool names each turn (existing layout; no prefix epoch/stable serialization refactor yet), so it does not strictly guarantee a frozen prefix; freezing system+tools per session/epoch, appending dynamic context only at the tail and adding `prefix_hash` tests is follow-up work. This round introduces no new prefix-breaking design.

## Lifecycle and failure isolation

- Context persists per-session records through `/common/storage` at path `/agent/context` (state schema 3), moves legacy host-state snapshots into `/common/storage` once during migration, and compacts deterministically with extractive summaries. Entries carry optional `preset`, `name`, `tool_call_id`, `tool_calls` and `is_error` metadata; legacy records without these fields remain readable. History is isolated by `session_id`; normal sessions start empty and never see banana singleton history.
- Workspace persists workspace and session records through `/common/storage` at path `/agent/workspace` (state schema 1, `concurrency 1`, keys `workspace/v1/<hex>` and `session/v1/<hex>`, `format_version: 1` with strict validation). `workspace_register` is idempotent/CONFLICT, normal sessions require an existing workspace and `preset: normal`, `banana-singleton` is reserved for the fixed singleton and restored by the coordinator at startup/reload/restart. Workspace registration stores directory path strings only and never accesses the filesystem.
- Tools audit is a bounded in-memory ring persisted best-effort through host state.
- Model provider state is stateless; the only model persistence is the optional egress hash registry under `/agent/model` through `/common/storage` (salted digests, placeholders, policy/scope metadata and salt; never plaintext), initialized lazily. Tools/UI registries are generation-scoped.
- Tools catalog/scope lives in `agent-tools`; tool visibility is filtered per request preset (`normal` UI tools only, `banana` adds `clevis.discover/describe/invoke`) and runtime passes the scope through.
- Context is the only session-history persistence; workspace holds registry metadata only. Runtime keeps only per-turn state plus a process-local active-run registry. It does not implement context storage, model SDKs, provider retries or tool policy, and is synchronous (no streaming).
- `agent-banana-state` owns a stoppable worker thread, records the last event's `session_id`/`preset` in its status and has no imports (no bridge/GPUI); `agent-banana` owns the chat executor/worker, restores `banana-singleton` history and pending confirmation state on startup/reload/restart, and removes its surface on deactivation.
- RPC errors are explicit dependency failures; a missing plugin does not crash the host. Native plugins are still trusted in-process code, so this is not memory isolation. Limits: no cross-process isolation; the UI uses the unmerged Clevis UI capability worktree (path deps in `Cargo.toml` must be aligned to the merged rev); `/agent/ui` still lacks scroll/drag/bounds RPCs; banana `clevis.*` tools require loading and granting `/common/clevis-gateway` (otherwise `GATEWAY_UNAVAILABLE`); chat history shows the latest 30 messages truncated to 2000 bytes each; there is no OS-level floating window (all surfaces stay in the current Clevis single window).