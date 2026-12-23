# Agent loop

`/agent/runtime` runs a real synchronous multi-turn Agent loop as a thin plugin adapter (RPC ports) over the pure-Rust `agent-runtime` core. Each `run` call alternates model turns and tool executions over `/agent/context`, `/agent/model` and `/agent/tools`, emitting `/ui/agent-banana` events and returning a structured `RunResponse`:

```text
validate RunRequest (session_id, goal, max_steps, timeout_ms, preset)
  -> /agent/context history (session isolated, includes compaction summary)
  -> non-resume: append CONFIRMATION_CANCELLED for abandoned pending calls, append user goal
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
| `cancelled` | `CANCELLED` | No tool entry when interrupted/skipped before execution; a tool that itself returns `CANCELLED` appends a structured error entry | `true` |
| `timeout` | `TIMEOUT` | No tool entry when the run deadline interrupts/skips a call; a tool/adapter that returns `TIMEOUT` appends a structured error entry | `true` |
| `error` | `EMPTY_RESPONSE`, `UNSUPPORTED`, `ELEMENT_NOT_FOUND`, `INVALID_ARGUMENTS`, `GATEWAY_UNAVAILABLE`, model/port errors (`CONFLICT` is returned before ports are touched) | Tool errors append a structured error entry; model errors append nothing | `true` (validation errors: `false`) |
| `max_steps` | `MAX_STEPS` | Stops before the next model request | `true` |

Request validation failures return `status=error` with `retryable=false`, `resumable=false`, empty `events`, and do not call any port: `INVALID_CONFIG` (bad plugin config), `BAD_REQUEST` (empty/`>256` byte `session_id`, empty `goal` when `resume=false`, zero `max_steps`/`timeout_ms`, overflowed timeout), and `denied`/`TOOL_NOT_ALLOWED` for `preset=banana` on any session other than `banana-singleton`. `INVALID_RESUME` (`error`, not resumable) is returned when `resume=true` has no pending tool calls and the session is empty or its last entry is not `User`/`Tool`. Failures after validation emit `Failed { error: "CODE: message" }`. A Banana event dispatch failure aborts the RPC with `BANANA_EVENT_ERROR`.

## Confirmation and resume

- Tool calls run in model order with the request's `confirmed` flag. When `/agent/tools` returns `CONFIRMATION_REQUIRED`, runtime does **not** automatically confirm and does **not** write a tool result: it immediately returns `status=awaiting_confirmation`, `error { tool, code: CONFIRMATION_REQUIRED, retryable: true }`, `pending_confirmation` with the blocked and remaining calls (each with the tool's reason), `resumable=true`. The assistant `tool_calls` entry stays in context so the pause is replayable.
- The user confirms by calling `run` again on the same `session_id` with `{"resume":true,"confirmed":true}` (goal may be empty). Runtime reloads history, recomputes uncompleted calls from the trailing assistant `tool_calls` entry, executes them with `confirmed=true`, then continues the normal model loop. If `resume=true` is sent with `confirmed=false`, the same call pauses again.
- A new non-resume goal on a session with unexecuted calls first appends a `Tool` entry per abandoned call with `CONFIRMATION_CANCELLED` (`is_error=true`), then appends the new `User` goal. This keeps the tool-call transcript valid.
- After a model error, timeout, cancellation, `max_steps`, or empty response, a `resume=true` call does not append the user goal again; it simply continues from the retained history when the last role is `User` or `Tool` (or pending calls exist).

## Session, preset and context metadata

- `preset` is propagated to every `/agent/tools list`/`execute` call and embedded in the model system prompt (`Session: ...`, `Preset: ...`, available tools, UI elements JSON). `normal` exposes the six UI tools; `banana` adds `clevis.discover/describe/invoke`. Tools still enforces scope: a normal-session model asking for `clevis.*` fails with `TOOL_NOT_ALLOWED` (runtime maps it to `denied`). Only `session_id == "banana-singleton"` may request `preset=banana`; the desktop singleton session registration/UI is not implemented yet — this is a fixed convention.
- Context entries written by runtime carry optional metadata: `preset`, `name`, `tool_call_id`, `tool_calls` (assistant tool calls) and `is_error`. Tool success entries store the serialized `ToolResult` JSON (`is_error=false`); tool failures store `{"ok":false,"error":{"code","message"}}` (`is_error=true`). Legacy context records without metadata deserialize with `None`.
- History is read/written only through `/agent/context`, which is the sole session-history persistence; runtime keeps no extra session state and is isolated per `session_id`. Compaction summaries are returned as synthetic `System` entries and replayed to the model.
- All `AgentEvent` variants (`Thinking`, `Flying`, `Acting`, `Idle`, `Failed`) carry optional `session_id` and `preset` (legacy events default to `None`/`normal`). Runtime emits `Thinking` at start, `Flying` only when a UI target has bounds in the fresh snapshot, `Acting` before each recognized UI action (or a label for `clevis.*` calls), `Idle` on completion and `Failed` on error. Banana's worker records and reports the last event's `session_id`/`preset` in its status.

## Model path and mock behavior

Runtime calls `/agent/model run` with a `ChatRequest` built from context entries (native `system`/`user`/`assistant` text, assistant `tool_calls`, `tool` results with `is_error`), the scoped tool definitions and `session_id`/`preset` metadata. The model may answer with native `tool_calls`; if it returns plain text containing a JSON `Plan` (optionally fenced), runtime synthesizes `plan_call_N` tool calls as a fallback. `/agent/model complete` with the typed `ModelRequest -> ModelResponse / Plan` contract is retained for compatibility and other callers.

`MockProvider` is deterministic and supports the loop: with no tools, `ChatProvider::complete` returns `mock: {last_user}`; with tools and a trailing `User` message it returns one tool call `mock_call_1` chosen from the goal text (`type` -> `type`, `click`/`fly` -> `click`, `scroll` -> `scroll`, otherwise `list`; if that tool is absent it falls back to `tools[0]` with `{}`); with tools and a trailing `Tool` message it returns `mock: completed`. `LlmProvider::complete` still maps goal keywords to a fixed `Plan` and is unchanged. See [model-providers.md](model-providers.md).

## Bounds, cancellation and limits

- `max_steps` stops with `status=max_steps` (`MAX_STEPS`) before issuing another model request; `timeout_ms` stops with `status=timeout` (`TIMEOUT`) when the deadline passes at step, call or post-call checks. `cancel` stops with `status=cancelled` (`CANCELLED`). All three are `resumable=true` and return the remaining pending calls if any.
- `POST /agent/runtime cancel` accepts `CancelRequest { session_id? }` (empty payload or absent/`null` `session_id` cancels all active runs in this process) and returns `CancelResponse { cancelled, session_id?, active_runs }`.
- Cancellation and timeout are cooperative: runtime checks the cancel flag and deadline before/after each blocking RPC and between tool calls. It cannot preempt an in-flight synchronous model HTTP call or tool call; cancellation/timeout is observed only after that call returns (the tool call also receives the remaining `timeout_ms`).
- Runtime manifest uses `concurrency 2` and a process-local shared active-run registry: a second `run` for a session already running returns `status=error`, code `CONFLICT`, `resumable=true` without starting work. `status` returns `RuntimeStatus { plugin:"agent-runtime", mode:"agent_loop", last_goal, max_steps, timeout_ms }`; `last_goal` is shared across plugin instances in the same process.
- Runtime is synchronous/non-streaming; it does not implement context storage, model SDKs, provider retries or tool policy. There is no real desktop Banana singleton session/workspace UI and no cross-process isolation; pinned Clevis now provides the trusted `/common/clevis-gateway` provider and r-gpui `type_text`, so gateway-loaded e2e and `/agent/ui` type_text mapping are the next integration steps; without a loaded/granted gateway provider `clevis.*` still returns `GATEWAY_UNAVAILABLE`, and the adapter currently returns `UNSUPPORTED` for `type_text`/`scroll`/`drag` with scroll/drag/bounds still absent upstream.

## Tool scope and preset

`/agent/tools` exposes `normal` (six UI tools) or `banana` (nine tools, adding `clevis.discover`, `clevis.describe`, `clevis.invoke`). Runtime passes `session_id`/`preset` to `list` and `execute` and enforces the `banana-singleton` constraint before any port call. `clevis.invoke` always requires `confirmed=true` and gateway grant enforcement; `clevis.*` calls fail explicitly with `GATEWAY_UNAVAILABLE` when no `/common/clevis-gateway` provider is loaded (pinned Clevis now includes the trusted gateway plugin). See [agent-tools.md](agent-tools.md).

## Context compaction

- `/agent/context` stores one record per session through `/common/storage` at path `/agent/context`; sequences are per session and survive plugin reload/restart.
- When retained entries exceed the default 24-entry or 8192-character threshold, the oldest entries are compacted into a deterministic `extractive-v1` summary while keeping the newest 8 entries. The summary records its covered sequence range and entry count, and is returned as metadata plus a synthetic `system` entry.
- `compact` allows manual compaction; `append_once` uses a `request_id` for idempotent retries. No provider SDK or Agent orchestration is involved.

## UI path

There is no standalone GPUI application. Banana publishes a declarative surface through `/ui/bridge`; the existing `/ui/render/r-gpui` renders it. `/agent/ui` defaults to the real r-gpui adapter (snapshot/click/screenshot) and retains the memory adapter for tests; `type/scroll/drag` report typed `UNSUPPORTED` (pinned r-gpui now exposes `type_text`, not yet mapped by `/agent/ui`; scroll/drag still absent) and `/agent/tools` passes that code through unchanged. The runtime/model/tools plugins never import GPUI.

## Tests and e2e

```bash
cargo fmt --check
cargo check --workspace
cargo test --workspace
cargo build --release --workspace
clevis rpc check plugins/agent/runtime
./scripts/e2e-runtime.sh
```

`agent-runtime` unit tests cover the multi-turn mock loop, confirmation pause/resume (including partial batches), replay of tool calls into the next model request, missing-target denials, normal-scope `clevis.*` denial, `banana-singleton` gating, session isolation, `max_steps`, timeout, cancellation, resumable model errors without duplicating the user goal, new-goal abandonment, JSON-plan fallback and request validation. `scripts/e2e-runtime.sh` runs a real Clevis host with a mock HTTP model provider end to end: multi-turn tool calls, confirmation pause/resume, preset filtering, session isolation, provider retry, timeout, cancellation and history persistence across restart (no real external LLM API is called).