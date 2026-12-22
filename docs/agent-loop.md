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

## UI path

There is no standalone GPUI application. Banana publishes a declarative surface through `/ui/bridge`; the existing `/ui/render/r-gpui` renders it. The runtime/model/tools plugins never import GPUI.
