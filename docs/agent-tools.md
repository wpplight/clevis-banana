# /agent/tools

## Boundary

`/agent/tools` owns the closed tool catalog, per-preset/session scope filtering,
argument schema validation, allowlist and confirmation policy, stable error
mapping, timeout/cancel checks and audit. It does not plan model calls, own
agent orchestration, render UI or call undeclared Clevis interfaces.

- Core crate `crates/agent-tools`: `ToolRegistry`, `SafetyPolicy`,
  `ClevisGateway` port, schema validator, audit ring and typed `ToolError`.
- Plugin wrapper `plugins/agent/tools`: adapts Clevis RPC payloads, reads the
  real caller identity (`HostContext::caller_id` / `caller_mount`), implements
  the UI adapter over the declared `/agent/ui` import and the gateway adapter
  over the optional `/common/clevis-gateway` import, and persists audit history
  through host state.
- No GPUI or other plugin implementation types are linked. Cross-plugin calls
  go through declared interfaces only.

## Closed catalog and schemas

The built-in catalog is immutable; `/agent/tools register` only accepts an
identical copy of a built-in schema (idempotent) and rejects adding tools or
changing schema/risk with `REGISTRATION_DENIED`.

| Tool | Risk | Arguments schema |
| --- | --- | --- |
| `list` | safe | `{}` |
| `click` | navigate | required `target: string(1..512)` |
| `type` | mutating | required `target`, `text: string(<=4096)` |
| `scroll` | navigate | required `target`, `delta: rect {x,y,width,height}` |
| `drag` | navigate | required `target`, `to: rect {x,y,width,height}` |
| `screenshot` | safe | `{}` |
| `clevis.discover` | safe | optional `query: string(1..256)` |
| `clevis.describe` | safe | required `service`, optional `method` |
| `clevis.invoke` | mutating | required `service`, `method`, optional any-JSON `payload` (defaults to `{}`) |

Every schema validates `type`, `required`, `properties`,
`additionalProperties`, `minLength`/`maxLength`, numeric bounds and the
rectangle/object shapes used by the catalog. Errors return `INVALID_ARGUMENTS`
with a path such as `arguments.delta.height: missing required field` before any
UI or gateway call runs.

Top-level null-valued fields are treated as absent during validation. This
keeps legacy `AgentAction::arguments()` payloads (all four fields present,
unused ones null) compatible with the compact schemas without loosening
required-field checks.

## Preset / session scope

`AgentPreset` is `normal` (default) or `banana`.

- `/agent/tools list` accepts `{"session_id": "...", "preset": "normal"|"banana"}`;
  `{}` defaults to an unscoped normal session.
- Tool schemas are filtered by preset: `normal` sees only the six UI tools;
  `banana` sees the six UI tools plus `clevis.discover`, `clevis.describe`
  and `clevis.invoke`. The gateway tools are never exposed globally.
- `/agent/tools execute` accepts `ToolExecuteRequest`: the legacy
  `ToolCall` fields (`name`, `arguments`, `confirmed`) plus optional
  `session_id`, `preset` and `timeout_ms`. `ToolCall` itself is unchanged so
  existing runtime producers remain source-compatible.
- Executing a known tool outside the request preset fails closed with
  `TOOL_NOT_ALLOWED` and an audit `denied` record.
- `/agent/runtime` now passes `session_id` and `preset` from `RunRequest` on
  every `/agent/tools list` and `/agent/tools execute` call; normal sessions
  (the default) only ever receive the six UI tools, and a model requesting
  `clevis.*` there is denied with `TOOL_NOT_ALLOWED` (runtime status `denied`).
  Runtime also enforces the fixed singleton rule before calling tools:
  `preset=banana` is accepted only for `session_id == "banana-singleton"`;
  any other session returns a structured denial without port calls. The
  fixed `banana-singleton` is registered persistently by `/agent/workspace`
  (`singleton_register`), and normal sessions created through
  `/agent/workspace` cannot request `preset: banana`.

## Policy and confirmation

Default UI policy:

1. `list` and `screenshot` are observation actions and allowed without target.
2. Every other UI action requires an allowlisted target (`banana.` or
   `demo.` prefix) that exists in the fresh snapshot and is not disabled.
3. Typing and click/action targets containing `submit`, `send`, `publish`,
   `delete`, `remove`, `pay` or `confirm` (case-insensitive) require
   confirmation.
