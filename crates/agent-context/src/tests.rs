use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread;

use agent_contracts::{
    AgentPreset, ContextAppendOnceRequest, ContextAppendRequest, ContextClearRequest,
    ContextCompactRequest, ContextHistoryRequest, ContextRole, ContextToolCall,
};
use serde_json::json;

use crate::{
    decode_session_state_key, session_state_key, stage_host_state_entries, CompactionPolicy,
    ContextError, ContextStore, KeyValueState, PersistentContext, LEGACY_STATE_KEY,
    MIGRATION_STAGING_KEY, SESSION_STATE_PREFIX,
};

#[derive(Default)]
struct MockInner {
    data: HashMap<String, Vec<u8>>,
    fail_get: bool,
    fail_set: bool,
    fail_delete: bool,
    fail_list: bool,
}

#[derive(Clone, Default)]
struct MockStorage {
    inner: Arc<Mutex<MockInner>>,
}

impl MockStorage {
    fn raw(&self, key: &str) -> Option<Vec<u8>> {
        self.inner.lock().unwrap().data.get(key).cloned()
    }

    fn put_raw(&self, key: &str, bytes: &[u8]) {
        self.inner
            .lock()
            .unwrap()
            .data
            .insert(key.to_string(), bytes.to_vec());
    }

    fn fail_get(&self, enabled: bool) {
        self.inner.lock().unwrap().fail_get = enabled;
    }

    fn fail_set(&self, enabled: bool) {
        self.inner.lock().unwrap().fail_set = enabled;
    }

    fn fail_delete(&self, enabled: bool) {
        self.inner.lock().unwrap().fail_delete = enabled;
    }

    fn fail_list(&self, enabled: bool) {
        self.inner.lock().unwrap().fail_list = enabled;
    }
}

impl KeyValueState for MockStorage {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, ContextError> {
        let inner = self.inner.lock().unwrap();
        if inner.fail_get {
            return Err(ContextError::StorageUnavailable(
                "host state unavailable".into(),
            ));
        }
        Ok(inner.data.get(key).cloned())
    }

    fn set(&self, key: &str, value: &[u8]) -> Result<(), ContextError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.fail_set {
            return Err(ContextError::Storage("host state write failed".into()));
        }
        inner.data.insert(key.to_string(), value.to_vec());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<bool, ContextError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.fail_delete {
            return Err(ContextError::Storage("host state delete failed".into()));
        }
        Ok(inner.data.remove(key).is_some())
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, ContextError> {
        let inner = self.inner.lock().unwrap();
        if inner.fail_list {
            return Err(ContextError::StorageUnavailable(
                "common storage list unavailable".into(),
            ));
        }
        let mut keys: Vec<String> = inner
            .data
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect();
        keys.sort();
        Ok(keys)
    }
}

fn policy(max_entries: usize, max_chars: usize, retain_recent: usize) -> CompactionPolicy {
    CompactionPolicy {
        max_entries,
        max_chars,
        retain_recent,
    }
}

fn append(
    context: &PersistentContext<MockStorage>,
    session_id: &str,
    role: ContextRole,
    content: &str,
) -> agent_contracts::ContextAppendResponse {
    context
        .append(ContextAppendRequest {
            session_id: session_id.into(),
            role,
            content: content.into(),
            preset: None,
            name: None,
            tool_call_id: None,
            tool_calls: None,
            is_error: None,

            images: None,
            reasoning: None,
            duration_ms: None,
        })
        .unwrap()
}

fn history(
    context: &PersistentContext<MockStorage>,
    session_id: &str,
    limit: Option<usize>,
) -> agent_contracts::ContextHistoryResponse {
    context
        .history(ContextHistoryRequest {
            session_id: session_id.into(),
            limit,
        })
        .unwrap()
}

fn append_once(
    context: &PersistentContext<MockStorage>,
    session_id: &str,
    request_id: &str,
    role: ContextRole,
    content: &str,
) -> agent_contracts::ContextAppendOnceResponse {
    context
        .append_once(ContextAppendOnceRequest {
            session_id: session_id.into(),
            request_id: request_id.into(),
            role,
            content: content.into(),
            preset: None,
            name: None,
            tool_call_id: None,
            tool_calls: None,
            is_error: None,

            images: None,
            reasoning: None,
            duration_ms: None,
        })
        .unwrap()
}

fn legacy_snapshot() -> serde_json::Value {
    json!({
        "sessions": {
            "s1": [
                {"session_id": "s1", "sequence": 1, "role": "user", "content": "hello"},
                {"session_id": "s1", "sequence": 2, "role": "assistant", "content": "hi"}
            ],
            "s2": [
                {"session_id": "s2", "sequence": 3, "role": "user", "content": "other session"}
            ]
        },
        "next_sequence": 3
    })
}

