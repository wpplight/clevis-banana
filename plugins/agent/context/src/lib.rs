#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;

use agent_context::ContextStore;
use agent_contracts::{ContextAppendRequest, ContextClearRequest, ContextHistoryRequest};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};

const STATE_KEY: &str = "agent.context.v1";

struct ContextPlugin {
    host: HostContext,
    store: ContextStore,
}

impl ContextPlugin {
    fn persist(&self) -> Result<(), RpcError> {
        let bytes = serde_json::to_vec(&self.store.snapshot())
            .map_err(|error| RpcError::new("ENCODE", error.to_string()))?;
        self.host.state_set(STATE_KEY, &bytes)
    }
}

impl Plugin for ContextPlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 = clevis_plugin_sdk::clevis_abi::CAP_SYNC;

    fn new(host: HostContext, _config: &[u8]) -> Result<Self, RpcError> {
        let store = match host.state_get(STATE_KEY) {
            Ok(Some(bytes)) => serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|value| ContextStore::restore(value).ok())
                .unwrap_or_default(),
            _ => ContextStore::default(),
        };
        Ok(Self { host, store })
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
                let input: ContextAppendRequest = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                let response = self.store.append(input);
                self.persist()?;
                serde_json::to_vec(&response)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::agent_context::HISTORY => {
                let input: ContextHistoryRequest = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                serde_json::to_vec(&self.store.history(input))
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::agent_context::CLEAR => {
                let input: ContextClearRequest = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                let response = self.store.clear(input);
                self.persist()?;
                serde_json::to_vec(&response)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-context method")),
        }
    }
}

export_plugin!(ContextPlugin, "agent-context", "0.1.0");
