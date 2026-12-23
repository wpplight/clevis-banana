#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;

use std::path::PathBuf;

use agent_contracts::{Rect, Screenshot, UiElement};
use agent_ui::{
    AdapterError, AdapterErrorKind, MemoryUiAdapter, RpcUiAdapter, TransportError,
    UiAutomationAdapter, UiRendererTransport,
};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

const DEFAULT_SCREENSHOT_DIR: &str = "clevis-agent-ui";

struct UiPlugin {
    adapter: Box<dyn UiAutomationAdapter>,
}

struct HostRendererTransport {
    host: HostContext,
}

impl HostRendererTransport {
    fn new(host: HostContext) -> Self {
        Self { host }
    }
}

impl UiRendererTransport for HostRendererTransport {
    fn invoke(&self, method: &str, payload: &Value) -> Result<Value, TransportError> {
        let method = match method {
            "elements" => rpc::imports::ui_render_r_gpui::ELEMENTS,
            "click" => rpc::imports::ui_render_r_gpui::CLICK,
            "type_text" => rpc::imports::ui_render_r_gpui::TYPE_TEXT,
            "screenshot" => rpc::imports::ui_render_r_gpui::SCREENSHOT,
            other => {
                return Err(TransportError::new(
                    "BAD_REQUEST",
                    format!("r-gpui adapter does not call renderer method {other}"),
                ))
            }
        };
        let payload = serde_json::to_vec(payload)
            .map_err(|error| TransportError::new("ENCODE", error.to_string()))?;
        let response = self
            .host
            .invoke(rpc::imports::ui_render_r_gpui::PATH, method, payload)
            .map_err(|error| TransportError::new(error.code, error.message))?;
        serde_json::from_slice(&response)
            .map_err(|error| TransportError::new("BAD_RESPONSE", error.to_string()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdapterSelection {
    RGpui,
    Memory,
}

#[derive(Debug, Default, Deserialize)]
struct UiConfig {
    #[serde(default)]
    adapter: Option<String>,
    #[serde(default)]
    screenshot_dir: Option<String>,
}

fn parse_config(config: &[u8]) -> Result<(AdapterSelection, PathBuf), RpcError> {
    let parsed: UiConfig = if config.is_empty() {
        UiConfig::default()
    } else {
        serde_json::from_slice(config)
            .map_err(|error| RpcError::new("CONFIG", format!("invalid agent-ui config: {error}")))?
    };
    let selection = match parsed.adapter.as_deref().unwrap_or("r-gpui").trim() {
        "r-gpui" | "rgpui" | "r_gpui" => AdapterSelection::RGpui,
        "memory" => AdapterSelection::Memory,
        other => {
            return Err(RpcError::new(
                "CONFIG",
                format!("unknown agent-ui adapter {other:?}; expected r-gpui or memory"),
            ))
        }
    };
    let screenshot_dir = parsed
        .screenshot_dir
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(DEFAULT_SCREENSHOT_DIR));
    Ok((selection, screenshot_dir))
}

fn build_adapter(
    host: HostContext,
    config: &[u8],
) -> Result<Box<dyn UiAutomationAdapter>, RpcError> {
    match parse_config(config)? {
        (AdapterSelection::RGpui, screenshot_dir) => Ok(Box::new(RpcUiAdapter::new(
            HostRendererTransport::new(host),
            screenshot_dir,
        ))),
        (AdapterSelection::Memory, _) => Ok(Box::new(MemoryUiAdapter::demo())),
    }
}

fn adapter_error_code(error: &AdapterError) -> &'static str {
    match error.kind {
        AdapterErrorKind::InvalidRequest => "BAD_REQUEST",
        AdapterErrorKind::ElementNotFound => "ELEMENT_NOT_FOUND",
        AdapterErrorKind::ElementDisabled => "ELEMENT_DISABLED",
        AdapterErrorKind::ElementNotEditable => "ELEMENT_NOT_EDITABLE",
        AdapterErrorKind::AmbiguousElement => "AMBIGUOUS_ELEMENT",
        AdapterErrorKind::Unsupported => "UNSUPPORTED",
        AdapterErrorKind::PermissionDenied => "PERMISSION_DENIED",
        AdapterErrorKind::Timeout => "TIMEOUT",
        AdapterErrorKind::RendererUnavailable => "UNAVAILABLE",
        AdapterErrorKind::RendererError => "RENDERER_ERROR",
        AdapterErrorKind::InvalidResponse => "INVALID_RESPONSE",
        AdapterErrorKind::Io => "IO_ERROR",
        AdapterErrorKind::Transport => "UI_ERROR",
        AdapterErrorKind::Other => "UI_ERROR",
    }
}

fn adapter_rpc_error(error: AdapterError) -> RpcError {
    RpcError::new(adapter_error_code(&error), error.message)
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

fn decode<T: DeserializeOwned>(payload: &[u8]) -> Result<T, RpcError> {
    serde_json::from_slice(payload).map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))
}

fn encode<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, RpcError> {
    serde_json::to_vec(value).map_err(|error| RpcError::new("ENCODE", error.to_string()))
}

impl Plugin for UiPlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 = clevis_plugin_sdk::clevis_abi::CAP_SYNC;