#[test]
fn persists_sessions_and_recovers_across_reload_and_restart() {
    let storage = MockStorage::default();
    let first = PersistentContext::with_default_policy(storage.clone());
    let user = append(&first, "s1", ContextRole::User, "hello");
    assert_eq!(user.sequence, 1);
    assert_eq!(user.total, 1);
    let assistant = append(&first, "s1", ContextRole::Assistant, "hi");
    assert_eq!(assistant.sequence, 2);
    assert_eq!(assistant.total, 2);

    let raw = storage
        .raw(&session_state_key("s1"))
        .expect("session key persisted");
    let record: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(record["format_version"], 2);
    assert_eq!(record["session_id"], "s1");
    assert!(storage.raw(LEGACY_STATE_KEY).is_none());

    drop(first);
    let restarted = PersistentContext::with_default_policy(storage.clone());
    let restored = history(&restarted, "s1", None);
    assert_eq!(restored.entries.len(), 2);
    assert_eq!(restored.entries[0].sequence, 1);
    assert_eq!(restored.entries[0].role, ContextRole::User);
    assert_eq!(restored.entries[0].content, "hello");
    assert_eq!(restored.entries[1].content, "hi");
    assert!(restored.summary.is_none());

    let next = append(&restarted, "s1", ContextRole::User, "after reload");
    assert_eq!(next.sequence, 3);
    assert_eq!(next.total, 3);
}

#[test]
fn isolates_sessions_and_clear_resets_sequence() {
    let storage = MockStorage::default();
    let context = PersistentContext::with_default_policy(storage.clone());
    assert_eq!(append(&context, "s1", ContextRole::User, "a").sequence, 1);
    assert_eq!(
        append(&context, "s1", ContextRole::Assistant, "b").sequence,
        2
    );
    let s2 = append(&context, "s2", ContextRole::User, "c");
    assert_eq!(s2.sequence, 1, "sequence numbers are per session");

    assert_eq!(history(&context, "s1", None).entries.len(), 2);
    assert_eq!(history(&context, "s2", None).entries.len(), 1);
    assert_eq!(history(&context, "s2", None).entries[0].content, "c");

    let cleared = context
        .clear(ContextClearRequest {
            session_id: "s1".into(),
        })
        .unwrap();
    assert_eq!(cleared.removed, 2);
    assert!(history(&context, "s1", None).entries.is_empty());
    assert_eq!(history(&context, "s2", None).entries.len(), 1);

    let again = context
        .clear(ContextClearRequest {
            session_id: "s1".into(),
        })
        .unwrap();
    assert_eq!(again.removed, 0);

    let fresh = append(&context, "s1", ContextRole::User, "fresh");
    assert_eq!(fresh.sequence, 1);
    assert_eq!(fresh.total, 1);
    assert_eq!(history(&context, "s1", None).entries.len(), 1);

    storage.put_raw(&session_state_key("s1"), b"{not-json");
    assert!(matches!(
        context.history(ContextHistoryRequest {
            session_id: "s1".into(),
            limit: None,
        }),
        Err(ContextError::CorruptState(_))
    ));
    assert_eq!(history(&context, "s2", None).entries.len(), 1);
    let recovered = context
        .clear(ContextClearRequest {
            session_id: "s1".into(),
        })
        .unwrap();
    assert_eq!(recovered.removed, 0);
    assert!(storage.raw(&session_state_key("s1")).is_none());
    assert_eq!(
        append(&context, "s1", ContextRole::User, "recovered").sequence,
        1
    );
}

#[test]
fn append_once_deduplicates_across_reload_and_rejects_conflicts() {
    let storage = MockStorage::default();
    let first = PersistentContext::with_default_policy(storage.clone());
    let initial = append_once(&first, "s1", "req-1", ContextRole::User, "hello");
    assert_eq!(initial.sequence, 1);
    assert_eq!(initial.total, 1);
    assert!(!initial.duplicate);

    let duplicate = append_once(&first, "s1", "req-1", ContextRole::User, "hello");
    assert_eq!(duplicate.sequence, 1);
    assert_eq!(duplicate.total, 1);
    assert!(duplicate.duplicate);
    assert_eq!(history(&first, "s1", None).entries.len(), 1);

    let conflict = first.append_once(ContextAppendOnceRequest {
        session_id: "s1".into(),
        request_id: "req-1".into(),
        role: ContextRole::User,
        content: "different".into(),
        preset: None,
        name: None,
        tool_call_id: None,
        tool_calls: None,
        is_error: None,

        images: None,
        reasoning: None,
        duration_ms: None,
    });
    assert!(matches!(
        conflict,
        Err(ContextError::IdempotencyConflict(_))
    ));
    let conflict_role = first.append_once(ContextAppendOnceRequest {
        session_id: "s1".into(),
        request_id: "req-1".into(),
        role: ContextRole::Assistant,
        content: "hello".into(),
        preset: None,
        name: None,
        tool_call_id: None,
        tool_calls: None,
        is_error: None,

        images: None,
        reasoning: None,
        duration_ms: None,
    });
    assert!(matches!(
        conflict_role,
        Err(ContextError::IdempotencyConflict(_))
    ));

    drop(first);
    let reloaded = PersistentContext::with_default_policy(storage.clone());
    let duplicate_after_reload = append_once(&reloaded, "s1", "req-1", ContextRole::User, "hello");
    assert!(duplicate_after_reload.duplicate);
    assert_eq!(duplicate_after_reload.sequence, 1);
    let second = append_once(&reloaded, "s1", "req-2", ContextRole::Assistant, "world");
    assert!(!second.duplicate);
    assert_eq!(second.sequence, 2);
    assert_eq!(history(&reloaded, "s1", None).entries.len(), 2);
}

