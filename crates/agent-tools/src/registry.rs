use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_contracts::{
    ActionKind, AgentAction, AgentPreset, ClevisDescribeRequest, ClevisDiscoverRequest,
    ClevisInvokeRequest, Rect, ToolAuditEvent, ToolAuditOutcome, ToolAuditQuery, ToolAuditResponse,
    ToolCall, ToolListResponse, ToolRegistration, ToolResult, ToolSchema, ToolScope, UiElement,
    UnavailableTool,
};
use agent_ui::{AdapterError, AdapterErrorKind, MemoryUiAdapter, UiAutomationAdapter};
use serde_json::{json, Value};

use crate::gateway::{ClevisGateway, GatewayError, UnavailableClevisGateway};
use crate::schema::{
    builtin_schemas, normalize_arguments, validate_arguments, GATEWAY_TOOL_NAMES, UI_TOOL_NAMES,
};

pub const MAX_AUDIT_EVENTS: usize = 500;

#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    Allow,
    NeedsConfirmation,
    Deny(String),
}

#[derive(Clone, Debug)]
pub struct SafetyPolicy {
    pub allowed_target_prefixes: Vec<String>,
}

impl Default for SafetyPolicy {
    fn default() -> Self {
        Self {
            allowed_target_prefixes: vec!["banana.".into(), "demo.".into()],
        }
    }
}

impl SafetyPolicy {
    pub fn validate(&self, action: &AgentAction, elements: &[UiElement]) -> Decision {
        match action.kind {
            ActionKind::List | ActionKind::Screenshot => return Decision::Allow,
            _ => {}
        }
        let Some(target) = action.target.as_deref() else {
            return Decision::Deny("target required".into());
        };
        if !self
            .allowed_target_prefixes
            .iter()
            .any(|prefix| target.starts_with(prefix))
        {
            return Decision::Deny(format!("target outside allowlist: {target}"));
        }
        let Some(element) = elements.iter().find(|element| element.id == target) else {
            return Decision::Deny(format!("target not found: {target}"));
        };
        if element.disabled {
            return Decision::Deny(format!("target disabled: {target}"));
        }
        let risky = matches!(action.kind, ActionKind::Type) || is_sensitive_target(target);
        if risky {
            Decision::NeedsConfirmation
        } else {
            Decision::Allow
        }
    }
}

fn is_sensitive_target(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    [
        "submit", "send", "publish", "delete", "remove", "pay", "confirm",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("{0}")]
    Adapter(AdapterError),
    #[error("gateway error: {0}")]
    Gateway(#[from] GatewayError),
    #[error("unknown tool: {0}")]
    UnknownTool(String),
    #[error("tool {tool} is not available in preset {preset}")]
    OutOfScope { tool: String, preset: &'static str },
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),
    #[error("confirmation required; resend the exact tool call with confirmed=true")]
    ConfirmationRequired,
    #[error("denied: {0}")]
    Denied(String),
    #[error("registration denied: {0}")]
    RegistrationDenied(String),
    #[error("cancelled: {0}")]
    Cancelled(String),
    #[error("timeout: {0}")]
    Timeout(String),
}

impl ToolError {
    pub fn code(&self) -> &str {
        match self {
            Self::Adapter(error) => {
                if error.message.starts_with("CANCELLED:") {
                    return "CANCELLED";
                }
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
                    AdapterErrorKind::Transport | AdapterErrorKind::Other => "UI_ERROR",
                }
            }
            Self::Gateway(error) => {
                if error.code.is_empty() {
                    "GATEWAY_ERROR"
                } else {
                    &error.code
                }
            }
            Self::UnknownTool(_) => "UNKNOWN_TOOL",
            Self::OutOfScope { .. } => "TOOL_NOT_ALLOWED",
            Self::InvalidArguments(_) => "INVALID_ARGUMENTS",
            Self::ConfirmationRequired => "CONFIRMATION_REQUIRED",
            Self::Denied(_) => "DENIED",
            Self::RegistrationDenied(_) => "REGISTRATION_DENIED",
            Self::Cancelled(_) => "CANCELLED",
            Self::Timeout(_) => "TIMEOUT",
        }
    }
}

impl From<AdapterError> for ToolError {
    fn from(error: AdapterError) -> Self {
        if let Some(message) = error.message.strip_prefix("CANCELLED:") {
            return Self::Cancelled(message.trim().to_string());
        }
        Self::Adapter(error)
    }
}

/// Caller identity recorded in audit events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCaller {
    pub caller_id: String,
    pub caller_mount: Option<String>,
}

impl Default for ToolCaller {
    fn default() -> Self {
        Self {
            caller_id: "unknown".into(),
            caller_mount: None,
        }
    }
}

impl ToolCaller {
    pub fn new(caller_id: impl Into<String>) -> Self {
        Self {
            caller_id: caller_id.into(),
            caller_mount: None,
        }
    }

    pub fn with_mount(caller_id: impl Into<String>, caller_mount: Option<String>) -> Self {
        Self {
            caller_id: caller_id.into(),
            caller_mount,
        }
    }
}

/// Cooperative cancellation token for embedders and tests. A synchronous
/// adapter call cannot be preempted mid-flight; the token is checked before
/// and after each pipeline step so a pre-cancelled call performs no side
/// effects and a post-call cancellation is reported explicitly.
#[derive(Clone, Debug, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ToolExecutionOptions {
    pub caller: ToolCaller,
    pub scope: ToolScope,
    pub timeout_ms: Option<u64>,
    pub cancel: Option<CancellationToken>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolKind {
    List,
    Click,
    Type,
    Scroll,
    Drag,
    Screenshot,
    Discover,
    Describe,
    Invoke,
}

impl ToolKind {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "list" => Some(Self::List),
            "click" => Some(Self::Click),
            "type" => Some(Self::Type),
            "scroll" => Some(Self::Scroll),
            "drag" => Some(Self::Drag),
            "screenshot" => Some(Self::Screenshot),
            "clevis.discover" => Some(Self::Discover),
            "clevis.describe" => Some(Self::Describe),
            "clevis.invoke" => Some(Self::Invoke),
            _ => None,
        }
    }
}

fn is_visible(name: &str, preset: AgentPreset) -> bool {
    if UI_TOOL_NAMES.contains(&name) {
        true
    } else if GATEWAY_TOOL_NAMES.contains(&name) {
        preset == AgentPreset::Banana
    } else {
        false
    }
}

#[derive(Debug)]
struct AuditState {
    next_seq: u64,
    events: VecDeque<ToolAuditEvent>,
}

pub struct ToolRegistry {
    schemas: BTreeMap<String, ToolSchema>,
    pub adapter: Box<dyn UiAutomationAdapter>,
    pub gateway: Box<dyn ClevisGateway>,
    pub policy: SafetyPolicy,
    audit: Mutex<AuditState>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new(Box::new(MemoryUiAdapter::demo()))
    }
}

impl ToolRegistry {
    pub fn new(adapter: Box<dyn UiAutomationAdapter>) -> Self {
        Self::with_gateway(adapter, Box::new(UnavailableClevisGateway::default()))
    }

    pub fn with_gateway(
        adapter: Box<dyn UiAutomationAdapter>,
        gateway: Box<dyn ClevisGateway>,
    ) -> Self {
        let schemas = builtin_schemas()
            .into_iter()
            .map(|schema| (schema.name.clone(), schema))
            .collect();
        Self {
            schemas,
            adapter,
            gateway,
            policy: SafetyPolicy::default(),
            audit: Mutex::new(AuditState {
                next_seq: 1,
                events: VecDeque::new(),
            }),
        }
    }

