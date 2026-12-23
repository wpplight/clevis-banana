# Repository and plugin architecture

## Dependency graph

```text
/agent/tools -> /agent/ui -> /ui/render/r-gpui
/agent/runtime -> /agent/context (append/history)
/agent/runtime -> /agent/model (complete/run)
/agent/runtime -> /agent/tools (list/execute)
/agent/runtime -> /ui/agent-banana (event)
/agent/context -> /common/storage -> /system/nexusdb/record
/agent/tools . . . . . . . . > /common/clevis-gateway (optional; banana preset; provider in pinned Clevis main, load and grant to enable)
/ui/agent-banana -> /ui/bridge -> /ui/render/r-gpui
```

Arrows are Clevis manifest imports/RPC calls, not direct links to another plugin implementation.

## Plugin responsibilities

| Plugin | Owns | Does not own |
| --- | --- | --- |
| context | Persistent per-session history with entry metadata, traceable extractive compaction, idempotent append, clear/reset | Model SDKs, UI, Agent orchestration |
| model | Provider registry, OpenAI-compatible/OpenAI Responses/Anthropic/Gemini adapters, complete/stream/run, model discovery/capability metadata, optional pre-send egress gateway with `/common/storage` hash registry, retry/timeout/cancellation | Tools, rendering |
| ui | Semantic snapshots and real r-gpui adapter (elements/click/screenshot) | Tool permissions, agent loop, GPUI linkage |
| tools | Closed catalog, preset/session scope, schema validation, allowlist/confirmation, timeout/cancel, audit, ClevisGateway port | Provider calls, rendering, calling undeclared interfaces |
| runtime | Synchronous multi-turn Agent loop over context/model/tools, session/preset scope, confirmation pause/resume, structured status, cooperative cancellation and event dispatch | Domain implementations, session storage, provider SDKs, tool policy |
| banana (`/ui/agent-banana`) | Mascot state, tween, declarative surface, UI actions | GPUI, model providers, tool policy |

## Crate layering

- `agent-contracts`: shared serializable types only (including `RunRequest`/`RunResponse`/`RunStatus`/`RuntimeStatus`, context entry metadata and scoped `AgentEvent`).
- `agent-context`, `agent-model`, `agent-ui`, `agent-tools`, `banana-core`, `agent-runtime`: pure Rust cores. `agent-runtime` owns the loop state machine over `ContextPort`/`ModelPort`/`ToolsPort`/`BananaPort` traits; `agent-model` owns provider configuration, blocking HTTP/SSE transport, wire adapters, deterministic egress policy/placeholder derivation and the `EgressStore` abstraction without importing Clevis or GPUI; only the `/agent/model` plugin adapter maps `EgressStore` to `/common/storage`.
- `plugins/agent/*`: cdylib adapters that translate RPC bytes to core types. `agent-runtime` maps its four ports to `/agent/context`, `/agent/model`, `/agent/tools` and `/ui/agent-banana`; `agent-ui`'s wrapper implements `UiRendererTransport` over its declared `/ui/render/r-gpui` import; `agent-tools`' wrapper implements `UiAutomationAdapter` over `/agent/ui`, `ClevisGateway` over optional `/common/clevis-gateway`, and host-state audit persistence; `agent-model`'s wrapper maps `EgressStore` to the optional `/common/storage` import.
- No workspace crate links GPUI. Rendering stays in Clevis `/ui/render/r-gpui`.

## UI automation adapter

