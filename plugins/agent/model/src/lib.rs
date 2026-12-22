#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;

use agent_contracts::{ModelRequest, ModelResponse};
use agent_model::{LlmProvider, MockProvider};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};

struct ModelPlugin;

impl Plugin for ModelPlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 =
        clevis_plugin_sdk::clevis_abi::CAP_SYNC | clevis_plugin_sdk::clevis_abi::CAP_STREAM;

    fn new(_host: HostContext, _config: &[u8]) -> Result<Self, RpcError> {
        Ok(Self)
    }

    fn invoke(&mut self, request: RpcRequest) -> Result<Vec<u8>, RpcError> {
        if request.service != rpc::provides::agent_model::PATH
            || request.method != rpc::provides::agent_model::COMPLETE
        {
            return Err(RpcError::new("NOT_FOUND", "unknown agent-model method"));
        }
        let input: ModelRequest = serde_json::from_slice(&request.payload)
            .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
        let response: ModelResponse = MockProvider
            .complete(&input)
            .map_err(|error| RpcError::new("MODEL_ERROR", error.to_string()))?;
        serde_json::to_vec(&response).map_err(|error| RpcError::new("ENCODE", error.to_string()))
    }

    fn stream(&mut self, request: RpcRequest) -> Result<Vec<Vec<u8>>, RpcError> {
        if request.service != rpc::provides::agent_model::PATH
            || request.method != rpc::provides::agent_model::TOKENS
        {
            return Err(RpcError::new("NOT_FOUND", "unknown agent-model stream"));
        }
        let input: ModelRequest = serde_json::from_slice(&request.payload)
            .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
        let chunks = MockProvider
            .stream(&input)
            .map_err(|error| RpcError::new("MODEL_ERROR", error.to_string()))?;
        Ok(chunks.into_iter().map(String::into_bytes).collect())
    }
}

export_plugin!(ModelPlugin, "agent-model", "0.1.0");
