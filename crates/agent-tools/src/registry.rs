use std::collections::BTreeMap;

use agent_contracts::{
    ActionKind, AgentAction, ToolCall, ToolListResponse, ToolRegistration, ToolResult, ToolRisk,
    ToolSchema, UiElement,
};
use agent_ui::{AdapterError, MemoryUiAdapter, UiAutomationAdapter};
use serde_json::{json, Value};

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
        let risky = matches!(action.kind, ActionKind::Type)
            || [
                "submit", "send", "publish", "delete", "remove", "pay", "confirm",
            ]
            .iter()
            .any(|marker| target.contains(marker));
        if risky {
            Decision::NeedsConfirmation
        } else {
            Decision::Allow
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("{0}")]
    Adapter(#[from] AdapterError),
    #[error("unknown tool: {0}")]
    UnknownTool(String),
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),
    #[error("confirmation required")]
    ConfirmationRequired,
    #[error("denied: {0}")]
    Denied(String),
}

pub struct ToolRegistry {
    schemas: BTreeMap<String, ToolSchema>,
    pub adapter: Box<dyn UiAutomationAdapter>,
    pub policy: SafetyPolicy,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new(Box::new(MemoryUiAdapter::demo()))
    }
}

impl ToolRegistry {
    pub fn new(adapter: Box<dyn UiAutomationAdapter>) -> Self {
        let mut schemas = BTreeMap::new();
        for (name, description, risk) in [
            ("list", "List UI elements", ToolRisk::Safe),
            ("click", "Click an allowlisted element", ToolRisk::Navigate),
            (
                "type",
                "Type text into an allowlisted element",
                ToolRisk::Mutating,
            ),
            (
                "scroll",
                "Scroll an allowlisted viewport",
                ToolRisk::Navigate,
            ),
            ("drag", "Drag an allowlisted element", ToolRisk::Navigate),
            ("screenshot", "Capture a screenshot", ToolRisk::Safe),
        ] {
            schemas.insert(
                name.into(),
                ToolSchema {
                    name: name.into(),
                    description: description.into(),
                    input_schema: json!({"type": "object", "additionalProperties": false}),
                    risk,
                },
            );
        }
        Self {
            schemas,
            adapter,
            policy: SafetyPolicy::default(),
        }
    }

    pub fn register(&mut self, registration: ToolRegistration) {
        self.schemas
            .insert(registration.schema.name.clone(), registration.schema);
    }

    pub fn list(&self) -> Result<ToolListResponse, ToolError> {
        Ok(ToolListResponse {
            tools: self.schemas.values().cloned().collect(),
            elements: self.adapter.list()?,
        })
    }

    pub fn execute(&self, call: ToolCall) -> Result<ToolResult, ToolError> {
        if !self.schemas.contains_key(&call.name) {
            return Err(ToolError::UnknownTool(call.name));
        }
        let action = self.action_from_call(&call)?;
        let elements = self.adapter.list()?;
        match self.policy.validate(&action, &elements) {
            Decision::Allow => {}
            Decision::NeedsConfirmation if !call.confirmed => {
                return Err(ToolError::ConfirmationRequired)
            }
            Decision::NeedsConfirmation => {}
            Decision::Deny(reason) => return Err(ToolError::Denied(reason)),
        }
        self.adapter.perform(&action)?;
        let output = json!({"action": action.describe()});
        let target = action.target.and_then(|target| {
            elements
                .iter()
                .find(|element| element.id == target)
                .and_then(|element| element.bounds)
                .map(|bounds| bounds.center())
        });
        Ok(ToolResult {
            ok: true,
            output,
            target,
        })
    }

    fn action_from_call(&self, call: &ToolCall) -> Result<AgentAction, ToolError> {
        let target = call
            .arguments
            .get("target")
            .and_then(Value::as_str)
            .map(str::to_string);
        let text = call
            .arguments
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string);
        let delta = call
            .arguments
            .get("delta")
            .filter(|value| !value.is_null())
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        let to = call
            .arguments
            .get("to")
            .filter(|value| !value.is_null())
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        let kind = match call.name.as_str() {
            "list" => ActionKind::List,
            "click" => ActionKind::Click,
            "type" => ActionKind::Type,
            "scroll" => ActionKind::Scroll,
            "drag" => ActionKind::Drag,
            "screenshot" => ActionKind::Screenshot,
            other => return Err(ToolError::UnknownTool(other.into())),
        };
        Ok(AgentAction {
            kind,
            target,
            text,
            delta,
            to,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
