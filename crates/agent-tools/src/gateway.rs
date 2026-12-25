use std::fmt;

use agent_contracts::{
    ClevisDescribeRequest, ClevisDescribeResponse, ClevisDiscoverRequest, ClevisDiscoverResponse,
    ClevisInvokeRequest, ClevisInvokeResponse,
};

/// Error returned by a ClevisGateway implementation. `code` is an uppercase
/// RPC-style code preserved by the tool layer; `message` is human-readable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayError {
    pub code: String,
    pub message: String,
}

impl GatewayError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        let code = code.into().trim().to_ascii_uppercase();
        Self {
            code: if code.is_empty() {
                "GATEWAY_ERROR".into()
            } else {
                code
            },
            message: message.into(),
        }
    }

    pub fn gateway_unavailable(message: impl Into<String>) -> Self {
        Self::new("GATEWAY_UNAVAILABLE", message)
    }

    pub fn permission_denied(message: impl Into<String>) -> Self {
        Self::new("PERMISSION_DENIED", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("NOT_FOUND", message)
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new("TIMEOUT", message)
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new("CANCELLED", message)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new("UNSUPPORTED", message)
    }
}

impl fmt::Display for GatewayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for GatewayError {}

/// Controlled port for discovering and invoking arbitrary Clevis interfaces.
///
/// The tools layer never calls undeclared interfaces directly: the plugin
/// wrapper implements this trait over the optional declared
/// `/common/clevis-gateway` import. The gateway (host-managed or trusted
/// plugin) is responsible for checking the caller's Clevis grants before
/// forwarding `invoke`.
pub trait ClevisGateway {
    fn discover(
        &self,
        request: &ClevisDiscoverRequest,
    ) -> Result<ClevisDiscoverResponse, GatewayError>;

    fn describe(
        &self,
        request: &ClevisDescribeRequest,
    ) -> Result<ClevisDescribeResponse, GatewayError>;

    fn invoke(&self, request: &ClevisInvokeRequest) -> Result<ClevisInvokeResponse, GatewayError>;

    /// Reports whether the gateway service is currently reachable. Returns
    /// `Ok(())` for adapters that cannot be probed separately and
    /// `GATEWAY_UNAVAILABLE` when the optional dependency is missing so the
    /// registry can withhold dependent tools instead of advertising them.
    fn availability(&self) -> Result<(), GatewayError> {
        Ok(())
    }
}

/// Default gateway used by core tests and when no gateway is configured.
/// It never fakes success: every operation fails with `GATEWAY_UNAVAILABLE`.
#[derive(Clone, Debug)]
pub struct UnavailableClevisGateway {
    reason: String,
}

impl Default for UnavailableClevisGateway {
    fn default() -> Self {
        Self {
            reason: "missing dependency /common/clevis-gateway: no controlled ClevisGateway is available; load plugins/common/clevis-gateway and grant agent-tools access".into(),
        }
    }
}

impl UnavailableClevisGateway {
    pub fn with_reason(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl ClevisGateway for UnavailableClevisGateway {
    fn availability(&self) -> Result<(), GatewayError> {
        Err(GatewayError::gateway_unavailable(self.reason.clone()))
    }

    fn discover(
        &self,
        _request: &ClevisDiscoverRequest,
    ) -> Result<ClevisDiscoverResponse, GatewayError> {
        Err(GatewayError::gateway_unavailable(self.reason.clone()))
    }

    fn describe(
        &self,
        _request: &ClevisDescribeRequest,
    ) -> Result<ClevisDescribeResponse, GatewayError> {
        Err(GatewayError::gateway_unavailable(self.reason.clone()))
    }

    fn invoke(&self, _request: &ClevisInvokeRequest) -> Result<ClevisInvokeResponse, GatewayError> {
        Err(GatewayError::gateway_unavailable(self.reason.clone()))
    }
}
