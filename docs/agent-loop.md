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
- Tools resolves every target against the latest `/agent/ui` snapshot.
- Unknown tools, missing targets, disabled elements and allowlist violations fail closed.
- Typing and risky click IDs require `confirmed: true`; the default RPC path is deny.
- Banana receives events before/after each action and owns visual timing independently.

## Context compaction

- `/agent/context` stores one record per session through `/common/storage` at path `/agent/context`; sequences are per session and survive plugin reload/restart.
- When retained entries exceed the default 24-entry or 8192-character threshold, the oldest entries are compacted into a deterministic `extractive-v1` summary while keeping the newest 8 entries. The summary records its covered sequence range and entry count, and is returned as metadata plus a synthetic `system` entry.
- `compact` allows manual compaction; `append_once` uses a `request_id` for idempotent retries. No provider SDK or Agent orchestration is involved.

## UI path

There is no standalone GPUI application. Banana publishes a declarative surface through `/ui/bridge`; the existing `/ui/render/r-gpui` renders it. The runtime/model/tools plugins never import GPUI.
