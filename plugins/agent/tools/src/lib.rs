#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;

use agent_contracts::{
    Rect, Screenshot, ToolCall, ToolListResponse, ToolRegistration, ToolResult, UiElement,
};
use agent_tools::ToolRegistry;
use agent_ui::{AdapterError, UiAutomationAdapter};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};
use serde::Deserialize;
use serde_json::json;

struct ToolsPlugin {
    registry: ToolRegistry,
}

struct RpcUiAdapter {
    host: HostContext,
}

#[derive(Debug, Deserialize)]
struct SnapshotResponse {
    elements: Vec<UiElement>,
}
#[derive(Debug, serde::Serialize, Deserialize)]
struct TargetRequest {
    target: String,
}
#[derive(Debug, serde::Serialize, Deserialize)]
struct TypeRequest {
    target: String,
    text: String,
}
#[derive(Debug, serde::Serialize, Deserialize)]
struct ScrollRequest {
    target: Option<String>,
    delta: Rect,
}
#[derive(Debug, serde::Serialize, Deserialize)]
struct DragRequest {
    target: String,
    to: Rect,
}

impl RpcUiAdapter {
    fn call<T: serde::Serialize>(
        &self,
        method: &str,
        payload: &T,
    ) -> Result<Vec<u8>, AdapterError> {
        let bytes = serde_json::to_vec(payload).map_err(|error| AdapterError(error.to_string()))?;
        self.host
            .invoke(rpc::imports::agent_ui::PATH, method, bytes)
            .map_err(|error| AdapterError(error.to_string()))
    }
}

impl UiAutomationAdapter for RpcUiAdapter {
    fn list(&self) -> Result<Vec<UiElement>, AdapterError> {
        let response: SnapshotResponse =
            serde_json::from_slice(&self.call(rpc::imports::agent_ui::SNAPSHOT, &json!({}))?)
                .map_err(|error| AdapterError(error.to_string()))?;
        Ok(response.elements)
    }
    fn click(&self, target: &str) -> Result<(), AdapterError> {
        self.call(
            rpc::imports::agent_ui::CLICK,
            &TargetRequest {
                target: target.into(),
            },
        )
        .map(|_| ())
    }
    fn type_text(&self, target: &str, text: &str) -> Result<(), AdapterError> {
        self.call(
            rpc::imports::agent_ui::TYPE_TEXT,
            &TypeRequest {
                target: target.into(),
                text: text.into(),
            },
        )
        .map(|_| ())
    }
    fn scroll(&self, target: Option<&str>, delta: Rect) -> Result<(), AdapterError> {
        self.call(
            rpc::imports::agent_ui::SCROLL,
            &ScrollRequest {
                target: target.map(str::to_string),
                delta,
            },
        )
        .map(|_| ())
    }
    fn drag(&self, target: &str, to: Rect) -> Result<(), AdapterError> {
        self.call(
            rpc::imports::agent_ui::DRAG,
            &DragRequest {
                target: target.into(),
                to,
            },
        )
        .map(|_| ())
    }
    fn screenshot(&self) -> Result<Screenshot, AdapterError> {
        serde_json::from_slice(&self.call(rpc::imports::agent_ui::SCREENSHOT, &json!({}))?)
            .map_err(|error| AdapterError(error.to_string()))
    }
}

impl Plugin for ToolsPlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 = clevis_plugin_sdk::clevis_abi::CAP_SYNC;

    fn new(host: HostContext, _config: &[u8]) -> Result<Self, RpcError> {
        Ok(Self {
            registry: ToolRegistry::new(Box::new(RpcUiAdapter { host })),
        })
    }

    fn invoke(&mut self, request: RpcRequest) -> Result<Vec<u8>, RpcError> {
        if request.service != rpc::provides::agent_tools::PATH {
            return Err(RpcError::new("NOT_FOUND", "unknown agent-tools interface"));
        }
        match request.method.as_str() {
            method if method == rpc::provides::agent_tools::REGISTER => {
                let input: ToolRegistration = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                self.registry.register(input);
                serde_json::to_vec(&json!({"ok": true}))
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::agent_tools::LIST => {
                let response: ToolListResponse = self
                    .registry
                    .list()
                    .map_err(|error| RpcError::new("TOOL_ERROR", error.to_string()))?;
                serde_json::to_vec(&response)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::agent_tools::EXECUTE => {
                let input: ToolCall = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                let result: ToolResult = self
                    .registry
                    .execute(input)
                    .map_err(|error| RpcError::new("TOOL_ERROR", error.to_string()))?;
                serde_json::to_vec(&result)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-tools method")),
        }
    }
}

export_plugin!(ToolsPlugin, "agent-tools", "0.1.0");
