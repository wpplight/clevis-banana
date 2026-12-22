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
- The Clevis host must not directly link NexusDB. Plugin persistence goes through `/common/storage` under the caller's mount path (host state APIs are only for compatibility migration/host-owned state); ordinary plugins never receive `/system/**` grants.

## Manifest and ABI

- Current upstream baseline: public commit `e6ed9b8e1b92614d8f170f479a58efd96d02fe3f` (`feat/common-storage-lifecycle-ui`); ABI v6, `HOST_API_VERSION = 8`, `RPC_VERSION = 1`, `CONTROL_PROTOCOL_VERSION = 1`.
- Every plugin and every `import`/`provide` block requires a non-empty `description`.
- Use `backend native`, `build cargo`, and artifact names matching each cdylib.
- Cross-dylib data is serialized bytes or opaque handles; never pass Rust structs by reference across the ABI.
- Native plugins are trusted code: Clevis does not sandbox files, network, threads or process operations.

## Plugin boundaries

- `/agent/context`: canonical per-session history and deterministic extractive compaction; no provider SDK or Agent orchestration. Persist through `/common/storage` under path `/agent/context`; host state is only a one-time compatibility migration path; never link NexusDB.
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

## Context persistence and compaction

- Manifest state schema is `state 3`; the plugin imports `/common/storage 1` (`put/get/delete/list`) and the host must load `/system/nexusdb` plus `plugins/common/storage`, with `clevis grant agent-context /common/storage`. Regenerate `INTERFACE_HASH` and generated RPC bindings with `clevis rpc generate plugins/agent/context` after manifest edits.
- Persist one record per session through `/common/storage` with path `/agent/context` (the caller mount) and key `agent.context.v2.session.<hex(session_id)>`; call `put/get/delete/list` through `HostContext::invoke`. Never access paths outside the caller mount, never link NexusDB, and never call `/system/**` directly.
- Host state is a one-time compatibility path only: `Plugin::migrate_state(from, 3, snapshot)` accepts schema 1 (`agent.context.v1`) and schema 2 per-session host-state entries via the bincode `Vec<(Vec<u8>, Vec<u8>)>` protocol and stages a single v2 snapshot under `agent.context.migration.v3.snapshot`, preserving unknown keys. Startup imports the staged or legacy snapshot into `/common/storage` idempotently (using `list` plus record comparison) and deletes the host key only after successful writes; a staging snapshot written after activation is imported on first read, and schema 2 session keys also fall back lazily on read. Conflicting existing storage records fail closed.
- Validate record JSON strictly: reject corrupt JSON, session ID mismatch, out-of-order sequences, inconsistent summaries and unsupported format versions with explicit errors (`STATE_CORRUPT` / `STATE_VERSION`); map storage permission failures to `PERMISSION_DENIED`. Never silently reset history. `clear` may delete a corrupt record as an explicit reset path.
- `append` assigns per-session sequences and may auto-compact; `append_once` deduplicates by `request_id` within the bounded receipt window and rejects payload reuse with `CONFLICT`; `history` returns retained entries plus optional `summary` metadata and a synthetic `system` summary entry; `compact` supports `keep_recent` and `force`; `clear` resets the session sequence.
- Compaction is deterministic `extractive-v1`, no provider SDK: default thresholds are 24 entries / 8192 characters, retaining 8 recent messages; summary metadata records `covered_from_sequence..=covered_through_sequence` and cumulative `compacted_entries`, with at most 16 excerpts.
- Keep concurrency safe with manifest `concurrency 1` plus serialized read-modify-write in `PersistentContext`; tests cover reload/restart persistence, session isolation, compaction thresholds, idempotency, migration, corruption, storage failures and cross-path denial. Run `./scripts/verify-context.sh` for real-host `/common/storage` verification.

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
./scripts/verify-context.sh
./scripts/verify.sh
```

- Regenerate RPC after manifest changes and commit generated files.
- `scripts/verify-context.sh` starts a real Clevis host with `nexusdb`, `common/storage` and `agent-context`, using `.clevis-context` as a disposable run directory, and removes it on exit.
- `scripts/verify.sh` uses `.clevis-verify` as a disposable run directory and removes it on exit.
- Do not modify the upstream Clevis checkout while working here.

## Banana conventions

- States: `Idle -> Thinking -> Flying -> Acting -> Idle`; cancellation returns to `Idle`.
- Flight uses time-based cubic easing and logical coordinates from `banana-core`.
- LLM output is a typed `Plan`; allowed actions are `list/click/type/scroll/drag/screenshot` only.
- Default target prefixes: `banana.` and `demo.`. Typing and risky click IDs require confirmation. No arbitrary shell action exists.
- Keep `MockProvider` deterministic. Real providers implement `LlmProvider` and return the same typed response.
