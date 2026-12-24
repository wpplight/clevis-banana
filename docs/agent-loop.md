# Agent loop

`/agent/runtime` runs a real synchronous multi-turn Agent loop as a thin plugin adapter (RPC ports) over the pure-Rust `agent-runtime` core. Each `run` call alternates model turns and tool executions over `/agent/context`, `/agent/model` and `/agent/tools`, emitting `/ui/agent-banana-state` events and returning a structured `RunResponse`:

```text
validate RunRequest (session_id, goal, max_steps, timeout_ms, preset, resume, cancel_pending)
  -> /agent/context history (session isolated, includes compaction summary)
  -> non-resume: append CONFIRMATION_CANCELLED for abandoned pending calls, append user goal
  -> resume + cancel_pending: append CONFIRMATION_CANCELLED per pending call, emit Failed -> cancelled
  -> emit Thinking
  -> resume with pending calls: execute them with request.confirmed
  -> loop:
       /agent/tools list(session_id, preset) -> tools + UI elements snapshot
       /agent/context history
       /agent/model run ChatRequest(messages, tools, session_id, preset)
       -> tool_calls?  no: non-empty text -> append assistant answer -> emit Idle -> completed
                       yes: append assistant tool_calls entry -> execute each call in order
                            /agent/tools execute(name, arguments, confirmed, session_id, preset, remaining timeout)
                            -> success: append Tool(result JSON) -> next call / next model turn
                            -> CONFIRMATION_REQUIRED: pause, no tool result, pending_confirmation
                            -> other error: append Tool(error JSON), stop with denied/cancelled/timeout/error
  -> max_steps / timeout / cancel -> resumable structured status
```

## Request and response contract

`POST /agent/runtime run` accepts `RunRequest` (`deny_unknown_fields`):

| Field | Default | Meaning |
| --- | --- | --- |
| `session_id` | required | Non-empty, `<= 256` bytes; scopes history, tools and events |
| `goal` | `""` | Required (non-empty) when `resume=false`; may be empty on `resume=true` (falls back to the last user entry in history) |
| `confirmed` | `false` | Passed to every `/agent/tools execute` in this run; never auto-set by runtime |
| `preset` | `normal` | `normal` or `banana`; `banana` is only accepted when `session_id == "banana-singleton"` |
| `max_steps` | `null` | Overrides config `max_steps` for this run; must be `> 0` |
| `timeout_ms` | `null` | Overrides config `timeout_ms` for this run; must be `> 0` |
| `resume` | `false` | Continue the session's pending tool calls / next step without appending the user goal again |
| `cancel_pending` | `false` | Requires `resume=true`; cancels the session's pending calls (`CONFIRMATION_CANCELLED`, no tool execution) instead of resuming them |

Plugin config accepts `{"max_steps": N, "timeout_ms": T}` (both `> 0`; defaults `8` and `120000`). Request fields override config per call. `steps` counts model requests. A deadline covers the whole run; each tool call receives the remaining budget (`remaining_ms.max(1)`).

`RunResponse` keeps `session_id`, `goal`, `rationale`, `actions`, `events` and adds:

| Field | Meaning |
| --- | --- |
| `preset` | Effective preset |
| `status` | `completed`, `awaiting_confirmation`, `denied`, `error`, `max_steps`, `timeout` or `cancelled` |
| `answer` | Final assistant text on `completed` |
| `steps` | Model requests performed in this run |
| `pending_confirmation` | Calls awaiting approval (`id`, `name`, `arguments`, optional `reason`) on `awaiting_confirmation`; may also list unexecuted calls on other stops |
| `error` | `RuntimeFailure { code, message, tool?, retryable }` on any non-`completed` status |
| `resumable` | Whether a follow-up `resume=true` call can continue the same session |

### Status table