#[test]
fn auto_compacts_over_entry_threshold_and_survives_reload() {
    let storage = MockStorage::default();
    let context = PersistentContext::new(storage.clone(), policy(4, 100_000, 2)).unwrap();
    for index in 1..=4 {
        append(
            &context,
            "s1",
            if index % 2 == 0 {
                ContextRole::Assistant
            } else {
                ContextRole::User
            },
            &format!("message {index}"),
        );
    }
    assert!(history(&context, "s1", None).summary.is_none());

    let fifth = append(&context, "s1", ContextRole::Assistant, "message 5");
    assert_eq!(fifth.sequence, 5);
    assert_eq!(fifth.total, 3, "summary plus two retained messages");

    let compacted = history(&context, "s1", None);
    assert_eq!(compacted.entries.len(), 3);
    assert_eq!(compacted.entries[0].role, ContextRole::System);
    assert_eq!(compacted.entries[0].sequence, 3);
    assert_eq!(compacted.entries[1].sequence, 4);
    assert_eq!(compacted.entries[2].sequence, 5);
    let summary = compacted.summary.as_ref().expect("summary metadata");
    assert_eq!(summary.session_id, "s1");
    assert_eq!(summary.strategy, crate::SUMMARY_STRATEGY);
    assert_eq!(summary.covered_from_sequence, 1);
    assert_eq!(summary.covered_through_sequence, 3);
    assert_eq!(summary.compacted_entries, 3);
    assert_eq!(summary.content, compacted.entries[0].content);
    assert!(summary.content.contains("covered_sequences=1..=3"));
    assert!(summary
        .content
        .contains("roles=system:0,user:2,assistant:1,tool:0"));
    assert!(summary.content.contains("#1 user: message 1"));
    assert!(summary.content.contains("#3 user: message 3"));

    let limited = history(&context, "s1", Some(1));
    assert_eq!(limited.entries.len(), 1);
    assert_eq!(limited.entries[0].sequence, 5);
    assert!(
        limited.summary.is_some(),
        "summary metadata remains traceable"
    );

    drop(context);
    let reloaded = PersistentContext::new(storage.clone(), policy(4, 100_000, 2)).unwrap();
    let restored = history(&reloaded, "s1", None);
    assert_eq!(restored.entries, compacted.entries);
    assert_eq!(restored.summary, compacted.summary);

    assert_eq!(
        append(&reloaded, "s1", ContextRole::User, "message 6").sequence,
        6
    );
    assert_eq!(
        append(&reloaded, "s1", ContextRole::Assistant, "message 7").sequence,
        7
    );
    let seventh = append(&reloaded, "s1", ContextRole::User, "message 8");
    assert_eq!(seventh.sequence, 8);
    assert_eq!(seventh.total, 3);
    let merged = history(&reloaded, "s1", None);
    let summary = merged.summary.unwrap();
    assert_eq!(summary.covered_from_sequence, 1);
    assert_eq!(summary.covered_through_sequence, 6);
    assert_eq!(summary.compacted_entries, 6);
    assert!(summary.content.contains("#4 assistant: message 4"));
    assert!(summary.content.contains("#6 user: message 6"));
    assert_eq!(merged.entries[0].sequence, 6);
    assert_eq!(merged.entries[1].sequence, 7);
    assert_eq!(merged.entries[2].sequence, 8);
}

#[test]
fn auto_compacts_over_character_threshold() {
    let storage = MockStorage::default();
    let context = PersistentContext::new(storage.clone(), policy(100, 50, 1)).unwrap();
    let thirty = "x".repeat(30);
    append(&context, "s1", ContextRole::User, &thirty);
    assert!(history(&context, "s1", None).summary.is_none());
    append(&context, "s1", ContextRole::Assistant, &thirty);
    let compacted = history(&context, "s1", None);
    let summary = compacted.summary.unwrap();
    assert_eq!(summary.covered_through_sequence, 1);
    assert_eq!(summary.compacted_entries, 1);
    assert_eq!(compacted.entries.len(), 2);
    assert_eq!(compacted.entries[1].sequence, 2);

    append(&context, "s1", ContextRole::User, &thirty);
    let compacted = history(&context, "s1", None);
    let summary = compacted.summary.unwrap();
    assert_eq!(summary.covered_from_sequence, 1);
    assert_eq!(summary.covered_through_sequence, 2);
    assert_eq!(summary.compacted_entries, 2);
    assert_eq!(compacted.entries.len(), 2);
    assert_eq!(compacted.entries[1].sequence, 3);
}

#[test]
fn manual_compaction_respects_force_keep_recent_and_validation() {
    let storage = MockStorage::default();
    let context = PersistentContext::new(storage.clone(), policy(24, 8192, 8)).unwrap();
    for index in 1..=5 {
        append(
            &context,
            "s1",
            ContextRole::User,
            &format!("manual message {index}"),
        );
    }
    let unchanged = context
        .compact(ContextCompactRequest {
            session_id: "s1".into(),
            keep_recent: Some(2),
            force: false,
        })
        .unwrap();
    assert!(!unchanged.changed);
    assert_eq!(unchanged.compacted, 0);
    assert_eq!(unchanged.remaining, 5);
    assert!(unchanged.summary.is_none());

    let compacted = context
        .compact(ContextCompactRequest {
            session_id: "s1".into(),
            keep_recent: Some(2),
            force: true,
        })
        .unwrap();
    assert!(compacted.changed);
    assert_eq!(compacted.compacted, 3);
    assert_eq!(compacted.remaining, 2);
    let summary = compacted.summary.as_ref().unwrap();
    assert_eq!(summary.covered_from_sequence, 1);
    assert_eq!(summary.covered_through_sequence, 3);
    assert_eq!(summary.compacted_entries, 3);
    assert_eq!(
        summary.content,
        history(&context, "s1", None).summary.unwrap().content
    );

    let invalid = context.compact(ContextCompactRequest {
        session_id: "s1".into(),
        keep_recent: Some(0),
        force: true,
    });
    assert!(matches!(invalid, Err(ContextError::InvalidRequest(_))));

    let no_op = context
        .compact(ContextCompactRequest {
            session_id: "s1".into(),
            keep_recent: Some(10),
            force: true,
        })
        .unwrap();
    assert!(!no_op.changed);
    assert_eq!(no_op.remaining, 2);

    let missing = context
        .compact(ContextCompactRequest {
            session_id: "missing".into(),
            keep_recent: None,
            force: true,
        })
        .unwrap();
    assert!(!missing.changed);
    assert_eq!(missing.remaining, 0);
    assert!(missing.summary.is_none());
}

