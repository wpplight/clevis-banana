---
name: clevis-plugin-rules
description: Apply Clevis native-plugin, /agent namespace, UI bridge and verification rules when working in the clevis-banana repository.
---

# Clevis plugin rules for Banana

## Repository contract

- This is a six-plugin Clevis repository under `plugins/agent/*`; do not create a standalone GPUI app or a new renderer.
- Mounts: `/agent/context`, `/agent/model`, `/agent/ui`, `/agent/tools`, `/agent/runtime`, `/agent/banana`.
- Dependency direction: `ui -> tools -> runtime -> banana`; `context -> runtime`; `model -> runtime`; `banana -> /ui/bridge -> /ui/render/r-gpui`.
- `agent-contracts` is foundation-level shared data. Core crates must not import Clevis runtime or GPUI. Plugin wrappers own Clevis SDK/RPC/UI dependencies.
- The Clevis host must not directly link NexusDB. Persistence goes through `clevis_core::StateStore` / host state APIs or `/common/storage`; ordinary plugins never receive `/system/**` grants.

## Manifest and ABI

- Current upstream baseline: public commit `e6ed9b8e1b92614d8f170f479a58efd96d02fe3f` (`feat/common-storage-lifecycle-ui`); ABI v6, `HOST_API_VERSION = 8`, `RPC_VERSION = 1`, `CONTROL_PROTOCOL_VERSION = 1`.
- Every plugin and every `import`/`provide` block requires a non-empty `description`.
- Use `backend native`, `build cargo`, and artifact names matching each cdylib.
- Cross-dylib data is serialized bytes or opaque handles; never pass Rust structs by reference across the ABI.
- Native plugins are trusted code: Clevis does not sandbox files, network, threads or process operations.

## Plugin boundaries

- `/agent/context`: canonical session history and compaction; no provider SDK.
- `/agent/model`: provider registry and stream contract; no UI or tool policy.
- `/agent/ui`: automation adapter only; no agent orchestration.
- `/agent/tools`: schema registry, permissions, confirmation and audit; delegates UI operations to `/agent/ui`.
- `/agent/runtime`: thin per-turn orchestration; imports context/model/tools/banana and must not duplicate their domain logic.
- `/agent/banana`: mascot state/tween/surface only; imports `/ui/bridge`, never links GPUI.

## UI bridge

- Banana publishes `banana.panel` to `window: home`, `slot: right`; `/ui/render/r-gpui` renders it.
- Use a unique `instance_token` per plugin instance and remove the surface in `deactivate()`.
- Bridge callbacks must not re-enter `/ui/bridge`; return an updated surface instead.
- r-gpui v1 has no animation node. Banana owns the cubic tween in a worker thread and publishes position/state updates through the bridge at about 30 Hz.
- Grant `agent-banana` access to `/ui/bridge`, then reload it. The grant is not implied by loading the plugin.

## Control socket

- The host control socket is token-authenticated, mode `0600`, and checks peer UID. Never print, commit or copy the token.
- Use the Clevis CLI or an authenticated control client; do not invent a parallel unauthenticated socket.

## Commands

```bash
for p in context model ui tools banana runtime; do
  clevis rpc generate "plugins/agent/$p"
  clevis rpc check "plugins/agent/$p"
done
cargo fmt --check
cargo check --workspace
cargo test --workspace
./scripts/verify.sh
```

- Regenerate RPC after manifest changes and commit generated files.
- `scripts/verify.sh` uses `.clevis-verify` as a disposable run directory and removes it on exit.
- Do not modify the upstream Clevis checkout while working here.

## Banana conventions

- States: `Idle -> Thinking -> Flying -> Acting -> Idle`; cancellation returns to `Idle`.
- Flight uses time-based cubic easing and logical coordinates from `banana-core`.
- LLM output is a typed `Plan`; allowed actions are `list/click/type/scroll/drag/screenshot` only.
- Default target prefixes: `banana.` and `demo.`. Typing and risky click IDs require confirmation. No arbitrary shell action exists.
- Keep `MockProvider` deterministic. Real providers implement `LlmProvider` and return the same typed response.