4. `confirmed=false` on a confirmation-required call returns the stable RPC
   error code `CONFIRMATION_REQUIRED` and audit outcome `needs_confirmation`;
   the adapter is not called. `confirmed=true` cannot override an allowlist
   denial or a disabled/missing target.
5. Banana gateway tools: `clevis.discover` and `clevis.describe` are read-only
   and run directly; `clevis.invoke` always requires `confirmed=true`
   (`CONFIRMATION_REQUIRED` otherwise). Grant enforcement for the invoked target
   is owned by the controlled `ClevisGateway`/host and surfaces as
   `PERMISSION_DENIED`; tools never bypass or fake that check.

## Execution pipeline

```text
/agent/tools execute
  -> closed catalog + preset visibility
  -> argument schema validation
  -> cancellation/deadline check
  -> UI tools: /agent/ui snapshot/click/type_text/scroll/drag/screenshot
  -> banana clevis.* tools: ClevisGateway over optional /common/clevis-gateway
  -> ToolResult + audit event
```

UI results carry real data instead of a placeholder:

- `list`: `{action, count, elements}` from `/agent/ui snapshot`
- `click`: `{action, target, clicked}`; `ToolResult.target` is the element
  center when bounds are available (r-gpui currently has no bounds, so `null`)
- `type`: `{action, target, text_len}` (text is not echoed in result or audit;
  the text is written through `/agent/ui type_text` into a `text_input`
  element, and non-editable targets fail with `ELEMENT_NOT_EDITABLE`)
- `scroll`: `{action, target, delta}`; `drag`: `{action, target, to}`
- `screenshot`: `{action, format:"png", width, height, bytes_len}`

`/agent/tools` maps `type` through `/agent/ui type_text` to r-gpui's
`type_text` RPC, so confirmed typing into `banana.input` really updates its
value; a button target fails with `ELEMENT_NOT_EDITABLE`. `scroll`/`drag`
still validate the target and return the same `UNSUPPORTED` code/error end to
end (no scroll/drag/bounds RPC upstream) rather than reporting success. If
`/agent/ui` itself reports `TIMEOUT`, `CANCELLED`, `ELEMENT_NOT_FOUND`,
`ELEMENT_DISABLED`, `ELEMENT_NOT_EDITABLE`, `AMBIGUOUS_ELEMENT`,
`PERMISSION_DENIED`, `UNAVAILABLE`, `RENDERER_ERROR`, `INVALID_RESPONSE` or
`IO_ERROR`, the tool layer preserves that code.

## Error codes

| Source | Tool/RPC code |
| --- | --- |
| Catalog/scope | `UNKNOWN_TOOL`, `TOOL_NOT_ALLOWED`, `REGISTRATION_DENIED` |
| Validation | `INVALID_ARGUMENTS` |
| Policy/approval | `DENIED`, `CONFIRMATION_REQUIRED` |
| Adapter/UI | `BAD_REQUEST`, `ELEMENT_NOT_FOUND`, `ELEMENT_DISABLED`, `ELEMENT_NOT_EDITABLE`, `AMBIGUOUS_ELEMENT`, `UNSUPPORTED`, `PERMISSION_DENIED`, `TIMEOUT`, `UNAVAILABLE`, `RENDERER_ERROR`, `INVALID_RESPONSE`, `IO_ERROR`, `UI_ERROR`, `CANCELLED` |
| Gateway | `GATEWAY_UNAVAILABLE`, `PERMISSION_DENIED`, `NOT_FOUND`, `TIMEOUT`, `CANCELLED`, `BAD_REQUEST`, `UNSUPPORTED`, or the gateway's uppercase error code |

## Timeout and cancellation

- `ToolExecuteRequest.timeout_ms` (optional, must be > 0) sets a deadline.
  The pipeline checks cancellation/deadline before each step, before dispatch
  and after an adapter/gateway call returns.
- A synchronous adapter call cannot be preempted in flight; if it overruns the
  deadline, the call returns `TIMEOUT` after the call returns and records an
  error audit event. r-gpui's own click timeout maps to `TIMEOUT`.
- `CancellationToken` in `agent-tools` allows embedders/tests to cancel
  cooperatively; a pre-cancelled call returns `CANCELLED` before side effects.
- A `CANCELLED` error from `/agent/ui` (host/task cancellation) is mapped to
  `CANCELLED` with the original message.

## Audit

Every `/agent/tools execute` attempt, including invalid arguments, unknown
tools, out-of-scope calls, denials, confirmation-required calls, adapter
errors, timeouts/cancellations and successes, appends a `ToolAuditEvent`:

