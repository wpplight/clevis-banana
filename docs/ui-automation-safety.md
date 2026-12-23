# UI automation safety boundary

## Closed capability set

`/agent/ui` exposes only:

- `snapshot`
- `click`
- `type_text`
- `scroll`
- `drag`
- `screenshot`

There is no shell, filesystem write, network, JavaScript evaluation or generic command method. `ActionKind` mirrors this set and rejects unknown JSON fields.

`/agent/tools` exposes the closed tool catalog:

- UI tools (all presets): `list`, `click`, `type`, `scroll`, `drag`, `screenshot`.
- Banana-preset tools only: `clevis.discover`, `clevis.describe`, `clevis.invoke`.

`/agent/tools register` only accepts an identical copy of a built-in schema; adding tools or changing schema/risk fails with `REGISTRATION_DENIED`.

## Policy

The default `/agent/tools` policy:

1. Allows observation actions (`list`, `screenshot`).
2. Requires a target for mutating/navigation actions (`click`, `type`, `scroll`, `drag`).
3. Requires the target to exist in the latest snapshot and not be disabled.
4. Allows only prefixes `banana.` and `demo.`.
5. Requires confirmation for typing and click/action targets containing `submit`, `send`, `publish`, `delete`, `remove`, `pay`, or `confirm` (case-insensitive).
6. `confirmed=false` on a confirmation-required call returns RPC error `CONFIRMATION_REQUIRED` and audit outcome `needs_confirmation` without calling the adapter. Denials are never overridden by `confirmed=true`.

RPC callers are default-deny. `/agent/runtime` passes `confirmed` from `RunRequest` to every tool call and additionally pauses on `CONFIRMATION_REQUIRED` instead of proceeding: it returns `status=awaiting_confirmation` with `pending_confirmation` and `resumable=true`, writes no tool result, and leaves the assistant `tool_calls` entry in context so the same session can resume with `resume=true, confirmed=true`. Runtime never auto-confirms and never retries a denial with confirmation. Binding approval cryptographically to one exact tool call and active turn remains follow-up work; the boolean is audited with each call.

### Preset and session scope

`/agent/tools list` and `execute` take optional `session_id` and `preset`
(`normal` default, `banana`). Normal sessions see only the six UI tools.
Only the Banana preset (the desktop Banana singleton session) sees the three
`clevis.*` tools. Executing a known `clevis.*` tool in a non-banana scope
returns `TOOL_NOT_ALLOWED`; the tools are never exposed globally.

`/agent/runtime` forwards `session_id` and `preset` from `RunRequest` to every
`list`/`execute` call. A normal session whose model requests any `clevis.*`
tool fails with `TOOL_NOT_ALLOWED`, which runtime reports as `status=denied`
and records as a structured tool error in context. The `banana` preset is only
accepted for `session_id == "banana-singleton"`; other sessions get a
structured `denied`/`TOOL_NOT_ALLOWED` response before any port is called.
Desktop singleton session registration and persistence UI are not implemented
yet, so this singleton id is a fixed convention.

Model-selected tools are executed sequentially with the remaining run timeout
budget. `CONFIRMATION_REQUIRED` pauses without auto-confirmation; denials
(`DENIED`, `TOOL_NOT_ALLOWED`, `PERMISSION_DENIED`), `CANCELLED` and `TIMEOUT`
map to runtime statuses `denied`/`cancelled`/`timeout`, while
`UNSUPPORTED`, `ELEMENT_NOT_FOUND`, `INVALID_ARGUMENTS` and
`GATEWAY_UNAVAILABLE` map to `error`. A tool-execution error other than the
pause is persisted as an `is_error=true` tool entry and surfaced as a
structured `RunResponse.error { code, message, tool, retryable }` with
`resumable=true`; cooperative timeout/cancellation observed between calls stops
without writing a tool entry.