| Status | Error code(s) | Context effect | Resumable |
| --- | --- | --- | --- |
| `completed` | — | Assistant final answer appended, `Idle` emitted | `false` |
| `awaiting_confirmation` | `CONFIRMATION_REQUIRED` (`tool` set) | Nothing appended for the blocked call; assistant `tool_calls` entry remains | `true` |
| `denied` | `TOOL_NOT_ALLOWED`, `DENIED`, `PERMISSION_DENIED` | Structured `{"ok":false,"error":{"code","message"}}` tool entry (`is_error=true`) | `true` |
| `cancelled` | `CANCELLED` | No tool entry when interrupted/skipped before execution; a tool that itself returns `CANCELLED` appends a structured error entry; `cancel_pending` appends a `CONFIRMATION_CANCELLED` error entry per pending call | `true` |
| `timeout` | `TIMEOUT` | No tool entry when the run deadline interrupts/skips a call; a tool/adapter that returns `TIMEOUT` appends a structured error entry | `true` |
| `error` | `EMPTY_RESPONSE`, `UNSUPPORTED`, `ELEMENT_NOT_FOUND`, `INVALID_ARGUMENTS`, `GATEWAY_UNAVAILABLE`, model/port errors (`CONFLICT` is returned before ports are touched) | Tool errors append a structured error entry; model errors append nothing | `true` (validation errors: `false`) |
| `max_steps` | `MAX_STEPS` | Stops before the next model request | `true` |

Request validation failures return `status=error` with `retryable=false`, `resumable=false`, empty `events`, and do not call any port: `INVALID_CONFIG` (bad plugin config), `BAD_REQUEST` (empty/`>256` byte `session_id`, empty `goal` when `resume=false`, zero `max_steps`/`timeout_ms`, overflowed timeout, or `cancel_pending=true` without `resume=true`), and `denied`/`TOOL_NOT_ALLOWED` for `preset=banana` on any session other than `banana-singleton`. `INVALID_RESUME` (`error`, not resumable) is returned when `resume=true` has no pending tool calls and the session is empty or its last entry is not `User`/`Tool`, and when `resume=true, cancel_pending=true` has no pending calls. Failures after validation emit `Failed { error: "CODE: message" }`. A Banana event dispatch failure aborts the RPC with `BANANA_EVENT_ERROR`.

## Confirmation and resume

- Tool calls run in model order with the request's `confirmed` flag. When `/agent/tools` returns `CONFIRMATION_REQUIRED`, runtime does **not** automatically confirm and does **not** write a tool result: it immediately returns `status=awaiting_confirmation`, `error { tool, code: CONFIRMATION_REQUIRED, retryable: true }`, `pending_confirmation` with the blocked and remaining calls (each with the tool's reason), `resumable=true`. The assistant `tool_calls` entry stays in context so the pause is replayable.
- The user confirms by calling `run` again on the same `session_id` with `{"resume":true,"confirmed":true}` (goal may be empty). Runtime reloads history, recomputes uncompleted calls from the trailing assistant `tool_calls` entry, executes them with `confirmed=true`, then continues the normal model loop. If `resume=true` is sent with `confirmed=false`, the same call pauses again.
- The user (or the Banana chat `Cancel` button) can abandon pending calls with `{"resume":true,"confirmed":false,"cancel_pending":true}`. For each pending call in order runtime appends a `Tool` context entry (`is_error=true`, content `{"ok":false,"error":{"code":"CONFIRMATION_CANCELLED","message":"pending tool call cancelled by user confirmation"}}`) without executing any tool, then returns `status=cancelled`, `error { code:"CANCELLED", message:"confirmation cancelled by user", retryable:true }`, `resumable=true`, `pending_confirmation=null`, and emits `Failed` (no `Thinking`). The session can start a new message or continue normally afterward. With no pending calls this returns `INVALID_RESUME` (`error`, not resumable, emits `Failed`).
- A new non-resume goal on a session with unexecuted calls first appends a `Tool` entry per abandoned call with `CONFIRMATION_CANCELLED` (`is_error=true`), then appends the new `User` goal. This keeps the tool-call transcript valid.
- After a model error, timeout, cancellation, `max_steps`, or empty response, a `resume=true` call does not append the user goal again; it simply continues from the retained history when the last role is `User` or `Tool` (or pending calls exist).

## Session, preset and context metadata

