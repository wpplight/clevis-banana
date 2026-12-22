# clevis-banana

Banana is the first product in the Clevis Agent series. This repository is a **Clevis plugin repository** composed of six `/agent/**` plugins; it is not a standalone application or a new renderer.

Banana UI is a declarative contributor to the existing `/ui/bridge`; `/ui/render/r-gpui` remains the only renderer. Agent orchestration, model and tool plugins do not depend on GPUI.

## Plugins

| Plugin | Mount | Responsibility |
| --- | --- | --- |
| context | `/agent/context` | Persistent per-session history over `/common/storage`, traceable extractive compaction, idempotent append and clear/reset |
| model | `/agent/model` | Provider registry, typed completion and streaming |
| ui | `/agent/ui` | Provider-neutral UI automation adapter and semantic snapshots |
| tools | `/agent/tools` | Tool schema registry, execution pipeline, permissions, allowlist, confirmation and audit |
| runtime | `/agent/runtime` | Thin per-turn orchestration and event dispatch |
| banana | `/agent/banana` | Mascot state, tween, declarative surface and UI actions |

Dependency flow:

```text
/agent/ui -> /agent/tools -> /agent/runtime -> /agent/banana
/agent/context --------------> /agent/runtime
/agent/context -> /common/storage -> /system/nexusdb/record
/agent/model ----------------> /agent/runtime
/agent/banana -> /ui/bridge -> /ui/render/r-gpui
```

## What is included

- Six Clevis manifests and generated RPC v1 bindings under `plugins/agent/*`.
- Shared serializable contracts in `crates/agent-contracts`.
- Persistent `/agent/context` history through `/common/storage` under its own mount path `/agent/context`, with per-session records, legacy host-state migration, idempotent append and deterministic extractive compaction; mock model/runtime remain for the first prototype.
- Closed UI tool registry and memory UI adapter.
- Banana state machine and cubic flight tween in `crates/banana-core`.
- Banana UI contributor that pushes position/state updates through `/ui/bridge`.
- Project Skill: `.minimax/skills/clevis-plugin-rules/SKILL.md`.

## Quick start

Prerequisites: Rust 1.100.1 and an existing Clevis CLI. Clevis dependencies are pinned to public commit `e6ed9b8e1b92614d8f170f479a58efd96d02fe3f` (`feat/common-storage-lifecycle-ui`), which includes `/common/storage` and `clevis-ui`.

```bash
cargo fmt --check
cargo check --workspace
cargo test --workspace
```

Regenerate and validate all plugin contracts:

```bash
for p in context model ui tools banana runtime; do
  clevis rpc generate "plugins/agent/$p"
  clevis rpc check "plugins/agent/$p"
done
```

Build all native plugins:

```bash
cargo build --workspace
```

Real-host context verification (loads `/system/nexusdb`, `/common/storage` and `agent-context`; requires Clevis release binaries at `CLEVIS_REPO`, default `/home/wpp/nexus/clevis`):

```bash
./scripts/verify-context.sh
```

## Running in Clevis

Install each `plugin.clevis` plus matching `.so` under `<plugin_dir>/agent/<name>/`. The host must also load `/system/nexusdb` and `plugins/common/storage` (providing `/common/storage`) before `agent-context` can persist. `/agent/context` uses manifest state schema 3; legacy host-state schemas 1 and 2 are staged through `migrate_state` and moved into `/common/storage`. Grant the declared imports, for example:

```bash
clevis grant agent-context /common/storage --socket <authenticated-control.sock>
clevis grant agent-tools /agent/ui --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/context --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/model --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/tools --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/banana --socket <authenticated-control.sock>
clevis grant agent-banana /ui/bridge --socket <authenticated-control.sock>
```

Reload the plugins after granting, then run:

```bash
clevis call /agent/runtime run --socket <authenticated-control.sock> \
  --payload '{"session_id":"demo","goal":"click banana.button","confirmed":false}'
```

The Banana surface appears in the existing GPUI renderer. Banana's worker thread advances the tween and publishes updated position/state through the bridge; it does not create a window or renderer.

## Safety model

The model returns typed data, not code. Plans may only contain `list/click/type/scroll/drag/screenshot`. Targets must exist and match the allowlist. Typing and risky click IDs require confirmation. There is no shell tool or arbitrary script evaluation. Native Clevis plugins remain trusted in-process code; this policy is an application boundary, not a sandbox.

## Documentation

- [Architecture](docs/architecture.md)
- [Architecture options and research](docs/architecture-options.md)
- [Agent loop](docs/agent-loop.md)
- [Context persistence and compaction](docs/context-persistence.md)
- [UI automation safety](docs/ui-automation-safety.md)
- [Animation and state machine](docs/animation-state-machine.md)
- [Clevis integration](docs/clevis-integration.md)

## Status

The context plugin now has durable per-session history through `/common/storage` and deterministic extractive compaction. Real model providers, approval/audit hardening, additional UI adapters and cross-process isolation are follow-up work.
