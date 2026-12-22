use serde::{Deserialize, Serialize};

/// Provenance of a capability field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilitySource {
    Unknown,
    Catalog,
    List,
    Override,
}

/// A capability value that explicitly distinguishes known values from unknown ones.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityValue<T> {
    #[serde(default)]
    pub value: Option<T>,
    pub source: CapabilitySource,
}

impl<T> Default for CapabilityValue<T> {
    fn default() -> Self {
        Self::unknown()
    }
}

impl<T> CapabilityValue<T> {
    pub fn unknown() -> Self {
        Self {
            value: None,
            source: CapabilitySource::Unknown,
        }
    }

    pub fn known(value: T, source: CapabilitySource) -> Self {
        Self {
            value: Some(value),
            source,
        }
    }

    pub fn is_known(&self) -> bool {
        self.value.is_some()
    }

    pub fn apply(&mut self, value: Option<T>, source: CapabilitySource) {
        if let Some(value) = value {
            self.value = Some(value);
            self.source = source;
        }
    }
}

/// Supported token-budget range for thinking/reasoning.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkingBudgetRange {
    pub min_tokens: u32,
    pub max_tokens: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningCapabilities {
    pub supported: CapabilityValue<bool>,
    pub efforts: CapabilityValue<Vec<String>>,
    pub thinking_budget: CapabilityValue<ThinkingBudgetRange>,
}

/// Unified model capability metadata. Unknown fields remain `value: null` with source `unknown`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCapabilities {
    pub context_window: CapabilityValue<u64>,
    pub max_output_tokens: CapabilityValue<u64>,
    pub tool_calling: CapabilityValue<bool>,
    pub structured_output: CapabilityValue<bool>,
    pub vision: CapabilityValue<bool>,
    pub input_modalities: CapabilityValue<Vec<String>>,
    pub reasoning: ReasoningCapabilities,
}

impl ModelCapabilities {
    /// Apply a partial override. Fields absent from the override keep their current value.
    pub fn apply_override(&mut self, over: &ModelCapabilityOverride, source: CapabilitySource) {
        self.context_window.apply(over.context_window, source);
        self.max_output_tokens.apply(over.max_output_tokens, source);
        self.tool_calling.apply(over.tool_calling, source);
        self.structured_output.apply(over.structured_output, source);
        if let Some(vision) = over.vision {
            self.vision = CapabilityValue::known(vision, source);
            if !vision && over.input_modalities.is_none() {
                // Do not keep stale image modalities from a lower-priority source.
                self.input_modalities = CapabilityValue::unknown();
            }
        }
        self.input_modalities
            .apply(over.input_modalities.clone(), source);
        if let Some(supported) = over.reasoning_supported {
            self.reasoning.supported = CapabilityValue::known(supported, source);
            if !supported && over.reasoning_efforts.is_none() {
                self.reasoning.efforts = CapabilityValue::known(Vec::new(), source);
                self.reasoning.thinking_budget = CapabilityValue::unknown();
            }
        }
        self.reasoning
            .efforts
            .apply(over.reasoning_efforts.clone(), source);
        self.reasoning
            .thinking_budget
            .apply(over.thinking_budget, source);
    }
}

/// Partial capability fields supplied by a list response, offline catalog, or manual override.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCapabilityOverride {
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub tool_calling: Option<bool>,
    #[serde(default)]
    pub structured_output: Option<bool>,
    #[serde(default)]
    pub vision: Option<bool>,
    #[serde(default)]
    pub input_modalities: Option<Vec<String>>,
    #[serde(default)]
    pub reasoning_supported: Option<bool>,
    #[serde(default)]
    pub reasoning_efforts: Option<Vec<String>>,
    #[serde(default)]
    pub thinking_budget: Option<ThinkingBudgetRange>,
}

impl ModelCapabilityOverride {
    pub fn is_empty(&self) -> bool {
        self.context_window.is_none()
            && self.max_output_tokens.is_none()
            && self.tool_calling.is_none()
            && self.structured_output.is_none()
            && self.vision.is_none()
            && self.input_modalities.is_none()
            && self.reasoning_supported.is_none()
            && self.reasoning_efforts.is_none()
            && self.thinking_budget.is_none()
    }
}
