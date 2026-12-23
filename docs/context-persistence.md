# /agent/context persistence and compaction

- Status: implemented
- Scope: `crates/agent-context`, `plugins/agent/context`, `crates/agent-contracts/src/context.rs`
- Storage backend: Clevis `/common/storage` (declared import `/common/storage 1`), with one-time host-state migration only.
- Clevis dependency: pinned to `bfe8f5d3e67781023437909b46c7f195d9a904d2` (`main`), which includes `/common/storage` with the same interface (and HostApi v9 / `/common/clevis-gateway`).

## RPC surface

`/agent/context` keeps the existing `append`, `history` and `clear` methods and adds two compatible methods:

| Method | Request | Response | Notes |
| --- | --- | --- | --- |
| `append` | `ContextAppendRequest` | `ContextAppendResponse` | Appends an entry, assigns a per-session sequence, and may auto-compact. |
| `append_once` | `ContextAppendOnceRequest` | `ContextAppendOnceResponse` | Idempotent append keyed by `request_id`; duplicate retries return the original sequence with `duplicate: true`. |
| `history` | `ContextHistoryRequest` | `ContextHistoryResponse` | Returns retained entries, the synthetic summary entry (if any) and optional `summary` metadata. |
| `compact` | `ContextCompactRequest` | `ContextCompactResponse` | Manual extractive compaction with optional `keep_recent` and `force`. |
| `clear` | `ContextClearRequest` | `ContextClearResponse` | Deletes the session record; the next append starts at sequence 1. Corrupt records can also be cleared. |

`ContextHistoryResponse` keeps `entries` and adds an optional `summary` field. Existing callers that deserialize only `entries` remain compatible; the synthetic summary is also present in `entries` as a `system` entry so existing model request builders still see the compressed context.

## Storage scheme: /common/storage

The plugin manifest imports `/common/storage 1` with `put/get/delete/list` and calls it through the generated client over `HostContext::invoke`. It never links NexusDB, never calls `/system/**` directly, and never bypasses Clevis path isolation.

- Storage path: `/agent/context` — exactly the caller's mount, so it is inside the mount boundary enforced by `/common/storage`.
- Session key: `agent.context.v2.session.<hex(session_id)>`. Hex encoding is injective for arbitrary UTF-8 session IDs and keeps keys flat under the path.
- Each value is a JSON `SessionRecord` with `format_version: 2`, `session_id`, `revision`, `next_sequence`, retained `entries`, optional summary, and bounded idempotency receipts.
- `list(prefix)` is used when importing snapshots to find existing session keys and verify idempotence/conflicts before writing.
- `/common/storage` resolves the caller's mount and rejects paths outside `/agent/context` with `PERMISSION_DENIED`; its path-to-namespace mapping keeps the context table private to the plugin mount.

Required deployment wiring:

- Host loads `/system/nexusdb` and `plugins/common/storage` (providing `/common/storage`).
- Grant the declared import: `clevis grant agent-context /common/storage`; reload `agent-context` after granting.
- Session IDs and idempotency request IDs are rejected when blank/whitespace or longer than 256 bytes.

Each operation reads the current session record through `/common/storage`, validates it, mutates it, and writes it back synchronously under the in-process lock. There is no cached stale copy, so reloading or restarting the plugin instance recovers the persisted state. Sessions are isolated by key and sequence numbers are per-session starting at 1.

### Reload, restart and legacy host-state migration

- Manifest state schema is `state 3`.
- On an upgrade from host-state schema 1 or 2, `Plugin::migrate_state(from, 3, snapshot)` decodes the host's bincode `Vec<(Vec<u8>, Vec<u8>)>` and stages a single v2 snapshot under host-state key `agent.context.migration.v3.snapshot`, preserving unknown keys. Schema 1 legacy `agent.context.v1` and schema 2 per-session records are both consumed.
- Plugin startup checks the staging key and the legacy `agent.context.v1` key, imports each session snapshot into `/common/storage` (idempotently comparing existing records), and deletes the host-state handoff key only after successful persistence. If a target session record already exists with different content, migration fails closed instead of overwriting it.
- If Clevis stages a migration snapshot after plugin activation, the first session read imports the staging snapshot on demand and deletes the staging key. Schema 2 per-session host-state records are also migrated lazily on first read if a handoff key is absent: the record is copied into `/common/storage` and the old host-state key is removed. Normal persistence never depends on host state.
- Legacy entries keep their original sequences; per-session `next_sequence` is derived from the highest sequence + 1.
- Corrupt JSON, mismatched session IDs, out-of-order sequences, inconsistent summaries, missing versions, and future format versions return explicit errors (`STATE_CORRUPT` or `STATE_VERSION`) instead of silently discarding history. `clear` can delete a corrupt session record as a recovery/reset path.

### Workspace and session registry storage (separate from context)

`/agent/workspace` is a separate plugin (`crates/agent-workspace` + `plugins/agent/workspace`) with its own storage mount path `/agent/workspace`; it imports `/common/storage 1` (`put/get/list`) and writes only under its own path using key prefixes `workspace/v1/<hex(id bytes)>` and `session/v1/<hex(id bytes)>`, with JSON records carrying `format_version: 1`. Validation is strict: unknown fields, corrupt JSON, id/key mismatch or a preset/workspace boundary mismatch return `STATE_CORRUPT`; `version != 1` returns `STATE_VERSION`; missing storage returns `STATE_UNAVAILABLE`; permission errors return `PERMISSION_DENIED`; `put` returning false returns `STATE_ERROR`; encoding failures return `ENCODE`.

