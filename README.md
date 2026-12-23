# clevis-banana

Banana is the first product in the Clevis Agent series. This repository is a **Clevis plugin repository** composed of six plugins: five `/agent/**` services plus Banana's UI contributor mounted at `/ui/agent-banana`; it is not a standalone application or a new renderer.

Banana UI is a declarative contributor to the existing `/ui/bridge`; `/ui/render/r-gpui` remains the only renderer. Agent orchestration, model and tool plugins do not depend on GPUI.

## Plugins

| Plugin | Mount | Responsibility |
| --- | --- | --- |
| context | `/agent/context` | Persistent per-session history over `/common/storage`, traceable extractive compaction, idempotent append and clear/reset |
| model | `/agent/model` | Provider registry, OpenAI-compatible/OpenAI Responses/Anthropic/Gemini adapters, typed completion, chat run/stream, model discovery and optional persistent outbound egress redaction |
| ui | `/agent/ui` | Provider-neutral UI automation adapter and semantic snapshots |
| tools | `/agent/tools` | Closed tool registry with preset/session scope, schema validation, allowlist/confirmation, audit and ClevisGateway port |
| runtime | `/agent/runtime` | Synchronous multi-turn Agent loop over context/model/tools with session/preset scope, confirmation pause/resume, structured status, cooperative cancellation and Banana events |
| banana | `/ui/agent-banana` | Mascot state, tween, declarative surface and UI actions (plugin id `agent-banana`) |

Dependency flow:

```text
/agent/tools -> /agent/ui -> /ui/render/r-gpui
/agent/runtime -> /agent/context (append/history)
/agent/runtime -> /agent/model (complete/run)
/agent/runtime -> /agent/tools (list/execute)
/agent/runtime -> /ui/agent-banana (event)
/agent/context -> /common/storage -> /system/nexusdb/record
/agent/tools . . . . . . . . > /common/clevis-gateway (optional; banana preset only; provider in pinned Clevis main, load and grant to enable)
/ui/agent-banana -> /ui/bridge -> /ui/render/r-gpui
```

## What is included

- Six Clevis manifests and generated RPC v1 bindings under `plugins/agent/*`.
- Shared serializable contracts in `crates/agent-contracts`.
- Real `/agent/runtime` multi-turn Agent loop: `run` validates scope/budget, replays session history, loops `/agent/model run` (`ChatRequest` with native tool calls) → `/agent/tools execute` → context entries, pauses on `CONFIRMATION_REQUIRED` without auto-confirming, resumes pending calls with `resume=true, confirmed=true`, and returns structured `RunResponse` statuses (`completed`, `awaiting_confirmation`, `denied`, `error`, `max_steps`, `timeout`, `cancelled`). `status` reports `mode: agent_loop`, config budget and last goal; `cancel` cooperatively flags active runs. Preset/session scope is forwarded to tools (only `session_id == "banana-singleton"` may request `preset: banana`), events carry `session_id`/`preset`, and context entries persist optional tool-call/error metadata.
- Persistent `/agent/context` history through `/common/storage` under its own mount path `/agent/context`, with per-session records, legacy host-state migration, idempotent append, entry metadata and deterministic extractive compaction.
- Real `/agent/tools` pipeline: closed tool catalog, JSON schema validation, `normal`/`banana` preset scope filtering, allowlist/confirmation policy, stable error codes, timeout/cancel checks and bounded persistent audit (`/agent/tools audit`).
- Real model provider layer in `crates/agent-model`: OpenAI-compatible Chat Completions, OpenAI Responses, Anthropic Messages and Google Gemini adapters, config/env API keys, blocking run/stream, retry/timeout/cancellation, structured output and tool calls. Empty plugin config still defaults to the deterministic `MockProvider`.
- Bounded model discovery (`/agent/model discover`) with OpenAI/Anthropic/Gemini/Responses model-list probing, pagination, offline capability catalog, unified capability metadata, manual overrides and secret redaction; provider routes can load without a selected model and discover first.
- Optional pre-send egress gateway in `agent-model` shared by all four protocols and retry/stream paths: deterministic rule-based redaction (built-ins, external literal terms, custom regex rules, allowlist, replacement format and explicit case/normalization options), stable HMAC placeholders with policy fingerprint diagnostics, and a persistent hash registry over Clevis `/common/storage` (optional manifest import, path `/agent/model`). Disabled by default; enabled without storage fails explicitly instead of using temporary mappings.
- `/agent/tools` delegates UI operations to `/agent/ui` over its declared import. A banana-only `ClevisGateway` port (`clevis.discover`/`describe`/`invoke`) is declared over the optional `/common/clevis-gateway` import; pinned Clevis provides the trusted `/common/clevis-gateway` provider backed by HostApi v9, so load `plugins/common/clevis-gateway` and grant `agent-tools /common/clevis-gateway` to enable it, otherwise calls fail explicitly with `GATEWAY_UNAVAILABLE`.
- Real `/agent/ui` adapter over the existing `/ui/render/r-gpui` service (elements/click/screenshot) with typed errors and selector resolution; `MemoryUiAdapter` is retained for tests/fallback via plugin config.
- Banana state machine and cubic flight tween in `crates/banana-core`.
- Banana UI contributor that pushes position/state updates through `/ui/bridge` as the settings-page surface (`window: settings`, `slot: center`, `grow: true` panel).
- Project Skill: `.minimax/skills/clevis-plugin-rules/SKILL.md`.

