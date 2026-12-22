# Agent loop

The first implementation is synchronous and mock-first:

```text
context.history + tools.list -> model.complete -> runtime events -> tools.execute -> context.append -> banana.Idle
```

## Provider boundary

`LlmProvider::complete(&ModelRequest)` and `LlmProvider::stream(&ModelRequest)` are the only model-facing traits. A production provider can call any LLM, but it must return the typed `ModelResponse`/`Plan`; free-form shell strings are not representable.

`MockProvider` deterministically maps goals containing `click`, `type`, `scroll` to fixed plans and otherwise returns `list`.

## Runtime bounds

- Runtime is a thin orchestrator; it does not implement context storage, model SDKs or tool policy.
- Tools resolves every UI target against the latest `/agent/ui` snapshot; argument schema validation runs before any adapter call.
- Unknown tools, missing targets, disabled elements, out-of-scope tools and allowlist violations fail closed.
- Typing and risky click IDs require `confirmed: true`; unconfirmed calls return `CONFIRMATION_REQUIRED` rather than a generic error. Denials are not bypassable by confirmation.
- `/agent/tools` records an audit event for every execute attempt (caller, session/preset, tool, target, outcome, error/result), queryable via `/agent/tools audit`.
- Banana receives events before/after each action and owns visual timing independently.

## Tool scope and preset

`/agent/tools` supports per-session scope: `normal` (default) exposes only the
six UI tools; `banana` additionally exposes `clevis.discover`,
`clevis.describe` and `clevis.invoke`. The legacy `ToolCall` payload defaults to
`normal`; `ToolExecuteRequest` adds optional `session_id`, `preset` and
`timeout_ms`. Wiring the desktop Banana singleton session's preset through
runtime/model is follow-up work; tools-side scoping, schemas, confirmation and
audit are implemented now.

`clevis.invoke` requires `confirmed=true` and Clevis grant approval enforced by
the controlled `ClevisGateway` (optional `/common/clevis-gateway` import).
Read-only discover/describe execute directly. When the upstream gateway is not
available, all three fail explicitly with `GATEWAY_UNAVAILABLE`; no fake
success is returned. See [agent-tools.md](agent-tools.md).

## Context compaction

- `/agent/context` stores one record per session through `/common/storage` at path `/agent/context`; sequences are per session and survive plugin reload/restart.
- When retained entries exceed the default 24-entry or 8192-character threshold, the oldest entries are compacted into a deterministic `extractive-v1` summary while keeping the newest 8 entries. The summary records its covered sequence range and entry count, and is returned as metadata plus a synthetic `system` entry.
- `compact` allows manual compaction; `append_once` uses a `request_id` for idempotent retries. No provider SDK or Agent orchestration is involved.

## UI path

There is no standalone GPUI application. Banana publishes a declarative surface through `/ui/bridge`; the existing `/ui/render/r-gpui` renders it. `/agent/ui` defaults to the real r-gpui adapter (snapshot/click/screenshot) and retains the memory adapter for tests; `type/scroll/drag` report typed `UNSUPPORTED` until r-gpui exposes matching RPCs and `/agent/tools` passes that code through unchanged. The runtime/model/tools plugins never import GPUI.
