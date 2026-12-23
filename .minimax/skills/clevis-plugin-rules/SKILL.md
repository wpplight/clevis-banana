---
name: clevis-plugin-rules
description: Apply Clevis native-plugin, /agent namespace, UI bridge and verification rules when working in the clevis-banana repository.
---

# Clevis plugin rules for Banana

## Repository contract

- This is a six-plugin Clevis repository under `plugins/agent/*`; do not create a standalone GPUI app or a new renderer.
- Mounts: `/agent/context`, `/agent/model`, `/agent/ui`, `/agent/tools`, `/agent/runtime`, and `/ui/agent-banana` (plugin id `agent-banana`; aligned with `ui-bridge`'s `/ui/<owner>` callback path).
- Dependency direction: `/agent/tools -> /agent/ui -> /ui/render/r-gpui`; `/agent/runtime -> /agent/context` (`append`/`history`), `/agent/runtime -> /agent/model` (`complete`/`run`), `/agent/runtime -> /agent/tools` (`list`/`execute`), `/agent/runtime -> /ui/agent-banana` (`event`); `/agent/tools` optionally imports `/common/clevis-gateway` for banana-preset `clevis.*` tools; `/agent/model` optionally imports `/common/storage` for its egress hash registry; `/ui/agent-banana -> /ui/bridge -> /ui/render/r-gpui`.
- `agent-contracts` is foundation-level shared data. Core crates must not import Clevis runtime or GPUI. Plugin wrappers own Clevis SDK/RPC/UI dependencies.
- The Clevis host must not directly link NexusDB. Plugin persistence goes through `/common/storage` under the caller's mount path (host state APIs are only for compatibility migration/host-owned state); ordinary plugins never receive `/system/**` grants.

## Manifest and ABI

- Current upstream baseline: public commit `bfe8f5d3e67781023437909b46c7f195d9a904d2` (`main`); ABI v6, `HOST_API_VERSION = 9`, `RPC_VERSION = 1`, `CONTROL_PROTOCOL_VERSION = 1`. It includes trusted `/common/clevis-gateway` (HostApi v9 interface catalogue/gateway/audit), UI `text_input` nodes with GPUI input/IME and r-gpui `type_text`.
- Every plugin and every `import`/`provide` block requires a non-empty `description`.
- Use `backend native`, `build cargo`, and artifact names matching each cdylib.
- Cross-dylib data is serialized bytes or opaque handles; never pass Rust structs by reference across the ABI.
- Native plugins are trusted code: Clevis does not sandbox files, network, threads or process operations.

## Plugin boundaries

- `/agent/context`: canonical per-session history and deterministic extractive compaction; no provider SDK or Agent orchestration. Persist through `/common/storage` under path `/agent/context`; host state is only a one-time compatibility migration path; never link NexusDB.
- `/agent/model`: provider registry and stream contract with OpenAI-compatible Chat Completions, OpenAI Responses, Anthropic Messages and Google Gemini adapters, bounded model discovery/capability metadata, optional pre-send egress gateway with persistent `/common/storage` hash registry at path `/agent/model`, plus deterministic `MockProvider`; no UI or tool policy. `/agent/runtime` uses `/agent/model run` (`ChatRequest`/`ChatResponse` with native tool calls); typed `complete` (`ModelRequest`/`ModelResponse`/`Plan`) remains for compatibility and other callers. `ChatRequest`/`ModelRequest` carry optional `session_id`/`preset` metadata that is never written to provider HTTP bodies.
- `/agent/ui`: automation adapter only; default real r-gpui adapter in `crates/agent-ui` (`RpcUiAdapter` over declared `/ui/render/r-gpui` import), memory adapter retained for tests/fallback via config `{"adapter":"memory"}`; maps `elements`/`click`/`screenshot`; r-gpui's new `type_text` is not mapped yet (returns `UNSUPPORTED`); no agent orchestration, no GPUI linkage.
- `/agent/tools`: closed tool catalog (`list/click/type/scroll/drag/screenshot`), JSON schema validation, per-preset/session scope (`normal` UI only; `banana` adds `clevis.discover/describe/invoke`), allowlist/confirmation, timeout/cancel checks and audit (`/agent/tools audit`). UI calls go through `/agent/ui` over the declared import; banana `clevis.*` tools use the `ClevisGateway` port over optional `/common/clevis-gateway` (or return explicit `GATEWAY_UNAVAILABLE`).
- `/agent/runtime`: real synchronous multi-turn Agent loop (`run`/`status`/`cancel`) over context/model/tools/Banana ports; manifest `concurrency 2` with process-local active-run/cancel registry; forwards `session_id`/`preset`, pauses on confirmation, returns structured statuses, persists only per-turn state (context is the sole history store); must not duplicate context/model/tools domain logic or auto-confirm tools.
- `agent-banana` at `/ui/agent-banana`: mascot state/tween/surface only; imports `/ui/bridge`, never links GPUI; records the last received event's `session_id`/`preset` in worker status.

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
- Pinned r-gpui exposes `type_text` and `clevis-ui` supports `text_input`, but this repository's `/agent/ui` adapter does not map `type_text` yet; `type_text/scroll/drag` resolve targets then return explicit `UNSUPPORTED`; scroll/drag RPCs and element bounds remain absent upstream. Do not fake success or add an undeclared side channel. Remaining adapter work is documented in `docs/agent-ui-r-gpui.md`.
- Core crate `agent-ui` stays free of Clevis/GPUI imports; only the plugin wrapper implements `UiRendererTransport` over `HostContext`.

## Tools registry and gateway

- `crates/agent-tools` owns `ToolRegistry`, `SafetyPolicy`, `ClevisGateway` port, schema validator and audit ring; plugin `plugins/agent/tools` owns RPC adaptation, caller identity, host-state audit persistence and the `/agent/ui` + optional `/common/clevis-gateway` adapters. Only tools core/plugin belong to this boundary; do not duplicate policy in runtime/model.
- Legacy `ToolCall` stays unchanged; `/agent/tools execute` accepts `ToolExecuteRequest` adding optional `session_id`, `preset`, `timeout_ms`; `/agent/tools list` accepts `ToolListRequest` (`session_id`, `preset`). Default scope is `normal` so legacy callers never see omnipotent tools. `normal` sees 6 UI tools; `banana` sees 9 (adds `clevis.discover/describe/invoke`). Out-of-scope execution returns `TOOL_NOT_ALLOWED`. `/agent/runtime` passes `session_id`/`preset` from `RunRequest` on every list/execute call and rejects non-singleton `preset=banana` before any port call (`session_id == "banana-singleton"` only; desktop singleton registry UI is not implemented).
- Schemas are explicit JSON Schemas; top-level null fields are normalized away for legacy `AgentAction::arguments()`. Argument errors return `INVALID_ARGUMENTS` before any adapter call. `/agent/tools register` is closed/immutable (`REGISTRATION_DENIED`).
- Confirmation: type and risky target markers require `confirmed=true`, else `CONFIRMATION_REQUIRED` + audit `needs_confirmation`; deny is never bypassable. `clevis.invoke` always requires `confirmed=true` plus gateway/host grant (`PERMISSION_DENIED`); discover/describe are read-only. Pass `/agent/ui` `UNSUPPORTED` through unchanged; map adapter timeouts/cancellation to `TIMEOUT`/`CANCELLED`.
- Audit every execute attempt with `caller_id`/`caller_mount` from `HostContext`, `session_id`, `preset`, `tool`, `target`, `confirmed`, `outcome`, `error_code`, `error`, `result`; bounded 500 ring persisted best-effort under `agent.tools.audit.v1`; query with `clevis call /agent/tools audit`.
- Optional import `/common/clevis-gateway` v1 has `discover/describe/invoke`; pinned Clevis provides the trusted `/common/clevis-gateway` plugin and HostApi v9 interface catalogue/gateway/audit callbacks. To enable banana `clevis.*` tools, load `plugins/common/clevis-gateway` and grant `agent-tools /common/clevis-gateway`; without a loaded provider calls fail honestly with `GATEWAY_UNAVAILABLE`, and without the grant with `PERMISSION_DENIED`. Contract details are in `docs/agent-tools.md`.

## Context persistence and compaction

- Manifest state schema is `state 3`; the plugin imports `/common/storage 1` (`put/get/delete/list`) and the host must load `/system/nexusdb` plus `plugins/common/storage`, with `clevis grant agent-context /common/storage`. Regenerate `INTERFACE_HASH` and generated RPC bindings with `clevis rpc generate plugins/agent/context` after manifest edits.
- Persist one record per session through `/common/storage` with path `/agent/context` (the caller mount) and key `agent.context.v2.session.<hex(session_id)>`; call `put/get/delete/list` through `HostContext::invoke`. Never access paths outside the caller mount, never link NexusDB, and never call `/system/**` directly.
- Host state is a one-time compatibility path only: `Plugin::migrate_state(from, 3, snapshot)` accepts schema 1 (`agent.context.v1`) and schema 2 per-session host-state entries via the bincode `Vec<(Vec<u8>, Vec<u8>)>` protocol and stages a single v2 snapshot under `agent.context.migration.v3.snapshot`, preserving unknown keys. Startup imports the staged or legacy snapshot into `/common/storage` idempotently (using `list` plus record comparison) and deletes the host key only after successful writes; a staging snapshot written after activation is imported on first read, and schema 2 session keys also fall back lazily on read. Conflicting existing storage records fail closed.
- Validate record JSON strictly: reject corrupt JSON, session ID mismatch, out-of-order sequences, inconsistent summaries and unsupported format versions with explicit errors (`STATE_CORRUPT` / `STATE_VERSION`); map storage permission failures to `PERMISSION_DENIED`. Never silently reset history. `clear` may delete a corrupt record as an explicit reset path.
- `append` assigns per-session sequences and may auto-compact; `append_once` deduplicates by `request_id` within the bounded receipt window and rejects payload reuse with `CONFLICT`; `history` returns retained entries plus optional `summary` metadata and a synthetic `system` summary entry; `compact` supports `keep_recent` and `force`; `clear` resets the session sequence.
- `ContextEntry`/`ContextAppendRequest`/`ContextAppendOnceRequest` accept optional metadata `preset`, `name`, `tool_call_id`, `tool_calls` (`Vec<ContextToolCall{id,name,arguments}>`) and `is_error`; all are `Option` and omitted from serialization when `None`, so legacy records remain readable. Runtime writes `preset` on every entry, assistant `tool_calls`, tool `name`/`tool_call_id`/`is_error`, serialized `ToolResult` on success and `{"ok":false,"error":{"code","message"}}` on failure; abandoned pending calls get `CONFIRMATION_CANCELLED`.
- Compaction is deterministic `extractive-v1`, no provider SDK: default thresholds are 24 entries / 8192 characters, retaining 8 recent messages; summary metadata records `covered_from_sequence..=covered_through_sequence` and cumulative `compacted_entries`, with at most 16 excerpts.
- Keep concurrency safe with manifest `concurrency 1` plus serialized read-modify-write in `PersistentContext`; tests cover reload/restart persistence, session isolation, compaction thresholds, idempotency, migration, corruption, storage failures and cross-path denial. Run `./scripts/verify-context.sh` for real-host `/common/storage` verification.

## Runtime loop contract

- Manifest: `concurrency 2`; imports `/agent/context` (`append`/`history`), `/agent/model` (`complete`/`run`), `/agent/tools` (`list`/`execute`), `/ui/agent-banana` (`event`); provides `/agent/runtime` `run`/`status`/`cancel`. Regenerate `INTERFACE_HASH`/bindings with `clevis rpc generate plugins/agent/runtime`.
- `RunRequest { session_id, goal (default "", empty allowed only on resume), confirmed (false), preset (normal|banana, default normal), max_steps?, timeout_ms?, resume (false) }` (`deny_unknown_fields`). Validate before any port call: session_id non-empty and <=256 bytes, goal non-empty when `resume=false`, `max_steps`/`timeout_ms > 0`, `preset=banana` only for `session_id == "banana-singleton"` (else `status=denied`, `TOOL_NOT_ALLOWED`). Validation failures are `status=error`, `retryable=false`, `resumable=false`, empty events.
- `RunResponse` keeps `session_id`/`goal`/`rationale`/`actions`/`events` and adds `preset`, `status` (`completed|awaiting_confirmation|denied|error|max_steps|timeout|cancelled`), `answer`, `steps` (model requests), `pending_confirmation` (`id/name/arguments/reason`), `error` (`RuntimeFailure{code,message,tool?,retryable}`), `resumable`. Defaults: `max_steps=8`, `timeout_ms=120000`; plugin config JSON `{max_steps,timeout_ms}` and per-request fields override.
- Flow: history (session-isolated, includes compaction summary) → non-resume appends `CONFIRMATION_CANCELLED` tool results for abandoned pending calls and appends the user goal (with preset metadata) → emit `Thinking` → resume-with-pending executes pending calls using `confirmed` → loop `/agent/tools list(scope)` + history → `/agent/model run` `ChatRequest` (native messages/tool_calls/tools; system prompt includes Session/Preset/tools/elements) → tool calls appended as assistant entry and executed in order with `session_id`/`preset`/`confirmed`/remaining `timeout_ms` → results appended as `Tool` entries and next model turn; final non-empty text appended as assistant and returned as `completed` + `answer` + `Idle`. If model returns JSON `Plan` text without native tool calls, synthesize `plan_call_N` calls; empty final text is `EMPTY_RESPONSE`.
- Confirmation/error semantics: `CONFIRMATION_REQUIRED` pauses immediately (`awaiting_confirmation`) without auto-confirming and without writing a tool result; assistant `tool_calls` stays in context, `pending_confirmation` lists the blocked/remaining calls, `resumable=true`. Resume on the same session with `resume=true, confirmed=true` (goal may be empty); `confirmed=false` pauses again. `DENIED`/`TOOL_NOT_ALLOWED`/`PERMISSION_DENIED` → `denied`; `CANCELLED` → `cancelled`; `TIMEOUT` → `timeout`; other tool errors (`UNSUPPORTED`, `ELEMENT_NOT_FOUND`, `INVALID_ARGUMENTS`, `GATEWAY_UNAVAILABLE`, ...) → `error`; tool-execution errors other than the confirmation pause append an `is_error=true` structured error tool entry and return `error { code, message, tool, retryable: true }` + `resumable=true` (cooperative cancel/timeout before a call writes no tool entry). Model/port errors keep history and are resumable without appending the user goal again. New non-resume goal abandons pending calls (`CONFIRMATION_CANCELLED`). `resume=true` requires pending calls or last entry role `User`/`Tool`, else `INVALID_RESUME`.
- Budget/cancel: deadline covers the whole run; checks before/after blocking RPCs and between tool calls; `max_steps` stops with `MAX_STEPS`/`status=max_steps`, deadline with `TIMEOUT`/`timeout`, `/agent/runtime cancel` with `CANCELLED`/`cancelled`; all `resumable=true` (pending calls returned when any remain). `cancel` accepts `CancelRequest{session_id?}` (empty payload cancels all active runs) and returns `CancelResponse{cancelled,session_id?,active_runs}`. Cancellation/timeout is cooperative and cannot preempt in-flight synchronous HTTP/tool calls. Process-local static active-run registry returns structured `status=error, code=CONFLICT, resumable=true` for concurrent `run` on the same session. `status` returns `RuntimeStatus{plugin:"agent-runtime", mode:"agent_loop", last_goal, max_steps, timeout_ms}` (last_goal shared across instances in process).
- Events: every `AgentEvent` (`Thinking/Flying/Acting/Idle/Failed`) has optional `session_id` and `preset` (legacy default `None`/`normal`); runtime sets both on emitted events; `Flying` only when a UI target has bounds in the fresh snapshot; `Acting` before recognized UI actions or `clevis.*` labels; `Failed` on post-validation errors; event dispatch failure surfaces as RPC `BANANA_EVENT_ERROR`.
- Model/mock: runtime uses `ChatRequest` metadata `session_id`/`preset` (never sent to provider HTTP bodies); `ModelRequest` also adds optional `session_id`/`preset` used in the typed plan prompt. `MockProvider` `ChatProvider::complete` stays deterministic: no tools → `mock: {last_user}`; tools + last `User` → one tool call `mock_call_1` by goal text (`type` → type, `click`/`fly` → click, `scroll` → scroll, else list; unknown tool falls back to `tools[0]` + `{}`); tools + last `Tool` → `mock: completed`; `LlmProvider::complete` still returns the deterministic `Plan`. Runtime does not stream.
- Limits: runtime keeps no session state (context is the only persistence); no desktop banana singleton session/workspace UI (fixed `banana-singleton` id only); no gateway-loaded runtime e2e in this repo (pinned Clevis provides `/common/clevis-gateway`, loaded/granted separately; without it `clevis.*` returns `GATEWAY_UNAVAILABLE`); no cross-process isolation; `/agent/ui` type_text mapping pending and upstream still lacks scroll/drag/bounds RPCs.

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
./scripts/verify-context.sh
./scripts/verify-model-egress.sh
./scripts/verify.sh
cargo test -p agent-model -p clevis-agent-model
# release builds of both checkouts first, then real host + r-gpui:
./scripts/e2e-settings.sh
./scripts/e2e-agent-ui.sh
# real Clevis host + mock HTTP model provider (multi-turn loop, confirmation pause/resume,
# preset filtering, session isolation, retry, timeout, cancellation, restart persistence):
./scripts/e2e-runtime.sh
```

- Regenerate RPC after manifest changes and commit generated files.
- `scripts/verify-context.sh` starts a real Clevis host with `nexusdb`, `common/storage` and `agent-context`, using `.clevis-context` as a disposable run directory, and removes it on exit.
- `scripts/verify-model-egress.sh` starts a real Clevis host with `nexusdb`, `common/storage` and `agent-model`, uses `.clevis-model-egress` as a disposable run directory (unless `CLEVIS_MODEL_EGRESS_KEEP` is set), and removes it on exit.
- `scripts/verify.sh` uses `.clevis-verify` as a disposable run directory and removes it on exit.
- `scripts/e2e-runtime.sh` runs a real Clevis host with a mock HTTP model provider (no real external LLM API) and verifies runtime multi-turn tool calls, confirmation pause/resume, preset filtering, session isolation, provider retry, timeout, cancellation and history persistence across restart.
- Do not modify the upstream Clevis checkout while working here. Update the Clevis rev in `Cargo.toml` when upstream lands API/UI changes.

## Banana conventions

- States: `Idle -> Thinking -> Flying -> Acting -> Idle`; cancellation/failure returns to `Idle`. Events carry optional `session_id`/`preset`; the worker reports the last event's scope in status.
- Flight uses time-based cubic easing and logical coordinates from `banana-core`.
- Allowed actions/tool calls are `list/click/type/scroll/drag/screenshot` (plus banana-scoped `clevis.*`). Typed `Plan` remains the `/agent/model complete` contract; runtime consumes native model `tool_calls` (or JSON `Plan` text as fallback).
- Default target prefixes: `banana.` and `demo.`. Typing and risky click IDs require confirmation; runtime pauses instead of auto-confirming. No arbitrary shell action exists.
- Keep `MockProvider` deterministic; empty model plugin config defaults to it. Real providers implement `ChatProvider` (`complete`/`stream` over `ChatRequest`/`ChatResponse`/`StreamEvent`) and are wrapped by `ProviderLlmAdapter` for the typed `ModelResponse`/`Plan` contract; with tools, mock chat returns one deterministic `mock_call_1` tool call and then `mock: completed`.
- Model API keys come only from plugin config `api_key_env`/`api_key` (or provider auth headers); never hardcode or log them. Provider docs: `docs/model-providers.md`; protocol tests use local mock HTTP fixtures with no real keys. `/agent/model` RPC methods: `complete`, `tokens`, `run`, `stream_chat`, `providers`, `discover`.
- Model routes may load without `model` so `discover` can list models/capabilities first; `complete`/`run` fail with `invalid_config` until a model is configured or passed. `discover` only calls model-list GET endpoints (never inference), uses bounded auto-probe/pagination, applies manual overrides over list fields over offline catalog over `unknown`, and must never return or leak keys or sensitive headers.
- Egress redaction has exactly one pre-send entry (`EgressGateway` in `HttpProvider`, before retry/HTTP for all four protocols and stream/complete). It is disabled by default; when enabled it redacts only outbound JSON body string values, never rewrites local history, does not rehydrate placeholders, and derives deterministic HMAC placeholders from salt + policy fingerprint (rules/literal terms/allowlist/format/matching/builtin version) + session scope hash + kind + value. Repeated calls, retries, reloads, host restarts and processes must produce byte-identical requests; appending messages must preserve old serialized prefix bytes; existing placeholders are protected from re-redaction; policy changes explicitly change fingerprint/prefix and retain old mappings.
- `/agent/model` declares `import /common/storage 1 optional` and writes the egress registry only under `/agent/model` keys `egress/v1/policy/...`, `egress/v1/map/...`, `egress/v1/claim/...`; grant `clevis grant agent-model /common/storage` only when egress is enabled. Storage metadata stores only salted fingerprints, placeholders, kind/policy/scope metadata and salt (never plaintext or headers). Registry init is lazy for host startup; enabled + storage unavailable must fail explicitly (`egress_failed` / `EGRESS_FAILED`), never fall back to random/temporary mappings. No eviction/TTL; collisions detected via secondary digest and placeholder claims; old policy namespaces are retained.
