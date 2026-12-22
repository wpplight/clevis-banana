# clevis-banana

Banana is the first product in the Clevis Agent series. This repository is a **Clevis plugin repository** composed of six plugins: five `/agent/**` services plus Banana's UI contributor mounted at `/ui/agent-banana`; it is not a standalone application or a new renderer.

Banana UI is a declarative contributor to the existing `/ui/bridge`; `/ui/render/r-gpui` remains the only renderer. Agent orchestration, model and tool plugins do not depend on GPUI.

## Plugins

| Plugin | Mount | Responsibility |
| --- | --- | --- |
| context | `/agent/context` | Persistent per-session history over `/common/storage`, traceable extractive compaction, idempotent append and clear/reset |
| model | `/agent/model` | Provider registry, typed completion and streaming |
| ui | `/agent/ui` | Provider-neutral UI automation adapter and semantic snapshots |
| tools | `/agent/tools` | Closed tool registry with preset/session scope, schema validation, allowlist/confirmation, audit and ClevisGateway port |
| runtime | `/agent/runtime` | Thin per-turn orchestration and event dispatch |
| banana | `/ui/agent-banana` | Mascot state, tween, declarative surface and UI actions (plugin id `agent-banana`) |

Dependency flow:

```text
/agent/tools -> /agent/ui -> /ui/render/r-gpui
/agent/runtime -> /agent/tools
/agent/context --------------> /agent/runtime
/agent/context -> /common/storage -> /system/nexusdb/record
/agent/model ----------------> /agent/runtime
/agent/tools . . . . . . . . > /common/clevis-gateway (optional, banana preset only; upstream provider pending)
/ui/agent-banana -> /ui/bridge -> /ui/render/r-gpui
```

## What is included

- Six Clevis manifests and generated RPC v1 bindings under `plugins/agent/*`.
- Shared serializable contracts in `crates/agent-contracts`.
- Persistent `/agent/context` history through `/common/storage` under its own mount path `/agent/context`, with per-session records, legacy host-state migration, idempotent append and deterministic extractive compaction.
- Mock model/runtime plus a real `/agent/tools` pipeline: closed tool catalog, JSON schema validation, `normal`/`banana` preset scope filtering, allowlist/confirmation policy, stable error codes, timeout/cancel checks and bounded persistent audit (`/agent/tools audit`).
- `/agent/tools` delegates UI operations to `/agent/ui` over its declared import. A banana-only `ClevisGateway` port (`clevis.discover`/`describe`/`invoke`) is declared over the optional `/common/clevis-gateway` import; it returns `GATEWAY_UNAVAILABLE` until upstream provides that controlled gateway.
- Real `/agent/ui` adapter over the existing `/ui/render/r-gpui` service (elements/click/screenshot) with typed errors and selector resolution; `MemoryUiAdapter` is retained for tests/fallback via plugin config.
- Banana state machine and cubic flight tween in `crates/banana-core`.
- Banana UI contributor that pushes position/state updates through `/ui/bridge` as the settings-page surface (`window: settings`, `slot: center`, `grow: true` panel).
- Project Skill: `.minimax/skills/clevis-plugin-rules/SKILL.md`.

## Quick start

Prerequisites: Rust 1.100.1 and an existing Clevis CLI. Clevis dependencies are pinned to public commit `898ec5e21a6a597823301d363df19fce586c5ce6` (`main`), which includes `clevis-ui`, `/common/storage` and the settings-page shell with category sidebar and open/close animation.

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
# Optional until a /common/clevis-gateway provider exists; banana preset clevis.* tools require it.
clevis grant agent-tools /common/clevis-gateway --socket <authenticated-control.sock>
clevis grant agent-ui /ui/render/r-gpui --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/context --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/model --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/tools --socket <authenticated-control.sock>
clevis grant agent-runtime /ui/agent-banana --socket <authenticated-control.sock>
clevis grant agent-banana /ui/bridge --socket <authenticated-control.sock>
```

Reload the plugins after granting, then run:

```bash
clevis call /agent/runtime run --socket <authenticated-control.sock> \
  --payload '{"session_id":"demo","goal":"click banana.button","confirmed":false}'