#[test]
fn summary_is_bounded_and_traceable_when_many_entries_compact() {
    let storage = MockStorage::default();
    let context = PersistentContext::new(storage.clone(), policy(100, 100_000, 8)).unwrap();
    for index in 1..=30 {
        append(
            &context,
            "s1",
            if index % 2 == 0 {
                ContextRole::Assistant
            } else {
                ContextRole::User
            },
            &format!("entry number {index} with some detail {}", "x".repeat(80)),
        );
    }
    let first = context
        .compact(ContextCompactRequest {
            session_id: "s1".into(),
            keep_recent: Some(5),
            force: true,
        })
        .unwrap();
    let summary = first.summary.as_ref().unwrap();
    assert_eq!(summary.covered_from_sequence, 1);
    assert_eq!(summary.covered_through_sequence, 25);
    assert_eq!(summary.compacted_entries, 25);
    assert!(summary.content.contains("covered_sequences=1..=25"));
    assert!(summary.content.contains("compacted_entries=25"));
    assert!(summary
        .content
        .contains("roles=system:0,user:13,assistant:12,tool:0"));
    assert!(summary.content.contains("(+9 earlier entries omitted"));
    assert!(summary.content.contains("#10 assistant: entry number 10"));
    assert!(summary.content.contains("#25 user: entry number 25"));
    assert!(!summary.content.contains("#1 user:"));
    assert!(
        summary.content.chars().count() < 2_500,
        "summary remains bounded for long histories"
    );

    let stored: serde_json::Value =
        serde_json::from_slice(&storage.raw(&session_state_key("s1")).unwrap()).unwrap();
    let excerpts = stored["summary"]["excerpts"].as_array().unwrap();
    assert_eq!(excerpts.len(), 16);
    assert_eq!(stored["summary"]["omitted_excerpts"], 9);

    let active = history(&context, "s1", None);
    assert_eq!(active.entries.len(), 6, "synthetic summary + five retained");
    assert_eq!(active.entries[0].sequence, 25);
    assert_eq!(active.entries[1].sequence, 26);
}

#[test]
fn imports_legacy_and_v2_snapshots_idempotently_and_rejects_conflicts() {
    let storage = MockStorage::default();
    let context = PersistentContext::with_default_policy(storage.clone());
    let legacy_bytes = serde_json::to_vec(&legacy_snapshot()).unwrap();
    assert_eq!(context.import_snapshot_bytes(&legacy_bytes).unwrap(), 2);
    assert_eq!(context.import_snapshot_bytes(&legacy_bytes).unwrap(), 2);
    let migrated = history(&context, "s1", None);
    assert_eq!(migrated.entries.len(), 2);
    assert_eq!(migrated.entries[0].sequence, 1);
    assert_eq!(
        append(&context, "s1", ContextRole::User, "third").sequence,
        3
    );
    assert_eq!(
        append(&context, "s2", ContextRole::Assistant, "fourth").sequence,
        4
    );

    let conflicting = json!({
        "sessions": {
            "s1": [
                {"session_id": "s1", "sequence": 1, "role": "user", "content": "different"}
            ]
        },
        "next_sequence": 1
    });
    assert!(matches!(
        context.import_snapshot_bytes(&serde_json::to_vec(&conflicting).unwrap()),
        Err(ContextError::Migration(_))
    ));
    assert!(matches!(
        context.import_snapshot_bytes(b"not-json"),
        Err(ContextError::CorruptState(_))
    ));

    let mut source = ContextStore::default();
    source.append(ContextAppendRequest {
        session_id: "s9".into(),
        role: ContextRole::Assistant,
        content: "from v2 snapshot".into(),
        preset: None,
        name: None,
        tool_call_id: None,
        tool_calls: None,
        is_error: None,

        images: None,
        reasoning: None,
        duration_ms: None,
    });
    let snapshot = serde_json::to_vec(&source.snapshot()).unwrap();
    let target = PersistentContext::with_default_policy(MockStorage::default());
    assert_eq!(target.import_snapshot_bytes(&snapshot).unwrap(), 1);
    assert_eq!(
        history(&target, "s9", None).entries[0].content,
        "from v2 snapshot"
    );
}

