# /agent/ui r-gpui adapter

## Scope and boundary

`/agent/ui` remains a page-automation adapter only: it owns semantic element snapshots and the closed operation set (`snapshot/click/type_text/scroll/drag/screenshot`). It does not orchestrate agents, plan model calls, own tool policy or link GPUI. Cross-plugin traffic goes through declared Clevis interfaces.

- Core crate `crates/agent-ui` defines `UiAutomationAdapter`, typed `AdapterError`/`AdapterErrorKind`, the real `RpcUiAdapter<T: UiRendererTransport>`, and the test/fallback `MemoryUiAdapter`.
- Plugin wrapper `plugins/agent/ui` implements `UiRendererTransport` over `HostContext::invoke` and the declared import `/ui/render/r-gpui` (optional, so the plugin also loads in memory/test mode).
- Default adapter is `r-gpui` (config empty or `{"adapter":"r-gpui"}`). `{"adapter":"memory"}` selects `MemoryUiAdapter::demo()` for tests/fallback. `screenshot_dir` optionally overrides the temporary PNG directory.
- No workspace crate imports GPUI or `clevis-ui-gpui` types.

## Clevis UI capabilities used by Banana

`/ui/render/r-gpui` declares six RPCs: `screenshot(bytes) -> bytes`, `info(bytes) -> bytes`, `activate(bytes) -> bytes`, `elements(bytes) -> bytes`, `click(bytes) -> bytes` and `type_text(bytes) -> bytes`. The unmerged Clevis UI capability worktree adds backward-compatible protocol v1 nodes `image`/`svg` (inline base64 data URI only, <=96 KiB decoded), `overlay` (window-root anchored layer with tween/motion, not an OS window), `scroll` (scrollable container) and `UiContribution.chrome: plain`; this worktree additionally adds optional `TextInput.autofocus` (focuses a visible composer when a surface appears/updates) and commits a dirty focused input's `change_action` before a clicked button action (without changing surface seq) so Send can receive the draft. `/ui/bridge` provides `publish/check/remove/sync/action` and routes UI action callbacks to `/ui/<owner>`.

| /agent/ui operation | Real r-gpui mapping |
| --- | --- |
| `snapshot` / `list` | `/ui/render/r-gpui elements` (`{}`) -> contract `UiElement` list |
| `click(target)` | resolve selector against fresh `elements`, check enabled, then `click` with `{"id":"<renderer id>"}` |
| `screenshot` | `screenshot` with `{"out":"<temp png>"}`, read PNG bytes/size, delete temp file |
| `type_text(target, text)` | resolve selector against fresh `elements`, check enabled, then `type_text` with `{"id":"<full renderer id>","text":"<text>"}`; r-gpui also accepts `element` as a serde alias for `id`, the adapter sends `id`; success requires `{"ok":true,...}` (`typed` is not forwarded) and `/agent/ui` returns `{"ok":true}` |
| `scroll`, `drag` | target is validated against `elements` (and checked enabled), then returns `AdapterErrorKind::Unsupported` (upstream still has no scroll/drag/bounds RPC) |

Pinned r-gpui's `type_text` replaces the input value without auto-submitting and returns `ELEMENT_NOT_FOUND`/`ELEMENT_NOT_EDITABLE`/`ELEMENT_DISABLED`/`UNSUPPORTED`/`BAD_REQUEST`/`TIMEOUT`/`UNAVAILABLE`; the adapter maps `ELEMENT_NOT_EDITABLE` to `ElementNotEditable` and keeps the matching RPC code. `InteractiveElement` rows expose `id`, `node_id`, `kind`, `label`, `action`, `payload`, `selected`, `disabled`, origin/slot metadata, but still no bounds, and scroll/drag RPCs remain absent upstream. The adapter does not invent a side channel, X11 automation or fake success.

### Element ids and selectors

