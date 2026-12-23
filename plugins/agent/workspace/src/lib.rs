#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;

use std::sync::Arc;

use agent_contracts::AgentPreset;
use agent_workspace::{
    Session, Workspace, WorkspaceError, WorkspaceRegistry, WorkspaceStorage, WORKSPACE_MOUNT_PATH,
};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};
use rpc::imports::common_storage::Client as StorageClient;
use rpc::types::{StorageGetRequest, StorageListRequest, StoragePutRequest};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceRegisterRequest {
    id: String,
    name: String,
    #[serde(alias = "path")]
    dir_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceGetRequest {
    id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyRequest {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceResponse {
    workspace: Workspace,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceListResponse {
    workspaces: Vec<Workspace>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionCreateRequest {
    workspace_id: String,
    session_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    preset: AgentPreset,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionListRequest {
    #[serde(default)]
    workspace_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionGetRequest {
    session_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionResponse {
    session: Session,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionListResponse {
    sessions: Vec<Session>,
}

struct HostStorage {
    host: Arc<HostContext>,
}

impl HostStorage {
    fn client(&self) -> StorageClient<'_> {
        StorageClient::new(&self.host)
    }
}

fn map_storage_error(error: RpcError) -> WorkspaceError {
    match error.code.as_str() {
        "PERMISSION_DENIED" => WorkspaceError::PermissionDenied(error.message),
        "STATE_UNAVAILABLE" | "UNAVAILABLE" | "NOT_FOUND" => {
            WorkspaceError::StorageUnavailable(format!("{}: {}", error.code, error.message))
        }
        _ => WorkspaceError::Storage(format!("{}: {}", error.code, error.message)),
    }
}

impl WorkspaceStorage for HostStorage {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, WorkspaceError> {
        let response = self
            .client()
            .get(&StorageGetRequest {
                path: WORKSPACE_MOUNT_PATH.into(),
                key: key.into(),
            })
            .map_err(map_storage_error)?;
        Ok(if response.found {
            Some(response.payload)
        } else {
            None
        })
    }

    fn put(&self, key: &str, value: &[u8]) -> Result<(), WorkspaceError> {
        let ok = self
            .client()
            .put(&StoragePutRequest {
                path: WORKSPACE_MOUNT_PATH.into(),
                key: key.into(),
                payload: value.to_vec(),
            })
            .map_err(map_storage_error)?;
        if ok {
            Ok(())
        } else {
            Err(WorkspaceError::Storage(
                "common storage put returned false".into(),
            ))
        }
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, WorkspaceError> {
        let response = self
            .client()
            .list(&StorageListRequest {
                path: WORKSPACE_MOUNT_PATH.into(),
                prefix: prefix.into(),
            })
            .map_err(map_storage_error)?;
        Ok(response.keys)
    }
}

fn map_workspace_error(error: WorkspaceError) -> RpcError {
    RpcError::new(error.code(), error.to_string())
}

fn decode_json<T: serde::de::DeserializeOwned>(payload: &[u8]) -> Result<T, RpcError> {
    serde_json::from_slice(payload).map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))
}

fn decode_json_or_default<T: serde::de::DeserializeOwned + Default>(
    payload: &[u8],
) -> Result<T, RpcError> {
    if payload.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Ok(T::default());
    }
    decode_json(payload)
}

fn encode_json<T: Serialize>(value: &T) -> Result<Vec<u8>, RpcError> {
    serde_json::to_vec(value).map_err(|error| RpcError::new("ENCODE", error.to_string()))
}

struct WorkspacePlugin {
    registry: WorkspaceRegistry<HostStorage>,
}

impl Plugin for WorkspacePlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 = clevis_plugin_sdk::clevis_abi::CAP_SYNC;

    fn new(host: HostContext, _config: &[u8]) -> Result<Self, RpcError> {
        let storage = HostStorage {
            host: Arc::new(host),
        };
        Ok(Self {
            registry: WorkspaceRegistry::new(storage),
        })
    }

    fn invoke(&mut self, request: RpcRequest) -> Result<Vec<u8>, RpcError> {
        if request.service != rpc::provides::agent_workspace::PATH {
            return Err(RpcError::new(
                "NOT_FOUND",
                "unknown agent-workspace interface",
            ));
        }
        match request.method.as_str() {
            method if method == rpc::provides::agent_workspace::WORKSPACE_REGISTER => {
                let input: WorkspaceRegisterRequest = decode_json(&request.payload)?;
                let workspace = self
                    .registry
                    .register_workspace(&input.id, &input.name, &input.dir_path)
                    .map_err(map_workspace_error)?;
                encode_json(&WorkspaceResponse { workspace })
            }
            method if method == rpc::provides::agent_workspace::WORKSPACE_LIST => {
                let _input: EmptyRequest = decode_json_or_default(&request.payload)?;
                let workspaces = self
                    .registry
                    .list_workspaces()
                    .map_err(map_workspace_error)?;
                encode_json(&WorkspaceListResponse { workspaces })
            }
            method if method == rpc::provides::agent_workspace::WORKSPACE_GET => {
                let input: WorkspaceGetRequest = decode_json(&request.payload)?;
                let workspace = self
                    .registry
                    .get_workspace(&input.id)
                    .map_err(map_workspace_error)?;
                encode_json(&WorkspaceResponse { workspace })
            }
            method if method == rpc::provides::agent_workspace::SESSION_CREATE => {
                let input: SessionCreateRequest = decode_json(&request.payload)?;
                let session = self
                    .registry
                    .create_session(
                        &input.workspace_id,
                        &input.session_id,
                        input.name,
                        input.preset,
                    )
                    .map_err(map_workspace_error)?;
                encode_json(&SessionResponse { session })
            }
            method if method == rpc::provides::agent_workspace::SESSION_LIST => {
                let input: SessionListRequest = decode_json_or_default(&request.payload)?;
                let sessions = self
                    .registry
                    .list_sessions(input.workspace_id.as_deref())
                    .map_err(map_workspace_error)?;
                encode_json(&SessionListResponse { sessions })
            }
            method if method == rpc::provides::agent_workspace::SESSION_GET => {
                let input: SessionGetRequest = decode_json(&request.payload)?;
                let session = self
                    .registry
                    .get_session(&input.session_id)
                    .map_err(map_workspace_error)?;
                encode_json(&SessionResponse { session })
            }
            method if method == rpc::provides::agent_workspace::SINGLETON_REGISTER => {
                let _input: EmptyRequest = decode_json_or_default(&request.payload)?;
                let session = self
                    .registry
                    .register_singleton()
                    .map_err(map_workspace_error)?;
                encode_json(&SessionResponse { session })
            }
            method if method == rpc::provides::agent_workspace::SINGLETON_GET => {
                let _input: EmptyRequest = decode_json_or_default(&request.payload)?;
                let session = self.registry.get_singleton().map_err(map_workspace_error)?;
                encode_json(&SessionResponse { session })
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-workspace method")),
        }
    }
}

export_plugin!(WorkspacePlugin, "agent-workspace", "0.1.0");

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_all_workspace_error_codes_to_rpc_errors() {
        let cases = [
            (WorkspaceError::InvalidRequest("x".into()), "BAD_REQUEST"),
            (WorkspaceError::NotFound("x".into()), "NOT_FOUND"),
            (WorkspaceError::Conflict("x".into()), "CONFLICT"),
            (
                WorkspaceError::PresetNotAllowed("x".into()),
                "PRESET_NOT_ALLOWED",
            ),
            (
                WorkspaceError::ReservedSessionId("x".into()),
                "RESERVED_SESSION_ID",
            ),
            (WorkspaceError::CorruptState("x".into()), "STATE_CORRUPT"),
            (WorkspaceError::UnsupportedVersion(2), "STATE_VERSION"),
            (
                WorkspaceError::StorageUnavailable("x".into()),
                "STATE_UNAVAILABLE",
            ),
            (
                WorkspaceError::PermissionDenied("x".into()),
                "PERMISSION_DENIED",
            ),
            (WorkspaceError::Storage("x".into()), "STATE_ERROR"),
            (WorkspaceError::Encode("x".into()), "ENCODE"),
        ];
        for (error, expected) in cases {
            let mapped = map_workspace_error(error);
            assert_eq!(mapped.code, expected);
            assert!(!mapped.message.is_empty());
        }
    }

    #[test]
    fn maps_storage_rpc_errors() {
        let permission = map_storage_error(RpcError::new("PERMISSION_DENIED", "denied call"));
        assert_eq!(
            permission,
            WorkspaceError::PermissionDenied("denied call".into())
        );
        for code in ["STATE_UNAVAILABLE", "UNAVAILABLE", "NOT_FOUND"] {
            let mapped = map_storage_error(RpcError::new(code, "down"));
            assert!(matches!(
                mapped,
                WorkspaceError::StorageUnavailable(ref message)
                    if message.contains(code) && message.contains("down")
            ));
        }
        let other = map_storage_error(RpcError::new("INTERNAL", "boom"));
        assert_eq!(other, WorkspaceError::Storage("INTERNAL: boom".into()));
    }

    #[test]
    fn empty_and_whitespace_payloads_decode_as_default_requests() {
        let empty: EmptyRequest = decode_json_or_default(b"").unwrap();
        assert_eq!(empty, EmptyRequest {});
        let empty: EmptyRequest = decode_json_or_default(b"   ").unwrap();
        assert_eq!(empty, EmptyRequest {});
        let empty: EmptyRequest = decode_json_or_default(b"{}").unwrap();
        assert_eq!(empty, EmptyRequest {});

        let list: SessionListRequest = decode_json_or_default(b"").unwrap();
        assert_eq!(list.workspace_id, None);
        let list: SessionListRequest = decode_json_or_default(b"{}").unwrap();
        assert_eq!(list.workspace_id, None);
        let list: SessionListRequest =
            decode_json_or_default(br#"{"workspace_id":"ws1"}"#).unwrap();
        assert_eq!(list.workspace_id.as_deref(), Some("ws1"));
        let list: SessionListRequest = decode_json_or_default(br#"{"workspace_id":null}"#).unwrap();
        assert_eq!(list.workspace_id, None);
    }

    #[test]
    fn unknown_fields_and_invalid_payloads_fail_with_bad_request() {
        let error = decode_json::<EmptyRequest>(br#"{"unknown":true}"#).unwrap_err();
        assert_eq!(error.code, "BAD_REQUEST");
        let error = decode_json_or_default::<EmptyRequest>(b"not-json").unwrap_err();
        assert_eq!(error.code, "BAD_REQUEST");
        let error = decode_json::<WorkspaceGetRequest>(br#"{"id":"ws1","extra":1}"#).unwrap_err();
        assert_eq!(error.code, "BAD_REQUEST");
        let error = decode_json::<WorkspaceGetRequest>(br#"{}"#).unwrap_err();
        assert_eq!(error.code, "BAD_REQUEST");
        let error = decode_json::<WorkspaceGetRequest>(br#"{"id":1}"#).unwrap_err();
        assert_eq!(error.code, "BAD_REQUEST");
        let error =
            decode_json::<SessionListRequest>(br#"{"workspace_id":"ws1","extra":1}"#).unwrap_err();
        assert_eq!(error.code, "BAD_REQUEST");
        let error =
            decode_json::<SessionGetRequest>(br#"{"session_id":"s1","extra":1}"#).unwrap_err();
        assert_eq!(error.code, "BAD_REQUEST");
        let error = decode_json::<SessionCreateRequest>(
            br#"{"workspace_id":"ws1","session_id":"s1","extra":1}"#,
        )
        .unwrap_err();
        assert_eq!(error.code, "BAD_REQUEST");
        let error =
            decode_json::<WorkspaceRegisterRequest>(br#"{"id":"ws1","name":"One"}"#).unwrap_err();
        assert_eq!(error.code, "BAD_REQUEST");
    }

    #[test]
    fn workspace_register_request_supports_dir_path_and_path_alias() {
        let canonical: WorkspaceRegisterRequest =
            decode_json(br#"{"id":"ws1","name":"One","dir_path":"/tmp/one"}"#).unwrap();
        let aliased: WorkspaceRegisterRequest =
            decode_json(br#"{"id":"ws1","name":"One","path":"/tmp/one"}"#).unwrap();
        assert_eq!(canonical, aliased);
        assert_eq!(canonical.dir_path, "/tmp/one");
        // Supplying both the canonical field and the alias is ambiguous.
        let error = decode_json::<WorkspaceRegisterRequest>(
            br#"{"id":"ws1","name":"One","dir_path":"/a","path":"/b"}"#,
        )
        .unwrap_err();
        assert_eq!(error.code, "BAD_REQUEST");
    }

    #[test]
    fn session_create_request_defaults_preset_and_parses_banana() {
        let defaulted: SessionCreateRequest =
            decode_json(br#"{"workspace_id":"ws1","session_id":"s1"}"#).unwrap();
        assert_eq!(defaulted.preset, AgentPreset::Normal);
        assert_eq!(defaulted.name, None);

        let named: SessionCreateRequest = decode_json(
            br#"{"workspace_id":"ws1","session_id":"s1","name":"Named","preset":"normal"}"#,
        )
        .unwrap();
        assert_eq!(named.name.as_deref(), Some("Named"));
        assert_eq!(named.preset, AgentPreset::Normal);

        let null_name: SessionCreateRequest =
            decode_json(br#"{"workspace_id":"ws1","session_id":"s1","name":null}"#).unwrap();
        assert_eq!(null_name.name, None);

        let banana: SessionCreateRequest =
            decode_json(br#"{"workspace_id":"ws1","session_id":"s1","preset":"banana"}"#).unwrap();
        assert_eq!(banana.preset, AgentPreset::Banana);

        let error = decode_json::<SessionCreateRequest>(
            br#"{"workspace_id":"ws1","session_id":"s1","preset":"other"}"#,
        )
        .unwrap_err();
        assert_eq!(error.code, "BAD_REQUEST");
        let error = decode_json::<SessionCreateRequest>(
            br#"{"workspace_id":"ws1","session_id":"s1","preset":null}"#,
        )
        .unwrap_err();
        assert_eq!(error.code, "BAD_REQUEST");
    }

    #[test]
    fn response_payloads_use_the_documented_json_shapes() {
        let workspace = Workspace {
            id: "ws1".into(),
            name: "One".into(),
            dir_path: "/one".into(),
        };
        let encoded = encode_json(&WorkspaceResponse {
            workspace: workspace.clone(),
        })
        .unwrap();
        let decoded: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded, json!({"workspace": workspace}));

        let encoded = encode_json(&WorkspaceListResponse {
            workspaces: vec![workspace],
        })
        .unwrap();
        let decoded: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded["workspaces"][0]["id"], "ws1");

        let session = Session {
            id: "banana-singleton".into(),
            workspace_id: None,
            preset: AgentPreset::Banana,
            name: None,
        };
        let encoded = encode_json(&SessionResponse {
            session: session.clone(),
        })
        .unwrap();
        let decoded: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(
            decoded,
            json!({"session": {"id": "banana-singleton", "preset": "banana"}})
        );

        let encoded = encode_json(&SessionListResponse {
            sessions: vec![session],
        })
        .unwrap();
        let decoded: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded["sessions"][0]["id"], "banana-singleton");
    }

    #[test]
    fn mount_and_storage_paths_match_the_manifest() {
        assert_eq!(WORKSPACE_MOUNT_PATH, "/agent/workspace");
        assert_eq!(rpc::provides::agent_workspace::PATH, WORKSPACE_MOUNT_PATH);
        assert_eq!(rpc::imports::common_storage::PATH, "/common/storage");
        assert_eq!(rpc::PLUGIN_ID, "agent-workspace");
    }
}
