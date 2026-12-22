---
name: clevis-plugin-rules
description: Apply Clevis native-plugin, /agent namespace, UI bridge and verification rules when working in the clevis-banana repository.
---

# Clevis plugin rules for Banana

## Repository contract

- This is a six-plugin Clevis repository under `plugins/agent/*`; do not create a standalone GPUI app or a new renderer.
- Mounts: `/agent/context`, `/agent/model`, `/agent/ui`, `/agent/tools`, `/agent/runtime`, `/agent/banana`.
- Dependency direction: `ui -> tools -> runtime -> banana`; `context -> runtime`; `model -> runtime`; `banana -> /ui/bridge -> /ui/render/r-gpui`.
- `agent-contracts` is foundation-level shared data. Core crates must not import Clevis runtime or GPUI. Plugin wrappers own Clevis SDK/RPC/UI dependencies.
- The Clevis host must not directly link NexusDB. Persistence goes through `clevis_core::StateStore` / host state APIs or `/common/storage`; ordinary plugins never receive `/system/**` grants.

## Manifest and ABI

- Current upstream baseline: public commit `e6ed9b8e1b92614d8f170f479a58efd96d02fe3f` (`feat/common-storage-lifecycle-ui`); ABI v6, `HOST_API_VERSION = 8`, `RPC_VERSION = 1`, `CONTROL_PROTOCOL_VERSION = 1`.
- Every plugin and every `import`/`provide` block requires a non-empty `description`.
- Use `backend native`, `build cargo`, and artifact names matching each cdylib.
- Cross-dylib data is serialized bytes or opaque handles; never pass Rust structs by reference across the ABI.
- Native plugins are trusted code: Clevis does not sandbox files, network, threads or process operations.

## Plugin boundaries

- `/agent/context`: canonical session history and compaction; no provider SDK.
- `/agent/model`: provider registry and stream contract with OpenAI-compatible Chat Completions, OpenAI Responses, Anthropic Messages and Google Gemini adapters, bounded model discovery/capability metadata, optional pre-send egress gateway with persistent `/common/storage` hash registry, plus deterministic `MockProvider`; no UI or tool policy.
- `/agent/ui`: automation adapter only; no agent orchestration.
- `/agent/tools`: schema registry, permissions, confirmation and audit; delegates UI operations to `/agent/ui`.
- `/agent/runtime`: thin per-turn orchestration; imports context/model/tools/banana and must not duplicate their domain logic.
- `/agent/banana`: mascot state/tween/surface only; imports `/ui/bridge`, never links GPUI.

## UI bridge

- Banana publishes `banana.panel` to `window: home`, `slot: right`; `/ui/render/r-gpui` renders it.
- Use a unique `instance_token` per plugin instance and remove the surface in `deactivate()`.
- Bridge callbacks must not re-enter `/ui/bridge`; return an updated surface instead.
- r-gpui v1 has no animation node. Banana owns the cubic tween in a worker thread and publishes position/state updates through the bridge at about 30 Hz.
- Grant `agent-banana` access to `/ui/bridge`, then reload it. The grant is not implied by loading the plugin.

## Control socket

- The host control socket is token-authenticated, mode `0600`, and checks peer UID. Never print, commit or copy the token.
- Use the Clevis CLI or an authenticated control client; do not invent a parallel unauthenticated socket.

## Commands

```bash
for p in context model ui tools banana runtime; do
  clevis rpc generate "plugins/agent/$p"
  clevis rpc check "plugins/agent/$p"
done
cargo fmt --check
cargo check --workspace
cargo test --workspace
cargo test -p agent-model -p clevis-agent-model
./scripts/verify.sh
./scripts/verify-model-egress.sh
```

- Regenerate RPC after manifest changes and commit generated files.
- `scripts/verify.sh` uses `.clevis-verify` as a disposable run directory and removes it on exit.
- Do not modify the upstream Clevis checkout while working here.

## Banana conventions

- States: `Idle -> Thinking -> Flying -> Acting -> Idle`; cancellation returns to `Idle`.
- Flight uses time-based cubic easing and logical coordinates from `banana-core`.
- LLM output is a typed `Plan`; allowed actions are `list/click/type/scroll/drag/screenshot` only.
- Default target prefixes: `banana.` and `demo.`. Typing and risky click IDs require confirmation. No arbitrary shell action exists.
- Keep `MockProvider` deterministic; empty model plugin config defaults to it. Real providers implement `ChatProvider` (`complete`/`stream` over `ChatRequest`/`ChatResponse`/`StreamEvent`) and are wrapped by `ProviderLlmAdapter` to return the same typed `ModelResponse`/`Plan`.
- Model API keys come only from plugin config `api_key_env`/`api_key` (or provider auth headers); never hardcode or log them. Provider docs: `docs/model-providers.md`; protocol tests use local mock HTTP fixtures with no real keys. `/agent/model` RPC methods: `complete`, `tokens`, `run`, `stream_chat`, `providers`, `discover`.
- Model routes may load without `model` so `discover` can list models/capabilities first; `complete`/`run` fail with `invalid_config` until a model is configured or passed. `discover` only calls model-list GET endpoints (never inference), uses bounded auto-probe/pagination, applies manual overrides over list fields over offline catalog over `unknown`, and must never return or leak keys or sensitive headers.
- Egress redaction has exactly one pre-send entry (`EgressGateway` in `HttpProvider`, before retry/HTTP for all four protocols and stream/complete). It is disabled by default; when enabled it redacts only outbound JSON body string values, never rewrites local history, does not rehydrate placeholders, and derives deterministic HMAC placeholders from salt + policy fingerprint (rules/literal terms/allowlist/format/matching/builtin version) + session scope hash + kind + value. Repeated calls, retries, reloads, host restarts and processes must produce byte-identical requests; appending messages must preserve old serialized prefix bytes; existing placeholders are protected from re-redaction; policy changes explicitly change fingerprint/prefix and retain old mappings.
- `/agent/model` declares `import /common/storage 1 optional` and writes the egress registry only under `/agent/model` keys `egress/v1/policy/...`, `egress/v1/map/...`, `egress/v1/claim/...`; grant `clevis grant agent-model /common/storage` only when egress is enabled. Storage metadata stores only salted fingerprints, placeholders, kind/policy/scope metadata and salt (never plaintext or headers). Registry init is lazy for host startup; enabled + storage unavailable must fail explicitly (`egress_failed` / `EGRESS_FAILED`), never fall back to random/temporary mappings. No eviction/TTL; collisions detected via secondary digest and placeholder claims; old policy namespaces are retained.
