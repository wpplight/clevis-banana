use std::collections::HashMap;

use agent_contracts::{
    ContextAppendRequest, ContextAppendResponse, ContextClearRequest, ContextClearResponse,
    ContextEntry, ContextHistoryRequest, ContextHistoryResponse,
};

#[derive(Debug, Default, Clone)]
pub struct ContextStore {
    sessions: HashMap<String, Vec<ContextEntry>>,
    next_sequence: u64,
}

impl ContextStore {
    pub fn append(&mut self, request: ContextAppendRequest) -> ContextAppendResponse {
        self.next_sequence += 1;
        let session_id = request.session_id;
        let entries = self.sessions.entry(session_id.clone()).or_default();
        entries.push(ContextEntry {
            session_id,
            sequence: self.next_sequence,
            role: request.role,
            content: request.content,
        });
        ContextAppendResponse {
            sequence: self.next_sequence,
            total: entries.len(),
        }
    }

    pub fn history(&self, request: ContextHistoryRequest) -> ContextHistoryResponse {
        let mut entries = self
            .sessions
            .get(&request.session_id)
            .cloned()
            .unwrap_or_default();
        if let Some(limit) = request.limit {
            let start = entries.len().saturating_sub(limit);
            entries = entries.split_off(start);
        }
        ContextHistoryResponse { entries }
    }

    pub fn clear(&mut self, request: ContextClearRequest) -> ContextClearResponse {
        let removed = self
            .sessions
            .remove(&request.session_id)
            .map(|entries| entries.len())
            .unwrap_or(0);
        ContextClearResponse { removed }
    }

    pub fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({ "sessions": self.sessions, "next_sequence": self.next_sequence })
    }

    pub fn restore(value: serde_json::Value) -> Result<Self, serde_json::Error> {
        #[derive(serde::Deserialize)]
        struct Snapshot {
            sessions: HashMap<String, Vec<ContextEntry>>,
            next_sequence: u64,
        }
        let snapshot: Snapshot = serde_json::from_value(value)?;
        Ok(Self {
            sessions: snapshot.sessions,
            next_sequence: snapshot.next_sequence,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_contracts::ContextRole;

    #[test]
    fn context_round_trips_and_limits_history() {
        let mut store = ContextStore::default();
        store.append(ContextAppendRequest {
            session_id: "s1".into(),
            role: ContextRole::User,
            content: "hello".into(),
        });
        store.append(ContextAppendRequest {
            session_id: "s1".into(),
            role: ContextRole::Assistant,
            content: "hi".into(),
        });
        let history = store.history(ContextHistoryRequest {
            session_id: "s1".into(),
            limit: Some(1),
        });
        assert_eq!(history.entries.len(), 1);
        assert_eq!(history.entries[0].content, "hi");
        let restored = ContextStore::restore(store.snapshot()).unwrap();
        assert_eq!(
            restored
                .history(ContextHistoryRequest {
                    session_id: "s1".into(),
                    limit: None
                })
                .entries
                .len(),
            2
        );
    }
}