`elements` returns full renderer keys such as `remote:agent-banana/banana.home.sidebar:banana.sidebar.avatar`, `remote:agent-banana/banana.home:banana.input`/`banana.send`, `remote:agent-banana/banana.home.context:banana.context.session`, `remote:agent-banana/banana.agent:banana.agent.entry` (overlay) or `local:shell.settings.orb`, plus the semantic `node_id`. The contract `UiElement.id` is the semantic `node_id` (falling back to the full id when empty), so `/agent/tools`' `banana.`/`demo.` allowlist and model targets keep matching. `bounds` is `None` because r-gpui v1 has no geometry.

Supported target selectors:

- bare value: exact full renderer `id`, then exact `node_id`, then exact `label`
- `#<id>` or `id:<id>`: exact full renderer id
- `node:<node_id>` or `node_id:<node_id>`: exact semantic node id
- `label:<text>` or `text:<text>`: exact label

Missing targets return `ELEMENT_NOT_FOUND`; disabled targets return `ELEMENT_DISABLED`; multiple matches return `AMBIGUOUS_ELEMENT` before any click/type_text RPC is sent.

## Error mapping

`RpcError` codes from Clevis/r-gpui map to typed `AdapterErrorKind` values and back to stable `/agent/ui` RPC codes:

- `PERMISSION_DENIED` -> `PermissionDenied` -> `PERMISSION_DENIED` (missing grant or manifest import)
- `TIMEOUT` / click `timed out ...` -> `Timeout` -> `TIMEOUT`
- `NOT_FOUND` / `UNAVAILABLE` -> `RendererUnavailable` -> `UNAVAILABLE`
- `ELEMENT_NOT_FOUND` / `ELEMENT_DISABLED` / `ELEMENT_NOT_EDITABLE` / `AMBIGUOUS_ELEMENT` / `BAD_REQUEST` -> matching kinds -> same RPC codes (also classified from `CLICK_FAILED` unknown/disabled/timed-out variants)
- `UNSUPPORTED` -> `Unsupported` -> `UNSUPPORTED`
- IO/parse failures -> `Io`/`InvalidResponse` -> `IO_ERROR`/`INVALID_RESPONSE`

`/agent/tools` consumes the same RPC payloads and response shapes (`{"elements":[...]}`, `{"ok":true}`, `Screenshot`), reuses `AdapterError::from_rpc` to preserve the kind, and exposes the closed catalog with per-preset scope, JSON schema validation, allowlist/confirmation policy, stable RPC error codes and audit. `ELEMENT_NOT_EDITABLE`, `ELEMENT_NOT_FOUND`, `ELEMENT_DISABLED` and `AMBIGUOUS_ELEMENT` are passed through unchanged; `UNSUPPORTED` from `scroll/drag` (or `type_text` when the renderer lacks it) is passed through unchanged; a host/task `CANCELLED` error is mapped to `CANCELLED`. See [agent-tools.md](agent-tools.md).

## Remaining adapter and upstream work

`/agent/ui type_text` is wired to r-gpui's `type_text` RPC: selector resolution and enabled validation happen before the call, the payload uses the full renderer id and text, and `ELEMENT_NOT_EDITABLE` is preserved end to end. `scroll`, `drag` and element `bounds` still need upstream RPCs before the adapter can implement them without side channels; until then they validate the target and return explicit `UNSUPPORTED`.

Banana artwork/flight now uses the Clevis design-system nodes: the three `chrome: plain` home columns (`banana.home.sidebar` left with avatar/`ListItem`/`SectionHeader`/`ListRow`/gear settings row, `banana.home` center with `Card` message bubbles, status line, growing `scroll` message list and rounded `Composer` with model pill + circular `IconButton` Send, `banana.home.context` right with `Tabs` switching Session/Context/Tools `Card`s) use an inline lossless 512px derivative of approved `assets/banana/banana.png` (`assets/banana/banana-512.png`, 61757 bytes) and the window-root `banana.agent` overlay uses approved `assets/banana/banana.svg` with renderer-side subtle motion and action `session.banana`. Clicking the banana switches/focuses `banana-singleton` direct chat and autofocuses the composer; it is a super-agent entry, not a pet or click counter. `scroll`/`drag`/element `bounds` RPCs are still absent upstream, so `/agent/ui` tools for scroll/drag remain `UNSUPPORTED` even though the renderer can scroll the message list.

