#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;

use std::rc::Rc;

use agent_contracts::{
    ClevisDescribeRequest, ClevisDescribeResponse, ClevisDiscoverRequest, ClevisDiscoverResponse,
    ClevisInvokeRequest, ClevisInvokeResponse, Rect, Screenshot, ToolAuditEvent, ToolAuditQuery,
    ToolCall, ToolExecuteRequest, ToolListRequest, ToolListResponse, ToolRegistration, ToolResult,
    ToolScope, UiElement,
};
use agent_tools::{
    ClevisGateway, GatewayError, ToolCaller, ToolError, ToolExecutionOptions, ToolRegistry,
};
use agent_ui::{AdapterError, AdapterErrorKind, UiAutomationAdapter};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const AUDIT_STATE_KEY: &str = "agent.tools.audit.v1";

struct ToolsPlugin {
    host: Rc<HostContext>,
    registry: ToolRegistry,
}

struct RpcUiAdapter {
    host: Rc<HostContext>,
}

#[derive(Debug, Deserialize)]
struct SnapshotResponse {
    elements: Vec<UiElement>,
}

#[derive(Debug, Serialize)]
struct TargetRequest<'a> {
    target: &'a str,
}

#[derive(Debug, Serialize)]
struct TypeRequest<'a> {
    target: &'a str,
    text: &'a str,
}

#[derive(Debug, Serialize)]
struct ScrollRequest<'a> {
    target: Option<&'a str>,
    delta: Rect,
}

#[derive(Debug, Serialize)]
struct DragRequest<'a> {
    target: &'a str,
    to: Rect,
}

fn map_ui_rpc_error(error: RpcError) -> AdapterError {
    if error.code.eq_ignore_ascii_case("CANCELLED") {
        AdapterError::new(
            AdapterErrorKind::Timeout,
            format!("CANCELLED: {}", error.message),
        )
    } else {
        AdapterError::from_rpc(Some(&error.code), error.message)
    }
}

fn ensure_response_ok(bytes: &[u8]) -> Result<(), AdapterError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|error| {
        AdapterError::new(
            AdapterErrorKind::InvalidResponse,
            format!("decode /agent/ui response: {error}"),
        )
    })?;
    if value.get("ok").and_then(Value::as_bool) == Some(false) {
        let message = value
            .get("error")
            .or_else(|| value.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("agent-ui reported ok=false");
        return Err(AdapterError::new(
            AdapterErrorKind::RendererError,
            format!("/agent/ui failed: {message}"),
        ));
    }
    Ok(())
}

impl RpcUiAdapter {
    fn call<T: Serialize>(&self, method: &str, payload: &T) -> Result<Vec<u8>, AdapterError> {
        let bytes = serde_json::to_vec(payload)
            .map_err(|error| AdapterError::new(AdapterErrorKind::Other, error.to_string()))?;
        let reply = self
            .host
            .invoke(rpc::imports::agent_ui::PATH, method, bytes)
            .map_err(map_ui_rpc_error)?;
        ensure_response_ok(&reply)?;
        Ok(reply)
    }
}

impl UiAutomationAdapter for RpcUiAdapter {
    fn list(&self) -> Result<Vec<UiElement>, AdapterError> {
        let response: SnapshotResponse =
            serde_json::from_slice(&self.call(rpc::imports::agent_ui::SNAPSHOT, &json!({}))?)
                .map_err(|error| {
                    AdapterError::new(AdapterErrorKind::InvalidResponse, error.to_string())
                })?;
        Ok(response.elements)
    }

    fn click(&self, target: &str) -> Result<(), AdapterError> {
        self.call(rpc::imports::agent_ui::CLICK, &TargetRequest { target })?;
        Ok(())
    }

    fn type_text(&self, target: &str, text: &str) -> Result<(), AdapterError> {
        self.call(
            rpc::imports::agent_ui::TYPE_TEXT,
            &TypeRequest { target, text },
        )?;
        Ok(())
    }

    fn scroll(&self, target: Option<&str>, delta: Rect) -> Result<(), AdapterError> {
        self.call(
            rpc::imports::agent_ui::SCROLL,
            &ScrollRequest { target, delta },
        )?;
        Ok(())
    }

    fn drag(&self, target: &str, to: Rect) -> Result<(), AdapterError> {
        self.call(rpc::imports::agent_ui::DRAG, &DragRequest { target, to })?;
        Ok(())
    }

    fn screenshot(&self) -> Result<Screenshot, AdapterError> {
        serde_json::from_slice(&self.call(rpc::imports::agent_ui::SCREENSHOT, &json!({}))?).map_err(
            |error| AdapterError::new(AdapterErrorKind::InvalidResponse, error.to_string()),
        )
    }
}

struct HostClevisGateway {
    host: Rc<HostContext>,
}

