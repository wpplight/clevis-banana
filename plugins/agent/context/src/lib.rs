#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use agent_context::{
    import_snapshot_into_storage, stage_host_state_entries, ContextError, KeyValueState,
    PersistentContext, LEGACY_STATE_KEY, MIGRATION_STAGING_KEY, SESSION_STATE_PREFIX,
};
use agent_contracts::{
    ContextAppendOnceRequest, ContextAppendRequest, ContextClearRequest, ContextCompactRequest,
    ContextHistoryRequest,
};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};
use rpc::imports::common_storage::Client as StorageClient;
use rpc::types::{StorageDeleteRequest, StorageGetRequest, StorageListRequest, StoragePutRequest};

const STORAGE_PATH: &str = "/agent/context";

struct HostStorage {
    host: Arc<HostContext>,
    staging_import: Arc<AtomicBool>,
}

impl HostStorage {
    fn storage(&self) -> StorageClient<'_> {
        StorageClient::new(&self.host)
    }

    fn get_stored(&self, key: &str) -> Result<Option<Vec<u8>>, ContextError> {
        let response = self
            .storage()
            .get(&StorageGetRequest {
                path: STORAGE_PATH.into(),
                key: key.into(),
            })
            .map_err(map_storage_error)?;
        Ok(if response.found {
            Some(response.payload)
        } else {
            None
        })
    }

    fn put_stored(&self, key: &str, value: &[u8]) -> Result<(), ContextError> {
        let ok = self
            .storage()
            .put(&StoragePutRequest {
                path: STORAGE_PATH.into(),
                key: key.into(),
                payload: value.to_vec(),
            })
            .map_err(map_storage_error)?;
        if ok {
            Ok(())
        } else {
            Err(ContextError::Storage(
                "common storage put returned false".into(),
            ))
        }
    }

    fn delete_stored(&self, key: &str) -> Result<bool, ContextError> {
        self.storage()
            .delete(&StorageDeleteRequest {
                path: STORAGE_PATH.into(),
                key: key.into(),
            })
            .map_err(map_storage_error)
    }

    fn import_staging_if_present(&self) -> Result<(), ContextError> {
        if self.staging_import.load(Ordering::Acquire) {
            return Ok(());
        }
        let bytes = match self.host.state_get(MIGRATION_STAGING_KEY) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok(()),
            Err(error) if legacy_state_unavailable(&error) => return Ok(()),
            Err(error) => return Err(map_host_error(error)),
        };
        if self.staging_import.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let result = import_snapshot_into_storage(self, &bytes);
        self.staging_import.store(false, Ordering::Release);
        result?;
        let _ = self.host.state_delete(MIGRATION_STAGING_KEY);
        Ok(())
    }
}

impl KeyValueState for HostStorage {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, ContextError> {
        if let Some(payload) = self.get_stored(key)? {
            return Ok(Some(payload));
        }
        if !key.starts_with(SESSION_STATE_PREFIX) {
            return Ok(None);
        }
        // A Clevis state-schema migration may stage its result after this
        // generation was constructed. Import it on first miss and retry.
        self.import_staging_if_present()?;
        if let Some(payload) = self.get_stored(key)? {
            return Ok(Some(payload));
        }
        // One-time compatibility fallback for schema 2 per-session host-state
        // records. The record is copied into /common/storage and the host key
        // is removed after a successful write.
        match self.host.state_get(key) {
            Ok(Some(bytes)) => {
                self.put_stored(key, &bytes)?;
                let _ = self.host.state_delete(key);
                Ok(Some(bytes))
            }
            Ok(None) => Ok(None),
            Err(error) if legacy_state_unavailable(&error) => Ok(None),
            Err(error) => Err(map_host_error(error)),
        }
    }

