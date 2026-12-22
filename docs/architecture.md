# Repository and plugin architecture

## Dependency graph

```text
/agent/tools -> /agent/ui -> /ui/render/r-gpui
/agent/runtime -> /agent/tools
/agent/context --------------> /agent/runtime
/agent/context -> /common/storage -> /system/nexusdb/record
/agent/model ----------------> /agent/runtime
/agent/tools . . . . . . . . > /common/clevis-gateway (optional; banana preset; upstream pending)
/ui/agent-banana -> /ui/bridge -> /ui/render/r-gpui
```

Arrows are Clevis manifest imports/RPC calls, not direct links to another plugin implementation.

## Plugin responsibilities

| Plugin | Owns | Does not own |
| --- | --- | --- |
| context | Persistent per-session history, traceable extractive compaction, idempotent append, clear/reset | Model SDKs, UI, Agent orchestration |
| model | Provider registry, complete/stream, retry policy | Tools, rendering |
| ui | Semantic snapshots and real r-gpui adapter (elements/click/screenshot) | Tool permissions, agent loop, GPUI linkage |
| tools | Closed catalog, preset/session scope, schema validation, allowlist/confirmation, timeout/cancel, audit, ClevisGateway port | Provider calls, rendering, calling undeclared interfaces |
| runtime | Per-turn orchestration, cancellation, event dispatch | Domain implementations |
| banana (`/ui/agent-banana`) | Mascot state, tween, declarative surface, UI actions | GPUI, model providers, tool policy |

## Crate layering

- `agent-contracts`: shared serializable types only.
- `agent-context`, `agent-model`, `agent-ui`, `agent-tools`, `banana-core`, `agent-runtime`: pure Rust cores.
- `plugins/agent/*`: cdylib adapters that translate RPC bytes to core types. `agent-ui`'s plugin wrapper implements `UiRendererTransport` over its declared `/ui/render/r-gpui` import; `agent-tools`' wrapper implements `UiAutomationAdapter` over `/agent/ui`, `ClevisGateway` over optional `/common/clevis-gateway`, and host-state audit persistence.
- No workspace crate links GPUI. Rendering stays in Clevis `/ui/render/r-gpui`.

## UI automation adapter

- `crates/agent-ui` defines `UiAutomationAdapter`, typed `AdapterError`, `RpcUiAdapter<T: UiRendererTransport>` and `MemoryUiAdapter`.
- `/agent/ui` defaults to the real r-gpui adapter; plugin config `{"adapter":"memory"}` keeps the memory double for tests/fallback.
- r-gpui v1 maps `snapshot` -> `elements`, `click` -> `click`, `screenshot` -> `screenshot`; `type_text/scroll/drag` validate the target then return `Unsupported` because r-gpui v1 has no input/scroll/drag RPC or element bounds. See [agent-ui-r-gpui.md](agent-ui-r-gpui.md).
- Element ids in the contract use semantic `node_id`; selectors accept full renderer id (`#id`/`id:`), `node:`, `label:` and bare node ids.

## Data flow

1. A goal enters `/agent/runtime`.
2. Runtime reads history (including any synthetic compaction summary entry) from context and tool/element snapshots from tools.
3. Model returns a typed plan.
4. Runtime emits Thinking/Flying/Acting events to Banana.
5. Tools validates scope visibility, argument schema, allowlist and confirmation, records an audit event, then delegates UI operations to `/agent/ui` (which calls `/ui/render/r-gpui`) or banana-preset `clevis.*` tools to the controlled `ClevisGateway`.
6. Runtime appends the result to context and emits Idle.
7. Banana's worker advances its tween and publishes updated state/position through `/ui/bridge`. Bridge action callbacks to `/ui/agent-banana::ui_action` drive Banana buttons; the mount matches `ui-bridge`'s `/ui/<owner>` convention.

## Lifecycle and failure isolation

- Context persists per-session records through `/common/storage` at path `/agent/context` (state schema 3), moves legacy host-state snapshots into `/common/storage` once during migration, and compacts deterministically with extractive summaries.
- Tools audit is a bounded in-memory ring persisted best-effort through host state.
- Model is stateless; tools/UI registries are generation-scoped.
- Tools catalog/scope lives in `agent-tools`; tool visibility is filtered per request preset (`normal` UI tools only, `banana` adds `clevis.discover/describe/invoke`).
- Runtime keeps only per-turn state.
- Banana owns a stoppable worker thread and removes its surface on deactivation.
- RPC errors are explicit dependency failures; a missing plugin does not crash the host. Native plugins are still trusted in-process code, so this is not memory isolation.