    /// Registration is restricted to the closed built-in catalog. Re-sending
    /// an identical built-in schema is idempotent; adding a new tool or
    /// replacing a schema/risk is rejected.
    pub fn register(&mut self, registration: ToolRegistration) -> Result<(), ToolError> {
        let name = registration.schema.name.clone();
        let Some(canonical) = self.schemas.get(&name) else {
            return Err(ToolError::RegistrationDenied(format!(
                "unknown tool {name}; registry is closed to {UI_TOOL_NAMES:?} plus banana preset {GATEWAY_TOOL_NAMES:?}"
            )));
        };
        if registration.schema.input_schema != canonical.input_schema
            || registration.schema.risk != canonical.risk
        {
            return Err(ToolError::RegistrationDenied(format!(
                "schema or risk for built-in tool {name} is immutable"
            )));
        }
        Ok(())
    }

    pub fn tool_names_for(&self, preset: AgentPreset) -> Vec<String> {
        self.schemas
            .values()
            .filter(|schema| is_visible(&schema.name, preset))
            .map(|schema| schema.name.clone())
            .collect()
    }

    fn visible_schemas(&self, preset: AgentPreset) -> Vec<ToolSchema> {
        self.schemas
            .values()
            .filter(|schema| is_visible(&schema.name, preset))
            .cloned()
            .collect()
    }

    pub fn list(&self) -> Result<ToolListResponse, ToolError> {
        self.list_scoped(&ToolScope::default())
    }

    pub fn list_scoped(&self, scope: &ToolScope) -> Result<ToolListResponse, ToolError> {
        let mut tools = self.visible_schemas(scope.preset);
        let mut unavailable = Vec::new();
        if scope.preset == AgentPreset::Banana {
            if let Err(error) = self.gateway.availability() {
                for schema in tools
                    .iter()
                    .filter(|schema| GATEWAY_TOOL_NAMES.contains(&schema.name.as_str()))
                {
                    unavailable.push(UnavailableTool {
                        name: schema.name.clone(),
                        code: error.code.clone(),
                        reason: error.message.clone(),
                        dependency: Some("/common/clevis-gateway".into()),
                    });
                }
                tools.retain(|schema| !GATEWAY_TOOL_NAMES.contains(&schema.name.as_str()));
            }
        }
        Ok(ToolListResponse {
            tools,
            elements: self.adapter.list()?,
            unavailable,
        })
    }

    fn ensure_gateway_available(&self) -> Result<(), ToolError> {
        self.gateway.availability().map_err(ToolError::Gateway)
    }

    pub fn execute(&self, call: ToolCall) -> Result<ToolResult, ToolError> {
        self.execute_with(call, ToolExecutionOptions::default())
    }

    pub fn execute_with(
        &self,
        call: ToolCall,
        options: ToolExecutionOptions,
    ) -> Result<ToolResult, ToolError> {
        let result = self.execute_checked(&call, &options);
        match result {
            Ok((tool_result, summary)) => {
                self.record_audit(
                    &call,
                    &options,
                    ToolAuditOutcome::Ok,
                    None,
                    None,
                    Some(summary),
                );
                Ok(tool_result)
            }
            Err(error) => {
                self.record_audit(
                    &call,
                    &options,
                    audit_outcome(&error),
                    Some(error.code().to_string()),
                    Some(error.to_string()),
                    None,
                );
                Err(error)
            }
        }
    }

    pub fn audit_events(&self, query: &ToolAuditQuery) -> ToolAuditResponse {
        let state = self.audit.lock().unwrap_or_else(|error| error.into_inner());
        let matching: Vec<ToolAuditEvent> = state
            .events
            .iter()
            .filter(|event| {
                query
                    .tool
                    .as_deref()
                    .map(|tool| event.tool == tool)
                    .unwrap_or(true)
                    && query
                        .session_id
                        .as_deref()
                        .map(|session| event.session_id.as_deref() == Some(session))
                        .unwrap_or(true)
                    && query
                        .preset
                        .map(|preset| event.preset == preset)
                        .unwrap_or(true)
                    && query
                        .outcome
                        .map(|outcome| event.outcome == outcome)
                        .unwrap_or(true)
            })
            .cloned()
            .collect();
        let total = matching.len();
        let limit = query.limit.unwrap_or(100);
        let events = if limit == 0 {
            Vec::new()
        } else if matching.len() > limit {
            matching[matching.len() - limit..].to_vec()
        } else {
            matching
        };
        ToolAuditResponse { events, total }
    }

    pub fn all_audit_events(&self) -> Vec<ToolAuditEvent> {
        let state = self.audit.lock().unwrap_or_else(|error| error.into_inner());
        state.events.iter().cloned().collect()
    }

    /// Restores persisted audit history (for example from the plugin state
    /// store) into the bounded in-memory audit ring.
    pub fn restore_audit(&self, events: Vec<ToolAuditEvent>) {
        let mut state = self.audit.lock().unwrap_or_else(|error| error.into_inner());
        state.events.clear();
        let mut next_seq = 1;
        let skip = events.len().saturating_sub(MAX_AUDIT_EVENTS);
        for event in events.into_iter().skip(skip) {
            next_seq = next_seq.max(event.seq.saturating_add(1));
            state.events.push_back(event);
        }
        state.next_seq = next_seq;
    }

    fn record_audit(
        &self,
        call: &ToolCall,
        options: &ToolExecutionOptions,
        outcome: ToolAuditOutcome,
        error_code: Option<String>,
        error: Option<String>,
        result: Option<String>,
    ) {
        let mut state = self.audit.lock().unwrap_or_else(|error| error.into_inner());
        let seq = state.next_seq;
        state.next_seq = state.next_seq.saturating_add(1);
        let event = ToolAuditEvent {
            seq,
            timestamp_ms: now_ms(),
            caller_id: if options.caller.caller_id.trim().is_empty() {
                "unknown".into()
            } else {
                options.caller.caller_id.clone()
            },
            caller_mount: options.caller.caller_mount.clone(),
            session_id: options.scope.session_id.clone(),
            preset: options.scope.preset,
            tool: call.name.clone(),
            target: audit_target(call),
            confirmed: call.confirmed,
            outcome,
            error_code,
            error,
            result,
        };
        state.events.push_back(event);
        while state.events.len() > MAX_AUDIT_EVENTS {
            state.events.pop_front();
        }
    }

    fn execute_checked(
        &self,
        call: &ToolCall,
        options: &ToolExecutionOptions,
    ) -> Result<(ToolResult, String), ToolError> {
        let deadline = match options.timeout_ms {
            Some(0) => {
                return Err(ToolError::InvalidArguments(
                    "timeout_ms must be greater than 0".into(),
                ))
            }
            Some(ms) => Some(Instant::now() + Duration::from_millis(ms)),
            None => None,
        };
        self.execute_inner(call, options, deadline)
    }

