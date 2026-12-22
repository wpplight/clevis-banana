# /agent/ui r-gpui adapter

## Scope and boundary

`/agent/ui` remains a page-automation adapter only: it owns semantic element snapshots and the closed operation set (`snapshot/click/type_text/scroll/drag/screenshot`). It does not orchestrate agents, plan model calls, own tool policy or link GPUI. Cross-plugin traffic goes through declared Clevis interfaces.

- Core crate `crates/agent-ui` defines `UiAutomationAdapter`, typed `AdapterError`/`AdapterErrorKind`, the real `RpcUiAdapter<T: UiRendererTransport>`, and the test/fallback `MemoryUiAdapter`.
- Plugin wrapper `plugins/agent/ui` implements `UiRendererTransport` over `HostContext::invoke` and the declared import `/ui/render/r-gpui` (optional, so the plugin also loads in memory/test mode).
- Default adapter is `r-gpui` (config empty or `{"adapter":"r-gpui"}`). `{"adapter":"memory"}` selects `MemoryUiAdapter::demo()` for tests/fallback. `screenshot_dir` optionally overrides the temporary PNG directory.
- No workspace crate imports GPUI or `clevis-ui-gpui` types.

## Existing Clevis 898ec5e capabilities

`/ui/render/r-gpui` declares five RPCs: `screenshot(bytes) -> bytes`, `info(bytes) -> bytes`, `activate(bytes) -> bytes`, `elements(bytes) -> bytes`, `click(bytes) -> bytes`. `/ui/bridge` provides `publish/check/remove/sync/action` and routes UI action callbacks to `/ui/<owner>`.

| /agent/ui operation | Real r-gpui mapping |
| --- | --- |
| `snapshot` / `list` | `/ui/render/r-gpui elements` (`{}`) -> contract `UiElement` list |
| `click(target)` | resolve selector against fresh `elements`, then `click` with `{"id":"<renderer id>"}` |
| `screenshot` | `screenshot` with `{"out":"<temp png>"}`, read PNG bytes/size, delete temp file |
| `type_text`, `scroll`, `drag` | target is validated against `elements`, then returns `AdapterErrorKind::Unsupported` (no r-gpui v1 RPC exists) |

Why the gap: r-gpui v1 `InteractiveElement` rows expose `id`, `node_id`, `kind`, `label`, `action`, `payload`, `selected`, `disabled`, origin/slot metadata, but no bounds; the renderer has no input/scroll/drag RPC and no editable input node in `clevis-ui`. The adapter does not invent a side channel, X11 automation or fake success.

### Element ids and selectors

`elements` returns full renderer keys such as `remote:agent-banana/banana.panel:banana.demo_fly` or `local:shell.settings.orb`, plus the semantic `node_id`. The contract `UiElement.id` is the semantic `node_id` (falling back to the full id when empty), so `/agent/tools`' `banana.`/`demo.` allowlist and model targets keep matching. `bounds` is `None` because r-gpui v1 has no geometry.

Supported target selectors:

- bare value: exact full renderer `id`, then exact `node_id`, then exact `label`
- `#<id>` or `id:<id>`: exact full renderer id
- `node:<node_id>` or `node_id:<node_id>`: exact semantic node id
- `label:<text>` or `text:<text>`: exact label

Missing targets return `ELEMENT_NOT_FOUND`; disabled targets return `ELEMENT_DISABLED`; multiple matches return `AMBIGUOUS_ELEMENT` before any click RPC is sent.

## Error mapping

`RpcError` codes from Clevis/r-gpui map to typed `AdapterErrorKind` values and back to stable `/agent/ui` RPC codes:

- `PERMISSION_DENIED` -> `PermissionDenied` -> `PERMISSION_DENIED` (missing grant or manifest import)
- `TIMEOUT` / click `timed out ...` -> `Timeout` -> `TIMEOUT`
- `NOT_FOUND` / `UNAVAILABLE` -> `RendererUnavailable` -> `UNAVAILABLE`
- `CLICK_FAILED` unknown/disabled/timed-out variants -> `ElementNotFound`/`ElementDisabled`/`Timeout`
- `UNSUPPORTED` -> `Unsupported` -> `UNSUPPORTED`
- IO/parse failures -> `Io`/`InvalidResponse` -> `IO_ERROR`/`INVALID_RESPONSE`

