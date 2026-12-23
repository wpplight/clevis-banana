use std::collections::{BTreeMap, HashMap};

use agent_contracts::{
    ContextAppendOnceRequest, ContextAppendOnceResponse, ContextAppendRequest,
    ContextAppendResponse, ContextClearRequest, ContextClearResponse, ContextCompactRequest,
    ContextCompactResponse, ContextEntry, ContextHistoryRequest, ContextHistoryResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::compaction::CompactionPolicy;
use crate::error::ContextError;
use crate::session::{
    validate_request_id, validate_session_id, EntryMetadata, SessionRecord, SessionState,
    RECORD_FORMAT_VERSION,
};

#[derive(Debug)]
pub struct ContextStore {
    sessions: HashMap<String, SessionState>,
    policy: CompactionPolicy,
}

impl Default for ContextStore {
    fn default() -> Self {
        Self {
            sessions: HashMap::new(),
            policy: CompactionPolicy::default(),
        }
    }
}

impl ContextStore {
    pub fn new(policy: CompactionPolicy) -> Result<Self, ContextError> {
        policy.validate()?;
        Ok(Self {
            sessions: HashMap::new(),
            policy,
        })
    }

    pub fn policy(&self) -> &CompactionPolicy {
        &self.policy
    }

    pub fn append(&mut self, request: ContextAppendRequest) -> ContextAppendResponse {
        let policy = self.policy.clone();
        let metadata = EntryMetadata::from_append_request(&request);
        let session = self
            .sessions
            .entry(request.session_id.clone())
            .or_insert_with(|| SessionState::new(request.session_id.clone()));
        let outcome = session.append(request.role, request.content, metadata, &policy);
        ContextAppendResponse {
            sequence: outcome.sequence,
            total: outcome.total,
        }
    }

    pub fn append_once(
        &mut self,
        request: ContextAppendOnceRequest,
    ) -> Result<ContextAppendOnceResponse, ContextError> {
        validate_session_id(&request.session_id)?;
        validate_request_id(&request.request_id)?;
        let policy = self.policy.clone();
        let metadata = EntryMetadata::from_append_once_request(&request);
        let session = self
            .sessions
            .entry(request.session_id.clone())
            .or_insert_with(|| SessionState::new(request.session_id.clone()));
        let outcome = session.append_once(
            &request.request_id,
            request.role,
            &request.content,
            metadata,
            &policy,
        )?;
        Ok(ContextAppendOnceResponse {
            sequence: outcome.sequence,
            total: outcome.total,
            duplicate: outcome.duplicate,
        })
    }

    pub fn history(&self, request: ContextHistoryRequest) -> ContextHistoryResponse {
        match self.sessions.get(&request.session_id) {
            Some(session) => session.history(request.limit),
            None => ContextHistoryResponse {
                entries: Vec::new(),
                summary: None,
            },
        }
    }

    pub fn compact(
        &mut self,
        request: ContextCompactRequest,
    ) -> Result<ContextCompactResponse, ContextError> {
        validate_session_id(&request.session_id)?;
        let keep_recent = request.keep_recent.unwrap_or(self.policy.retain_recent);
        if keep_recent == 0 {
            return Err(ContextError::InvalidRequest(
                "keep_recent must be at least 1".into(),
            ));
        }
        let policy = self.policy.clone();
        let Some(session) = self.sessions.get_mut(&request.session_id) else {
            return Ok(ContextCompactResponse {
                changed: false,
                compacted: 0,
                remaining: 0,
                summary: None,
            });
        };
        let outcome = session.compact(keep_recent, request.force, &policy)?;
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

    pub fn clear(&mut self, request: ContextClearRequest) -> ContextClearResponse {
        let removed = self
            .sessions
            .remove(&request.session_id)
            .map(|session| session.active_entry_count())
            .unwrap_or(0);
        ContextClearResponse { removed }
    }

    pub fn snapshot(&self) -> Value {
        let snapshot = SnapshotV2 {
            format_version: RECORD_FORMAT_VERSION,
            policy: self.policy.clone(),
            sessions: self
                .sessions
                .iter()
                .map(|(session_id, state)| (session_id.clone(), state.to_record()))
                .collect(),
        };
        serde_json::to_value(snapshot).unwrap_or(Value::Null)
    }

    pub fn restore(value: Value) -> Result<Self, ContextError> {
        let object = value.as_object().ok_or_else(|| {
            ContextError::CorruptState("context snapshot must be a JSON object".into())
        })?;
        match object.get("format_version") {
            None => {
                let records = legacy_snapshot_records(&value)?;
                let mut sessions = HashMap::new();
                for (session_id, record) in records {
                    let session = SessionState::from_record(&session_id, record)?;
                    sessions.insert(session_id, session);
                }
                Ok(Self {
                    sessions,
                    policy: CompactionPolicy::default(),
                })
            }
            Some(version_value) => {
                let version = version_value.as_u64().ok_or_else(|| {
                    ContextError::CorruptState(
                        "context snapshot format_version must be an integer".into(),
                    )
                })?;
                if version != RECORD_FORMAT_VERSION as u64 {
                    return Err(ContextError::UnsupportedVersion(
                        u32::try_from(version).unwrap_or(u32::MAX),
                    ));
                }
                let snapshot: SnapshotV2 = serde_json::from_value(value).map_err(|error| {
                    ContextError::CorruptState(format!("invalid context snapshot: {error}"))
                })?;
                snapshot.policy.validate().map_err(|error| {
                    ContextError::CorruptState(format!("invalid context snapshot policy: {error}"))
                })?;
                let mut sessions = HashMap::new();
                for (session_id, record) in snapshot.sessions {
                    let session = SessionState::from_record(&session_id, record)?;
                    sessions.insert(session_id, session);
                }
                Ok(Self {
                    sessions,
                    policy: snapshot.policy,
                })
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotV2 {
    format_version: u32,
    #[serde(default)]
    policy: CompactionPolicy,
    sessions: BTreeMap<String, SessionRecord>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacySnapshot {
    sessions: BTreeMap<String, Vec<ContextEntry>>,
    next_sequence: u64,
}

pub(crate) fn legacy_snapshot_records(
    value: &Value,
) -> Result<BTreeMap<String, SessionRecord>, ContextError> {
    let legacy: LegacySnapshot = serde_json::from_value(value.clone()).map_err(|error| {
        ContextError::CorruptState(format!("invalid legacy context snapshot: {error}"))
    })?;
    let mut max_sequence = 0u64;
    let mut records = BTreeMap::new();
    for (session_id, entries) in legacy.sessions {
        validate_session_id(&session_id).map_err(|error| {
            ContextError::CorruptState(format!("invalid legacy session id: {error}"))
        })?;
        let mut previous_sequence = 0u64;
        for entry in &entries {
            if entry.session_id != session_id {
                return Err(ContextError::CorruptState(format!(
                    "legacy entry in session '{session_id}' carries session_id '{}'",
                    entry.session_id
                )));
            }
            if entry.sequence == 0 || entry.sequence <= previous_sequence {
                return Err(ContextError::CorruptState(format!(
                    "legacy session '{session_id}' has invalid entry sequence {}",
                    entry.sequence
                )));
            }
            previous_sequence = entry.sequence;
            max_sequence = max_sequence.max(entry.sequence);
        }
        let next_sequence = entries
            .last()
            .map(|entry| entry.sequence.saturating_add(1))
            .unwrap_or(1);
        let record = SessionRecord {
            format_version: RECORD_FORMAT_VERSION,
            session_id: session_id.clone(),
            revision: 1,
            next_sequence,
            entries,
            summary: None,
            idempotency: Vec::new(),
        };
        let state = SessionState::from_record(&session_id, record)?;
        records.insert(session_id, state.to_record());
    }
    if legacy.next_sequence < max_sequence {
        return Err(ContextError::CorruptState(format!(
            "legacy snapshot next_sequence {} is below recorded sequence {}",
            legacy.next_sequence, max_sequence
        )));
    }
    Ok(records)
}

pub(crate) fn snapshot_bytes_from_sessions(
    sessions: BTreeMap<String, SessionState>,
) -> Result<Vec<u8>, ContextError> {
    let snapshot = SnapshotV2 {
        format_version: RECORD_FORMAT_VERSION,
        policy: CompactionPolicy::default(),
        sessions: sessions
            .into_iter()
            .map(|(session_id, state)| (session_id, state.to_record()))
            .collect(),
    };
    serde_json::to_vec(&snapshot).map_err(|error| ContextError::Encode(error.to_string()))
}

pub(crate) fn snapshot_sessions_from_json_bytes(
    bytes: &[u8],
) -> Result<BTreeMap<String, SessionRecord>, ContextError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|error| {
        ContextError::CorruptState(format!("context snapshot is not valid JSON: {error}"))
    })?;
    let object = value.as_object().ok_or_else(|| {
        ContextError::CorruptState("context snapshot must be a JSON object".into())
    })?;
    match object.get("format_version") {
        None => legacy_snapshot_records(&value),
        Some(version_value) => {
            let version = version_value.as_u64().ok_or_else(|| {
                ContextError::CorruptState(
                    "context snapshot format_version must be an integer".into(),
                )
            })?;
            if version != RECORD_FORMAT_VERSION as u64 {
                return Err(ContextError::UnsupportedVersion(
                    u32::try_from(version).unwrap_or(u32::MAX),
                ));
            }
            let snapshot: SnapshotV2 = serde_json::from_value(value).map_err(|error| {
                ContextError::CorruptState(format!("invalid context snapshot: {error}"))
            })?;
            snapshot.policy.validate().map_err(|error| {
                ContextError::CorruptState(format!("invalid context snapshot policy: {error}"))
            })?;
            let mut records = BTreeMap::new();
            for (session_id, record) in snapshot.sessions {
                let state = SessionState::from_record(&session_id, record)?;
                records.insert(session_id, state.to_record());
            }
            Ok(records)
        }
    }
}
