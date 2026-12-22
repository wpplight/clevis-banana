# Clevis host and UI bridge integration

## Versions and loading

This repository pins Clevis commit `e6ed9b8e1b92614d8f170f479a58efd96d02fe3f`: ABI v6, HostApi v8, RPC v1, control protocol v1. Six cdylibs are built under `plugins/agent/*`.

Install each manifest and artifact under:

```text
<plugin_dir>/agent/context/plugin.clevis
<plugin_dir>/agent/model/plugin.clevis
<plugin_dir>/agent/ui/plugin.clevis
<plugin_dir>/agent/tools/plugin.clevis
<plugin_dir>/agent/runtime/plugin.clevis
<plugin_dir>/agent/banana/plugin.clevis
```

The host validates descriptor size, ABI/API range, ID/version, interface hash, state schema, artifact hash, capabilities and mount policy before activation.

## Grants and reload

```bash
clevis grant agent-tools /agent/ui --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/context --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/model --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/tools --socket <authenticated-control.sock>
clevis grant agent-runtime /agent/banana --socket <authenticated-control.sock>
clevis grant agent-banana /ui/bridge --socket <authenticated-control.sock>
```

Reload after granting. Required runtime imports fail closed if a dependency is absent; Banana's bridge import is optional so the plugin can load before the grant exists.

## Mock run

```bash
clevis call /agent/runtime run --socket <authenticated-control.sock> \
  --payload '{"session_id":"demo","goal":"click banana.button","confirmed":false}'
```

Runtime calls context, model, tools and Banana over declared RPC. Tools calls `/agent/ui`; Banana publishes `banana.panel` through `/ui/bridge`.

## Model provider config

`/agent/model` reads its plugin config as JSON. Empty config keeps the deterministic mock provider. To select a real provider, configure a single provider object or a `{default, providers}` registry with `api_key_env`/`api_key`, model, base URL, headers, timeouts, retry and defaults; provider routes may omit `model` and call `discover` first to list models and capabilities, then set `model` (or pass `ChatRequest.model`) for inference. See [Model providers](model-providers.md). API keys are resolved from environment variables or config at request time and are never logged by the plugin; discovery errors/warnings also redact keys and sensitive header values.

The model plugin also declares an optional `import /common/storage 1 optional` for its outbound egress hash registry. The host must load `/system/nexusdb` and `plugins/common/storage`, and grant `clevis grant agent-model /common/storage` when `egress.enabled` is true. The plugin writes only under storage path `/agent/model` (keys `egress/v1/...`) and stores salted fingerprints, placeholders, kinds, policy/scope metadata and salt; it never persists plaintext secrets or headers. With egress disabled no storage service or grant is required. When enabled, the registry is initialized lazily on the first outbound request (or `ensure_ready`); if storage is unavailable or unauthorized, that request fails explicitly with `egress_failed` (`EGRESS_FAILED` at the plugin RPC boundary) instead of falling back to a temporary mapping.

## Rendering

- Banana surface: `window: home`, `slot: right`, `surface_id: banana.panel`.
- Renderer: existing `/ui/render/r-gpui`; no new GPUI binary or renderer plugin is added here.
- Banana's worker publishes state/position updates at about 30 Hz during flight.
- Renderer syncs bridge snapshots and sends actions back through `/ui/bridge action` to `/agent/banana::ui_action`.

## Host boundaries

- The control socket uses a startup token, `0600` permissions and peer UID checks.
- Ordinary plugins cannot mount or receive grants under `/system/**` or `/common/**`.
- The host does not link NexusDB. Context persists through host state APIs.
- Native plugins are trusted code; UI document validation is not a sandbox.