`/agent/tools` consumes the same RPC payloads and response shapes (`{"elements":[...]}`, `{"ok":true}`, `Screenshot`), reuses `AdapterError::from_rpc` to preserve the kind, and exposes the closed catalog with per-preset scope, JSON schema validation, allowlist/confirmation policy, stable RPC error codes and audit. `UNSUPPORTED` from `type_text/scroll/drag` is passed through unchanged; a host/task `CANCELLED` error is mapped to `CANCELLED`. See [agent-tools.md](agent-tools.md).

## Minimal upstream extension needed for full coverage

To make `type/scroll/drag` real without changing this boundary, Clevis `/ui/render/r-gpui` would need additional declared RPCs, for example:

- `type_text(bytes)` payload `{"id":"<renderer id>","text":"..."}` (or a focused-input target)
- `scroll(bytes)` payload `{"id":<optional renderer id>,"delta":{"x":...,"y":...}}`
- `drag(bytes)` payload `{"id":"<renderer id>","to":{"x":...,"y":...}}`
- include `bounds:{x,y,width,height}` in `elements` output (also needed for coordinate targets and Banana flying).

Impact: r-gpui plugin manifest/provide + generated RPC/interface hash + `clevis-ui-gpui` interaction plumbing and tests; then `/agent/ui` can map those methods in `RpcUiAdapter` and remove the `Unsupported` branches. No Clevis checkout was modified for this task.

## Remote UI callback path fix

Root cause: `ui-bridge` computes callback paths as `/ui/<owner>` where `owner` is the calling plugin id (`agent-banana`), and its manifest import documents callbacks at `/ui/<plugin-id>`. Banana mounted `/agent/banana` and provided `ui_action` there, so `/ui/bridge action` invoked `/ui/agent-banana` and failed with `ACTION_UNAVAILABLE`.

Minimal clevis-banana-side fix: mount/provide Banana at `/ui/agent-banana` (plugin id stays `agent-banana`), change Runtime's declared import to `/ui/agent-banana`, regenerate RPC, and grant `agent-runtime /ui/agent-banana`. Accepted side effect: Banana's service path moves out of `/agent/**` to match the bridge convention; all other five plugins stay under `/agent/**`. Upstream alternative (not applied): let contributions declare a validated callback path or alias `/ui/<id>` to a provider-declared `ui_action`, which would let Banana stay under `/agent/banana`.

## Verification

Unit tests: `cargo test --workspace` covers snapshot mapping, selector resolution (id/node/label/ambiguous), missing/disabled errors, RPC error mapping, screenshot temp-file handling, unsupported capability errors, memory adapter recording, plugin config parsing and error-code mapping.

Real host + r-gpui carve-out: `./scripts/e2e-agent-ui.sh` (after `cargo build --release --workspace`) verifies:

- `/agent/ui snapshot` returns 22 elements including `banana.demo_fly` with `bounds: null`
- missing target -> `ELEMENT_NOT_FOUND`; `type_text` -> explicit `UNSUPPORTED`
- `/agent/tools list` (normal scope) sees the same elements and only the six UI tool schemas; `preset: banana` adds `clevis.discover/describe/invoke`
- `/agent/tools execute` click `banana.demo_fly` -> `/agent/ui` -> r-gpui click -> `/ui/bridge action` -> `/ui/agent-banana::ui_action`, Banana reaches (600, 178)
- unconfirmed type/clevis.invoke -> `CONFIRMATION_REQUIRED`; confirmed type/scroll/drag -> `UNSUPPORTED` passthrough; normal-scope clevis.discover -> `TOOL_NOT_ALLOWED`; banana clevis.discover without a gateway provider -> `GATEWAY_UNAVAILABLE`
- `/agent/tools execute screenshot` returns PNG metadata (`width`, `height`, `bytes_len`)
- `/agent/tools audit` returns caller/tool/target/outcome/error records for all execute attempts
- full renderer id selector `#remote:agent-banana/banana.panel:banana.cancel` cancels Banana
- `/agent/ui screenshot` returns a valid 2800x1760 PNG (saved under `artifacts/agent-ui/`)

`./scripts/e2e-settings.sh` still passes the settings-page surface checks after the mount fix.