    fn set(&self, key: &str, value: &[u8]) -> Result<(), ContextError> {
        self.put_stored(key, value)?;
        // Best-effort cleanup of any stale schema 2 host-state copy.
        let _ = self.host.state_delete(key);
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<bool, ContextError> {
        let deleted = self.delete_stored(key)?;
        let legacy_deleted = self.host.state_delete(key).unwrap_or(false);
        Ok(deleted || legacy_deleted)
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, ContextError> {
        let response = self
            .storage()
            .list(&StorageListRequest {
                path: STORAGE_PATH.into(),
                prefix: prefix.into(),
            })
            .map_err(map_storage_error)?;
        Ok(response.keys)
    }
}

struct ContextPlugin {
    context: PersistentContext<HostStorage>,
}

fn legacy_state_unavailable(error: &RpcError) -> bool {
    matches!(
        error.code.as_str(),
        "STATE_UNAVAILABLE" | "UNAVAILABLE" | "NOT_FOUND" | "NOT_SUPPORTED"
    )
}

fn map_host_error(error: RpcError) -> ContextError {
    if error.code == "STATE_UNAVAILABLE" {
        ContextError::StorageUnavailable(error.message)
    } else if error.code == "PERMISSION_DENIED" {
        ContextError::PermissionDenied(error.message)
    } else {
        ContextError::Storage(format!("{}: {}", error.code, error.message))
    }
}

fn map_storage_error(error: RpcError) -> ContextError {
    match error.code.as_str() {
        "STATE_UNAVAILABLE" | "UNAVAILABLE" | "NOT_FOUND" => {
            ContextError::StorageUnavailable(format!("{}: {}", error.code, error.message))
        }
        "PERMISSION_DENIED" => ContextError::PermissionDenied(error.message),
        _ => ContextError::Storage(format!("{}: {}", error.code, error.message)),
    }
}

fn map_context_error(error: ContextError) -> RpcError {
    match error {
        ContextError::InvalidRequest(message) => RpcError::new("BAD_REQUEST", message),
        ContextError::CorruptState(message) => RpcError::new("STATE_CORRUPT", message),
        ContextError::UnsupportedVersion(version) => RpcError::new(
            "STATE_VERSION",
            format!("unsupported context state version {version}"),
        ),
        ContextError::Migration(message) => RpcError::new("STATE_MIGRATION", message),
        ContextError::IdempotencyConflict(message) => RpcError::new("CONFLICT", message),
        ContextError::PermissionDenied(message) => RpcError::new("PERMISSION_DENIED", message),
        ContextError::StorageUnavailable(message) => RpcError::new("STATE_UNAVAILABLE", message),
        ContextError::Storage(message) => RpcError::new("STATE_ERROR", message),
        ContextError::Encode(message) => RpcError::new("ENCODE", message),
    }
}

fn decode_json<T: serde::de::DeserializeOwned>(payload: &[u8]) -> Result<T, RpcError> {
    serde_json::from_slice(payload).map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))
}

fn encode_json<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, RpcError> {
    serde_json::to_vec(value).map_err(|error| RpcError::new("ENCODE", error.to_string()))
}

fn read_legacy_host_state(host: &HostContext, key: &str) -> Result<Option<Vec<u8>>, ContextError> {
    match host.state_get(key) {
        Ok(value) => Ok(value),
        Err(error) if legacy_state_unavailable(&error) => Ok(None),
        Err(error) => Err(map_host_error(error)),
    }
}

fn migrate_legacy_host_state(
    host: &HostContext,
    context: &PersistentContext<HostStorage>,
) -> Result<(), ContextError> {
    for key in [MIGRATION_STAGING_KEY, LEGACY_STATE_KEY] {
        if let Some(bytes) = read_legacy_host_state(host, key)? {
            context.import_snapshot_bytes(&bytes)?;
            let _ = host.state_delete(key);
        }
    }
    Ok(())
}