    fn execute_inner(
        &self,
        call: &ToolCall,
        options: &ToolExecutionOptions,
        deadline: Option<Instant>,
    ) -> Result<(ToolResult, String), ToolError> {
        let Some(kind) = ToolKind::parse(&call.name) else {
            return Err(ToolError::UnknownTool(call.name.clone()));
        };
        if !is_visible(&call.name, options.scope.preset) {
            return Err(ToolError::OutOfScope {
                tool: call.name.clone(),
                preset: options.scope.preset.as_str(),
            });
        }
        let Some(schema) = self.schemas.get(&call.name) else {
            return Err(ToolError::UnknownTool(call.name.clone()));
        };
        let arguments =
            normalize_arguments(&call.arguments).map_err(ToolError::InvalidArguments)?;
        validate_arguments(&schema.input_schema, &arguments)
            .map_err(ToolError::InvalidArguments)?;
        check_control(options.cancel.as_ref(), deadline)?;
        match kind {
            ToolKind::Discover => self.execute_discover(&arguments, options, deadline),
            ToolKind::Describe => self.execute_describe(&arguments, options, deadline),
            ToolKind::Invoke => self.execute_invoke(&arguments, call.confirmed, options, deadline),
            ToolKind::List
            | ToolKind::Click
            | ToolKind::Type
            | ToolKind::Scroll
            | ToolKind::Drag
            | ToolKind::Screenshot => {
                self.execute_ui(kind, &arguments, call.confirmed, options, deadline)
            }
        }
    }

    fn execute_ui(
        &self,
        kind: ToolKind,
        arguments: &Value,
        confirmed: bool,
        options: &ToolExecutionOptions,
        deadline: Option<Instant>,
    ) -> Result<(ToolResult, String), ToolError> {
        let action = action_from_arguments(kind, arguments)?;
        check_control(options.cancel.as_ref(), deadline)?;

        match kind {
            ToolKind::List => {
                let elements = self.adapter.list()?;
                check_control(options.cancel.as_ref(), deadline)?;
                let count = elements.len();
                let summary = format!("list UI elements ({count} elements)");
                let output = json!({
                    "action": "list UI elements",
                    "count": count,
                    "elements": elements,
                });
                Ok((
                    ToolResult {
                        ok: true,
                        output,
                        target: None,
                    },
                    summary,
                ))
            }
            ToolKind::Screenshot => {
                let screenshot = self.adapter.screenshot()?;
                check_control(options.cancel.as_ref(), deadline)?;
                let summary = format!(
                    "capture screenshot {}x{} ({} bytes)",
                    screenshot.width,
                    screenshot.height,
                    screenshot.bytes.len()
                );
                let output = json!({
                    "action": "capture screenshot",
                    "format": "png",
                    "width": screenshot.width,
                    "height": screenshot.height,
                    "bytes_len": screenshot.bytes.len(),
                });
                Ok((
                    ToolResult {
                        ok: true,
                        output,
                        target: None,
                    },
                    summary,
                ))
            }
            ToolKind::Click | ToolKind::Type | ToolKind::Scroll | ToolKind::Drag => {
                let elements = self.adapter.list()?;
                check_control(options.cancel.as_ref(), deadline)?;
                match self.policy.validate(&action, &elements) {
                    Decision::Allow => {}
                    Decision::NeedsConfirmation if !confirmed => {
                        return Err(ToolError::ConfirmationRequired)
                    }
                    Decision::NeedsConfirmation => {}
                    Decision::Deny(reason) => return Err(ToolError::Denied(reason)),
                }
                check_control(options.cancel.as_ref(), deadline)?;
                let target_id = action.target.clone().ok_or_else(|| {
                    ToolError::InvalidArguments(format!("{:?} requires target", action.kind))
                })?;
                match action.kind {
                    ActionKind::Click => self.adapter.click(&target_id)?,
                    ActionKind::Type => self.adapter.type_text(
                        &target_id,
                        action.text.as_deref().ok_or_else(|| {
                            ToolError::InvalidArguments("type requires text".into())
                        })?,
                    )?,
                    ActionKind::Scroll => self.adapter.scroll(
                        action.target.as_deref(),
                        action.delta.ok_or_else(|| {
                            ToolError::InvalidArguments("scroll requires delta".into())
                        })?,
                    )?,
                    ActionKind::Drag => self.adapter.drag(
                        &target_id,
                        action.to.ok_or_else(|| {
                            ToolError::InvalidArguments("drag requires destination".into())
                        })?,
                    )?,
                    _ => unreachable!("observation actions handled above"),
                }
                check_control(options.cancel.as_ref(), deadline)?;
                let target_point = elements
                    .iter()
                    .find(|element| element.id == target_id)
                    .and_then(|element| element.bounds)
                    .map(|bounds| bounds.center());
                let (output, summary) = match kind {
                    ToolKind::Click => (
                        json!({
                            "action": format!("click {target_id}"),
                            "target": target_id,
                            "clicked": true,
                        }),
                        format!("click {target_id}"),
                    ),
                    ToolKind::Type => {
                        let text_len = action
                            .text
                            .as_deref()
                            .map(|text| text.chars().count())
                            .unwrap_or(0);
                        (
                            json!({
                                "action": format!("type into {target_id}"),
                                "target": target_id,
                                "text_len": text_len,
                            }),
                            format!("type into {target_id} ({text_len} chars)"),
                        )
                    }
                    ToolKind::Scroll => (
                        json!({
                            "action": format!("scroll {target_id}"),
                            "target": target_id,
                            "delta": action.delta,
                        }),
                        format!("scroll {target_id}"),
                    ),
                    ToolKind::Drag => (
                        json!({
                            "action": format!("drag {target_id}"),
                            "target": target_id,
                            "to": action.to,
                        }),
                        format!("drag {target_id}"),
                    ),
                    _ => unreachable!(),
                };
                Ok((
                    ToolResult {
                        ok: true,
                        output,
                        target: target_point,
                    },
                    summary,
                ))
            }
            _ => unreachable!("non-UI tools handled separately"),
        }
    }

    fn execute_discover(
        &self,
        arguments: &Value,
        options: &ToolExecutionOptions,
        deadline: Option<Instant>,
    ) -> Result<(ToolResult, String), ToolError> {
        let query = arguments
            .get("query")
            .and_then(Value::as_str)
            .map(str::to_string);
        let request = ClevisDiscoverRequest {
            query: query.clone(),
        };
        self.ensure_gateway_available()?;
        let response = self.gateway.discover(&request)?;
        check_control(options.cancel.as_ref(), deadline)?;
        let count = response.services.len();
        let summary = match &query {
            Some(query) => {
                format!("discover clevis services matching {query:?} ({count} services)")
            }
            None => format!("discover clevis services ({count} services)"),
        };
        let output = json!({
            "action": "clevis.discover",
            "query": query,
            "count": count,
            "services": response.services,
        });
        Ok((
            ToolResult {
                ok: true,
                output,
                target: None,
            },
            summary,
        ))
    }

    fn execute_describe(
        &self,
        arguments: &Value,
        options: &ToolExecutionOptions,
        deadline: Option<Instant>,
    ) -> Result<(ToolResult, String), ToolError> {
        let request: ClevisDescribeRequest = serde_json::from_value(arguments.clone())
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        self.ensure_gateway_available()?;
        let response = self.gateway.describe(&request)?;
        check_control(options.cancel.as_ref(), deadline)?;
        let summary = match &request.method {
            Some(method) => format!("describe {}::{method}", request.service),
            None => format!("describe {}", request.service),
        };
        let output = json!({
            "action": "clevis.describe",
            "requested_method": request.method,
            "descriptor": response.service,
        });
        Ok((
            ToolResult {
                ok: true,
                output,
                target: None,
            },
            summary,
        ))
    }

