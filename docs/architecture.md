# Repository and plugin architecture

## Dependency graph

```text
/agent/ui -> /agent/tools -> /agent/runtime -> /agent/banana
/agent/context --------------> /agent/runtime
/agent/context -> /common/storage -> /system/nexusdb/record
/agent/model ----------------> /agent/runtime
/agent/banana -> /ui/bridge -> /ui/render/r-gpui
```

Arrows are Clevis manifest imports/RPC calls, not direct links to another plugin implementation.

## Plugin responsibilities

| Plugin | Owns | Does not own |
| --- | --- | --- |
| context | Persistent per-session history, traceable extractive compaction, idempotent append, clear/reset | Model SDKs, UI, Agent orchestration |
| model | Provider registry, complete/stream, retry policy | Tools, rendering |
| ui | Semantic snapshots and automation adapter | Tool permissions, agent loop |
| tools | Tool schemas, execution pipeline, allowlist, confirmation, audit | Provider calls, rendering |
| runtime | Per-turn orchestration, cancellation, event dispatch | Domain implementations |
| banana | Mascot state, tween, declarative surface, UI actions | GPUI, model providers, tool policy |

## Crate layering

- `agent-contracts`: shared serializable types only.
- `agent-context`, `agent-model`, `agent-ui`, `agent-tools`, `banana-core`, `agent-runtime`: pure Rust cores.
- `plugins/agent/*`: cdylib adapters that translate RPC bytes to core types.
- No workspace crate links GPUI. Rendering stays in Clevis `/ui/render/r-gpui`.

## Data flow

1. A goal enters `/agent/runtime`.
2. Runtime reads history (including any synthetic compaction summary entry) from context and tool/element snapshots from tools.
3. Model returns a typed plan.
4. Runtime emits Thinking/Flying/Acting events to Banana.
5. Tools validates each call and delegates the UI operation to `/agent/ui`.
6. Runtime appends the result to context and emits Idle.
7. Banana's worker advances its tween and publishes updated state/position through `/ui/bridge`.

## Lifecycle and failure isolation

- Context persists per-session records through `/common/storage` at path `/agent/context` (state schema 3), moves legacy host-state snapshots into `/common/storage` once during migration, and compacts deterministically with extractive summaries.
- Model is stateless; tools/UI registries are generation-scoped.
- Runtime keeps only per-turn state.
- Banana owns a stoppable worker thread and removes its surface on deactivation.
- RPC errors are explicit dependency failures; a missing plugin does not crash the host. Native plugins are still trusted in-process code, so this is not memory isolation.
