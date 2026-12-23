use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};

use agent_contracts::{
    ContextAppendOnceRequest, ContextAppendOnceResponse, ContextAppendRequest,
    ContextAppendResponse, ContextClearRequest, ContextClearResponse, ContextCompactRequest,
    ContextCompactResponse, ContextHistoryRequest, ContextHistoryResponse,
};

use crate::compaction::CompactionPolicy;
use crate::error::ContextError;
use crate::session::{validate_request_id, validate_session_id, EntryMetadata, SessionState};
use crate::store::{snapshot_bytes_from_sessions, snapshot_sessions_from_json_bytes};

/// Legacy whole-plugin host-state snapshot key (original schema 1 format).
pub const LEGACY_STATE_KEY: &str = "agent.context.v1";
/// Host-state staging key produced by Clevis state-schema migration (schema 3).
/// Startup moves this snapshot into `/common/storage` and deletes the key.
pub const MIGRATION_STAGING_KEY: &str = "agent.context.migration.v3.snapshot";
pub const SESSION_STATE_PREFIX: &str = "agent.context.v2.session.";

pub trait KeyValueState {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, ContextError>;
    fn set(&self, key: &str, value: &[u8]) -> Result<(), ContextError>;
    fn delete(&self, key: &str) -> Result<bool, ContextError>;
    fn list(&self, prefix: &str) -> Result<Vec<String>, ContextError>;
}

pub fn session_state_key(session_id: &str) -> String {
    format!(
        "{SESSION_STATE_PREFIX}{}",
        hex_encode(session_id.as_bytes())
    )
}

pub fn decode_session_state_key(key: &str) -> Option<String> {
    let encoded = key.strip_prefix(SESSION_STATE_PREFIX)?;
    let bytes = hex_decode(encoded)?;
    String::from_utf8(bytes).ok()
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

fn hex_decode(value: &str) -> Option<Vec<u8>> {
    if value.len() % 2 != 0 {
        return None;
    }
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let high = hex_nibble(pair[0])?;
        let low = hex_nibble(pair[1])?;
        decoded.push((high << 4) | low);
    }
    Some(decoded)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub struct PersistentContext<S> {
    storage: S,
    policy: CompactionPolicy,
    lock: Mutex<()>,
}

impl<S: KeyValueState> PersistentContext<S> {
    pub fn new(storage: S, policy: CompactionPolicy) -> Result<Self, ContextError> {
        policy.validate()?;
        Ok(Self {
            storage,
            policy,
            lock: Mutex::new(()),
        })
    }

    pub fn with_default_policy(storage: S) -> Self {
        Self {
            storage,
            policy: CompactionPolicy::default(),
            lock: Mutex::new(()),
        }
    }

    pub fn storage(&self) -> &S {
        &self.storage
    }

    pub fn policy(&self) -> &CompactionPolicy {
        &self.policy
    }

    fn lock(&self) -> Result<MutexGuard<'_, ()>, ContextError> {
        self.lock
            .lock()
            .map_err(|_| ContextError::Storage("context state lock poisoned".into()))
    }

    fn load_session(&self, session_id: &str) -> Result<Option<SessionState>, ContextError> {
        let key = session_state_key(session_id);
        let Some(bytes) = self.storage.get(&key)? else {
            return Ok(None);
        };
        SessionState::decode(session_id, &bytes).map(Some)
    }

    fn save_session(&self, session: &SessionState) -> Result<(), ContextError> {
        let key = session_state_key(&session.session_id);
        let bytes = session.encode()?;
        self.storage.set(&key, &bytes)
    }

    /// Import a v2 snapshot (or legacy v1 snapshot) into per-session storage.
    ///
    /// Import is idempotent when existing records match, and fails closed on
    /// conflicting records instead of overwriting them.
    pub fn import_snapshot_bytes(&self, snapshot_bytes: &[u8]) -> Result<usize, ContextError> {
        let _guard = self.lock()?;
        import_snapshot_into_storage(&self.storage, snapshot_bytes)
    }

    pub fn append(
        &self,
        request: ContextAppendRequest,
    ) -> Result<ContextAppendResponse, ContextError> {
        validate_session_id(&request.session_id)?;
        let _guard = self.lock()?;
        let mut session = self
            .load_session(&request.session_id)?
            .unwrap_or_else(|| SessionState::new(request.session_id.clone()));
        let metadata = EntryMetadata::from_append_request(&request);
        let outcome = session.append(request.role, request.content, metadata, &self.policy);
        self.save_session(&session)?;
        Ok(ContextAppendResponse {
            sequence: outcome.sequence,
            total: outcome.total,
        })
    }

    pub fn append_once(
        &self,
        request: ContextAppendOnceRequest,
    ) -> Result<ContextAppendOnceResponse, ContextError> {
        validate_session_id(&request.session_id)?;
        validate_request_id(&request.request_id)?;
        let _guard = self.lock()?;
        let mut session = self
            .load_session(&request.session_id)?
            .unwrap_or_else(|| SessionState::new(request.session_id.clone()));
        let metadata = EntryMetadata::from_append_once_request(&request);
        let outcome = session.append_once(
            &request.request_id,
            request.role,
            &request.content,
            metadata,
            &self.policy,
        )?;
        if !outcome.duplicate {
            self.save_session(&session)?;
        }
        Ok(ContextAppendOnceResponse {
            sequence: outcome.sequence,
            total: outcome.total,
            duplicate: outcome.duplicate,
        })
    }

    pub fn history(
        &self,
        request: ContextHistoryRequest,
    ) -> Result<ContextHistoryResponse, ContextError> {
        validate_session_id(&request.session_id)?;
        let _guard = self.lock()?;
        match self.load_session(&request.session_id)? {
            Some(session) => Ok(session.history(request.limit)),
            None => Ok(ContextHistoryResponse {
                entries: Vec::new(),
                summary: None,
            }),
        }
    }

    pub fn compact(
        &self,
        request: ContextCompactRequest,
    ) -> Result<ContextCompactResponse, ContextError> {
        validate_session_id(&request.session_id)?;
        let keep_recent = request.keep_recent.unwrap_or(self.policy.retain_recent);
        if keep_recent == 0 {
            return Err(ContextError::InvalidRequest(
                "keep_recent must be at least 1".into(),
            ));
        }
        let _guard = self.lock()?;
        let Some(mut session) = self.load_session(&request.session_id)? else {
            return Ok(ContextCompactResponse {
                changed: false,
                compacted: 0,
                remaining: 0,
                summary: None,
            });
        };
        let outcome = session.compact(keep_recent, request.force, &self.policy)?;
        if outcome.changed {
            self.save_session(&session)?;
        }
        Ok(ContextCompactResponse {
            changed: outcome.changed,
            compacted: outcome.compacted,
            remaining: outcome.remaining,
            summary: session
                .summary
                .as_ref()
                .map(|summary| summary.to_public(&session.session_id)),
        })
    }

    pub fn clear(
        &self,
        request: ContextClearRequest,
    ) -> Result<ContextClearResponse, ContextError> {
        validate_session_id(&request.session_id)?;
        let _guard = self.lock()?;
        let key = session_state_key(&request.session_id);
        let Some(bytes) = self.storage.get(&key)? else {
            return Ok(ContextClearResponse { removed: 0 });
        };
        let removed = match SessionState::decode(&request.session_id, &bytes) {
            Ok(session) => session.active_entry_count(),
            Err(ContextError::CorruptState(_)) | Err(ContextError::UnsupportedVersion(_)) => 0,
            Err(error) => return Err(error),
        };
        let deleted = self.storage.delete(&key)?;
        Ok(ContextClearResponse {
            removed: if deleted { removed } else { 0 },
        })
    }
}