#[test]
fn stages_host_state_entries_from_schema_1_and_2() {
    let legacy_bytes = serde_json::to_vec(&legacy_snapshot()).unwrap();
    let staged = stage_host_state_entries(
        1,
        vec![
            (LEGACY_STATE_KEY.into(), legacy_bytes.clone()),
            ("unrelated.key".into(), b"keep".to_vec()),
        ],
    )
    .unwrap();
    assert!(staged
        .iter()
        .any(|(key, value)| key == "unrelated.key" && value == b"keep"));
    assert!(!staged.iter().any(|(key, _)| key == LEGACY_STATE_KEY));
    let (_, snapshot_bytes) = staged
        .iter()
        .find(|(key, _)| key == MIGRATION_STAGING_KEY)
        .expect("staging snapshot");
    let snapshot: serde_json::Value = serde_json::from_slice(snapshot_bytes).unwrap();
    assert_eq!(snapshot["format_version"], 2);
    assert_eq!(
        snapshot["sessions"]["s1"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        snapshot["sessions"]["s2"]["entries"][0]["content"],
        "other session"
    );

    let source = PersistentContext::with_default_policy(MockStorage::default());
    append(&source, "s2", ContextRole::User, "one");
    let raw = source.storage().raw(&session_state_key("s2")).unwrap();
    let staged_v2 = stage_host_state_entries(
        2,
        vec![
            (session_state_key("s2"), raw),
            ("unrelated.key".into(), b"keep".to_vec()),
        ],
    )
    .unwrap();
    assert!(staged_v2
        .iter()
        .any(|(key, value)| key == "unrelated.key" && value == b"keep"));
    assert!(!staged_v2
        .iter()
        .any(|(key, _)| key == &session_state_key("s2")));
    let (_, snapshot_bytes) = staged_v2
        .iter()
        .find(|(key, _)| key == MIGRATION_STAGING_KEY)
        .expect("staging snapshot");
    let snapshot: serde_json::Value = serde_json::from_slice(snapshot_bytes).unwrap();
    assert_eq!(snapshot["sessions"]["s2"]["entries"][0]["content"], "one");

    assert_eq!(
        decode_session_state_key(&session_state_key("sessions/测试")),
        Some("sessions/测试".into())
    );
    assert_eq!(
        decode_session_state_key("agent.context.v2.session.zz"),
        None
    );

    assert!(matches!(
        stage_host_state_entries(1, vec![(LEGACY_STATE_KEY.into(), b"bad".to_vec())]),
        Err(ContextError::CorruptState(_))
    ));
    assert!(matches!(
        stage_host_state_entries(
            2,
            vec![("agent.context.v2.session.zz".into(), b"{}".to_vec())]
        ),
        Err(ContextError::Migration(_))
    ));
    assert!(matches!(
        stage_host_state_entries(3, vec![]),
        Err(ContextError::UnsupportedVersion(3))
    ));
}

#[test]
fn rejects_corrupt_and_unsupported_session_records() {
    let storage = MockStorage::default();
    let context = PersistentContext::with_default_policy(storage.clone());
    let request = || ContextHistoryRequest {
        session_id: "s1".into(),
        limit: None,
    };

    storage.put_raw(&session_state_key("s1"), b"not-json");
    assert!(matches!(
        context.history(request()),
        Err(ContextError::CorruptState(_))
    ));
    assert!(matches!(
        context.append(ContextAppendRequest {
            session_id: "s1".into(),
            role: ContextRole::User,
            content: "x".into(),
            preset: None,
            name: None,
            tool_call_id: None,
            tool_calls: None,
            is_error: None,

            images: None,
            reasoning: None,
            duration_ms: None,
        }),
        Err(ContextError::CorruptState(_))
    ));

    storage.put_raw(
        &session_state_key("s1"),
        br#"{"format_version":99,"session_id":"s1"}"#,
    );
    assert!(matches!(
        context.history(request()),
        Err(ContextError::UnsupportedVersion(99))
    ));

    let mismatched = json!({
        "format_version": 2,
        "session_id": "other",
        "revision": 1,
        "next_sequence": 2,
        "entries": [{"session_id": "other", "sequence": 1, "role": "user", "content": "x"}],
        "summary": null,
        "idempotency": []
    });
    storage.put_raw(
        &session_state_key("s1"),
        &serde_json::to_vec(&mismatched).unwrap(),
    );
    assert!(matches!(
        context.history(request()),
        Err(ContextError::CorruptState(_))
    ));

    let unordered = json!({
        "format_version": 2,
        "session_id": "s1",
        "revision": 1,
        "next_sequence": 4,
        "entries": [
            {"session_id": "s1", "sequence": 2, "role": "user", "content": "b"},
            {"session_id": "s1", "sequence": 1, "role": "user", "content": "a"}
        ],
        "summary": null,
        "idempotency": []
    });
    storage.put_raw(
        &session_state_key("s1"),
        &serde_json::to_vec(&unordered).unwrap(),
    );
    assert!(matches!(
        context.history(request()),
        Err(ContextError::CorruptState(_))
    ));

    let bad_summary = json!({
        "format_version": 2,
        "session_id": "s1",
        "revision": 1,
        "next_sequence": 3,
        "entries": [],
        "summary": {
            "strategy": "extractive-v1",
            "covered_from_sequence": 1,
            "covered_through_sequence": 2,
            "compacted_entries": 2,
            "role_counts": {"system": 0, "user": 1, "assistant": 0, "tool": 0},
            "excerpts": [],
            "omitted_excerpts": 2
        },
        "idempotency": []
    });
    storage.put_raw(
        &session_state_key("s1"),
        &serde_json::to_vec(&bad_summary).unwrap(),
    );
    assert!(matches!(
        context.history(request()),
        Err(ContextError::CorruptState(_))
    ));
}

#[test]
fn reports_storage_failures_without_partial_writes() {
    let storage = MockStorage::default();
    let context = PersistentContext::with_default_policy(storage.clone());
    append(&context, "s1", ContextRole::User, "saved");

    storage.fail_get(true);
    assert!(matches!(
        context.history(ContextHistoryRequest {
            session_id: "s1".into(),
            limit: None,
        }),
        Err(ContextError::StorageUnavailable(_))
    ));
    storage.fail_get(false);

    storage.fail_set(true);
    assert!(matches!(
        context.append(ContextAppendRequest {
            session_id: "s1".into(),
            role: ContextRole::Assistant,
            content: "not persisted".into(),
            preset: None,
            name: None,
            tool_call_id: None,
            tool_calls: None,
            is_error: None,

            images: None,
            reasoning: None,
            duration_ms: None,
        }),
        Err(ContextError::Storage(_))
    ));
    storage.fail_set(false);
    let entries = history(&context, "s1", None).entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].content, "saved");

    storage.fail_delete(true);
    assert!(matches!(
        context.clear(ContextClearRequest {
            session_id: "s1".into(),
        }),
        Err(ContextError::Storage(_))
    ));
    storage.fail_delete(false);
    assert_eq!(history(&context, "s1", None).entries.len(), 1);

    let legacy_bytes = serde_json::to_vec(&legacy_snapshot()).unwrap();
    storage.fail_list(true);
    assert!(matches!(
        context.import_snapshot_bytes(&legacy_bytes),
        Err(ContextError::StorageUnavailable(_))
    ));
    storage.fail_list(false);
    let target = PersistentContext::with_default_policy(MockStorage::default());
    assert_eq!(target.import_snapshot_bytes(&legacy_bytes).unwrap(), 2);
    assert!(!SESSION_STATE_PREFIX.is_empty());
}