## Remote UI callback path fix

Root cause: `ui-bridge` computes callback paths as `/ui/<owner>` where `owner` is the calling plugin id (`agent-banana`), and its manifest import documents callbacks at `/ui/<plugin-id>`. Banana mounted `/agent/banana` and provided `ui_action` there, so `/ui/bridge action` invoked `/ui/agent-banana` and failed with `ACTION_UNAVAILABLE`.

Minimal clevis-banana-side fix: mount/provide Banana at `/ui/agent-banana` (plugin id stays `agent-banana`), so `ui-bridge` callbacks still reach `/ui/agent-banana::ui_action` and remote element ids stay `remote:agent-banana/banana.home.sidebar:*`, `remote:agent-banana/banana.home:*`, `remote:agent-banana/banana.home.context:*`, `remote:agent-banana/banana.agent:*` and `remote:agent-banana/banana.panel:*`. After the plugin split, `/ui/agent-banana` is the coordinator (runtime/context/workspace/banana-state/bridge imports) and the banana state service lives in `/ui/agent-banana-state` (no imports), which removes the runtime↔banana cycle and keeps the callback path/element ids unchanged; `/agent/runtime` now imports `/ui/agent-banana-state` for events instead of `/ui/agent-banana`.

## Verification

Unit tests: `cargo test --workspace` covers snapshot mapping, selector resolution (id/node/label/ambiguous), missing/disabled errors, `type_text` payload/selector mapping and `ELEMENT_NOT_EDITABLE` error mapping, RPC error mapping, screenshot temp-file handling, unsupported capability errors, memory adapter recording, plugin config parsing and error-code mapping.

Real host + r-gpui carve-out: `./scripts/e2e-agent-ui.sh` (after `cargo build --release --workspace`) verifies:

- `/agent/ui snapshot` returns the home elements including `banana.agent.entry` (overlay), `banana.input` and `banana.send` with `bounds: null`
- `/agent/ui type_text`: missing target -> `ELEMENT_NOT_FOUND`; overlay `banana.agent.entry` -> `ELEMENT_NOT_EDITABLE`; `banana.input` succeeds with `{"ok":true}` and r-gpui `elements` reports its value updated to `"hello via ui"`
- `/agent/tools list` (normal scope) sees the same elements and only the six UI tool schemas; `preset: banana` adds `clevis.discover/describe/invoke`
- `/agent/tools execute` click `banana.agent.entry` -> `/agent/ui` -> r-gpui click -> `/ui/bridge action` -> `/ui/agent-banana::ui_action`, activating Super Banana direct chat
- unconfirmed type/clevis.invoke -> `CONFIRMATION_REQUIRED`; confirmed type into `banana.input` succeeds (`action`, `target`, `text_len`) while confirmed type into the overlay -> `ELEMENT_NOT_EDITABLE`; scroll/drag -> `UNSUPPORTED` passthrough; normal-scope clevis.discover -> `TOOL_NOT_ALLOWED`; banana clevis.discover without a gateway provider -> `GATEWAY_UNAVAILABLE`
- `/agent/tools execute screenshot` returns PNG metadata (`width`, `height`, `bytes_len`)
- `/agent/tools audit` returns caller/tool/target/outcome/error records for all execute attempts
- full renderer id selector `#remote:agent-banana/banana.home.sidebar:banana.sidebar.banana` selects Super Banana direct chat
- `/agent/ui screenshot` returns a valid 1640x920 PNG (saved under `artifacts/agent-ui/`)

`./scripts/e2e-settings.sh` passes the settings-page surface checks (home shows the three columns + banana overlay, settings shows `banana.panel`, closing restores home). `./scripts/e2e-home-chat.sh` covers the Codex three-column home, approved watercolor SVG/PNG assets, real X11 banana click/focus with keyboard input and Send, normal vs banana preset/tool-scope isolation, and settings round-trip.