    fn execute_invoke(
        &self,
        arguments: &Value,
        confirmed: bool,
        options: &ToolExecutionOptions,
        deadline: Option<Instant>,
    ) -> Result<(ToolResult, String), ToolError> {
        let mut request: ClevisInvokeRequest = serde_json::from_value(arguments.clone())
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        if request.payload.is_null() {
            request.payload = json!({});
        }
        if !confirmed {
            return Err(ToolError::ConfirmationRequired);
        }
        check_control(options.cancel.as_ref(), deadline)?;
        self.ensure_gateway_available()?;
        let response = self.gateway.invoke(&request)?;
        check_control(options.cancel.as_ref(), deadline)?;
        let summary = format!("invoke {}::{}", request.service, request.method);
        let output = json!({
            "action": "clevis.invoke",
            "service": request.service,
            "method": request.method,
            "output": response.output,
        });
        Ok((
            ToolResult {
                ok: true,
                output,
                target: None,
            },
            summary,
        ))
    }
}

fn action_from_arguments(kind: ToolKind, arguments: &Value) -> Result<AgentAction, ToolError> {
    let target = arguments
        .get("target")
        .and_then(Value::as_str)
        .map(str::to_string);
    let text = arguments
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_string);
    let delta = parse_optional_rect(arguments.get("delta"))?;
    let to = parse_optional_rect(arguments.get("to"))?;
    let action_kind = match kind {
        ToolKind::List => ActionKind::List,
        ToolKind::Click => ActionKind::Click,
        ToolKind::Type => ActionKind::Type,
        ToolKind::Scroll => ActionKind::Scroll,
        ToolKind::Drag => ActionKind::Drag,
        ToolKind::Screenshot => ActionKind::Screenshot,
        _ => {
            return Err(ToolError::InvalidArguments(
                "gateway tool is not a UI action".into(),
            ))
        }
    };
    Ok(AgentAction {
        kind: action_kind,
        target,
        text,
        delta,
        to,
    })
}

fn parse_optional_rect(value: Option<&Value>) -> Result<Option<Rect>, ToolError> {
    match value {
        Some(value) => serde_json::from_value::<Rect>(value.clone())
            .map(Some)
            .map_err(|error| ToolError::InvalidArguments(error.to_string())),
        None => Ok(None),
    }
}

fn check_control(
    cancel: Option<&CancellationToken>,
    deadline: Option<Instant>,
) -> Result<(), ToolError> {
    if let Some(cancel) = cancel {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled("tool execution cancelled".into()));
        }
    }
    if let Some(deadline) = deadline {
        if Instant::now() >= deadline {
            return Err(ToolError::Timeout("tool call deadline exceeded".into()));
        }
    }
    Ok(())
}

fn audit_outcome(error: &ToolError) -> ToolAuditOutcome {
    match error {
        ToolError::ConfirmationRequired => ToolAuditOutcome::NeedsConfirmation,
        ToolError::Denied(_) | ToolError::OutOfScope { .. } => ToolAuditOutcome::Denied,
        ToolError::Gateway(gateway)
            if matches!(
                gateway.code.as_str(),
                "PERMISSION_DENIED" | "DENIED" | "FORBIDDEN" | "UNAUTHORIZED"
            ) =>
        {
            ToolAuditOutcome::Denied
        }
        _ => ToolAuditOutcome::Error,
    }
}

