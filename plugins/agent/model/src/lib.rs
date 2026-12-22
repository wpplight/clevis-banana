#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;
mod service;
mod storage;

use std::sync::Arc;

use agent_contracts::{ModelRequest, ModelResponse};
use agent_model::{
    ChatRequest, ChatResponse, DiscoverRequest, DiscoverResponse, EgressStore, ProviderError,
    ProviderErrorCode, ProviderListResponse,
};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};
use service::ModelService;
use storage::{HostContextHandle, HostEgressStore};

struct ModelPlugin {
    service: ModelService,
    _host: Arc<HostContextHandle>,
}

fn model_error(error: ProviderError) -> RpcError {
    let code = if error.code == ProviderErrorCode::EgressFailed {
        "EGRESS_FAILED"
    } else {
        "MODEL_ERROR"
    };
    RpcError::new(code, format!("{}: {}", error.code.as_str(), error.message))
}

fn decode<T: serde::de::DeserializeOwned>(payload: &[u8]) -> Result<T, RpcError> {
    serde_json::from_slice(payload).map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))
}

fn encode<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, RpcError> {
    serde_json::to_vec(value).map_err(|error| RpcError::new("ENCODE", error.to_string()))
}

impl Plugin for ModelPlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 =
        clevis_plugin_sdk::clevis_abi::CAP_SYNC | clevis_plugin_sdk::clevis_abi::CAP_STREAM;

    fn new(host: HostContext, config: &[u8]) -> Result<Self, RpcError> {
        let host = Arc::new(HostContextHandle::new(host));
        let store: Arc<dyn EgressStore> = Arc::new(HostEgressStore::new(Arc::clone(&host)));
        let service =
            ModelService::from_config_with_storage(config, Some(store)).map_err(|error| {
                let code = if error.code == ProviderErrorCode::EgressFailed {
                    "EGRESS_FAILED"
                } else {
                    "INVALID_CONFIG"
                };
                RpcError::new(code, format!("{}: {}", error.code.as_str(), error.message))
            })?;
        Ok(Self {
            service,
            _host: host,
        })
    }

    fn invoke(&mut self, request: RpcRequest) -> Result<Vec<u8>, RpcError> {
        if request.service != rpc::provides::agent_model::PATH {
            return Err(RpcError::new("NOT_FOUND", "unknown agent-model interface"));
        }
        match request.method.as_str() {
            method if method == rpc::provides::agent_model::COMPLETE => {
                let input: ModelRequest = decode(&request.payload)?;
                let response: ModelResponse = self.service.complete(&input).map_err(model_error)?;
                encode(&response)
            }
            method if method == rpc::provides::agent_model::RUN => {
                let input: ChatRequest = decode(&request.payload)?;
                let response: ChatResponse = self.service.run(input).map_err(model_error)?;
                encode(&response)
            }
            method if method == rpc::provides::agent_model::PROVIDERS => {
                let response: ProviderListResponse = self.service.providers();
                encode(&response)
            }
            method if method == rpc::provides::agent_model::DISCOVER => {
                let input: DiscoverRequest = decode(&request.payload)?;
                let response: DiscoverResponse =
                    self.service.discover(input).map_err(model_error)?;
                encode(&response)
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-model method")),
        }
    }

    fn stream(&mut self, request: RpcRequest) -> Result<Vec<Vec<u8>>, RpcError> {
        if request.service != rpc::provides::agent_model::PATH {
            return Err(RpcError::new("NOT_FOUND", "unknown agent-model interface"));
        }
        match request.method.as_str() {
            method if method == rpc::provides::agent_model::TOKENS => {
                let input: ModelRequest = decode(&request.payload)?;
                let chunks = self.service.tokens(&input).map_err(model_error)?;
                Ok(chunks.into_iter().map(String::into_bytes).collect())
            }
            method if method == rpc::provides::agent_model::STREAM_CHAT => {
                let input: ChatRequest = decode(&request.payload)?;
                self.service.stream_chat(input).map_err(model_error)
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-model stream")),
        }
    }
}

export_plugin!(ModelPlugin, "agent-model", "0.1.0");