## Quick start

Prerequisites: Rust 1.100.1 and an existing Clevis CLI. Clevis dependencies are pinned to public commit `bfe8f5d3e67781023437909b46c7f195d9a904d2` (`main`), which includes `clevis-ui`, `/common/storage`, the settings-page shell with category sidebar and open/close animation, UI `text_input`/`type_text`, and the trusted `/common/clevis-gateway` with HostApi v9.

```bash
cargo fmt --check
cargo check --workspace
cargo test --workspace
```

Real-host egress/storage verification (loads `/system/nexusdb`, `/common/storage` and `agent-model`; requires Clevis release binaries at `CLEVIS_REPO`, default `/home/wpp/nexus/clevis`):

```bash
./scripts/verify-model-egress.sh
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

Runtime end-to-end verification (real Clevis host + mock HTTP model provider; covers multi-turn tool calls, confirmation pause/resume, preset filtering, session isolation, provider retry, timeout, cancellation and history persistence across restart; no real external LLM API):

```bash
./scripts/e2e-runtime.sh
```

## Running in Clevis

Install each `plugin.clevis` plus matching `.so` under `<plugin_dir>/agent/<name>/`. The host must also load `/system/nexusdb` and `plugins/common/storage` (providing `/common/storage`) before `agent-context` can persist (and before `agent-model` can persist its egress hash registry when egress is enabled). `/agent/context` uses manifest state schema 3; legacy host-state schemas 1 and 2 are staged through `migrate_state` and moved into `/common/storage`. Grant the declared imports, for example:

```bash
clevis grant agent-context /common/storage --socket <authenticated-control.sock>
clevis grant agent-tools /agent/ui --socket <authenticated-control.sock>
# Required for banana-preset clevis.* tools; load plugins/common/clevis-gateway (included in pinned Clevis main) and grant it.
clevis grant agent-tools /common/clevis-gateway --socket <authenticated-control.sock>
clevis grant agent-ui /ui/render/r-gpui --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/context --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/model --socket <authenticated-control.sock>
clevis grant agent-model /common/storage --socket <authenticated-control.sock> # required only when egress is enabled
clevis grant agent-runtime /agent/tools --socket <authenticated-control.sock>
clevis grant agent-runtime /ui/agent-banana --socket <authenticated-control.sock>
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