`clevis.discover`/`clevis.describe` are read-only and run through the same
pipeline without confirmation. `clevis.invoke` always requires
`confirmed=true` (`CONFIRMATION_REQUIRED` otherwise) and must pass Clevis grant
enforcement plus audit in the controlled `ClevisGateway`/host
(`PERMISSION_DENIED` on refusal). Tools never bypass grant checks; pinned Clevis now provides the trusted
`/common/clevis-gateway` provider, so with it loaded and granted these calls use
its real-caller grant/import/system-boundary checks and audit, while without a
loaded/granted provider they fail explicitly with
`GATEWAY_UNAVAILABLE`/`PERMISSION_DENIED`.

### Audit

Every `/agent/tools execute` attempt records `seq`, `timestamp_ms`, `caller_id`,
`caller_mount`, `session_id`, `preset`, `tool`, `target`, `confirmed`,
`outcome` (`ok|needs_confirmation|denied|error`), `error_code`, `error` and a
concise `result` summary. Audit is a bounded 500-event ring persisted
best-effort under host state key `agent.tools.audit.v1` and queryable through
`/agent/tools audit` (filters: `limit`, `tool`, `session_id`, `preset`,
`outcome`).

## Adapters and errors

- Default `/agent/ui` adapter is the real r-gpui adapter over the declared optional `/ui/render/r-gpui` import; `{"adapter":"memory"}` selects `MemoryUiAdapter` for tests/fallback.
- `snapshot` calls r-gpui `elements`; contract `UiElement.id` uses the semantic `node_id` (e.g. `banana.demo_fly`), `bounds` is `None`, and selectors accept bare id/node id/label plus `#id`, `id:`, `node:`, `node_id:`, `label:` and `text:` forms.
- `click` resolves against a fresh snapshot (so stale elements fail before dispatch) and calls r-gpui `click` with the full renderer id. `screenshot` writes/reads/deletes a temporary PNG via r-gpui `screenshot`.
- Errors are typed (`AdapterErrorKind`) and mapped to stable RPC codes: `ELEMENT_NOT_FOUND`, `ELEMENT_DISABLED`, `AMBIGUOUS_ELEMENT`, `BAD_REQUEST`, `PERMISSION_DENIED`, `TIMEOUT`, `UNAVAILABLE`, `UNSUPPORTED`, `RENDERER_ERROR`, `INVALID_RESPONSE`, `IO_ERROR`, `CANCELLED`.
- Pinned r-gpui now exposes `type_text` and `clevis-ui` supports `text_input`, but this repository's `/agent/ui` adapter has not mapped `type_text` yet; `type_text`, `scroll` and `drag` validate the target then return `UNSUPPORTED` instead of faking success or adding an undeclared side channel. Upstream still lacks scroll/drag RPCs and element bounds. `/agent/tools` preserves that `UNSUPPORTED` code and message.
- Tool argument schema errors return `INVALID_ARGUMENTS` before any adapter call. `timeout_ms` (must be > 0) checks a deadline before/after pipeline steps; `CancellationToken` provides cooperative cancellation; `/agent/ui` `TIMEOUT`/`CANCELLED` are preserved. Synchronous adapter calls cannot be preempted mid-flight; runtime checks its own cancel flag/deadline at the same cooperative boundaries and maps results to structured `RunStatus` values.
- `/agent/runtime` itself never bypasses `/agent/tools`: it only lists scoped tools and executes model-chosen calls, surfaces structured statuses/errors, and pauses on confirmation. Cancellation (`/agent/runtime cancel`) is cooperative and can only be observed after an in-flight blocking model/tool call returns.
- Banana `clevis.*` tools use the optional declared import `/common/clevis-gateway`; pinned Clevis provides the trusted provider, and with it loaded and granted calls go through real-caller grant/import/system-boundary enforcement and audit, otherwise calls fail explicitly with `GATEWAY_UNAVAILABLE`/`PERMISSION_DENIED`. See [agent-tools.md](agent-tools.md).

## Trust caveat

Clevis NativeBackend loads trusted native code in-process. These checks protect against malformed or over-broad model plans; they do not sandbox a malicious plugin. Untrusted plugins must use a future Process/Wasm backend. The UI bridge validates declarative documents and ownership, but does not execute contributor scripts.