`seq`, `timestamp_ms`, `caller_id`, `caller_mount`, `session_id`, `preset`,
`tool`, `target`, `confirmed`, `outcome` (`ok|needs_confirmation|denied|error`),
`error_code`, `error`, `result` (concise summary; typed text is not logged).

Audit is a bounded in-memory ring (last 500 events) and the plugin persists it
best-effort to host state key `agent.tools.audit.v1`, restoring it on creation.
Read it with:

```bash
clevis call /agent/tools audit --socket <authenticated-control.sock> \
  --payload '{"limit":100,"tool":"click","preset":"normal","outcome":"ok"}'
```

Query filters: `limit` (last N matching events, default 100), `tool`,
`session_id`, `preset`, `outcome`. `total` is the number of matching events
before the limit; `events` is chronological.

## ClevisGateway integration

`crates/agent-contracts/src/gateway.rs` defines serializable
`ClevisDiscover/Describe/Invoke` request/response descriptors.
`crates/agent-tools/src/gateway.rs` defines the `ClevisGateway` trait;
`plugins/agent/tools` declares an optional `/common/clevis-gateway 1` import
with `discover`, `describe` and `invoke` RPCs and implements the trait over
`HostContext::invoke`. When no provider exists, the host error is mapped to
`GATEWAY_UNAVAILABLE` with an explanatory message (never fake success).

Pinned Clevis `bfe8f5d` (HostApi v9) ships the trusted `/common/clevis-gateway 1`
provider and host-side interface catalogue/gateway plumbing:

- The host exposes read-only interface discovery (`interfaces_list` /
  `interfaces_describe`) plus gateway invoke and audit callbacks; the gateway
  checks the real caller id/mount, caller grants and manifest imports for the
  target, rejects self-invocation and system-boundary targets, supports
  typed/optional/bytes unary calls with timeout/cancellation, and audits
  metadata only.
- To enable banana-preset `clevis.*` tools, load `plugins/common/clevis-gateway`
  (from the pinned Clevis checkout) alongside the eight plugins and grant
  `clevis grant agent-tools /common/clevis-gateway`; no tools code change is
  needed. Without a loaded provider, calls fail explicitly with
  `GATEWAY_UNAVAILABLE`; without the grant the host returns `PERMISSION_DENIED`,
  which tools preserves.
- Ordinary plugins still cannot call undeclared interfaces; `/agent/tools` only
  uses the declared optional gateway import, while the trusted gateway enforces
  caller grants before forwarding.

Existing e2e suites that do not load the gateway provider continue to verify
the explicit `GATEWAY_UNAVAILABLE` path; contract details are in
[clevis-integration.md](clevis-integration.md) and Clevis
`doc/clevis-gateway.md`.

## Verification

```bash
cargo fmt --check
cargo check --workspace
cargo test --workspace
cargo build --release --workspace
clevis rpc check .
CLEVIS_ROOT=/path/to/clevis ./scripts/e2e-agent-ui.sh
./scripts/e2e-runtime.sh
./scripts/e2e-workspace-chat.sh
```

The e2e script verifies normal (6) vs banana (9) tool lists, schema presence,
click through `/agent/tools -> /agent/ui -> /ui/render/r-gpui` (Banana reaches
activating Super Banana direct chat via `banana.agent.entry`), `CONFIRMATION_REQUIRED` for unconfirmed type/clevis.invoke,
confirmed type into `banana.input` succeeding through real r-gpui `type_text`
while confirmed type into a button returns `ELEMENT_NOT_EDITABLE`,
`UNSUPPORTED` passthrough for scroll/drag, tools screenshot metadata,
`TOOL_NOT_ALLOWED` for normal-scope clevis tools, `GATEWAY_UNAVAILABLE` for
banana discover and confirmed invoke without a provider, and audit events with
caller/tool/target/outcome/error fields.

`scripts/e2e-runtime.sh` drives the full runtime loop on a real Clevis host with
a mock HTTP model provider: multi-turn tool calls, confirmation pause/resume,
preset filtering, session isolation, provider retry, timeout, cancellation and
history persistence across restart. It complements the direct `/agent/tools`
checks above by exercising the same registry through runtime scope propagation.
`scripts/e2e-workspace-chat.sh` exercises the same `type` tool through the
Banana chat confirm flow and the `CONFIRMATION_CANCELLED` cancel path.