    fn new(host: HostContext, config: &[u8]) -> Result<Self, RpcError> {
        Ok(Self {
            adapter: build_adapter(host, config)?,
        })
    }

    fn invoke(&mut self, request: RpcRequest) -> Result<Vec<u8>, RpcError> {
        if request.service != rpc::provides::agent_ui::PATH {
            return Err(RpcError::new("NOT_FOUND", "unknown agent-ui interface"));
        }
        match request.method.as_str() {
            method if method == rpc::provides::agent_ui::SNAPSHOT => {
                let elements: Vec<UiElement> = self.adapter.list().map_err(adapter_rpc_error)?;
                encode(&json!({"elements": elements}))
            }
            method if method == rpc::provides::agent_ui::CLICK => {
                let input: TargetRequest = decode(&request.payload)?;
                self.adapter
                    .click(&input.target)
                    .map_err(adapter_rpc_error)?;
                encode(&json!({"ok": true}))
            }
            method if method == rpc::provides::agent_ui::TYPE_TEXT => {
                let input: TypeRequest = decode(&request.payload)?;
                self.adapter
                    .type_text(&input.target, &input.text)
                    .map_err(adapter_rpc_error)?;
                encode(&json!({"ok": true}))
            }
            method if method == rpc::provides::agent_ui::SCROLL => {
                let input: ScrollRequest = decode(&request.payload)?;
                self.adapter
                    .scroll(input.target.as_deref(), input.delta)
                    .map_err(adapter_rpc_error)?;
                encode(&json!({"ok": true}))
            }
            method if method == rpc::provides::agent_ui::DRAG => {
                let input: DragRequest = decode(&request.payload)?;
                self.adapter
                    .drag(&input.target, input.to)
                    .map_err(adapter_rpc_error)?;
                encode(&json!({"ok": true}))
            }
            method if method == rpc::provides::agent_ui::SCREENSHOT => {
                let screenshot: Screenshot =
                    self.adapter.screenshot().map_err(adapter_rpc_error)?;
                encode(&screenshot)
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-ui method")),
        }
    }
}

export_plugin!(UiPlugin, "agent-ui", "0.1.0");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_to_real_rgpui_adapter_and_allows_memory_for_tests() {
        let (selection, dir) = parse_config(b"").unwrap();
        assert_eq!(selection, AdapterSelection::RGpui);
        assert!(dir.ends_with(DEFAULT_SCREENSHOT_DIR));

        let (selection, _) = parse_config(br#"{"adapter":"memory"}"#).unwrap();
        assert_eq!(selection, AdapterSelection::Memory);

        let (selection, dir) =
            parse_config(br#"{"adapter":"r-gpui","screenshot_dir":"/tmp/custom-shots"}"#).unwrap();
        assert_eq!(selection, AdapterSelection::RGpui);
        assert_eq!(dir, PathBuf::from("/tmp/custom-shots"));
    }

    #[test]
    fn invalid_adapter_config_is_rejected() {
        let error = parse_config(br#"{"adapter":"cdp"}"#).unwrap_err();
        assert_eq!(error.code, "CONFIG");
        let error = parse_config(b"not-json").unwrap_err();
        assert_eq!(error.code, "CONFIG");
    }

    #[test]
    fn adapter_errors_map_to_stable_rpc_codes() {
        for (kind, code) in [
            (AdapterErrorKind::InvalidRequest, "BAD_REQUEST"),
            (AdapterErrorKind::ElementNotFound, "ELEMENT_NOT_FOUND"),
            (AdapterErrorKind::ElementDisabled, "ELEMENT_DISABLED"),
            (AdapterErrorKind::ElementNotEditable, "ELEMENT_NOT_EDITABLE"),
            (AdapterErrorKind::AmbiguousElement, "AMBIGUOUS_ELEMENT"),
            (AdapterErrorKind::Unsupported, "UNSUPPORTED"),
            (AdapterErrorKind::PermissionDenied, "PERMISSION_DENIED"),
            (AdapterErrorKind::Timeout, "TIMEOUT"),
            (AdapterErrorKind::RendererUnavailable, "UNAVAILABLE"),
            (AdapterErrorKind::RendererError, "RENDERER_ERROR"),
            (AdapterErrorKind::InvalidResponse, "INVALID_RESPONSE"),
            (AdapterErrorKind::Io, "IO_ERROR"),
            (AdapterErrorKind::Transport, "UI_ERROR"),
            (AdapterErrorKind::Other, "UI_ERROR"),
        ] {
            let error = AdapterError::new(kind, "detail");
            assert_eq!(adapter_error_code(&error), code);
        }
    }
}