```

The Banana surface appears in the existing GPUI renderer's settings page: click the gear orb in the bottom-left corner to open the management page, where `banana.panel` renders in the center slot and grows into the available main area. Banana's worker thread advances the tween and publishes updated position/state through the bridge; it does not create a window or renderer.

## Settings-page acceptance

`scripts/e2e-settings.sh` launches a real Clevis host with `/ui/bridge` and `/ui/render/r-gpui` from `CLEVIS_ROOT`, grants and reloads the six plugins, checks that Banana is absent on the home canvas, clicks the gear orb (`shell.settings.orb`), verifies `remote:agent-banana/banana.panel:banana.demo_fly` is present in the `center` slot, captures the management page, then closes the gear and checks Banana is hidden again. Build release artifacts first:

```bash
cargo build --release --workspace
CLEVIS_ROOT=/path/to/clevis ./scripts/e2e-settings.sh
```

It needs an X11 `DISPLAY`; artifacts land in `artifacts/settings-page/`.

## Safety model

The model returns typed data, not code. The closed tool catalog is `list/click/type/scroll/drag/screenshot` for `normal` sessions; only the `banana` preset (the desktop Banana singleton session) additionally sees `clevis.discover`, `clevis.describe` and `clevis.invoke`. UI targets must validate against the latest snapshot and match the `banana.`/`demo.` allowlist. Typing and risky click IDs require `confirmed=true`; `clevis.invoke` always requires `confirmed=true` plus Clevis grant approval enforced by the controlled gateway and is audited. Read-only discover/describe execute within the same pipeline. There is no shell tool or arbitrary script evaluation. Native Clevis plugins remain trusted in-process code; this policy is an application boundary, not a sandbox.

## Documentation

- [Architecture](docs/architecture.md)
- [Architecture options and research](docs/architecture-options.md)
- [Agent loop](docs/agent-loop.md)
- [Agent tools](docs/agent-tools.md)
- [Context persistence and compaction](docs/context-persistence.md)
- [UI automation safety](docs/ui-automation-safety.md)
- [Animation and state machine](docs/animation-state-machine.md)
- [Clevis integration](docs/clevis-integration.md)
- [r-gpui UI adapter](docs/agent-ui-r-gpui.md)

## Agent UI acceptance

`scripts/e2e-agent-ui.sh` launches a real Clevis host with `/ui/render/r-gpui` and checks the real `/agent/ui` adapter plus `/agent/tools`: `snapshot` lists `banana.demo_fly`, a missing target returns `ELEMENT_NOT_FOUND`, `type_text` reports `UNSUPPORTED` because r-gpui v1 has no input RPC; normal tools list exposes only six UI tools while banana scope exposes nine; `/agent/tools execute` clicks through `/agent/ui` and `/ui/bridge` (Banana reaches 600,178); unconfirmed typing/clevis.invoke returns `CONFIRMATION_REQUIRED`; confirmed type/scroll/drag pass through `UNSUPPORTED`; tools screenshot returns PNG metadata; banana `clevis.discover` reports `GATEWAY_UNAVAILABLE`; `/agent/tools audit` verifies caller/tool/target/outcome/error records; a full renderer id selector cancels the flight; `/agent/ui screenshot` returns a decoded PNG. Artifacts land in `artifacts/agent-ui/`.

## Status

First prototype: mock provider, real r-gpui `/agent/ui` adapter for elements/click/screenshot, memory adapter for tests/fallback, a real `/agent/tools` registry/policy/audit pipeline with `normal`/`banana` preset scoping, and durable per-session `/agent/context` history through `/common/storage` with deterministic extractive compaction. r-gpui v1 has no type/scroll/drag/bounds RPC; those operations validate targets and return explicit `UNSUPPORTED` errors until the upstream control protocol exposes them. The banana-only `clevis.discover`/`describe`/`invoke` tools are defined and scoped, but return `GATEWAY_UNAVAILABLE` until a controlled `/common/clevis-gateway` (or host gateway capability) is provided upstream. Runtime/desktop session preset wiring, real providers, approval/audit hardening and cross-process isolation are follow-up work.