`RunResponse` reports `status` (`completed|awaiting_confirmation|denied|error|max_steps|timeout|cancelled`), `preset`, `answer`, `steps`, `pending_confirmation`, `error { code, message, tool, retryable }` and `resumable` alongside `session_id`/`goal`/`rationale`/`actions`/`events`. `awaiting_confirmation` leaves the tool call pending without writing a result or auto-confirming; resume on the same session with `--payload '{"session_id":"demo","resume":true,"confirmed":true}'` (goal may be empty). Only `session_id == "banana-singleton"` may request `preset: banana`; other sessions are denied with `TOOL_NOT_ALLOWED`. Default budget is 8 model steps and 120000 ms, overridable by plugin config or per-request fields.

The Banana surface appears in the existing GPUI renderer's settings page: click the gear orb in the bottom-left corner to open the management page, where `banana.panel` renders in the center slot and grows into the available main area. Banana's worker thread advances the tween and publishes updated position/state through the bridge; it does not create a window or renderer.

## Settings-page acceptance

`scripts/e2e-settings.sh` launches a real Clevis host with `/ui/bridge` and `/ui/render/r-gpui` from `CLEVIS_ROOT`, grants and reloads the six plugins, checks that Banana is absent on the home canvas, clicks the gear orb (`shell.settings.orb`), verifies `remote:agent-banana/banana.panel:banana.demo_fly` is present in the `center` slot, captures the management page, then closes the gear and checks Banana is hidden again. Build release artifacts first:

```bash
cargo build --release --workspace
CLEVIS_ROOT=/path/to/clevis ./scripts/e2e-settings.sh
```

It needs an X11 `DISPLAY`; artifacts land in `artifacts/settings-page/`.

## Safety model

The model returns typed data or closed tool calls, not code. The closed tool catalog is `list/click/type/scroll/drag/screenshot` for `normal` sessions; only the `banana` preset additionally sees `clevis.discover`, `clevis.describe` and `clevis.invoke`, and runtime accepts `preset: banana` only for `session_id == "banana-singleton"` (desktop singleton registration is not implemented yet). Runtime forwards `session_id`/`preset` to every tool list/execute call; a normal session asking for `clevis.*` gets `TOOL_NOT_ALLOWED` and runtime status `denied`. UI targets must validate against the latest snapshot and match the `banana.`/`demo.` allowlist. Typing and risky click IDs require `confirmed=true`; on `CONFIRMATION_REQUIRED` runtime pauses with `awaiting_confirmation` instead of auto-confirming and resumes only when the caller explicitly sends `resume=true, confirmed=true`; denials are never bypassed by confirmation. `clevis.invoke` always requires `confirmed=true` plus Clevis grant approval enforced by the controlled gateway and is audited. Read-only discover/describe execute within the same pipeline; with pinned Clevis's `/common/clevis-gateway` loaded and granted they run through its real-caller grant/import/system-boundary checks and audit, and without a provider or grant they fail explicitly with `GATEWAY_UNAVAILABLE`/`PERMISSION_DENIED`. Cancellation and timeouts are cooperative between blocking calls. There is no shell tool or arbitrary script evaluation. Native Clevis plugins remain trusted in-process code; this policy is an application boundary, not a sandbox.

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

`scripts/e2e-agent-ui.sh` launches a real Clevis host with `/ui/render/r-gpui` and checks the real `/agent/ui` adapter plus `/agent/tools`: `snapshot` lists `banana.demo_fly`, a missing target returns `ELEMENT_NOT_FOUND`, `type_text` reports `UNSUPPORTED` because the `/agent/ui` adapter does not yet map pinned r-gpui's `type_text` RPC; normal tools list exposes only six UI tools while banana scope exposes nine; `/agent/tools execute` clicks through `/agent/ui` and `/ui/bridge` (Banana reaches 600,178); unconfirmed typing/clevis.invoke returns `CONFIRMATION_REQUIRED`; confirmed type/scroll/drag pass through `UNSUPPORTED`; tools screenshot returns PNG metadata; banana `clevis.discover` reports `GATEWAY_UNAVAILABLE` when no gateway plugin is loaded; `/agent/tools audit` verifies caller/tool/target/outcome/error records; a full renderer id selector cancels the flight; `/agent/ui screenshot` returns a decoded PNG. Artifacts land in `artifacts/agent-ui/`.

