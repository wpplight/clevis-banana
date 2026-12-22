---
name: clevis-plugin-rules
description: Apply Clevis native-plugin, /agent namespace, UI bridge and verification rules when working in the clevis-banana repository.
---

# Clevis plugin rules for Banana

## Repository contract

- This is a six-plugin Clevis repository under `plugins/agent/*`; do not create a standalone GPUI app or a new renderer.
- Mounts: `/agent/context`, `/agent/model`, `/agent/ui`, `/agent/tools`, `/agent/runtime`, and `/ui/agent-banana` (plugin id `agent-banana`; aligned with `ui-bridge`'s `/ui/<owner>` callback path).
- Dependency direction: `/agent/tools -> /agent/ui -> /ui/render/r-gpui`; `/agent/runtime -> /agent/tools`; `context -> runtime`; `model -> runtime`; `/agent/tools` optionally imports `/common/clevis-gateway` for banana-preset `clevis.*` tools; `/ui/agent-banana -> /ui/bridge -> /ui/render/r-gpui`.
- `agent-contracts` is foundation-level shared data. Core crates must not import Clevis runtime or GPUI. Plugin wrappers own Clevis SDK/RPC/UI dependencies.
- The Clevis host must not directly link NexusDB. Persistence goes through `clevis_core::StateStore` / host state APIs or `/common/storage`; ordinary plugins never receive `/system/**` grants.

## Manifest and ABI

- Current upstream baseline: public commit `b17a81844395ed7f1570961c0e8c5ad0b690df0e` (`main`); ABI v6, `HOST_API_VERSION = 8`, `RPC_VERSION = 1`, `CONTROL_PROTOCOL_VERSION = 1`.
- Every plugin and every `import`/`provide` block requires a non-empty `description`.
- Use `backend native`, `build cargo`, and artifact names matching each cdylib.
- Cross-dylib data is serialized bytes or opaque handles; never pass Rust structs by reference across the ABI.
- Native plugins are trusted code: Clevis does not sandbox files, network, threads or process operations.

## Plugin boundaries

- `/agent/context`: canonical session history and compaction; no provider SDK.
- `/agent/model`: provider registry and stream contract; no UI or tool policy.
- `/agent/ui`: automation adapter only; default real r-gpui adapter in `crates/agent-ui` (`RpcUiAdapter` over declared `/ui/render/r-gpui` import), memory adapter retained for tests/fallback via config `{"adapter":"memory"}`; no agent orchestration, no GPUI linkage.
- `/agent/tools`: closed tool catalog (`list/click/type/scroll/drag/screenshot`), JSON schema validation, per-preset/session scope (`normal` UI only; `banana` adds `clevis.discover/describe/invoke`), allowlist/confirmation, timeout/cancel checks and audit (`/agent/tools audit`). UI calls go through `/agent/ui` over the declared import; banana `clevis.*` tools use the `ClevisGateway` port over optional `/common/clevis-gateway` (or return explicit `GATEWAY_UNAVAILABLE`).
- `/agent/runtime`: thin per-turn orchestration; imports context/model/tools and `/ui/agent-banana`; must not duplicate their domain logic.
- `agent-banana` at `/ui/agent-banana`: mascot state/tween/surface only; imports `/ui/bridge`, never links GPUI.

## UI bridge

- Banana publishes `banana.panel` to `window: settings`, `slot: center` with a `grow: true` panel and a two-column facts grid; the GPUI shell only mounts `settings` surfaces while the gear orb (`admin.settings.toggle`) opens the management page. `/ui/render/r-gpui` renders it.
- Use a unique `instance_token` per plugin instance and remove the surface in `deactivate()`.
- `ui-bridge` routes action callbacks to `/ui/<owner>` where owner is the contributor plugin id. Keep Banana mounted/providing `/ui/agent-banana` and keep Runtime's import/grants on that path; moving it back to `/agent/banana` breaks callbacks (`ACTION_UNAVAILABLE`) unless Clevis upstream gains a configurable callback path/alias.
- Bridge callbacks must not re-enter `/ui/bridge`; return an updated surface instead.
- r-gpui v1 has no animation node. Banana owns the cubic tween in a worker thread and publishes position/state updates through the bridge at about 30 Hz.
- Grant `agent-banana` access to `/ui/bridge` and `agent-runtime` access to `/ui/agent-banana`, then reload. The grant is not implied by loading the plugin.

## UI automation adapter (r-gpui)

- `/agent/ui` manifest imports `/ui/render/r-gpui` optionally with `elements/click/screenshot`; grant `agent-ui /ui/render/r-gpui` for real host runs.
- `RpcUiAdapter` maps snapshot -> `elements`, click -> resolve selector then `click {"id":"<full renderer id>"}`, screenshot -> `screenshot {"out":"<temp png>"}` then read/delete PNG. Contract `UiElement.id` is semantic `node_id`; selectors support bare id/node/label, `#id`, `id:`, `node:`, `node_id:`, `label:`, `text:`.
- Errors map to typed kinds/codes: `ELEMENT_NOT_FOUND`, `ELEMENT_DISABLED`, `AMBIGUOUS_ELEMENT`, `BAD_REQUEST`, `PERMISSION_DENIED`, `TIMEOUT`, `UNAVAILABLE`, `UNSUPPORTED`, `INVALID_RESPONSE`, `IO_ERROR`.
- r-gpui v1 has no type/scroll/drag RPC and no element bounds: `type_text/scroll/drag` resolve targets then return explicit `UNSUPPORTED`; do not fake success or add an undeclared side channel. Minimal upstream extension is documented in `docs/agent-ui-r-gpui.md`.
- Core crate `agent-ui` stays free of Clevis/GPUI imports; only the plugin wrapper implements `UiRendererTransport` over `HostContext`.

## Tools registry and gateway

- `crates/agent-tools` owns `ToolRegistry`, `SafetyPolicy`, `ClevisGateway` port, schema validator and audit ring; plugin `plugins/agent/tools` owns RPC adaptation, caller identity, host-state audit persistence and the `/agent/ui` + optional `/common/clevis-gateway` adapters. Only tools core/plugin belong to this boundary; do not duplicate policy in runtime/model.
- Legacy `ToolCall` stays unchanged; `/agent/tools execute` accepts `ToolExecuteRequest` adding optional `session_id`, `preset`, `timeout_ms`; `/agent/tools list` accepts `ToolListRequest` (`session_id`, `preset`). Default scope is `normal` so legacy callers never see omnipotent tools. `normal` sees 6 UI tools; `banana` sees 9 (adds `clevis.discover/describe/invoke`). Out-of-scope execution returns `TOOL_NOT_ALLOWED`.
- Schemas are explicit JSON Schemas; top-level null fields are normalized away for legacy `AgentAction::arguments()`. Argument errors return `INVALID_ARGUMENTS` before any adapter call. `/agent/tools register` is closed/immutable (`REGISTRATION_DENIED`).
- Confirmation: type and risky target markers require `confirmed=true`, else `CONFIRMATION_REQUIRED` + audit `needs_confirmation`; deny is never bypassable. `clevis.invoke` always requires `confirmed=true` plus gateway/host grant (`PERMISSION_DENIED`); discover/describe are read-only. Pass `/agent/ui` `UNSUPPORTED` through unchanged; map adapter timeouts/cancellation to `TIMEOUT`/`CANCELLED`.
- Audit every execute attempt with `caller_id`/`caller_mount` from `HostContext`, `session_id`, `preset`, `tool`, `target`, `confirmed`, `outcome`, `error_code`, `error`, `result`; bounded 500 ring persisted best-effort under `agent.tools.audit.v1`; query with `clevis call /agent/tools audit`.
- Optional import `/common/clevis-gateway` v1 has `discover/describe/invoke`; grant `agent-tools /common/clevis-gateway` when a provider exists. Current Clevis lacks an interface registry/gateway, so banana `clevis.*` calls fail honestly with `GATEWAY_UNAVAILABLE`; minimal upstream plan is in `docs/agent-tools.md`.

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
./scripts/verify.sh
# release builds of both checkouts first, then real host + r-gpui:
./scripts/e2e-settings.sh
./scripts/e2e-agent-ui.sh
```

- Regenerate RPC after manifest changes and commit generated files.
- `scripts/verify.sh` uses `.clevis-verify` as a disposable run directory and removes it on exit.
- Do not modify the upstream Clevis checkout while working here. Update the Clevis rev in `Cargo.toml` when upstream lands API/UI changes.

## Banana conventions

- States: `Idle -> Thinking -> Flying -> Acting -> Idle`; cancellation returns to `Idle`.
- Flight uses time-based cubic easing and logical coordinates from `banana-core`.
- LLM output is a typed `Plan`; allowed actions are `list/click/type/scroll/drag/screenshot` only.
- Default target prefixes: `banana.` and `demo.`. Typing and risky click IDs require confirmation. No arbitrary shell action exists.
- Keep `MockProvider` deterministic. Real providers implement `LlmProvider` and return the same typed response.