/// Import a v2 (or legacy v1) snapshot into a storage backend.
///
/// Existing session keys are checked via `list` and compared with the snapshot;
/// matching records are kept and conflicting records fail closed.
pub fn import_snapshot_into_storage<S: KeyValueState>(
    storage: &S,
    snapshot_bytes: &[u8],
) -> Result<usize, ContextError> {
    let records = snapshot_sessions_from_json_bytes(snapshot_bytes)?;
    let existing_keys: BTreeSet<String> = storage.list(SESSION_STATE_PREFIX)?.into_iter().collect();
    let mut imported = 0usize;
    for (session_id, record) in records {
        let session = SessionState::from_record(&session_id, record)?;
        if session.entries.is_empty() && session.summary.is_none() {
            continue;
        }
        let key = session_state_key(&session_id);
        if existing_keys.contains(&key) {
            let bytes = storage.get(&key)?.ok_or_else(|| {
                ContextError::Migration(format!(
                    "listed storage key '{key}' disappeared during migration"
                ))
            })?;
            let existing = SessionState::decode(&session_id, &bytes)?;
            if existing != session {
                return Err(ContextError::Migration(format!(
                    "conflicting migrated state for session '{session_id}'"
                )));
            }
        } else {
            let bytes = session.encode()?;
            storage.set(&key, &bytes)?;
        }
        imported += 1;
    }
    Ok(imported)
}

/// Convert host-state entries from schema 1 or 2 into a single staging snapshot.
///
/// Unknown keys are preserved. Schema 3 keeps host state only as a one-time
/// migration handoff; the plugin startup moves the staged snapshot into
/// `/common/storage` and deletes the staging key.
pub fn stage_host_state_entries(
    from_schema: u32,
    entries: Vec<(String, Vec<u8>)>,
) -> Result<Vec<(String, Vec<u8>)>, ContextError> {
    if from_schema != 1 && from_schema != 2 {
        return Err(ContextError::UnsupportedVersion(from_schema));
    }
    let mut preserved: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut sessions: BTreeMap<String, SessionState> = BTreeMap::new();
    for (key, value) in entries {
        if key == LEGACY_STATE_KEY || key == MIGRATION_STAGING_KEY {
            let records = snapshot_sessions_from_json_bytes(&value)?;
            for (session_id, record) in records {
                let session = SessionState::from_record(&session_id, record)?;
                insert_staged_session(&mut sessions, session)?;
            }
        } else if from_schema == 2 && key.starts_with(SESSION_STATE_PREFIX) {
            let session_id = decode_session_state_key(&key).ok_or_else(|| {
                ContextError::Migration(format!("invalid session state key '{key}'"))
            })?;
            let session = SessionState::decode(&session_id, &value)?;
            insert_staged_session(&mut sessions, session)?;
        } else {
            if preserved.insert(key.clone(), value).is_some() {
                return Err(ContextError::Migration(format!(
                    "duplicate state key '{key}' during migration"
                )));
            }
        }
    }
    if !sessions.is_empty() {
        let snapshot = snapshot_bytes_from_sessions(sessions)?;
        preserved.insert(MIGRATION_STAGING_KEY.to_string(), snapshot);
    }
    Ok(preserved.into_iter().collect())
}

fn insert_staged_session(
    sessions: &mut BTreeMap<String, SessionState>,
    session: SessionState,
) -> Result<(), ContextError> {
    if session.entries.is_empty() && session.summary.is_none() {
        return Ok(());
    }
    let session_id = session.session_id.clone();
    if sessions.insert(session_id.clone(), session).is_some() {
        return Err(ContextError::Migration(format!(
            "duplicate session '{session_id}' during state migration"
        )));
    }
    Ok(())
}