fn map_gateway_rpc_error(error: RpcError) -> GatewayError {
    let code = error.code.trim().to_ascii_uppercase();
    let message = error.message;
    let lower = message.to_ascii_lowercase();
    match code.as_str() {
        "PERMISSION_DENIED" | "FORBIDDEN" | "UNAUTHORIZED" => GatewayError::new(
            "PERMISSION_DENIED",
            format!("Clevis gateway rejected the call: {message}"),
        ),
        "NOT_FOUND" => {
            if message.contains(rpc::imports::common_clevis_gateway::PATH)
                || lower.contains("service not found")
                || lower.contains("no provider")
                || lower.contains("not mounted")
                || lower.contains("no route")
            {
                GatewayError::gateway_unavailable(format!(
                    "missing dependency {}: Clevis gateway is not available: {message}",
                    rpc::imports::common_clevis_gateway::PATH
                ))
            } else {
                GatewayError::not_found(message)
            }
        }
        "UNAVAILABLE" | "NOT_SUPPORTED" => GatewayError::gateway_unavailable(format!(
            "missing dependency {}: Clevis gateway is unavailable: {message}",
            rpc::imports::common_clevis_gateway::PATH
        )),
        "TIMEOUT" | "DEADLINE_EXCEEDED" => GatewayError::timeout(message),
        "CANCELLED" => GatewayError::cancelled(message),
        "BAD_REQUEST" | "INVALID_REQUEST" => GatewayError::new("BAD_REQUEST", message),
        "UNSUPPORTED" => GatewayError::unsupported(message),
        "" => GatewayError::new("GATEWAY_ERROR", message),
        other => GatewayError::new(other, message),
    }
}

impl HostClevisGateway {
    fn call<T: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        payload: &T,
    ) -> Result<R, GatewayError> {
        let bytes = serde_json::to_vec(payload).map_err(|error| {
            GatewayError::new(
                "BAD_REQUEST",
                format!("encode ClevisGateway {method} request: {error}"),
            )
        })?;
        let reply = self
            .host
            .invoke(rpc::imports::common_clevis_gateway::PATH, method, bytes)
            .map_err(map_gateway_rpc_error)?;
        serde_json::from_slice(&reply).map_err(|error| {
            GatewayError::new(
                "INVALID_RESPONSE",
                format!("decode ClevisGateway {method} response: {error}"),
            )
        })
    }
}

impl ClevisGateway for HostClevisGateway {
    fn availability(&self) -> Result<(), GatewayError> {
        // Probe the declared optional import with a read-only unknown method:
        // when the gateway plugin is active it rejects the unknown method
        // without auditing side effects; when the service is missing routing
        // fails with NOT_FOUND/service-not-found. This is the authoritative
        // real-service availability check for the optional dependency.
        let path = rpc::imports::common_clevis_gateway::PATH;
        match self.host.invoke(path, "__availability_probe__", Vec::new()) {
            Ok(_) => Ok(()),
            Err(error) => {
                let message = error.message;
                if error.code.eq_ignore_ascii_case("NOT_FOUND")
                    && message.contains("unknown gateway method")
                {
                    Ok(())
                } else if error.code.eq_ignore_ascii_case("PERMISSION_DENIED") {
                    Err(GatewayError::permission_denied(format!(
                        "missing dependency {path}: gateway probe denied: {message}"
                    )))
                } else {
                    Err(GatewayError::gateway_unavailable(format!(
                        "missing dependency {path}: no active provider provides {path}; load plugins/common/clevis-gateway and grant agent-tools access ({})",
                        message
                    )))
                }
            }
        }
    }

    fn discover(
        &self,
        request: &ClevisDiscoverRequest,
    ) -> Result<ClevisDiscoverResponse, GatewayError> {
        self.call(rpc::imports::common_clevis_gateway::DISCOVER, request)
    }

    fn describe(
        &self,
        request: &ClevisDescribeRequest,
    ) -> Result<ClevisDescribeResponse, GatewayError> {
        self.call(rpc::imports::common_clevis_gateway::DESCRIBE, request)
    }

    fn invoke(&self, request: &ClevisInvokeRequest) -> Result<ClevisInvokeResponse, GatewayError> {
        self.call(rpc::imports::common_clevis_gateway::INVOKE, request)
    }
}

fn decode<T: DeserializeOwned>(payload: &[u8]) -> Result<T, RpcError> {
    serde_json::from_slice(payload).map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))
}

