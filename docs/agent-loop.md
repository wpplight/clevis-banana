# Agent loop

The first implementation is synchronous and mock-first:

```text
context.history + tools.list -> model.complete -> runtime events -> tools.execute -> context.append -> banana.Idle
```

## Provider boundary

`/agent/runtime` still sees only `LlmProvider::complete(&ModelRequest)` / `LlmProvider::stream(&ModelRequest)` and the typed `ModelResponse` / `Plan`; free-form shell strings are not representable. Inside `agent-model`, real providers implement the provider-neutral `ChatProvider` (`complete` / `stream` over `ChatRequest` / `ChatResponse` / `StreamEvent`) and are wrapped by `ProviderLlmAdapter` for the typed plan contract.

The plugin config selects provider routes (`kind`, `base_url`, `api_key_env`/`api_key`, `model`, `headers`, timeouts, retry, defaults, compat, `extra_body`, `model_capabilities`, `egress`). Empty config defaults to the deterministic `MockProvider`. The four implemented wire protocols are OpenAI-compatible Chat Completions, OpenAI Responses, Anthropic Messages and Google Gemini; keys are read from environment variables or config and never hardcoded. Streaming, timeout, retry, cancellation, usage and error mapping live in `/agent/model`; model discovery (`discover`) probes model-list endpoints without inference calls, merges list/catalog/override capabilities, and lets a route load without a selected model so selection can happen first. When `egress.enabled` is true, the single pre-send `EgressGateway` redacts outbound JSON request body strings for all four protocols and retries using deterministic policy/session-scoped placeholders backed by a `/common/storage` registry at `/agent/model`; local history is not rewritten and placeholders are not rehydrated. See [Model providers](model-providers.md).

`MockProvider` deterministically maps goals containing `click`, `type`, `scroll` to fixed plans and otherwise returns `list`.

## Runtime bounds

- Runtime is a thin orchestrator; it does not implement context storage, model SDKs or tool policy.
- Tools resolves every target against the latest `/agent/ui` snapshot.
- Unknown tools, missing targets, disabled elements and allowlist violations fail closed.
- Typing and risky click IDs require `confirmed: true`; the default RPC path is deny.
- Banana receives events before/after each action and owns visual timing independently.

## UI path

There is no standalone GPUI application. Banana publishes a declarative surface through `/ui/bridge`; the existing `/ui/render/r-gpui` renders it. The runtime/model/tools plugins never import GPUI.