- `preset` is propagated to every `/agent/tools list`/`execute` call and embedded in the model system prompt (`Session: ...`, `Preset: ...`, available tools, UI elements JSON). `normal` exposes the six UI tools; `banana` adds `clevis.discover/describe/invoke`. Tools still enforces scope: a normal-session model asking for `clevis.*` fails with `TOOL_NOT_ALLOWED` (runtime maps it to `denied`). Only `session_id == "banana-singleton"` may request `preset=banana`; `/agent/workspace` persists this fixed singleton (`singleton_register`/`singleton_get`, `preset: banana`, no workspace) and the `/ui/agent-banana` coordinator ensures it on startup/reload, while runtime still enforces the id convention. Normal sessions created through `/agent/workspace` must belong to an existing workspace and use `preset: normal`; the desktop resident window and final Banana art are not implemented yet.
- Context entries written by runtime carry optional metadata: `preset`, `name`, `tool_call_id`, `tool_calls` (assistant tool calls) and `is_error`. Tool success entries store the serialized `ToolResult` JSON (`is_error=false`); tool failures store `{"ok":false,"error":{"code","message"}}` (`is_error=true`). Legacy context records without metadata deserialize with `None`.
- History is read/written only through `/agent/context`, which is the sole session-history persistence; runtime keeps no extra session state and is isolated per `session_id`. All session data is isolated per session (normal sessions start with empty history and never see `banana-singleton` history). Compaction summaries are returned as synthetic `System` entries and replayed to the model.
- All `AgentEvent` variants (`Thinking`, `Flying`, `Acting`, `Idle`, `Failed`) carry optional `session_id` and `preset` (legacy events default to `None`/`normal`). Runtime emits `Thinking` at start, `Flying` only when a UI target has bounds in the fresh snapshot, `Acting` before each recognized UI action (or a label for `clevis.*` calls), `Idle` on completion and `Failed` on error, dispatching to `/ui/agent-banana-state` (the `/ui/agent-banana` coordinator exposes a compatible `event` RPC and forwards to the state plugin). The state plugin's worker records and reports the last event's `session_id`/`preset` in its status.

## Model path and mock behavior

Runtime calls `/agent/model run` with a `ChatRequest` built from context entries (native `system`/`user`/`assistant` text, assistant `tool_calls`, `tool` results with `is_error`), the scoped tool definitions and `session_id`/`preset` metadata. The model may answer with native `tool_calls`; if it returns plain text containing a JSON `Plan` (optionally fenced), runtime synthesizes `plan_call_N` tool calls as a fallback. `/agent/model complete` with the typed `ModelRequest -> ModelResponse / Plan` contract is retained for compatibility and other callers.

`MockProvider` is deterministic and supports the loop: with no tools, `ChatProvider::complete` returns `mock: {last_user}`; with tools and a trailing `User` message it returns one tool call `mock_call_1` chosen from the goal text (`type` -> `type`, `click`/`fly` -> `click`, `scroll` -> `scroll`, otherwise `list`; if that tool is absent it falls back to `tools[0]` with `{}`); with tools and a trailing `Tool` message it returns `mock: completed`. `LlmProvider::complete` still maps goal keywords to a fixed `Plan` and is unchanged. See [model-providers.md](model-providers.md).

Prefix consistency: the workspace/coordinator code adds no dynamic data to the model system prompt and never modifies existing history; a Banana chat submission goes through the same `RunRequest` path and only appends new user/assistant/tool entries at the context tail, while the tool catalog remains an immutable registry with stable per-preset filtering (`normal` 6 / `banana` 9). The existing runtime system prompt still contains the current UI elements snapshot and tool names on every turn (existing layout; no prefix epoch/stable serialization refactor yet), so the runtime does not strictly guarantee a frozen prefix. A follow-up should freeze system+tools per session/epoch, append dynamic context only at the tail and add `prefix_hash` tests. This round's chat/workspace work introduces no new prefix-breaking design.

## Bounds, cancellation and limits

- `max_steps` stops with `status=max_steps` (`MAX_STEPS`) before issuing another model request; `timeout_ms` stops with `status=timeout` (`TIMEOUT`) when the deadline passes at step, call or post-call checks. `cancel` stops with `status=cancelled` (`CANCELLED`). All three are `resumable=true` and return the remaining pending calls if any.
- `POST /agent/runtime cancel` accepts `CancelRequest { session_id? }` (empty payload or absent/`null` `session_id` cancels all active runs in this process) and returns `CancelResponse { cancelled, session_id?, active_runs }`.
- Cancellation and timeout are cooperative: runtime checks the cancel flag and deadline before/after each blocking RPC and between tool calls. It cannot preempt an in-flight synchronous model HTTP call or tool call; cancellation/timeout is observed only after that call returns (the tool call also receives the remaining `timeout_ms`).
- Runtime manifest uses `concurrency 2` and a process-local shared active-run registry: a second `run` for a session already running returns `status=error`, code `CONFLICT`, `resumable=true` without starting work. `status` returns `RuntimeStatus { plugin:"agent-runtime", mode:"agent_loop", last_goal, max_steps, timeout_ms }`; `last_goal` is shared across plugin instances in the same process.
- Runtime is synchronous/non-streaming; it does not implement context storage, model SDKs, provider retries or tool policy. There is no cross-process isolation and no OS-level floating Banana window: the Super Banana entry and chat columns render inside the current Clevis single window (`banana.home.sidebar`/`banana.home`/`banana.home.context` + `banana.agent` overlay on the home canvas and `banana.panel` in settings); approved `assets/banana/banana.svg`/`banana.png` artwork renders inline through the unmerged Clevis UI capability nodes (path deps in `Cargo.toml` must be aligned to the merged rev). `/agent/workspace` persists the fixed `banana-singleton` and workspace/session records but only stores directory path strings (no filesystem access). Upstream still lacks scroll/drag/bounds RPCs, so `/agent/ui` maps `type_text` (preserving `ELEMENT_NOT_EDITABLE`) and returns `UNSUPPORTED` for `scroll`/`drag`; `clevis.*` still returns `GATEWAY_UNAVAILABLE` unless `plugins/common/clevis-gateway` is loaded and granted; tools audit stays in host state; mock-host e2e uses deterministic providers while `scripts/e2e-magpie-chat.sh` exercises a real model through a reachable local magpie gateway with isolated host config and no stored/printed credentials.

