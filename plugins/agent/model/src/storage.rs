use std::sync::Arc;

use agent_model::{EgressStore, ProviderError, ProviderErrorCode, EGRESS_STORAGE_PATH};
use clevis_plugin_sdk::HostContext;
use clevis_rpc::RpcError;

use crate::rpc::imports::common_storage::Client as StorageClient;
use crate::rpc::types::{StorageGetRequest, StorageListRequest, StoragePutRequest};

/// Shared host handle wrapper.
///
/// HostContext carries an opaque host-owned pointer. Clevis plugin instances
/// are invoked under the generation pool lease with manifest `concurrency 1`,
/// and the host API calls used here only access immutable HostCallContext data
/// via the runtime Arc; wrapping the handle for the core ChatProvider
/// Send+Sync bound does not create concurrent access to plugin state.
pub struct HostContextHandle {
    inner: HostContext,
}

unsafe impl Send for HostContextHandle {}
unsafe impl Sync for HostContextHandle {}

impl HostContextHandle {
    pub fn new(host: HostContext) -> Self {
        Self { inner: host }
    }

    fn context(&self) -> &HostContext {
        &self.inner
    }

    /// Invokes another plugin RPC with this plugin's caller context.
    pub fn invoke(&self, path: &str, method: &str, payload: Vec<u8>) -> Result<Vec<u8>, RpcError> {
        self.context().invoke(path, method, payload)
    }

    /// Reads a raw value from /common/storage under the plugin's /agent/model path.
    pub fn storage_get(&self, key: &str) -> Result<Option<Vec<u8>>, RpcError> {
        let response = StorageClient::new(self.context()).get(&StorageGetRequest {
            path: EGRESS_STORAGE_PATH.into(),
            key: key.into(),
        })?;
        Ok(if response.found {
            Some(response.payload)
        } else {
            None
        })
    }

    /// Persists a raw value to /common/storage under the plugin's /agent/model path.
    pub fn storage_put(&self, key: &str, value: &[u8]) -> Result<bool, RpcError> {
        StorageClient::new(self.context()).put(&StoragePutRequest {
            path: EGRESS_STORAGE_PATH.into(),
            key: key.into(),
            payload: value.to_vec(),
        })
    }
}

/// `/common/storage` adapter for the persistent egress registry.
///
/// Every request uses the plugin's own mount path `/agent/model`; the shared
/// storage plugin rejects any path outside the caller mount.
pub struct HostEgressStore {
    host: Arc<HostContextHandle>,
}

impl HostEgressStore {
    pub fn new(host: Arc<HostContextHandle>) -> Self {
        Self { host }
    }

    fn client(&self) -> StorageClient<'_> {
        StorageClient::new(self.host.context())
    }
}

fn map_storage_error(error: RpcError) -> ProviderError {
    let code = error.code.as_str();
    let message = match code {
        "NOT_FOUND" | "UNAVAILABLE" | "STATE_UNAVAILABLE" | "PERMISSION_DENIED" => {
            format!("egress storage unavailable ({code})")
        }
        _ => format!("egress storage error ({code})"),
    };
    ProviderError::new(ProviderErrorCode::EgressFailed, message)
}

impl EgressStore for HostEgressStore {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, ProviderError> {
        let response = self
            .client()
            .get(&StorageGetRequest {
                path: EGRESS_STORAGE_PATH.into(),
                key: key.into(),
            })
            .map_err(map_storage_error)?;
        Ok(if response.found {
            Some(response.payload)
        } else {
            None
        })
    }

    fn put(&self, key: &str, value: &[u8]) -> Result<(), ProviderError> {
        let ok = self
            .client()
            .put(&StoragePutRequest {
                path: EGRESS_STORAGE_PATH.into(),
                key: key.into(),
                payload: value.to_vec(),
            })
            .map_err(map_storage_error)?;
        if ok {
            Ok(())
        } else {
            Err(ProviderError::new(
                ProviderErrorCode::EgressFailed,
                "egress storage put returned false",
            ))
        }
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, ProviderError> {
        let response = self
            .client()
            .list(&StorageListRequest {
                path: EGRESS_STORAGE_PATH.into(),
                prefix: prefix.into(),
            })
            .map_err(map_storage_error)?;
        Ok(response.keys)
    }
}