fn decode_or_default<T: DeserializeOwned + Default>(payload: &[u8]) -> Result<T, RpcError> {
    if payload.is_empty() {
        return Ok(T::default());
    }
    decode(payload)
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, RpcError> {
    serde_json::to_vec(value).map_err(|error| RpcError::new("ENCODE", error.to_string()))
}

fn tool_rpc_error(error: ToolError) -> RpcError {
    RpcError::new(error.code(), error.to_string())
}

impl ToolsPlugin {
    fn persist_audit(&self) {
        let events = self.registry.all_audit_events();
        if let Ok(bytes) = serde_json::to_vec(&events) {
            let _ = self.host.state_set(AUDIT_STATE_KEY, &bytes);
        }
    }
}

impl Plugin for ToolsPlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 = clevis_plugin_sdk::clevis_abi::CAP_SYNC;

    fn new(host: HostContext, _config: &[u8]) -> Result<Self, RpcError> {
        let host = Rc::new(host);
        let registry = ToolRegistry::with_gateway(
            Box::new(RpcUiAdapter {
                host: Rc::clone(&host),
            }),
            Box::new(HostClevisGateway {
                host: Rc::clone(&host),
            }),
        );
        if let Ok(Some(bytes)) = host.state_get(AUDIT_STATE_KEY) {
            if let Ok(events) = serde_json::from_slice::<Vec<ToolAuditEvent>>(&bytes) {
                registry.restore_audit(events);
            }
        }
        Ok(Self { host, registry })
    }

    fn invoke(&mut self, request: RpcRequest) -> Result<Vec<u8>, RpcError> {
        if request.service != rpc::provides::agent_tools::PATH {
            return Err(RpcError::new("NOT_FOUND", "unknown agent-tools interface"));
        }
        match request.method.as_str() {
            method if method == rpc::provides::agent_tools::REGISTER => {
                let input: ToolRegistration = decode(&request.payload)?;
                self.registry.register(input).map_err(tool_rpc_error)?;
                encode(&json!({"ok": true}))
            }
            method if method == rpc::provides::agent_tools::LIST => {
                let input: ToolListRequest = decode_or_default(&request.payload)?;
                let scope = ToolScope::from(&input);
                let response: ToolListResponse =
                    self.registry.list_scoped(&scope).map_err(tool_rpc_error)?;
                encode(&response)
            }
            method if method == rpc::provides::agent_tools::EXECUTE => {
                let input: ToolExecuteRequest = decode(&request.payload)?;
                let caller_id = self
                    .host
                    .caller_id()
                    .unwrap_or_else(|_| "unknown".to_string());
                let caller_mount = self.host.caller_mount().ok().flatten();
                let options = ToolExecutionOptions {
                    caller: ToolCaller::with_mount(caller_id, caller_mount),
                    scope: input.scope(),
                    timeout_ms: input.timeout_ms,
                    cancel: None,
                };
                let call: ToolCall = input.call();
                let result = self.registry.execute_with(call, options);
                self.persist_audit();
                let result: ToolResult = result.map_err(tool_rpc_error)?;
                encode(&result)
            }
            method if method == rpc::provides::agent_tools::AUDIT => {
                let query: ToolAuditQuery = decode_or_default(&request.payload)?;
                encode(&self.registry.audit_events(&query))
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown agent-tools method")),
        }
    }
}

export_plugin!(ToolsPlugin, "agent-tools", "0.1.0");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_rpc_cancellation_is_preserved_for_tool_layer() {
        let error = map_ui_rpc_error(RpcError::new("CANCELLED", "task cancelled by host"));
        assert_eq!(ToolError::from(error).code(), "CANCELLED");

        let error = map_ui_rpc_error(RpcError::new(
            "UNSUPPORTED",
            "r-gpui v1 has no type_text RPC",
        ));
        assert_eq!(error.kind, AdapterErrorKind::Unsupported);
        assert_eq!(ToolError::from(error).code(), "UNSUPPORTED");

        let error = map_ui_rpc_error(RpcError::new("TIMEOUT", "plugin call timed out"));
        assert_eq!(ToolError::from(error).code(), "TIMEOUT");
    }

    #[test]
    fn gateway_errors_map_to_typed_codes() {
        let missing = map_gateway_rpc_error(RpcError::new(
            "NOT_FOUND",
            "not found: /common/clevis-gateway",
        ));
        assert_eq!(missing.code, "GATEWAY_UNAVAILABLE");
        assert!(missing.message.contains("missing dependency"));
        assert!(missing.message.contains("/common/clevis-gateway"));
        assert_eq!(
            map_gateway_rpc_error(RpcError::new(
                "PERMISSION_DENIED",
                "plugin agent-tools lacks a grant"
            ))
            .code,
            "PERMISSION_DENIED"
        );
        assert_eq!(
            map_gateway_rpc_error(RpcError::new("NOT_FOUND", "unknown service /x")).code,
            "NOT_FOUND"
        );
        assert_eq!(
            map_gateway_rpc_error(RpcError::new("TIMEOUT", "gateway timed out")).code,
            "TIMEOUT"
        );
    }

    #[test]
    fn tool_error_codes_are_stable_rpc_codes() {
        assert_eq!(
            tool_rpc_error(ToolError::ConfirmationRequired).code,
            "CONFIRMATION_REQUIRED"
        );
        assert_eq!(
            tool_rpc_error(ToolError::InvalidArguments("bad".into())).code,
            "INVALID_ARGUMENTS"
        );
        assert_eq!(
            tool_rpc_error(ToolError::OutOfScope {
                tool: "clevis.invoke".into(),
                preset: "normal"
            })
            .code,
            "TOOL_NOT_ALLOWED"
        );
    }
}