## Tool scope and preset

`/agent/tools` exposes `normal` (six UI tools) or `banana` (nine tools, adding `clevis.discover`, `clevis.describe`, `clevis.invoke`). Runtime passes `session_id`/`preset` to `list` and `execute` and enforces the `banana-singleton` constraint before any port call. `clevis.invoke` always requires `confirmed=true` and gateway grant enforcement; `clevis.*` calls fail explicitly with `GATEWAY_UNAVAILABLE` when no `/common/clevis-gateway` provider is loaded (pinned Clevis now includes the trusted gateway plugin). See [agent-tools.md](agent-tools.md).

## Context compaction

- `/agent/context` stores one record per session through `/common/storage` at path `/agent/context`; sequences are per session and survive plugin reload/restart.
- When retained entries exceed the default 24-entry or 8192-character threshold, the oldest entries are compacted into a deterministic `extractive-v1` summary while keeping the newest 8 entries. The summary records its covered sequence range and entry count, and is returned as metadata plus a synthetic `system` entry.
- `compact` allows manual compaction; `append_once` uses a `request_id` for idempotent retries. No provider SDK or Agent orchestration is involved.

## UI path

There is no standalone GPUI application. Banana publishes a declarative surface through `/ui/bridge`; the existing `/ui/render/r-gpui` renders it. `/ui/agent-banana-state` (no imports) owns the mascot state machine and cubic tween in real time; `/ui/agent-banana` is the chat coordinator/panel publisher whose worker re-publishes only when chat state or bridge error changes plus a bounded startup heartbeat (300 ms interval, up to 900 ms, stopped after the first UI action; not the 30 Hz flight tween). `/agent/ui` defaults to the real r-gpui adapter (`snapshot`/`click`/`type_text`/`screenshot`) and retains the memory adapter for tests; `scroll/drag` report typed `UNSUPPORTED` (scroll/drag/bounds still absent upstream) and `/agent/tools` passes codes through unchanged. The runtime/model/tools/workspace plugins never import GPUI.

## Tests and e2e

```bash
cargo fmt --check
cargo check --workspace
cargo test --workspace
cargo build --release --workspace
clevis rpc check plugins/agent/runtime
clevis rpc check .
./scripts/e2e-runtime.sh
./scripts/e2e-workspace-chat.sh
```

`agent-runtime` unit tests cover the multi-turn mock loop, confirmation pause/resume (including partial batches), `cancel_pending` (BAD_REQUEST without resume, INVALID_RESUME without pending calls, `CONFIRMATION_CANCELLED` tool entries + `cancelled`/`CANCELLED` response + resumable follow-up), replay of tool calls into the next model request, missing-target denials, normal-scope `clevis.*` denial, `banana-singleton` gating, session isolation, `max_steps`, timeout, cancellation, resumable model errors without duplicating the user goal, new-goal abandonment, JSON-plan fallback and request validation. `scripts/e2e-runtime.sh` runs a real Clevis host with a mock HTTP model provider end to end: multi-turn tool calls, confirmation pause/resume, preset filtering, session isolation, provider retry, timeout, cancellation and history persistence across restart (no real external LLM API is called). `scripts/e2e-workspace-chat.sh` covers workspace persistence and the Banana chat entry (submit, confirm, cancel with `cancel_pending`, context restore, host restart).