- `crates/agent-ui` defines `UiAutomationAdapter`, typed `AdapterError`, `RpcUiAdapter<T: UiRendererTransport>` and `MemoryUiAdapter`.
- `/agent/ui` defaults to the real r-gpui adapter; plugin config `{"adapter":"memory"}` keeps the memory double for tests/fallback.
- r-gpui maps `snapshot` -> `elements`, `click` -> `click`, `screenshot` -> `screenshot`; `type_text/scroll/drag` validate the target then return `Unsupported` (the adapter does not yet map pinned r-gpui's `type_text` RPC; scroll/drag and element bounds are still absent upstream). See [agent-ui-r-gpui.md](agent-ui-r-gpui.md).
- Element ids in the contract use semantic `node_id`; selectors accept full renderer id (`#id`/`id:`), `node:`, `label:` and bare node ids.

## Data flow

1. A `RunRequest` enters `/agent/runtime` and is validated (session id, goal/resume, budget, `banana-singleton` preset rule).
2. Runtime reads session history (including any synthetic compaction summary entry) from `/agent/context`; on a new non-resume goal it first records `CONFIRMATION_CANCELLED` for abandoned pending calls and appends the user goal with `preset` metadata; it emits `Thinking` to Banana.
3. On `resume=true` with pending tool calls, runtime executes those calls first using the request's `confirmed` flag; then it enters the model loop.
4. Each turn lists scoped tools and UI elements from `/agent/tools`, reads history from `/agent/context`, and calls `/agent/model run` with a `ChatRequest` (native messages, `tool_calls`, tool definitions, `session_id`/`preset` metadata and a system prompt with session/preset/tool/element snapshot).
5. If the model returns `tool_calls` (or JSON `Plan` text as fallback), runtime appends the assistant tool-call entry and executes calls in order through `/agent/tools execute` with `session_id`, `preset`, `confirmed` and the remaining timeout. Tools validates scope/schema/allowlist/confirmation, audits, then delegates UI operations to `/agent/ui` (which calls `/ui/render/r-gpui`) or banana-preset `clevis.*` tools to the controlled `ClevisGateway`.
6. Success results are appended as `Tool` context entries (`is_error=false`); failures are appended as structured error JSON (`is_error=true`) and stop the run with `denied`/`cancelled`/`timeout`/`error`. `CONFIRMATION_REQUIRED` pauses immediately (`awaiting_confirmation`) without auto-confirming or writing a tool result, keeping the assistant `tool_calls` entry for resume.
7. Tool results feed the next model turn; a final non-empty assistant text is appended and returned as `completed` with `answer`, after emitting `Idle`.
8. Banana's worker advances its tween and publishes updated state/position through `/ui/bridge`; events carry optional `session_id`/`preset` scope. Bridge action callbacks to `/ui/agent-banana::ui_action` drive Banana buttons; the mount matches `ui-bridge`'s `/ui/<owner>` convention.

Steps are bounded by `max_steps` (default 8 model requests) and a run deadline (`timeout_ms`, default 120000, checked before/after blocking calls and between tool calls). `cancel` sets a cooperative flag inspected at the same points and cannot preempt an in-flight synchronous model or tool call. Same-session concurrent runs return structured `CONFLICT`; the runtime manifest is `concurrency 2` with a process-local shared active-run/cancel registry.

## Lifecycle and failure isolation

- Context persists per-session records through `/common/storage` at path `/agent/context` (state schema 3), moves legacy host-state snapshots into `/common/storage` once during migration, and compacts deterministically with extractive summaries. Entries carry optional `preset`, `name`, `tool_call_id`, `tool_calls` and `is_error` metadata; legacy records without these fields remain readable.
- Tools audit is a bounded in-memory ring persisted best-effort through host state.
- Model provider state is stateless; the only model persistence is the optional egress hash registry under `/agent/model` through `/common/storage` (salted digests, placeholders, policy/scope metadata and salt; never plaintext), initialized lazily. Tools/UI registries are generation-scoped.
- Tools catalog/scope lives in `agent-tools`; tool visibility is filtered per request preset (`normal` UI tools only, `banana` adds `clevis.discover/describe/invoke`) and runtime passes the scope through.
- Context is the only session-history persistence; runtime keeps only per-turn state plus a process-local active-run registry. It does not implement context storage, model SDKs, provider retries or tool policy, and is synchronous (no streaming).
- Banana owns a stoppable worker thread, records the last event's `session_id`/`preset` in its status, and removes its surface on deactivation.
- RPC errors are explicit dependency failures; a missing plugin does not crash the host. Native plugins are still trusted in-process code, so this is not memory isolation. No real desktop Banana singleton session/workspace UI, controlled `ClevisGateway` provider or cross-process isolation exists yet; r-gpui v1 still lacks type/scroll/drag/bounds RPCs.