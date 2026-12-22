#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;

use agent_contracts::{Rect, Screenshot, UiElement};
use agent_ui::{MemoryUiAdapter, UiAutomationAdapter};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};
use serde::Deserialize;
use serde_json::json;

struct UiPlugin {
    adapter: MemoryUiAdapter,
}

#[derive(Debug, Deserialize)]
struct TargetRequest {
    target: String,
}
#[derive(Debug, Deserialize)]
struct TypeRequest {
    target: String,
    text: String,
}
#[derive(Debug, Deserialize)]
struct ScrollRequest {
    target: Option<String>,
    delta: Rect,
}
#[derive(Debug, Deserialize)]
struct DragRequest {
    target: String,
    to: Rect,
}

impl Plugin for UiPlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 = clevis_plugin_sdk::clevis_abi::CAP_SYNC;

    fn new(_host: HostContext, _config: &[u8]) -> Result<Self, RpcError> {
        Ok(Self {
            adapter: MemoryUiAdapter::demo(),
        })
    }

    fn invoke(&mut self, request: RpcRequest) -> Result<Vec<u8>, RpcError> {
        if request.service != rpc::provides::agent_ui::PATH {
            return Err(RpcError::new("NOT_FOUND", "unknown agent-ui interface"));
        }
        match request.method.as_str() {
            method if method == rpc::provides::agent_ui::SNAPSHOT => {
                let elements: Vec<UiElement> = self
                    .adapter
                    .list()
                    .map_err(|error| RpcError::new("UI_ERROR", error.to_string()))?;
                serde_json::to_vec(&json!({"elements": elements}))
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::agent_ui::CLICK => {
                let input: TargetRequest = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                self.adapter
                    .click(&input.target)
                    .map_err(|error| RpcError::new("UI_ERROR", error.to_string()))?;
                serde_json::to_vec(&json!({"ok": true}))
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::agent_ui::TYPE_TEXT => {
                let input: TypeRequest = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                self.adapter
                    .type_text(&input.target, &input.text)
                    .map_err(|error| RpcError::new("UI_ERROR", error.to_string()))?;
                serde_json::to_vec(&json!({"ok": true}))
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::agent_ui::SCROLL => {
                let input: ScrollRequest = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                self.adapter
                    .scroll(input.target.as_deref(), input.delta)
                    .map_err(|error| RpcError::new("UI_ERROR", error.to_string()))?;
                serde_json::to_vec(&json!({"ok": true}))
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::agent_ui::DRAG => {
                let input: DragRequest = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                self.adapter
                    .drag(&input.target, input.to)
                    .map_err(|error| RpcError::new("UI_ERROR", error.to_string()))?;
                serde_json::to_vec(&json!({"ok": true}))
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::agent_ui::SCREENSHOT => {
                let screenshot: Screenshot = self
                    .adapter
                    .screenshot()
                    .map_err(|error| RpcError::new("UI_ERROR", error.to_string()))?;
                serde_json::to_vec(&screenshot)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-ui method")),
        }
    }
}

export_plugin!(UiPlugin, "agent-ui", "0.1.0");