fn audit_target(call: &ToolCall) -> Option<String> {
    if let Some(target) = call.arguments.get("target").and_then(Value::as_str) {
        return Some(target.to_string());
    }
    let service = call.arguments.get("service").and_then(Value::as_str);
    let method = call.arguments.get("method").and_then(Value::as_str);
    match (service, method) {
        (Some(service), Some(method)) => Some(format!("{service}::{method}")),
        (Some(service), None) => Some(service.to_string()),
        (None, _) => call
            .arguments
            .get("query")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_contracts::{ClevisDescribeResponse, ClevisDiscoverResponse, ClevisInvokeResponse};
    use agent_contracts::{ClevisMethodDescriptor, ClevisServiceDescriptor};
    use std::sync::atomic::AtomicUsize;

    #[derive(Debug)]
    struct TestAdapter {
        elements: Vec<UiElement>,
        clicks: Mutex<Vec<String>>,
        typed: Mutex<Vec<(String, String)>>,
        scrolls: Mutex<Vec<(Option<String>, Rect)>>,
        drags: Mutex<Vec<(String, Rect)>>,
        screenshots: AtomicUsize,
        click_error: Mutex<Option<AdapterError>>,
        type_error: Mutex<Option<AdapterError>>,
        list_delay: Mutex<Option<Duration>>,
    }

    impl TestAdapter {
        fn element(id: &str) -> UiElement {
            UiElement {
                id: id.into(),
                label: format!("label {id}"),
                kind: "button".into(),
                disabled: false,
                bounds: Some(Rect::new(10.0, 20.0, 100.0, 40.0)),
            }
        }

        fn demo() -> Self {
            Self {
                elements: vec![
                    Self::element("banana.button"),
                    Self::element("banana.input"),
                    Self::element("banana.viewport"),
                    Self::element("banana.confirm_delete"),
                ],
                clicks: Mutex::new(Vec::new()),
                typed: Mutex::new(Vec::new()),
                scrolls: Mutex::new(Vec::new()),
                drags: Mutex::new(Vec::new()),
                screenshots: AtomicUsize::new(0),
                click_error: Mutex::new(None),
                type_error: Mutex::new(None),
                list_delay: Mutex::new(None),
            }
        }
    }

    impl UiAutomationAdapter for TestAdapter {
        fn list(&self) -> Result<Vec<UiElement>, AdapterError> {
            if let Some(delay) = *self.list_delay.lock().unwrap() {
                std::thread::sleep(delay);
            }
            Ok(self.elements.clone())
        }

        fn click(&self, target: &str) -> Result<(), AdapterError> {
            if let Some(error) = self.click_error.lock().unwrap().clone() {
                return Err(error);
            }
            self.clicks.lock().unwrap().push(target.into());
            Ok(())
        }

        fn type_text(&self, target: &str, text: &str) -> Result<(), AdapterError> {
            if let Some(error) = self.type_error.lock().unwrap().clone() {
                return Err(error);
            }
            self.typed
                .lock()
                .unwrap()
                .push((target.into(), text.into()));
            Ok(())
        }

        fn scroll(&self, target: Option<&str>, delta: Rect) -> Result<(), AdapterError> {
            self.scrolls
                .lock()
                .unwrap()
                .push((target.map(str::to_string), delta));
            Ok(())
        }

        fn drag(&self, target: &str, to: Rect) -> Result<(), AdapterError> {
            self.drags.lock().unwrap().push((target.into(), to));
            Ok(())
        }

        fn screenshot(&self) -> Result<agent_contracts::Screenshot, AdapterError> {
            self.screenshots.fetch_add(1, Ordering::SeqCst);
            Ok(agent_contracts::Screenshot {
                width: 10,
                height: 20,
                bytes: vec![1, 2, 3, 4],
            })
        }
    }

    #[derive(Clone, Debug)]
    struct SharedAdapter(Arc<TestAdapter>);

    impl UiAutomationAdapter for SharedAdapter {
        fn list(&self) -> Result<Vec<UiElement>, AdapterError> {
            self.0.list()
        }
        fn click(&self, target: &str) -> Result<(), AdapterError> {
            self.0.click(target)
        }
        fn type_text(&self, target: &str, text: &str) -> Result<(), AdapterError> {
            self.0.type_text(target, text)
        }
        fn scroll(&self, target: Option<&str>, delta: Rect) -> Result<(), AdapterError> {
            self.0.scroll(target, delta)
        }
        fn drag(&self, target: &str, to: Rect) -> Result<(), AdapterError> {
            self.0.drag(target, to)
        }
        fn screenshot(&self) -> Result<agent_contracts::Screenshot, AdapterError> {
            self.0.screenshot()
        }
    }

    #[derive(Debug, Default)]
    struct TestGateway {
        discover_calls: Mutex<Vec<ClevisDiscoverRequest>>,
        describe_calls: Mutex<Vec<ClevisDescribeRequest>>,
        invoke_calls: Mutex<Vec<ClevisInvokeRequest>>,
        invoke_error: Mutex<Option<GatewayError>>,
        discover_error: Mutex<Option<GatewayError>>,
        availability_error: Mutex<Option<GatewayError>>,
    }

    impl ClevisGateway for TestGateway {
        fn availability(&self) -> Result<(), GatewayError> {
            if let Some(error) = self.availability_error.lock().unwrap().clone() {
                return Err(error);
            }
            Ok(())
        }

        fn discover(
            &self,
            request: &ClevisDiscoverRequest,
        ) -> Result<ClevisDiscoverResponse, GatewayError> {
            if let Some(error) = self.discover_error.lock().unwrap().clone() {
                return Err(error);
            }
            self.discover_calls.lock().unwrap().push(request.clone());
            Ok(ClevisDiscoverResponse {
                services: vec![ClevisServiceDescriptor {
                    path: "/agent/tools".into(),
                    version: Some(1),
                    description: Some("tools".into()),
                    provider: Some("agent-tools".into()),
                    methods: vec![ClevisMethodDescriptor {
                        name: "list".into(),
                        kind: Some("rpc".into()),
                        description: None,
                        input_schema: None,
                    }],
                }],
            })
        }

        fn describe(
            &self,
            request: &ClevisDescribeRequest,
        ) -> Result<ClevisDescribeResponse, GatewayError> {
            self.describe_calls.lock().unwrap().push(request.clone());
            Ok(ClevisDescribeResponse {
                service: ClevisServiceDescriptor {
                    path: request.service.clone(),
                    version: Some(1),
                    description: None,
                    provider: Some("agent-tools".into()),
                    methods: vec![],
                },
            })
        }

        fn invoke(
            &self,
            request: &ClevisInvokeRequest,
        ) -> Result<ClevisInvokeResponse, GatewayError> {
            if let Some(error) = self.invoke_error.lock().unwrap().clone() {
                return Err(error);
            }
            self.invoke_calls.lock().unwrap().push(request.clone());
            Ok(ClevisInvokeResponse {
                output: json!({"echo": request.payload}),
            })
        }
    }

    fn banana_scope() -> ToolScope {
        ToolScope {
            session_id: Some("banana-singleton".into()),
            preset: AgentPreset::Banana,
        }
    }

    fn options(scope: ToolScope) -> ToolExecutionOptions {
        ToolExecutionOptions {
            caller: ToolCaller::with_mount("agent-runtime", Some("/agent/runtime".into())),
            scope,
            timeout_ms: None,
            cancel: None,
        }
    }

    #[test]
    fn registry_enforces_allowlist_and_confirmation() {
        let registry = ToolRegistry::default();
        let elements = registry.list().unwrap().elements;
        assert_eq!(
            registry
                .policy
                .validate(&AgentAction::click("banana.button"), &elements),
            Decision::Allow
        );
        assert!(matches!(
            registry
                .policy
                .validate(&AgentAction::click("system.shutdown"), &elements),
            Decision::Deny(_)
        ));
        assert_eq!(
            registry
                .policy
                .validate(&AgentAction::type_text("banana.input", "x"), &elements),
            Decision::NeedsConfirmation
        );
    }

    #[test]
    fn policy_requires_confirmation_for_risky_click_ids_and_validates_targets() {
        let adapter = Arc::new(TestAdapter::demo());
        let registry = ToolRegistry::new(Box::new(SharedAdapter(adapter.clone())));
        let elements = registry.adapter.list().unwrap();
        assert_eq!(
            registry
                .policy
                .validate(&AgentAction::click("banana.confirm_delete"), &elements),
            Decision::NeedsConfirmation
        );
        assert!(matches!(
            registry
                .policy
                .validate(&AgentAction::click("system.shutdown"), &elements),
            Decision::Deny(reason) if reason.contains("outside allowlist")
        ));
        assert!(matches!(
            registry
                .policy
                .validate(&AgentAction::click("banana.missing"), &elements),
            Decision::Deny(reason) if reason.contains("not found")
        ));
        let mut disabled = TestAdapter::demo();
        disabled.elements[0].disabled = true;
        let registry = ToolRegistry::new(Box::new(SharedAdapter(Arc::new(disabled))));
        let elements = registry.adapter.list().unwrap();
        assert!(matches!(
            registry
                .policy
                .validate(&AgentAction::click("banana.button"), &elements),
            Decision::Deny(reason) if reason.contains("disabled")
        ));
    }

    #[test]
    fn schema_validation_runs_before_adapter_side_effects() {
        let adapter = Arc::new(TestAdapter::demo());
        let registry = ToolRegistry::new(Box::new(SharedAdapter(adapter.clone())));

        let missing = registry
            .execute(ToolCall {
                name: "click".into(),
                arguments: json!({}),
                confirmed: false,
            })
            .unwrap_err();
        assert!(matches!(missing, ToolError::InvalidArguments(_)));
        assert_eq!(missing.code(), "INVALID_ARGUMENTS");

        let extra = registry
            .execute(ToolCall {
                name: "click".into(),
                arguments: json!({"target": "banana.button", "extra": true}),
                confirmed: false,
            })
            .unwrap_err();
        assert_eq!(extra.code(), "INVALID_ARGUMENTS");

        let unknown = registry
            .execute(ToolCall {
                name: "shell".into(),
                arguments: json!({"command": "id"}),
                confirmed: true,
            })
            .unwrap_err();
        assert_eq!(unknown.code(), "UNKNOWN_TOOL");

        let clicks = adapter.clicks.lock().unwrap().len();
        assert_eq!(clicks, 0);
        let events = registry.all_audit_events();
        assert!(events
            .iter()
            .all(|event| event.outcome == ToolAuditOutcome::Error));
    }

    #[test]
    fn list_and_screenshot_return_real_metadata_and_summaries() {
        let adapter = Arc::new(TestAdapter::demo());
        let registry = ToolRegistry::new(Box::new(SharedAdapter(adapter.clone())));

        let list = registry
            .execute(ToolCall {
                name: "list".into(),
                arguments: json!({}),
                confirmed: false,
            })
            .unwrap();
        assert_eq!(list.output["count"], json!(4));
        assert_eq!(list.output["elements"].as_array().unwrap().len(), 4);

        let shot = registry
            .execute(ToolCall {
                name: "screenshot".into(),
                arguments: json!({}),
                confirmed: false,
            })
            .unwrap();
        assert_eq!(shot.output["width"], json!(10));
        assert_eq!(shot.output["height"], json!(20));
        assert_eq!(shot.output["bytes_len"], json!(4));
        assert!(shot.output["action"]
            .as_str()
            .unwrap()
            .contains("screenshot"));

        let events = registry.all_audit_events();
        assert_eq!(events.len(), 2);
        assert!(events[1].result.as_deref().unwrap().contains("10x20"));
    }

    #[test]
    fn click_returns_target_center_and_audit_records_caller_and_target() {
        let adapter = Arc::new(TestAdapter::demo());
        let registry = ToolRegistry::new(Box::new(SharedAdapter(adapter.clone())));
        let result = registry
            .execute_with(
                ToolCall {
                    name: "click".into(),
                    arguments: json!({"target": "banana.button", "text": null, "delta": null, "to": null}),
                    confirmed: false,
                },
                options(ToolScope {
                    session_id: Some("normal-session".into()),
                    preset: AgentPreset::Normal,
                }),
            )
            .unwrap();
        assert_eq!(
            result.target.unwrap(),
            agent_contracts::Point::new(60.0, 40.0)
        );
        assert_eq!(adapter.clicks.lock().unwrap().as_slice(), ["banana.button"]);

        let events = registry.all_audit_events();
        let event = events.last().unwrap();
        assert_eq!(event.caller_id, "agent-runtime");
        assert_eq!(event.caller_mount.as_deref(), Some("/agent/runtime"));
        assert_eq!(event.session_id.as_deref(), Some("normal-session"));
        assert_eq!(event.preset, AgentPreset::Normal);
        assert_eq!(event.tool, "click");
        assert_eq!(event.target.as_deref(), Some("banana.button"));
        assert!(!event.confirmed);
        assert_eq!(event.outcome, ToolAuditOutcome::Ok);
        assert_eq!(event.result.as_deref(), Some("click banana.button"));
    }

    #[test]
    fn confirmation_is_required_for_type_and_risky_click_and_not_bypassable() {
        let adapter = Arc::new(TestAdapter::demo());
        let registry = ToolRegistry::new(Box::new(SharedAdapter(adapter.clone())));

        let unconfirmed = registry
            .execute(ToolCall {
                name: "type".into(),
                arguments: json!({"target": "banana.input", "text": "secret"}),
                confirmed: false,
            })
            .unwrap_err();
        assert!(matches!(unconfirmed, ToolError::ConfirmationRequired));
        assert_eq!(unconfirmed.code(), "CONFIRMATION_REQUIRED");
        assert!(adapter.typed.lock().unwrap().is_empty());

        let risky = registry
            .execute(ToolCall {
                name: "click".into(),
                arguments: json!({"target": "banana.confirm_delete"}),
                confirmed: false,
            })
            .unwrap_err();
        assert!(matches!(risky, ToolError::ConfirmationRequired));
        assert!(adapter.clicks.lock().unwrap().is_empty());

        let denied = registry
            .execute(ToolCall {
                name: "click".into(),
                arguments: json!({"target": "system.shutdown"}),
                confirmed: true,
            })
            .unwrap_err();
        assert!(matches!(denied, ToolError::Denied(_)));
        assert_eq!(denied.code(), "DENIED");
        assert!(adapter.clicks.lock().unwrap().is_empty());

        let events = registry.all_audit_events();
        assert_eq!(events[0].outcome, ToolAuditOutcome::NeedsConfirmation);
        assert_eq!(
            events[0].error_code.as_deref(),
            Some("CONFIRMATION_REQUIRED")
        );
        assert_eq!(events[1].outcome, ToolAuditOutcome::NeedsConfirmation);
        assert_eq!(events[2].outcome, ToolAuditOutcome::Denied);
        assert_eq!(events[2].error_code.as_deref(), Some("DENIED"));

        let typed = registry
            .execute(ToolCall {
                name: "type".into(),
                arguments: json!({"target": "banana.input", "text": "secret"}),
                confirmed: true,
            })
            .unwrap();
        assert_eq!(typed.output["text_len"], json!(6));
        assert_eq!(adapter.typed.lock().unwrap().len(), 1);
    }

    #[test]
    fn adapter_unsupported_errors_pass_through_with_code_and_audit() {
        let adapter = Arc::new(TestAdapter::demo());
        *adapter.type_error.lock().unwrap() = Some(AdapterError::new(
            AdapterErrorKind::Unsupported,
            "r-gpui v1 does not expose a type_text RPC",
        ));
        let registry = ToolRegistry::new(Box::new(SharedAdapter(adapter.clone())));
        let error = registry
            .execute(ToolCall {
                name: "type".into(),
                arguments: json!({"target": "banana.input", "text": "hi"}),
                confirmed: true,
            })
            .unwrap_err();
        assert_eq!(error.code(), "UNSUPPORTED");
        assert!(error.to_string().contains("type_text"));
        let events = registry.all_audit_events();
        assert_eq!(events.last().unwrap().outcome, ToolAuditOutcome::Error);
        assert_eq!(
            events.last().unwrap().error_code.as_deref(),
            Some("UNSUPPORTED")
        );
    }

    #[test]
    fn adapter_element_not_editable_maps_to_stable_code() {
        let adapter = Arc::new(TestAdapter::demo());
        *adapter.type_error.lock().unwrap() = Some(AdapterError::new(
            AdapterErrorKind::ElementNotEditable,
            "element is not editable: banana.input",
        ));
        let registry = ToolRegistry::new(Box::new(SharedAdapter(adapter.clone())));
        let error = registry
            .execute(ToolCall {
                name: "type".into(),
                arguments: json!({"target": "banana.input", "text": "hi"}),
                confirmed: true,
            })
            .unwrap_err();
        assert_eq!(error.code(), "ELEMENT_NOT_EDITABLE");
        let events = registry.all_audit_events();
        assert_eq!(
            events.last().unwrap().error_code.as_deref(),
            Some("ELEMENT_NOT_EDITABLE")
        );
    }

    #[test]
    fn adapter_timeout_and_cancellation_map_to_stable_codes() {
        let adapter = Arc::new(TestAdapter::demo());
        *adapter.click_error.lock().unwrap() = Some(AdapterError::new(
            AdapterErrorKind::Timeout,
            "timed out waiting for UI thread",
        ));
        let registry = ToolRegistry::new(Box::new(SharedAdapter(adapter.clone())));
        let error = registry
            .execute(ToolCall {
                name: "click".into(),
                arguments: json!({"target": "banana.button"}),
                confirmed: false,
            })
            .unwrap_err();
        assert_eq!(error.code(), "TIMEOUT");

        let adapter = Arc::new(TestAdapter::demo());
        let registry = ToolRegistry::new(Box::new(SharedAdapter(adapter.clone())));
        let token = CancellationToken::new();
        token.cancel();
        let error = registry
            .execute_with(
                ToolCall {
                    name: "click".into(),
                    arguments: json!({"target": "banana.button"}),
                    confirmed: false,
                },
                ToolExecutionOptions {
                    cancel: Some(token),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert_eq!(error.code(), "CANCELLED");
        assert!(adapter.clicks.lock().unwrap().is_empty());

        let zero = registry
            .execute_with(
                ToolCall {
                    name: "list".into(),
                    arguments: json!({}),
                    confirmed: false,
                },
                ToolExecutionOptions {
                    timeout_ms: Some(0),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert_eq!(zero.code(), "INVALID_ARGUMENTS");
    }

    #[test]
    fn deadline_is_enforced_around_synchronous_adapter_calls() {
        let adapter = Arc::new(TestAdapter::demo());
        *adapter.list_delay.lock().unwrap() = Some(Duration::from_millis(15));
        let registry = ToolRegistry::new(Box::new(SharedAdapter(adapter.clone())));
        let error = registry
            .execute_with(
                ToolCall {
                    name: "click".into(),
                    arguments: json!({"target": "banana.button"}),
                    confirmed: false,
                },
                ToolExecutionOptions {
                    timeout_ms: Some(1),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert_eq!(error.code(), "TIMEOUT");
        assert!(adapter.clicks.lock().unwrap().is_empty());
        let events = registry.all_audit_events();
        assert_eq!(
            events.last().unwrap().error_code.as_deref(),
            Some("TIMEOUT")
        );
    }

    #[test]
    fn adapter_cancellation_prefix_maps_to_cancelled() {
        let adapter = Arc::new(TestAdapter::demo());
        *adapter.click_error.lock().unwrap() = Some(AdapterError::new(
            AdapterErrorKind::Timeout,
            "CANCELLED: task cancelled by host",
        ));
        let registry = ToolRegistry::new(Box::new(SharedAdapter(adapter.clone())));
        let error = registry
            .execute(ToolCall {
                name: "click".into(),
                arguments: json!({"target": "banana.button"}),
                confirmed: false,
            })
            .unwrap_err();
        assert!(matches!(error, ToolError::Cancelled(_)));
        assert_eq!(error.code(), "CANCELLED");
    }

    #[test]
    fn register_is_closed_to_builtin_catalog_and_immutable() {
        let mut registry = ToolRegistry::default();
        let unknown = registry
            .register(ToolRegistration {
                schema: ToolSchema {
                    name: "shell".into(),
                    description: "run shell".into(),
                    input_schema: json!({"type": "object"}),
                    risk: agent_contracts::ToolRisk::Mutating,
                },
            })
            .unwrap_err();
        assert!(matches!(unknown, ToolError::RegistrationDenied(_)));
        assert_eq!(unknown.code(), "REGISTRATION_DENIED");

        let canonical = registry
            .list()
            .unwrap()
            .tools
            .into_iter()
            .find(|tool| tool.name == "click")
            .unwrap();
        registry
            .register(ToolRegistration {
                schema: canonical.clone(),
            })
            .unwrap();

        let mut modified = canonical;
        modified.input_schema = json!({"type": "object"});
        let error = registry
            .register(ToolRegistration { schema: modified })
            .unwrap_err();
        assert!(matches!(error, ToolError::RegistrationDenied(_)));
    }

    #[test]
    fn preset_scope_hides_gateway_tools_from_normal_sessions() {
        let registry = ToolRegistry::default();
        let normal_response = registry.list().unwrap();
        let normal: Vec<_> = normal_response
            .tools
            .iter()
            .map(|tool| tool.name.clone())
            .collect();
        assert_eq!(
            normal,
            vec!["click", "drag", "list", "screenshot", "scroll", "type"]
        );
        assert!(normal.iter().all(|name| !name.starts_with("clevis.")));
        assert!(normal_response.unavailable.is_empty());

        // Without a reachable gateway the banana preset only exposes UI tools
        // and reports the gateway tools as explicitly unavailable.
        let banana_unavailable = registry.list_scoped(&banana_scope()).unwrap();
        let banana_names: Vec<_> = banana_unavailable
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        assert_eq!(
            banana_names,
            vec!["click", "drag", "list", "screenshot", "scroll", "type"]
        );
        assert_eq!(banana_unavailable.unavailable.len(), 3);
        assert!(banana_unavailable.unavailable.iter().all(|tool| {
            tool.code == "GATEWAY_UNAVAILABLE"
                && tool.reason.contains("missing dependency")
                && tool.dependency.as_deref() == Some("/common/clevis-gateway")
        }));

        let with_gateway = ToolRegistry::with_gateway(
            Box::new(TestAdapter::demo()),
            Box::new(TestGateway::default()),
        );
        let banana = with_gateway
            .list_scoped(&banana_scope())
            .unwrap()
            .tools
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<_>>();
        assert!(banana.iter().any(|name| name == "clevis.discover"));
        assert!(banana.iter().any(|name| name == "clevis.describe"));
        assert!(banana.iter().any(|name| name == "clevis.invoke"));
        assert_eq!(banana.len(), 9);
    }

    #[test]
    fn gateway_tools_execute_only_in_banana_scope_with_confirmation_and_audit() {
        let adapter = Arc::new(TestAdapter::demo());
        let gateway = Arc::new(TestGateway::default());
        struct SharedGateway(Arc<TestGateway>);
        impl ClevisGateway for SharedGateway {
            fn discover(
                &self,
                request: &ClevisDiscoverRequest,
            ) -> Result<ClevisDiscoverResponse, GatewayError> {
                self.0.discover(request)
            }
            fn describe(
                &self,
                request: &ClevisDescribeRequest,
            ) -> Result<ClevisDescribeResponse, GatewayError> {
                self.0.describe(request)
            }
            fn invoke(
                &self,
                request: &ClevisInvokeRequest,
            ) -> Result<ClevisInvokeResponse, GatewayError> {
                self.0.invoke(request)
            }
        }
        let registry = ToolRegistry::with_gateway(
            Box::new(SharedAdapter(adapter.clone())),
            Box::new(SharedGateway(gateway.clone())),
        );

        let out_of_scope = registry
            .execute(ToolCall {
                name: "clevis.discover".into(),
                arguments: json!({}),
                confirmed: false,
            })
            .unwrap_err();
        assert!(matches!(out_of_scope, ToolError::OutOfScope { .. }));
        assert_eq!(out_of_scope.code(), "TOOL_NOT_ALLOWED");
        assert!(gateway.discover_calls.lock().unwrap().is_empty());

        let discover = registry
            .execute_with(
                ToolCall {
                    name: "clevis.discover".into(),
                    arguments: json!({"query": "tools"}),
                    confirmed: false,
                },
                options(banana_scope()),
            )
            .unwrap();
        assert_eq!(discover.output["count"], json!(1));
        assert_eq!(gateway.discover_calls.lock().unwrap().len(), 1);

        let describe = registry
            .execute_with(
                ToolCall {
                    name: "clevis.describe".into(),
                    arguments: json!({"service": "/agent/tools"}),
                    confirmed: false,
                },
                options(banana_scope()),
            )
            .unwrap();
        assert_eq!(describe.output["descriptor"]["path"], json!("/agent/tools"));

        let unconfirmed = registry
            .execute_with(
                ToolCall {
                    name: "clevis.invoke".into(),
                    arguments: json!({"service": "/agent/tools", "method": "list", "payload": {}}),
                    confirmed: false,
                },
                options(banana_scope()),
            )
            .unwrap_err();
        assert!(matches!(unconfirmed, ToolError::ConfirmationRequired));
        assert_eq!(unconfirmed.code(), "CONFIRMATION_REQUIRED");
        assert!(gateway.invoke_calls.lock().unwrap().is_empty());

        let invoked = registry
            .execute_with(
                ToolCall {
                    name: "clevis.invoke".into(),
                    arguments: json!({"service": "/agent/tools", "method": "list", "payload": {"a": 1}}),
                    confirmed: true,
                },
                options(banana_scope()),
            )
            .unwrap();
        assert_eq!(invoked.output["service"], json!("/agent/tools"));
        assert_eq!(invoked.output["method"], json!("list"));
        assert_eq!(gateway.invoke_calls.lock().unwrap().len(), 1);
        assert_eq!(
            gateway.invoke_calls.lock().unwrap()[0].payload,
            json!({"a": 1})
        );

        let events = registry.all_audit_events();
        let unconfirmed_event = events
            .iter()
            .find(|event| event.outcome == ToolAuditOutcome::NeedsConfirmation)
            .unwrap();
        assert_eq!(unconfirmed_event.preset, AgentPreset::Banana);
        assert_eq!(
            unconfirmed_event.session_id.as_deref(),
            Some("banana-singleton")
        );
        assert_eq!(
            unconfirmed_event.target.as_deref(),
            Some("/agent/tools::list")
        );
        assert_eq!(
            unconfirmed_event.error_code.as_deref(),
            Some("CONFIRMATION_REQUIRED")
        );
    }

    #[test]
    fn gateway_permission_denied_is_reported_and_audited_as_denied() {
        let gateway = Arc::new(TestGateway::default());
        *gateway.invoke_error.lock().unwrap() = Some(GatewayError::permission_denied(
            "agent-tools lacks grant for /system/nexusdb",
        ));
        struct SharedGateway(Arc<TestGateway>);
        impl ClevisGateway for SharedGateway {
            fn discover(
                &self,
                request: &ClevisDiscoverRequest,
            ) -> Result<ClevisDiscoverResponse, GatewayError> {
                self.0.discover(request)
            }
            fn describe(
                &self,
                request: &ClevisDescribeRequest,
            ) -> Result<ClevisDescribeResponse, GatewayError> {
                self.0.describe(request)
            }
            fn invoke(
                &self,
                request: &ClevisInvokeRequest,
            ) -> Result<ClevisInvokeResponse, GatewayError> {
                self.0.invoke(request)
            }
        }
        let registry = ToolRegistry::with_gateway(
            Box::new(TestAdapter::demo()),
            Box::new(SharedGateway(gateway)),
        );
        let error = registry
            .execute_with(
                ToolCall {
                    name: "clevis.invoke".into(),
                    arguments: json!({"service": "/system/nexusdb", "method": "x"}),
                    confirmed: true,
                },
                options(banana_scope()),
            )
            .unwrap_err();
        assert_eq!(error.code(), "PERMISSION_DENIED");
        let events = registry.all_audit_events();
        assert_eq!(events.last().unwrap().outcome, ToolAuditOutcome::Denied);
        assert_eq!(
            events.last().unwrap().error_code.as_deref(),
            Some("PERMISSION_DENIED")
        );
    }

    #[test]
    fn unavailable_gateway_fails_explicitly_instead_of_faking_success() {
        let registry = ToolRegistry::default();
        let error = registry
            .execute_with(
                ToolCall {
                    name: "clevis.discover".into(),
                    arguments: json!({}),
                    confirmed: false,
                },
                options(banana_scope()),
            )
            .unwrap_err();
        assert_eq!(error.code(), "GATEWAY_UNAVAILABLE");
        assert!(error.to_string().contains("ClevisGateway"));
        assert!(error
            .to_string()
            .contains("missing dependency /common/clevis-gateway"));
    }

    #[test]
    fn missing_gateway_withholds_banana_tools_and_recovers_when_available() {
        let gateway = Arc::new(TestGateway::default());
        struct SharedGateway(Arc<TestGateway>);
        impl ClevisGateway for SharedGateway {
            fn availability(&self) -> Result<(), GatewayError> {
                self.0.availability()
            }
            fn discover(
                &self,
                request: &ClevisDiscoverRequest,
            ) -> Result<ClevisDiscoverResponse, GatewayError> {
                self.0.discover(request)
            }
            fn describe(
                &self,
                request: &ClevisDescribeRequest,
            ) -> Result<ClevisDescribeResponse, GatewayError> {
                self.0.describe(request)
            }
            fn invoke(
                &self,
                request: &ClevisInvokeRequest,
            ) -> Result<ClevisInvokeResponse, GatewayError> {
                self.0.invoke(request)
            }
        }
        let registry = ToolRegistry::with_gateway(
            Box::new(TestAdapter::demo()),
            Box::new(SharedGateway(gateway.clone())),
        );
        *gateway.availability_error.lock().unwrap() = Some(GatewayError::gateway_unavailable(
            "missing dependency /common/clevis-gateway: service is not active",
        ));

        let missing = registry.list_scoped(&banana_scope()).unwrap();
        assert_eq!(missing.tools.len(), 6);
        assert!(missing
            .tools
            .iter()
            .all(|tool| !GATEWAY_TOOL_NAMES.contains(&tool.name.as_str())));
        assert_eq!(missing.unavailable.len(), 3);
        let dependencies: Vec<_> = missing
            .unavailable
            .iter()
            .map(|tool| tool.dependency.as_deref())
            .collect();
        assert!(dependencies
            .iter()
            .all(|dep| *dep == Some("/common/clevis-gateway")));
        assert!(missing
            .unavailable
            .iter()
            .all(|tool| tool.reason.contains("missing dependency")));

        // The normal preset is unaffected by the missing gateway.
        let normal = registry.list_scoped(&ToolScope::default()).unwrap();
        assert_eq!(normal.tools.len(), 6);
        assert!(normal.unavailable.is_empty());

        // Ordinary UI tools keep working while the gateway is missing.
        let ui = registry
            .execute_with(
                ToolCall {
                    name: "list".into(),
                    arguments: json!({}),
                    confirmed: false,
                },
                options(banana_scope()),
            )
            .unwrap();
        assert_eq!(ui.output["count"], 4);

        // Direct calls fail with a typed missing-dependency error.
        let error = registry
            .execute_with(
                ToolCall {
                    name: "clevis.discover".into(),
                    arguments: json!({}),
                    confirmed: false,
                },
                options(banana_scope()),
            )
            .unwrap_err();
        assert_eq!(error.code(), "GATEWAY_UNAVAILABLE");
        assert!(error.to_string().contains("missing dependency"));
        assert!(error.to_string().contains("/common/clevis-gateway"));
        let audit = registry.all_audit_events();
        let failed = audit.last().unwrap();
        assert_eq!(failed.tool, "clevis.discover");
        assert_eq!(failed.error_code.as_deref(), Some("GATEWAY_UNAVAILABLE"));

        // Once the gateway is reachable the tools come back without restarting.
        *gateway.availability_error.lock().unwrap() = None;
        let recovered = registry.list_scoped(&banana_scope()).unwrap();
        assert_eq!(recovered.tools.len(), 9);
        assert!(recovered.unavailable.is_empty());
        let discovered = registry
            .execute_with(
                ToolCall {
                    name: "clevis.discover".into(),
                    arguments: json!({}),
                    confirmed: false,
                },
                options(banana_scope()),
            )
            .unwrap();
        assert_eq!(discovered.output["count"], 1);
    }

    #[test]
    fn audit_query_filters_and_limits_and_restores() {
        let registry = ToolRegistry::default();
        for _ in 0..3 {
            registry
                .execute(ToolCall {
                    name: "list".into(),
                    arguments: json!({}),
                    confirmed: false,
                })
                .unwrap();
        }
        registry
            .execute_with(
                ToolCall {
                    name: "click".into(),
                    arguments: json!({"target": "banana.button"}),
                    confirmed: false,
                },
                options(banana_scope()),
            )
            .unwrap();

        let all = registry.audit_events(&ToolAuditQuery::default());
        assert_eq!(all.total, 4);
        assert_eq!(all.events.len(), 4);

        let limited = registry.audit_events(&ToolAuditQuery {
            limit: Some(2),
            ..Default::default()
        });
        assert_eq!(limited.total, 4);
        assert_eq!(limited.events.len(), 2);
        assert_eq!(limited.events[1].tool, "click");

        let filtered = registry.audit_events(&ToolAuditQuery {
            preset: Some(AgentPreset::Banana),
            tool: Some("click".into()),
            ..Default::default()
        });
        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.events[0].target.as_deref(), Some("banana.button"));

        let restored = ToolRegistry::default();
        restored.restore_audit(all.events.clone());
        let after = restored.audit_events(&ToolAuditQuery::default());
        assert_eq!(after.total, 4);
        let next = restored
            .execute(ToolCall {
                name: "list".into(),
                arguments: json!({}),
                confirmed: false,
            })
            .unwrap();
        let _ = next;
        let after_next = restored.audit_events(&ToolAuditQuery::default());
        assert_eq!(after_next.events.last().unwrap().seq, 5);
    }
}