fn migrate_state_snapshot(
    from_schema: u32,
    to_schema: u32,
    snapshot: &[u8],
) -> Result<Vec<u8>, RpcError> {
    if to_schema != 3 || (from_schema != 1 && from_schema != 2) {
        return Err(RpcError::new(
            "NOT_SUPPORTED",
            format!("unsupported context state migration {from_schema} -> {to_schema}"),
        ));
    }
    let entries: Vec<(Vec<u8>, Vec<u8>)> = bincode::deserialize(snapshot).map_err(|error| {
        RpcError::new(
            "STATE_MIGRATION",
            format!("invalid context state migration snapshot: {error}"),
        )
    })?;
    let mut string_entries = Vec::with_capacity(entries.len());
    for (key, value) in entries {
        let key = String::from_utf8(key).map_err(|error| {
            RpcError::new(
                "STATE_MIGRATION",
                format!("context state key is not UTF-8: {error}"),
            )
        })?;
        string_entries.push((key, value));
    }
    let migrated =
        stage_host_state_entries(from_schema, string_entries).map_err(map_context_error)?;
    let encoded: Vec<(Vec<u8>, Vec<u8>)> = migrated
        .into_iter()
        .map(|(key, value)| (key.into_bytes(), value))
        .collect();
    bincode::serialize(&encoded).map_err(|error| {
        RpcError::new(
            "STATE_MIGRATION",
            format!("failed to encode migrated context state: {error}"),
        )
    })
}

impl Plugin for ContextPlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 = clevis_plugin_sdk::clevis_abi::CAP_SYNC;

    fn new(host: HostContext, _config: &[u8]) -> Result<Self, RpcError> {
        let host = Arc::new(host);
        let context = PersistentContext::with_default_policy(HostStorage {
            host: Arc::clone(&host),
            staging_import: Arc::new(AtomicBool::new(false)),
        });
        migrate_legacy_host_state(&host, &context).map_err(map_context_error)?;
        Ok(Self { context })
    }

    fn invoke(&mut self, request: RpcRequest) -> Result<Vec<u8>, RpcError> {
        if request.service != rpc::provides::agent_context::PATH {
            return Err(RpcError::new(
                "NOT_FOUND",
                "unknown agent-context interface",
            ));
        }
        match request.method.as_str() {
            method if method == rpc::provides::agent_context::APPEND => {
                let input: ContextAppendRequest = decode_json(&request.payload)?;
                let response = self.context.append(input).map_err(map_context_error)?;
                encode_json(&response)
            }
            method if method == rpc::provides::agent_context::APPEND_ONCE => {
                let input: ContextAppendOnceRequest = decode_json(&request.payload)?;
                let response = self.context.append_once(input).map_err(map_context_error)?;
                encode_json(&response)
            }
            method if method == rpc::provides::agent_context::HISTORY => {
                let input: ContextHistoryRequest = decode_json(&request.payload)?;
                let response = self.context.history(input).map_err(map_context_error)?;
                encode_json(&response)
            }
            method if method == rpc::provides::agent_context::COMPACT => {
                let input: ContextCompactRequest = decode_json(&request.payload)?;
                let response = self.context.compact(input).map_err(map_context_error)?;
                encode_json(&response)
            }
            method if method == rpc::provides::agent_context::CLEAR => {
                let input: ContextClearRequest = decode_json(&request.payload)?;
                let response = self.context.clear(input).map_err(map_context_error)?;
                encode_json(&response)
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-context method")),
        }
    }

    fn migrate_state(
        &mut self,
        from_schema: u32,
        to_schema: u32,
        snapshot: &[u8],
    ) -> Result<Vec<u8>, RpcError> {
        migrate_state_snapshot(from_schema, to_schema, snapshot)
    }
}

export_plugin!(ContextPlugin, "agent-context", "0.1.0");

#[cfg(test)]
mod tests {
    use super::*;
    use agent_context::session_state_key;
    use serde_json::json;

    fn legacy_snapshot_json() -> Vec<u8> {
        serde_json::to_vec(&json!({
            "sessions": {
                "s1": [
                    {
                        "session_id": "s1",
                        "sequence": 1,
                        "role": "user",
                        "content": "hello"
                    },
                    {
                        "session_id": "s1",
                        "sequence": 2,
                        "role": "assistant",
                        "content": "hi"
                    }
                ]
            },
            "next_sequence": 2
        }))
        .unwrap()
    }

    fn decode_migration_entries(output: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        bincode::deserialize(output).unwrap()
    }