- Records are `Workspace {id, name, dir_path}` and `Session {id, workspace_id? (omitted when None), preset: normal|banana, name? (omitted when None)}`. `workspace_register` is idempotent for identical records and `CONFLICT` otherwise; workspace ids are 1..=128 bytes starting with an ASCII letter/digit followed by `[A-Za-z0-9._-]` unchanged by trim; names/paths are trimmed non-empty ≤256/4096 bytes without control characters. Normal sessions require an existing workspace and `preset: normal` (`preset: banana` -> `PRESET_NOT_ALLOWED`); `banana-singleton` is reserved on `session_create` (`RESERVED_SESSION_ID`); session ids are globally unique (`CONFLICT`); unknown ids return `NOT_FOUND`. `singleton_register`/`singleton_get` manage the fixed `Session {id: "banana-singleton", preset: "banana"}`; a tampered record returns `STATE_CORRUPT`.
- Boundary: workspace records contain directory path strings only and never access or validate the filesystem; they do not read or modify `/agent/context` session records. Context history remains keyed by `session_id` at `/agent/context` (`agent.context.v2.session.<hex>`), so sessions are isolated by key and normal sessions start empty without seeing `banana-singleton` history. Grant `clevis grant agent-workspace /common/storage` alongside the context grant.

### Concurrency and duplicate writes

- Manifest declares `concurrency 1`; `PersistentContext` also serializes operations with a `Mutex` and performs a fresh read-modify-write under that lock.
- Concurrent appends produce unique, strictly increasing sequences and a valid stored record; concurrent `append_once` calls with the same `request_id` append only once.
- `append` is intentionally at-least-once: retries should use `append_once` with a stable `request_id`. Receipts are bounded to the latest 128 per session; reusing a receipt with a different role/content fails with `CONFLICT`.
- `/common/storage` has no compare-and-swap primitive; cross-process concurrent writers rely on Clevis `concurrency 1`, generation drain on reload, and fresh reads.

## Compaction strategy (extractive-v1)

Compaction is deterministic and local; it uses no provider SDK and no Agent orchestration.

- Default policy: `max_entries = 24`, `max_chars = 8192`, `retain_recent = 8`. `CompactionPolicy::validate` requires `retain_recent >= 1`, `max_entries > retain_recent`, and `max_chars >= 1`.
- Automatic trigger: after an append, if retained original entry count is greater than `max_entries` or their total content character count is greater than `max_chars`, the oldest entries are compacted until `retain_recent` newest original entries remain.
- Manual `compact`: `force: false` only compacts when the threshold is exceeded; `force: true` compacts whenever more than `keep_recent` entries exist. `keep_recent` defaults to `retain_recent` and must be at least 1.
- The summary stores `strategy = "extractive-v1"`, `covered_from_sequence`, `covered_through_sequence`, cumulative `compacted_entries`, per-role counts, up to 16 excerpts (96 characters each), and the omitted-excerpt count. Repeated compactions merge the previous summary metadata and excerpts rather than losing the covered range.
- Public `ContextSummary` exposes session ID, strategy, covered sequence range, cumulative compacted entry count, and rendered content. The rendered content starts with a header containing session, covered range, counts and role totals, followed by lines like `#12 user: excerpt` and an omission note when excerpts overflow.
- The summary is exposed in `history` as metadata and as a synthetic `system` entry at `sequence = covered_through_sequence`, so retained entries always have strictly greater sequences.

## Error mapping

| Core error | RPC code |
| --- | --- |
| `InvalidRequest` | `BAD_REQUEST` |
| `IdempotencyConflict` | `CONFLICT` |
| `PermissionDenied` | `PERMISSION_DENIED` |
| `CorruptState` | `STATE_CORRUPT` |
| `UnsupportedVersion` | `STATE_VERSION` |
| `Migration` | `STATE_MIGRATION` |
| `StorageUnavailable` | `STATE_UNAVAILABLE` |
| `Storage` | `STATE_ERROR` |
| `Encode` | `ENCODE` |

## Verification

- `cargo test -p agent-context` covers persistence across reload/restart, per-session isolation and clear/reset, corrupt/unsupported records, storage failures, snapshot import/migration (`list`-based conflict detection), host-state staging from schema 1/2, automatic entry/character compaction, manual compaction, summary bounds/traceability, concurrent appends, concurrent idempotent appends, and snapshot restore.
- `cargo test -p clevis-agent-context` covers schema 1/2 to 3 host-state migration encoding, error codes and storage path constants.
- `scripts/verify-context.sh` starts a real Clevis host with `/system/nexusdb`, `plugins/common/storage` and `agent-context`, grants `agent-context /common/storage`, and verifies append, `append_once`, compaction, invalid session rejection, cross-path denial, plugin reload recovery, host restart recovery and clear reset.
- `cargo test -p agent-workspace` covers workspace/session validation, persistence, preset/reserved boundaries, corruption/version/storage errors; `scripts/e2e-workspace-chat.sh` verifies `/agent/workspace` records under `/common/storage` survive plugin reload and host restart, and that normal session context history stays empty while banana singleton history restores.