#[test]
fn validates_requests_and_policies() {
    assert!(matches!(
        PersistentContext::new(MockStorage::default(), policy(4, 100, 0)),
        Err(ContextError::InvalidRequest(_))
    ));
    assert!(matches!(
        PersistentContext::new(MockStorage::default(), policy(4, 100, 4)),
        Err(ContextError::InvalidRequest(_))
    ));
    assert!(matches!(
        PersistentContext::new(MockStorage::default(), policy(4, 0, 2)),
        Err(ContextError::InvalidRequest(_))
    ));

    let context = PersistentContext::with_default_policy(MockStorage::default());
    assert!(matches!(
        context.append(ContextAppendRequest {
            session_id: " ".into(),
            role: ContextRole::User,
            content: "x".into(),
            preset: None,
            name: None,
            tool_call_id: None,
            tool_calls: None,
            is_error: None,

            images: None,
            reasoning: None,
            duration_ms: None,
        }),
        Err(ContextError::InvalidRequest(_))
    ));
    assert!(matches!(
        context.history(ContextHistoryRequest {
            session_id: "x".repeat(257),
            limit: None,
        }),
        Err(ContextError::InvalidRequest(_))
    ));
    assert!(matches!(
        context.clear(ContextClearRequest {
            session_id: "".into(),
        }),
        Err(ContextError::InvalidRequest(_))
    ));
    assert!(matches!(
        context.append_once(ContextAppendOnceRequest {
            session_id: "s1".into(),
            request_id: "".into(),
            role: ContextRole::User,
            content: "x".into(),
            preset: None,
            name: None,
            tool_call_id: None,
            tool_calls: None,
            is_error: None,

            images: None,
            reasoning: None,
            duration_ms: None,
        }),
        Err(ContextError::InvalidRequest(_))
    ));
}

#[test]
fn snapshot_restore_round_trips_and_migrates_legacy_value() {
    let mut store = ContextStore::default();
    store.append(ContextAppendRequest {
        session_id: "s1".into(),
        role: ContextRole::User,
        content: "hello".into(),
        preset: None,
        name: None,
        tool_call_id: None,
        tool_calls: None,
        is_error: None,

        images: None,
        reasoning: None,
        duration_ms: None,
    });
    store.append(ContextAppendRequest {
        session_id: "s1".into(),
        role: ContextRole::Assistant,
        content: "hi".into(),
        preset: None,
        name: None,
        tool_call_id: None,
        tool_calls: None,
        is_error: None,

        images: None,
        reasoning: None,
        duration_ms: None,
    });
    store.append(ContextAppendRequest {
        session_id: "s2".into(),
        role: ContextRole::User,
        content: "second".into(),
        preset: None,
        name: None,
        tool_call_id: None,
        tool_calls: None,
        is_error: None,

        images: None,
        reasoning: None,
        duration_ms: None,
    });
    let snapshot = store.snapshot();
    assert_eq!(snapshot["format_version"], 2);
    let restored = ContextStore::restore(snapshot).unwrap();
    let s1 = restored.history(ContextHistoryRequest {
        session_id: "s1".into(),
        limit: None,
    });
    assert_eq!(s1.entries.len(), 2);
    assert_eq!(s1.entries[0].content, "hello");
    let s2 = restored.history(ContextHistoryRequest {
        session_id: "s2".into(),
        limit: Some(1),
    });
    assert_eq!(s2.entries.len(), 1);
    assert_eq!(s2.entries[0].sequence, 1);

    let legacy = ContextStore::restore(legacy_snapshot()).unwrap();
    let migrated = legacy.history(ContextHistoryRequest {
        session_id: "s2".into(),
        limit: None,
    });
    assert_eq!(migrated.entries.len(), 1);
    assert_eq!(migrated.entries[0].sequence, 3);

    let future = json!({"format_version": 99});
    assert!(matches!(
        ContextStore::restore(future),
        Err(ContextError::UnsupportedVersion(99))
    ));
    assert!(matches!(
        ContextStore::restore(json!({"sessions": {}})),
        Err(ContextError::CorruptState(_))
    ));
}

