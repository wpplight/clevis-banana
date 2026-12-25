use std::collections::HashSet;

use agent_contracts::{
    AgentPreset, ContextAppendOnceRequest, ContextAppendRequest, ContextEntry,
    ContextHistoryResponse, ContextImage, ContextRole, ContextToolCall,
};
use serde::{Deserialize, Serialize};

use crate::compaction::{CompactionPolicy, StoredSummary};
use crate::error::ContextError;

pub const MAX_SESSION_ID_BYTES: usize = 256;
pub const MAX_REQUEST_ID_BYTES: usize = 256;
pub(crate) const MAX_IDEMPOTENCY_RECEIPTS: usize = 128;
pub(crate) const RECORD_FORMAT_VERSION: u32 = 2;

/// Optional structured metadata carried alongside one appended context entry.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct EntryMetadata {
    pub preset: Option<AgentPreset>,
    pub name: Option<String>,
    pub tool_call_id: Option<String>,
    pub tool_calls: Option<Vec<ContextToolCall>>,
    pub is_error: Option<bool>,
    pub images: Option<Vec<ContextImage>>,
    pub reasoning: Option<String>,
    pub duration_ms: Option<u64>,
}

impl EntryMetadata {
    pub(crate) fn from_append_request(request: &ContextAppendRequest) -> Self {
        Self {
            preset: request.preset,
            name: request.name.clone(),
            tool_call_id: request.tool_call_id.clone(),
            tool_calls: request.tool_calls.clone(),
            is_error: request.is_error,
            images: request.images.clone(),
            reasoning: request.reasoning.clone(),
            duration_ms: request.duration_ms,
        }
    }

    pub(crate) fn from_append_once_request(request: &ContextAppendOnceRequest) -> Self {
        Self {
            preset: request.preset,
            name: request.name.clone(),
            tool_call_id: request.tool_call_id.clone(),
            tool_calls: request.tool_calls.clone(),
            is_error: request.is_error,
            images: request.images.clone(),
            reasoning: request.reasoning.clone(),
            duration_ms: request.duration_ms,
        }
    }
}

pub fn validate_session_id(session_id: &str) -> Result<(), ContextError> {
    if session_id.trim().is_empty() {
        return Err(ContextError::InvalidRequest(
            "session_id must not be empty".into(),
        ));
    }
    if session_id.len() > MAX_SESSION_ID_BYTES {
        return Err(ContextError::InvalidRequest(format!(
            "session_id exceeds {MAX_SESSION_ID_BYTES} bytes"
        )));
    }
    Ok(())
}