    #[test]
    fn migration_from_schema_1_stages_a_v2_snapshot() {
        let input = vec![
            (LEGACY_STATE_KEY.as_bytes().to_vec(), legacy_snapshot_json()),
            (b"unrelated.key".to_vec(), b"keep".to_vec()),
        ];
        let snapshot = bincode::serialize(&input).unwrap();
        let output = migrate_state_snapshot(1, 3, &snapshot).unwrap();
        let migrated = decode_migration_entries(&output);
        assert!(migrated
            .iter()
            .any(|(key, value)| key == b"unrelated.key" && value == b"keep"));
        assert!(!migrated
            .iter()
            .any(|(key, _)| key == LEGACY_STATE_KEY.as_bytes()));
        let (_, staged) = migrated
            .iter()
            .find(|(key, _)| key == MIGRATION_STAGING_KEY.as_bytes())
            .expect("staging snapshot entry");
        let snapshot: serde_json::Value = serde_json::from_slice(staged).unwrap();
        assert_eq!(snapshot["format_version"], 2);
        assert_eq!(snapshot["sessions"]["s1"]["session_id"], "s1");
        assert_eq!(
            snapshot["sessions"]["s1"]["entries"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn migration_from_schema_2_stages_per_session_records() {
        let record = serde_json::to_vec(&json!({
            "format_version": 2,
            "session_id": "s2",
            "revision": 1,
            "next_sequence": 2,
            "entries": [
                {"session_id": "s2", "sequence": 1, "role": "user", "content": "one"}
            ],
            "summary": null,
            "idempotency": []
        }))
        .unwrap();
        let input = vec![(session_state_key("s2").into_bytes(), record)];
        let snapshot = bincode::serialize(&input).unwrap();
        let output = migrate_state_snapshot(2, 3, &snapshot).unwrap();
        let migrated = decode_migration_entries(&output);
        let (_, staged) = migrated
            .iter()
            .find(|(key, _)| key == MIGRATION_STAGING_KEY.as_bytes())
            .expect("staging snapshot entry");
        let snapshot: serde_json::Value = serde_json::from_slice(staged).unwrap();
        assert_eq!(snapshot["sessions"]["s2"]["entries"][0]["content"], "one");
        assert!(!migrated
            .iter()
            .any(|(key, _)| key == session_state_key("s2").as_bytes()));
    }

    #[test]
    fn rejects_corrupt_legacy_state_and_unsupported_migrations() {
        let input = vec![(LEGACY_STATE_KEY.as_bytes().to_vec(), b"not-json".to_vec())];
        let snapshot = bincode::serialize(&input).unwrap();
        let error = migrate_state_snapshot(1, 3, &snapshot).unwrap_err();
        assert_eq!(error.code, "STATE_CORRUPT");

        let error = migrate_state_snapshot(3, 2, &snapshot).unwrap_err();
        assert_eq!(error.code, "NOT_SUPPORTED");

        let error = migrate_state_snapshot(1, 3, b"bad-bincode").unwrap_err();
        assert_eq!(error.code, "STATE_MIGRATION");
    }

    #[test]
    fn maps_context_error_codes_explicitly() {
        assert_eq!(
            map_context_error(ContextError::InvalidRequest("x".into())).code,
            "BAD_REQUEST"
        );
        assert_eq!(
            map_context_error(ContextError::IdempotencyConflict("x".into())).code,
            "CONFLICT"
        );
        assert_eq!(
            map_context_error(ContextError::PermissionDenied("x".into())).code,
            "PERMISSION_DENIED"
        );
        assert_eq!(
            map_context_error(ContextError::UnsupportedVersion(9)).code,
            "STATE_VERSION"
        );
        assert_eq!(
            map_context_error(ContextError::Migration("x".into())).code,
            "STATE_MIGRATION"
        );
        assert_eq!(
            map_context_error(ContextError::StorageUnavailable("x".into())).code,
            "STATE_UNAVAILABLE"
        );
        assert_eq!(STORAGE_PATH, "/agent/context");
    }
}