#[test]
fn concurrent_appends_are_serialized_and_persisted() {
    let storage = MockStorage::default();
    let context =
        Arc::new(PersistentContext::new(storage.clone(), policy(100_000, 100_000_000, 8)).unwrap());
    let mut handles = Vec::new();
    for worker in 0..4 {
        let context = Arc::clone(&context);
        handles.push(thread::spawn(move || {
            for item in 0..10 {
                let response = context
                    .append(ContextAppendRequest {
                        session_id: "shared".into(),
                        role: ContextRole::User,
                        content: format!("w{worker}-{item}"),
                        preset: None,
                        name: None,
                        tool_call_id: None,
                        tool_calls: None,
                        is_error: None,

                        images: None,
                        reasoning: None,
                        duration_ms: None,
                    })
                    .unwrap();
                assert!(response.sequence >= 1);
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let entries = history(&context, "shared", None).entries;
    assert_eq!(entries.len(), 40);
    let mut sequences: Vec<u64> = entries.iter().map(|entry| entry.sequence).collect();
    sequences.sort_unstable();
    assert_eq!(sequences, (1..=40).collect::<Vec<_>>());

    let reloaded = PersistentContext::new(storage, policy(100_000, 100_000_000, 8)).unwrap();
    assert_eq!(history(&reloaded, "shared", None).entries.len(), 40);
}

#[test]
fn concurrent_append_once_is_idempotent() {
    let storage = MockStorage::default();
    let context = Arc::new(PersistentContext::with_default_policy(storage.clone()));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let context = Arc::clone(&context);
        handles.push(thread::spawn(move || {
            context
                .append_once(ContextAppendOnceRequest {
                    session_id: "shared".into(),
                    request_id: "same-request".into(),
                    role: ContextRole::User,
                    content: "only once".into(),
                    preset: None,
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    is_error: None,

                    images: None,
                    reasoning: None,
                    duration_ms: None,
                })
                .unwrap()
        }));
    }
    let responses: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    assert!(responses.iter().all(|response| response.sequence == 1));
    assert!(responses.iter().all(|response| response.total == 1));
    assert_eq!(
        responses
            .iter()
            .filter(|response| !response.duplicate)
            .count(),
        1
    );
    assert_eq!(history(&context, "shared", None).entries.len(), 1);
}

#[test]
fn small_sessions_keep_default_store_behavior() {
    let mut store = ContextStore::default();
    store.append(ContextAppendRequest {
        session_id: "s1".into(),
        role: ContextRole::User,
        content: "hello".into(),
        preset: None,
        name: None,
        tool_call_id: None,
        tool_calls: None,
        is_error: None,

        images: None,
        reasoning: None,
        duration_ms: None,
    });
    store.append(ContextAppendRequest {
        session_id: "s1".into(),
        role: ContextRole::Assistant,
        content: "hi".into(),
        preset: None,
        name: None,
        tool_call_id: None,
        tool_calls: None,
        is_error: None,

        images: None,
        reasoning: None,
        duration_ms: None,
    });
    let limited = store.history(ContextHistoryRequest {
        session_id: "s1".into(),
        limit: Some(1),
    });
    assert_eq!(limited.entries.len(), 1);
    assert_eq!(limited.entries[0].content, "hi");
    let restored = ContextStore::restore(store.snapshot()).unwrap();
    assert_eq!(
        restored
            .history(ContextHistoryRequest {
                session_id: "s1".into(),
                limit: None,
            })
            .entries
            .len(),
        2
    );
}

#[test]
fn entry_metadata_round_trips_through_storage_and_compaction() {
    let storage = MockStorage::default();
    let context = PersistentContext::new(storage.clone(), policy(4, 100_000, 2)).unwrap();
    context
        .append(ContextAppendRequest {
            session_id: "s1".into(),
            role: ContextRole::Assistant,
            content: String::new(),
            preset: Some(AgentPreset::Banana),
            name: Some("assistant".into()),
            tool_call_id: None,
            tool_calls: Some(vec![ContextToolCall {
                id: "call_1".into(),
                name: "click".into(),
                arguments: json!({"target": "banana.button"}),
            }]),
            is_error: None,

            images: None,
            reasoning: Some("plan the click".into()),
            duration_ms: None,
        })
        .unwrap();
    context
        .append_once(ContextAppendOnceRequest {
            session_id: "s1".into(),
            request_id: "tool-result-1".into(),
            role: ContextRole::Tool,
            content: "{\"ok\":true}".into(),
            preset: Some(AgentPreset::Banana),
            name: Some("click".into()),
            tool_call_id: Some("call_1".into()),
            tool_calls: None,
            is_error: Some(false),

            images: None,
            reasoning: None,
            duration_ms: Some(123),
        })
        .unwrap();

    drop(context);
    let reloaded = PersistentContext::new(storage.clone(), policy(4, 100_000, 2)).unwrap();
    let restored = history(&reloaded, "s1", None);
    assert_eq!(restored.entries.len(), 2);
    let assistant = &restored.entries[0];
    assert_eq!(assistant.preset, Some(AgentPreset::Banana));
    assert_eq!(assistant.name.as_deref(), Some("assistant"));
    assert_eq!(assistant.tool_call_id, None);
    let tool_calls = assistant.tool_calls.as_ref().expect("tool calls persisted");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].id, "call_1");
    assert_eq!(tool_calls[0].name, "click");
    assert_eq!(tool_calls[0].arguments["target"], "banana.button");
    assert_eq!(assistant.is_error, None);
    assert_eq!(assistant.reasoning.as_deref(), Some("plan the click"));
    assert_eq!(assistant.duration_ms, None);
    let tool = &restored.entries[1];
    assert_eq!(tool.preset, Some(AgentPreset::Banana));
    assert_eq!(tool.name.as_deref(), Some("click"));
    assert_eq!(tool.tool_call_id.as_deref(), Some("call_1"));
    assert_eq!(tool.tool_calls, None);
    assert_eq!(tool.is_error, Some(false));
    assert_eq!(tool.reasoning, None);
    assert_eq!(tool.duration_ms, Some(123));

    // Compaction may cover older entries, but retained entries keep their metadata.
    append(&reloaded, "s1", ContextRole::User, "later message 3");
    reloaded
        .append(ContextAppendRequest {
            session_id: "s1".into(),
            role: ContextRole::User,
            content: "later message 4".into(),
            preset: Some(AgentPreset::Normal),
            name: Some("kept".into()),
            tool_call_id: Some("call_kept".into()),
            tool_calls: None,
            is_error: Some(true),

            images: None,
            reasoning: None,
            duration_ms: None,
        })
        .unwrap();
    append(&reloaded, "s1", ContextRole::User, "later message 5");
    let compacted = history(&reloaded, "s1", None);
    assert_eq!(compacted.entries.len(), 3);
    let summary_entry = &compacted.entries[0];
    assert_eq!(summary_entry.role, ContextRole::System);
    assert_eq!(summary_entry.sequence, 3);
    assert_eq!(summary_entry.preset, None);
    assert_eq!(summary_entry.tool_calls, None);
    assert_eq!(summary_entry.reasoning, None);
    assert_eq!(summary_entry.duration_ms, None);
    assert!(!summary_entry.content.contains("plan the click"));
    let retained = &compacted.entries[1];
    assert_eq!(retained.sequence, 4);
    assert_eq!(retained.content, "later message 4");
    assert_eq!(retained.preset, Some(AgentPreset::Normal));
    assert_eq!(retained.name.as_deref(), Some("kept"));
    assert_eq!(retained.tool_call_id.as_deref(), Some("call_kept"));
    assert_eq!(retained.is_error, Some(true));
    assert!(compacted.summary.is_some());
}

#[test]
fn context_store_preserves_metadata_across_snapshot_restore() {
    let mut store = ContextStore::default();
    store.append(ContextAppendRequest {
        session_id: "s1".into(),
        role: ContextRole::Assistant,
        content: "calling".into(),
        preset: Some(AgentPreset::Banana),
        name: Some("assistant".into()),
        tool_call_id: None,
        tool_calls: Some(vec![ContextToolCall {
            id: "call_1".into(),
            name: "click".into(),
            arguments: json!({"target": "banana.button"}),
        }]),
        is_error: None,

        images: None,
        reasoning: None,
        duration_ms: None,
    });
    let restored = ContextStore::restore(store.snapshot()).unwrap();
    let entries = restored
        .history(ContextHistoryRequest {
            session_id: "s1".into(),
            limit: None,
        })
        .entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].preset, Some(AgentPreset::Banana));
    assert_eq!(entries[0].name.as_deref(), Some("assistant"));
    let tool_calls = entries[0].tool_calls.as_ref().unwrap();
    assert_eq!(tool_calls[0].id, "call_1");
    assert_eq!(tool_calls[0].arguments["target"], "banana.button");
}

#[test]
fn legacy_session_record_json_without_metadata_deserializes() {
    let storage = MockStorage::default();
    let legacy_record = json!({
        "format_version": 2,
        "session_id": "s1",
        "revision": 1,
        "next_sequence": 2,
        "entries": [
            {"session_id": "s1", "sequence": 1, "role": "user", "content": "old entry"}
        ],
        "summary": null,
        "idempotency": []
    });
    storage.put_raw(
        &session_state_key("s1"),
        &serde_json::to_vec(&legacy_record).unwrap(),
    );
    let context = PersistentContext::with_default_policy(storage.clone());
    let entries = history(&context, "s1", None).entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].content, "old entry");
    assert_eq!(entries[0].preset, None);
    assert_eq!(entries[0].name, None);
    assert_eq!(entries[0].tool_call_id, None);
    assert_eq!(entries[0].tool_calls, None);
    assert_eq!(entries[0].is_error, None);

    let next = append(&context, "s1", ContextRole::Assistant, "new entry");
    assert_eq!(next.sequence, 2);
    let entries = history(&context, "s1", None).entries;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].content, "new entry");
}