## Status

`/agent/model` ships a real provider layer alongside the deterministic `MockProvider` (empty plugin config still defaults to the mock). Real providers are configured with JSON (`api_key_env` or `api_key`, never hardcoded) and support OpenAI-compatible Chat Completions, OpenAI Responses, Anthropic Messages and Google Gemini over blocking HTTP with SSE streaming, retry/timeout/cancellation, usage/error mapping, structured output and tool calls; `/agent/model discover` performs bounded model-list probing (no inference calls), merges list fields with an offline capability catalog, supports manual capability overrides, marks unknown capabilities explicitly, and redacts API keys and sensitive headers from errors and responses. The optional egress gateway redacts outbound JSON request bodies before HTTP send, derives deterministic placeholders scoped by policy fingerprint and session, and persists only salted digests/placeholder metadata through `/common/storage` at path `/agent/model`; it does not rehydrate placeholders or rewrite local history. No API key is stored in the repository.

`/agent/runtime` now runs a real synchronous multi-turn Agent loop (`run`/`status`/`cancel`) over `/agent/context`, `/agent/model run` (native `ChatRequest`/`tool_calls`; typed `complete` Plan contract retained for compatibility), `/agent/tools` and `/ui/agent-banana`. It propagates `session_id`/`preset` scope, enforces the fixed `banana-singleton` preset rule, pauses on confirmation without auto-confirming and resumes pending calls, returns structured statuses/errors (`completed`, `awaiting_confirmation`, `denied`, `error`, `max_steps`, `timeout`, `cancelled`) with `resumable`, persists tool-call/error/preset metadata in context entries, scopes events with `session_id`/`preset`, and shares a process-local active-run/cancel registry (`concurrency 2`; same-session concurrent runs return `CONFLICT`). `scripts/e2e-runtime.sh` exercises it on a real Clevis host with a mock HTTP model provider.

The UI side has a real r-gpui `/agent/ui` adapter for elements/click/screenshot with memory adapter for tests/fallback, a real `/agent/tools` registry/policy/audit pipeline with `normal`/`banana` preset scoping, and durable per-session `/agent/context` history through `/common/storage` with deterministic extractive compaction. Pinned Clevis r-gpui now provides `type_text` and `clevis-ui` supports `text_input`; the `/agent/ui` adapter still maps only elements/click/screenshot and returns explicit `UNSUPPORTED` for `type_text`/`scroll`/`drag` until type_text mapping is added, and upstream still has no scroll/drag/bounds RPCs. The banana-only `clevis.discover`/`describe`/`invoke` tools are declared over optional `/common/clevis-gateway`; pinned Clevis provides the trusted gateway plugin, so load it and grant `agent-tools /common/clevis-gateway` to enable them, otherwise calls fail explicitly with `GATEWAY_UNAVAILABLE`/`PERMISSION_DENIED`.

Remaining limits: no real desktop Banana singleton session registration/workspace/session-management UI (the `banana-singleton` id is a fixed convention); no gateway-loaded e2e/runtime wiring in this repository (pinned Clevis provides `/common/clevis-gateway`; banana `clevis.*` tools only use it when loaded and granted), `/agent/ui` type_text mapping pending; runtime is synchronous and non-streaming; cancellation/timeout is cooperative between blocking calls and cannot preempt an in-flight synchronous HTTP or tool call; context is the only session-history persistence (runtime keeps no extra state); no real external LLM API is called by repository e2e tests (mock HTTP only); same-session concurrent runs conflict and there is no cross-process isolation or cross-process run coordination; multimodal inputs and per-call approval binding remain follow-up work.
