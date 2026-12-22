# clevis-banana

Banana is the first product in the Clevis Agent series. This repository is a **Clevis plugin repository** composed of six `/agent/**` plugins; it is not a standalone application or a new renderer.

Banana UI is a declarative contributor to the existing `/ui/bridge`; `/ui/render/r-gpui` remains the only renderer. Agent orchestration, model and tool plugins do not depend on GPUI.

## Plugins

| Plugin | Mount | Responsibility |
| --- | --- | --- |
| context | `/agent/context` | Session log, history, compaction and memory references |
| model | `/agent/model` | Provider registry, OpenAI-compatible/OpenAI Responses/Anthropic/Gemini adapters, typed completion, chat run/stream, model discovery and optional persistent outbound egress redaction |
| ui | `/agent/ui` | Provider-neutral UI automation adapter and semantic snapshots |
| tools | `/agent/tools` | Tool schema registry, execution pipeline, permissions and audit |
| runtime | `/agent/runtime` | Thin per-turn orchestration and event dispatch |
| banana | `/agent/banana` | Mascot state, tween, declarative surface and UI actions |

Dependency flow:

```text
/agent/ui -> /agent/tools -> /agent/runtime -> /agent/banana
/agent/context --------------> /agent/runtime
/agent/model ----------------> /agent/runtime
/agent/banana -> /ui/bridge -> /ui/render/r-gpui
```

## What is included

- Six Clevis manifests and generated RPC v1 bindings under `plugins/agent/*`.
- Shared serializable contracts in `crates/agent-contracts`.
- Deterministic mock context/runtime, closed UI tool registry and memory UI adapter.
- Real model provider layer in `crates/agent-model`: OpenAI-compatible Chat Completions, OpenAI Responses, Anthropic Messages and Google Gemini adapters, config/env API keys, blocking run/stream, retry/timeout/cancellation, structured output and tool calls.
- Bounded model discovery (`/agent/model discover`) with OpenAI/Anthropic/Gemini/Responses model-list probing, pagination, offline capability catalog, unified capability metadata, manual overrides and secret redaction; provider routes can load without a selected model and discover first.
- Optional pre-send egress gateway in `agent-model` shared by all four protocols and retry/stream paths: deterministic rule-based redaction (built-ins, external literal terms, custom regex rules, allowlist, replacement format and explicit case/normalization options), stable HMAC placeholders with policy fingerprint diagnostics, and a persistent hash registry over Clevis `/common/storage` (optional manifest import, path `/agent/model`). Disabled by default; enabled without storage fails explicitly instead of using temporary mappings.
- Banana state machine and cubic flight tween in `crates/banana-core`.
- Banana UI contributor that pushes position/state updates through `/ui/bridge`.
- Project Skill: `.minimax/skills/clevis-plugin-rules/SKILL.md`.

## Quick start

Prerequisites: Rust 1.100.1 and an existing Clevis CLI. Clevis dependencies are pinned to public commit `e6ed9b8e1b92614d8f170f479a58efd96d02fe3f` (`feat/common-storage-lifecycle-ui`), which includes `clevis-ui`.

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

## Running in Clevis

Install each `plugin.clevis` plus matching `.so` under `<plugin_dir>/agent/<name>/`. Grant the declared imports, for example:

```bash
clevis grant agent-tools /agent/ui --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/context --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/model --socket <authenticated-control.sock>
clevis grant agent-model /common/storage --socket <authenticated-control.sock> # required only when egress is enabled
clevis grant agent-runtime /agent/tools --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/banana --socket <authenticated-control.sock>
clevis grant agent-banana /ui/bridge --socket <authenticated-control.sock>
```

Reload the plugins, then run:

```bash
clevis call /agent/runtime run --socket <authenticated-control.sock> \
  --payload '{"session_id":"demo","goal":"click banana.button","confirmed":false}'
```

The Banana surface appears in the existing GPUI renderer. Banana's worker thread advances the tween and publishes updated position/state through the bridge; it does not create a window or renderer.

## Safety model

The model returns typed data, not code. Plans may only contain `list/click/type/scroll/drag/screenshot`. Targets must exist and match the allowlist. Typing and risky click IDs require confirmation. There is no shell tool or arbitrary script evaluation. Native Clevis plugins remain trusted in-process code; this policy is an application boundary, not a sandbox.

## Documentation

- [Architecture](docs/architecture.md)
- [Model providers](docs/model-providers.md)
- [Architecture options and research](docs/architecture-options.md)
- [Agent loop](docs/agent-loop.md)
- [UI automation safety](docs/ui-automation-safety.md)
- [Animation and state machine](docs/animation-state-machine.md)
- [Clevis integration](docs/clevis-integration.md)

## Status

`/agent/model` ships a real provider layer alongside the deterministic `MockProvider`. Empty plugin config still defaults to the mock provider; real providers are configured with JSON (`api_key_env` or `api_key`, never hardcoded) and support OpenAI-compatible Chat Completions, OpenAI Responses, Anthropic Messages and Google Gemini over blocking HTTP with SSE streaming, retry/timeout/cancellation, usage/error mapping, structured output and tool calls. `/agent/model discover` performs bounded model-list probing (no inference calls), merges list fields with an offline capability catalog, supports manual capability overrides, marks unknown capabilities explicitly, and redacts API keys and sensitive headers from errors and responses. The optional egress gateway redacts outbound JSON request bodies before HTTP send, derives deterministic placeholders scoped by policy fingerprint and session, and persists only salted digests/placeholder metadata through `/common/storage` at path `/agent/model`; it does not rehydrate placeholders or rewrite local history. No API key is stored in the repository. Multimodal inputs, durable compaction, additional UI adapters and cross-process isolation remain follow-up work.