pub fn validate_request_id(request_id: &str) -> Result<(), ContextError> {
    if request_id.trim().is_empty() {
        return Err(ContextError::InvalidRequest(
            "request_id must not be empty".into(),
        ));
    }
    if request_id.len() > MAX_REQUEST_ID_BYTES {
        return Err(ContextError::InvalidRequest(format!(
            "request_id exceeds {MAX_REQUEST_ID_BYTES} bytes"
        )));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IdempotencyReceipt {
    pub request_id: String,
    pub sequence: u64,
    pub role: ContextRole,
    pub content_hash: u64,
    pub content_len: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionRecord {
    pub format_version: u32,
    pub session_id: String,
    pub revision: u64,
    pub next_sequence: u64,
    pub entries: Vec<ContextEntry>,
    pub summary: Option<StoredSummary>,
    pub idempotency: Vec<IdempotencyReceipt>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SessionState {
    pub session_id: String,
    pub revision: u64,
    pub next_sequence: u64,
    pub entries: Vec<ContextEntry>,
    pub summary: Option<StoredSummary>,
    pub idempotency: Vec<IdempotencyReceipt>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AppendOutcome {
    pub sequence: u64,
    pub total: usize,
    pub compacted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AppendOnceOutcome {
    pub sequence: u64,
    pub total: usize,
    pub duplicate: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompactionOutcome {
    pub changed: bool,
    pub compacted: usize,
    pub remaining: usize,
}

impl SessionState {
    pub(crate) fn new(session_id: String) -> Self {
        Self {
            session_id,
            revision: 0,
            next_sequence: 1,
            entries: Vec::new(),
            summary: None,
            idempotency: Vec::new(),
        }
    }

    pub(crate) fn append(
        &mut self,
        role: ContextRole,
        content: String,
        metadata: EntryMetadata,
        policy: &CompactionPolicy,
    ) -> AppendOutcome {
        self.append_raw(role, content, metadata, policy)
    }

    fn append_raw(
        &mut self,
        role: ContextRole,
        content: String,
        metadata: EntryMetadata,
        policy: &CompactionPolicy,
    ) -> AppendOutcome {
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        self.revision = self.revision.saturating_add(1);
        self.entries.push(ContextEntry {
            session_id: self.session_id.clone(),
            sequence,
            role,
            content,
            images: metadata.images,
            preset: metadata.preset,
            name: metadata.name,
            tool_call_id: metadata.tool_call_id,
            tool_calls: metadata.tool_calls,
            is_error: metadata.is_error,
            reasoning: metadata.reasoning,
            duration_ms: metadata.duration_ms,
        });

        let compacted = if policy.should_compact(&self.entries) {
            match self.compact_prefix(policy.retain_recent) {
                Ok(outcome) => outcome.changed,
                Err(_) => false,
            }
        } else {
            false
        };
        AppendOutcome {
            sequence,
            total: self.active_entry_count(),
            compacted,
        }
    }

    pub(crate) fn append_once(
        &mut self,
        request_id: &str,
        role: ContextRole,
        content: &str,
        metadata: EntryMetadata,
        policy: &CompactionPolicy,
    ) -> Result<AppendOnceOutcome, ContextError> {
        validate_request_id(request_id)?;
        let (content_hash, content_len) = fingerprint(role, content);
        if let Some(receipt) = self
            .idempotency
            .iter()
            .find(|receipt| receipt.request_id == request_id)
        {
            if receipt.role == role
                && receipt.content_hash == content_hash
                && receipt.content_len == content_len
            {
                return Ok(AppendOnceOutcome {
                    sequence: receipt.sequence,
                    total: self.active_entry_count(),
                    duplicate: true,
                });
            }
            return Err(ContextError::IdempotencyConflict(format!(
                "request_id '{request_id}' was already used with different role or content"
            )));
        }

        let outcome = self.append_raw(role, content.to_string(), metadata, policy);
        self.idempotency.push(IdempotencyReceipt {
            request_id: request_id.to_string(),
            sequence: outcome.sequence,
            role,
            content_hash,
            content_len,
        });
        if self.idempotency.len() > MAX_IDEMPOTENCY_RECEIPTS {
            let excess = self.idempotency.len() - MAX_IDEMPOTENCY_RECEIPTS;
            self.idempotency.drain(..excess);
        }
        Ok(AppendOnceOutcome {
            sequence: outcome.sequence,
            total: outcome.total,
            duplicate: false,
        })
    }

    pub(crate) fn history(&self, limit: Option<usize>) -> ContextHistoryResponse {
        let mut entries =
            Vec::with_capacity(self.entries.len() + usize::from(self.summary.is_some()));
        if let Some(summary) = &self.summary {
            entries.push(ContextEntry {
                session_id: self.session_id.clone(),
                sequence: summary.covered_through_sequence,
                role: ContextRole::System,
                content: summary.render(&self.session_id),
                preset: None,
                name: None,
                tool_call_id: None,
                tool_calls: None,
                is_error: None,
                reasoning: None,
                duration_ms: None,

                images: None,
            });
        }
        entries.extend(self.entries.iter().cloned());
        if let Some(limit) = limit {
            if entries.len() > limit {
                entries = entries.split_off(entries.len() - limit);
            }
        }
        ContextHistoryResponse {
            entries,
            summary: self
                .summary
                .as_ref()
                .map(|summary| summary.to_public(&self.session_id)),
        }
    }

    pub(crate) fn compact(
        &mut self,
        keep_recent: usize,
        force: bool,
        policy: &CompactionPolicy,
    ) -> Result<CompactionOutcome, ContextError> {
        policy.validate()?;
        if keep_recent == 0 {
            return Err(ContextError::InvalidRequest(
                "keep_recent must be at least 1".into(),
            ));
        }
        if !force && !policy.should_compact(&self.entries) {
            return Ok(CompactionOutcome {
                changed: false,
                compacted: 0,
                remaining: self.entries.len(),
            });
        }
        self.compact_prefix(keep_recent)
    }

    fn compact_prefix(&mut self, keep_recent: usize) -> Result<CompactionOutcome, ContextError> {
        if keep_recent == 0 {
            return Err(ContextError::InvalidRequest(
                "keep_recent must be at least 1".into(),
            ));
        }
        if self.entries.len() <= keep_recent {
            return Ok(CompactionOutcome {
                changed: false,
                compacted: 0,
                remaining: self.entries.len(),
            });
        }
        let cutoff = self.entries.len() - keep_recent;
        let compacted_entries: Vec<ContextEntry> = self.entries[..cutoff].to_vec();
        let compacted = compacted_entries.len();
        let summary = StoredSummary::extend(self.summary.as_ref(), &compacted_entries)?;
        self.entries.drain(..cutoff);
        self.summary = Some(summary);
        self.revision = self.revision.saturating_add(1);
        Ok(CompactionOutcome {
            changed: true,
            compacted,
            remaining: self.entries.len(),
        })
    }

    pub(crate) fn active_entry_count(&self) -> usize {
        self.entries.len() + usize::from(self.summary.is_some())
    }

    pub(crate) fn to_record(&self) -> SessionRecord {
        SessionRecord {
            format_version: RECORD_FORMAT_VERSION,
            session_id: self.session_id.clone(),
            revision: self.revision,
            next_sequence: self.next_sequence,
            entries: self.entries.clone(),
            summary: self.summary.clone(),
            idempotency: self.idempotency.clone(),
        }
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>, ContextError> {
        serde_json::to_vec(&self.to_record())
            .map_err(|error| ContextError::Encode(error.to_string()))
    }

    pub(crate) fn decode(expected_session_id: &str, bytes: &[u8]) -> Result<Self, ContextError> {
        let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|error| {
            ContextError::CorruptState(format!(
                "session '{expected_session_id}' state is not valid JSON: {error}"
            ))
        })?;
        let version = value
            .get("format_version")
            .and_then(|version| version.as_u64())
            .ok_or_else(|| {
                ContextError::CorruptState(format!(
                    "session '{expected_session_id}' state is missing integer format_version"
                ))
            })?;
        if version != RECORD_FORMAT_VERSION as u64 {
            let version = u32::try_from(version).unwrap_or(u32::MAX);
            return Err(ContextError::UnsupportedVersion(version));
        }
        let record: SessionRecord = serde_json::from_value(value).map_err(|error| {
            ContextError::CorruptState(format!(
                "session '{expected_session_id}' state has an invalid shape: {error}"
            ))
        })?;
        Self::from_record(expected_session_id, record)
    }

    pub(crate) fn from_record(
        expected_session_id: &str,
        record: SessionRecord,
    ) -> Result<Self, ContextError> {
        if record.format_version != RECORD_FORMAT_VERSION {
            return Err(ContextError::UnsupportedVersion(record.format_version));
        }
        let session = Self {
            session_id: record.session_id,
            revision: record.revision,
            next_sequence: record.next_sequence,
            entries: record.entries,
            summary: record.summary,
            idempotency: record.idempotency,
        };
        session.validate()?;
        if session.session_id != expected_session_id {
            return Err(ContextError::CorruptState(format!(
                "session id mismatch: key '{expected_session_id}', record '{}'",
                session.session_id
            )));
        }
        Ok(session)
    }

    pub(crate) fn validate(&self) -> Result<(), ContextError> {
        if self.session_id.trim().is_empty() || self.session_id.len() > MAX_SESSION_ID_BYTES {
            return Err(ContextError::CorruptState(
                "session record has an invalid session_id".into(),
            ));
        }
        if self.next_sequence == 0 {
            return Err(ContextError::CorruptState(
                "session record next_sequence must be at least 1".into(),
            ));
        }
        let mut previous_sequence = 0;
        for entry in &self.entries {
            if entry.session_id != self.session_id {
                return Err(ContextError::CorruptState(format!(
                    "entry in session '{}' carries session_id '{}'",
                    self.session_id, entry.session_id
                )));
            }
            if entry.sequence == 0 || entry.sequence >= self.next_sequence {
                return Err(ContextError::CorruptState(format!(
                    "entry sequence {} is out of range for next_sequence {}",
                    entry.sequence, self.next_sequence
                )));
            }
            if entry.sequence <= previous_sequence {
                return Err(ContextError::CorruptState(format!(
                    "entry sequences are not strictly increasing: {} after {}",
                    entry.sequence, previous_sequence
                )));
            }
            previous_sequence = entry.sequence;
        }
        if let Some(summary) = &self.summary {
            summary.validate()?;
            if summary.covered_through_sequence >= self.next_sequence {
                return Err(ContextError::CorruptState(format!(
                    "summary covers sequence {} but next_sequence is {}",
                    summary.covered_through_sequence, self.next_sequence
                )));
            }
            if let Some(first) = self.entries.first() {
                if first.sequence <= summary.covered_through_sequence {
                    return Err(ContextError::CorruptState(format!(
                        "retained entry sequence {} overlaps summary covered_through {}",
                        first.sequence, summary.covered_through_sequence
                    )));
                }
            }
        }
        if self.idempotency.len() > MAX_IDEMPOTENCY_RECEIPTS {
            return Err(ContextError::CorruptState(format!(
                "idempotency receipts exceed limit {}",
                MAX_IDEMPOTENCY_RECEIPTS
            )));
        }
        let mut request_ids = HashSet::new();
        let mut receipt_sequences = HashSet::new();
        for receipt in &self.idempotency {
            if receipt.request_id.trim().is_empty()
                || receipt.request_id.len() > MAX_REQUEST_ID_BYTES
            {
                return Err(ContextError::CorruptState(
                    "idempotency receipt has an invalid request_id".into(),
                ));
            }
            if !request_ids.insert(receipt.request_id.as_str()) {
                return Err(ContextError::CorruptState(format!(
                    "duplicate idempotency request_id '{}'",
                    receipt.request_id
                )));
            }
            if receipt.sequence == 0 || receipt.sequence >= self.next_sequence {
                return Err(ContextError::CorruptState(format!(
                    "idempotency receipt sequence {} is out of range for next_sequence {}",
                    receipt.sequence, self.next_sequence
                )));
            }
            if !receipt_sequences.insert(receipt.sequence) {
                return Err(ContextError::CorruptState(format!(
                    "duplicate idempotency sequence {}",
                    receipt.sequence
                )));
            }
        }
        Ok(())
    }
}

fn fingerprint(role: ContextRole, content: &str) -> (u64, usize) {
    let mut hash = 0xcbf29ce484222325u64;
    let role_tag = match role {
        ContextRole::System => 1u8,
        ContextRole::User => 2u8,
        ContextRole::Assistant => 3u8,
        ContextRole::Tool => 4u8,
    };
    hash ^= role_tag as u64;
    hash = hash.wrapping_mul(0x100000001b3);
    for byte in content.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    (hash, content.len())
}
