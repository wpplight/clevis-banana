use agent_contracts::{ToolRisk, ToolSchema};
use serde_json::{json, Map, Value};

pub const UI_TOOL_NAMES: [&str; 6] = ["list", "click", "type", "scroll", "drag", "screenshot"];
pub const GATEWAY_TOOL_NAMES: [&str; 3] = ["clevis.discover", "clevis.describe", "clevis.invoke"];

fn rect_schema(description: &str) -> Value {
    json!({
        "type": "object",
        "description": description,
        "properties": {
            "x": { "type": "number" },
            "y": { "type": "number" },
            "width": { "type": "number" },
            "height": { "type": "number" }
        },
        "required": ["x", "y", "width", "height"],
        "additionalProperties": false
    })
}

pub fn builtin_schemas() -> Vec<ToolSchema> {
    vec![
        ToolSchema {
            name: "list".into(),
            description: "List the semantic UI elements in the latest snapshot. Takes no arguments.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            risk: ToolRisk::Safe,
        },
        ToolSchema {
            name: "click".into(),
            description: "Click an enabled, allowlisted UI element (banana.* or demo.*).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 512,
                        "description": "Allowlisted semantic element id, e.g. banana.demo_fly."
                    }
                },
                "required": ["target"],
                "additionalProperties": false
            }),
            risk: ToolRisk::Navigate,
        },
        ToolSchema {
            name: "type".into(),
            description: "Type text into an enabled, allowlisted UI element. Requires explicit confirmation.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 512,
                        "description": "Allowlisted semantic element id."
                    },
                    "text": {
                        "type": "string",
                        "maxLength": 4096,
                        "description": "Text to enter."
                    }
                },
                "required": ["target", "text"],
                "additionalProperties": false
            }),
            risk: ToolRisk::Mutating,
        },
        ToolSchema {
            name: "scroll".into(),
            description: "Scroll an enabled, allowlisted UI target by a rectangular delta {x,y,width,height}.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 512,
                        "description": "Allowlisted scrollable element or viewport id."
                    },
                    "delta": rect_schema("Scroll delta rect; width/height may be zero.")
                },
                "required": ["target", "delta"],
                "additionalProperties": false
            }),
            risk: ToolRisk::Navigate,
        },
        ToolSchema {
            name: "drag".into(),
            description: "Drag an enabled, allowlisted UI target to a destination rect {x,y,width,height}.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 512,
                        "description": "Allowlisted draggable element id."
                    },
                    "to": rect_schema("Destination rect; width/height may be zero for a point.")
                },
                "required": ["target", "to"],
                "additionalProperties": false
            }),
            risk: ToolRisk::Navigate,
        },
        ToolSchema {
            name: "screenshot".into(),
            description: "Capture a PNG screenshot from the renderer. Takes no arguments.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            risk: ToolRisk::Safe,
        },
        ToolSchema {
            name: "clevis.discover".into(),
            description: "Banana preset only: discover Clevis interfaces through the controlled ClevisGateway. Read-only.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 256,
                        "description": "Optional case-insensitive filter over interface path, provider, description or methods."
                    }
                },
                "additionalProperties": false
            }),
            risk: ToolRisk::Safe,
        },
        ToolSchema {
            name: "clevis.describe".into(),
            description: "Banana preset only: describe one Clevis interface through the controlled ClevisGateway. Read-only.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "service": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 512,
                        "description": "Interface path, e.g. /agent/tools."
                    },
                    "method": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 256,
                        "description": "Optional method filter."
                    }
                },
                "required": ["service"],
                "additionalProperties": false
            }),
            risk: ToolRisk::Safe,
        },
        ToolSchema {
            name: "clevis.invoke".into(),
            description: "Banana preset only: invoke a Clevis interface method through the controlled ClevisGateway. Requires Clevis grant approval plus confirmed=true.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "service": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 512,
                        "description": "Target Clevis interface path."
                    },
                    "method": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 256,
                        "description": "Target RPC method name."
                    },
                    "payload": {
                        "description": "JSON payload forwarded to the target interface (defaults to {})."
                    }
                },
                "required": ["service", "method"],
                "additionalProperties": false
            }),
            risk: ToolRisk::Mutating,
        },
    ]
}

/// Normalizes top-level tool arguments. Null fields are treated as absent so
/// legacy `AgentAction::arguments()` payloads (all fields present, unused ones
/// null) still validate against the compact per-tool schemas.
pub fn normalize_arguments(arguments: &Value) -> Result<Value, String> {
    match arguments {
        Value::Null => Ok(json!({})),
        Value::Object(map) => {
            let mut normalized = Map::new();
            for (key, value) in map {
                if !value.is_null() {
                    normalized.insert(key.clone(), value.clone());
                }
            }
            Ok(Value::Object(normalized))
        }
        _ => Err("arguments must be a JSON object".into()),
    }
}

/// Validates a JSON value against the JSON Schema subset used by the closed
/// built-in tool catalog (type, required, properties, additionalProperties,
/// enum, string length and numeric bounds).
pub fn validate_arguments(schema: &Value, value: &Value) -> Result<(), String> {
    validate_value(schema, value, "arguments")
}

fn validate_value(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    match schema {
        Value::Bool(true) => return Ok(()),
        Value::Bool(false) => return Err(format!("{path}: schema rejects any value")),
        Value::Object(_) => {}
        _ => return Err(format!("{path}: schema must be an object or boolean")),
    }
    let schema = schema.as_object().expect("checked object");

    if let Some(expected) = schema.get("type") {
        let matches = match expected {
            Value::String(kind) => type_matches(kind, value),
            Value::Array(kinds) => kinds
                .iter()
                .filter_map(Value::as_str)
                .any(|kind| type_matches(kind, value)),
            _ => false,
        };
        if !matches {
            let expected = match expected {
                Value::String(kind) => kind.clone(),
                Value::Array(kinds) => kinds
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("|"),
                _ => "valid".into(),
            };
            return Err(format!(
                "{path}: expected {expected}, got {}",
                json_type(value)
            ));
        }
    }

    if let Some(Value::Array(options)) = schema.get("enum") {
        if !options.iter().any(|option| option == value) {
            return Err(format!(
                "{path}: value is not one of the allowed enum values"
            ));
        }
    }

    match value {
        Value::String(text) => {
            let length = text.chars().count();
            if let Some(min) = schema.get("minLength").and_then(Value::as_u64) {
                if (length as u64) < min {
                    return Err(format!("{path}: string shorter than minLength {min}"));
                }
            }
            if let Some(max) = schema.get("maxLength").and_then(Value::as_u64) {
                if (length as u64) > max {
                    return Err(format!("{path}: string longer than maxLength {max}"));
                }
            }
        }
        Value::Number(number) => {
            if let Some(min) = schema.get("minimum").and_then(Value::as_f64) {
                if number.as_f64().map(|n| n < min).unwrap_or(true) {
                    return Err(format!("{path}: number below minimum {min}"));
                }
            }
            if let Some(max) = schema.get("maximum").and_then(Value::as_f64) {
                if number.as_f64().map(|n| n > max).unwrap_or(true) {
                    return Err(format!("{path}: number above maximum {max}"));
                }
            }
        }
        Value::Array(items) => {
            if let Some(min) = schema.get("minItems").and_then(Value::as_u64) {
                if (items.len() as u64) < min {
                    return Err(format!("{path}: array shorter than minItems {min}"));
                }
            }
            if let Some(max) = schema.get("maxItems").and_then(Value::as_u64) {
                if (items.len() as u64) > max {
                    return Err(format!("{path}: array longer than maxItems {max}"));
                }
            }
            if let Some(item_schema) = schema.get("items") {
                for (index, item) in items.iter().enumerate() {
                    validate_value(item_schema, item, &format!("{path}[{index}]"))?;
                }
            }
        }
        Value::Object(map) => {
            if let Some(Value::Array(required)) = schema.get("required") {
                for key in required.iter().filter_map(Value::as_str) {
                    if !map.contains_key(key) {
                        return Err(format!("{path}.{key}: missing required field"));
                    }
                }
            }
            let properties = schema.get("properties").and_then(Value::as_object);
            let additional = schema.get("additionalProperties");
            for (key, item) in map {
                let child_path = format!("{path}.{key}");
                if let Some(property_schema) = properties.and_then(|props| props.get(key)) {
                    validate_value(property_schema, item, &child_path)?;
                } else {
                    match additional {
                        Some(Value::Bool(false)) => {
                            return Err(format!(
                                "{child_path}: additional property is not allowed"
                            ));
                        }
                        Some(Value::Bool(true)) | None => {}
                        Some(extra_schema @ Value::Object(_)) => {
                            validate_value(extra_schema, item, &child_path)?;
                        }
                        Some(other) => {
                            return Err(format!(
                                "{child_path}: unsupported additionalProperties schema {}",
                                other
                            ));
                        }
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn type_matches(kind: &str, value: &Value) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(name: &str) -> Value {
        builtin_schemas()
            .into_iter()
            .find(|schema| schema.name == name)
            .unwrap()
            .input_schema
    }

    #[test]
    fn catalog_is_closed_and_has_explicit_schemas() {
        let names: Vec<_> = builtin_schemas()
            .into_iter()
            .map(|schema| schema.name)
            .collect();
        assert_eq!(
            names,
            vec![
                "list",
                "click",
                "type",
                "scroll",
                "drag",
                "screenshot",
                "clevis.discover",
                "clevis.describe",
                "clevis.invoke",
            ]
        );
        assert_eq!(schema("click")["required"], json!(["target"]));
        assert_eq!(schema("click")["additionalProperties"], json!(false));
        assert_eq!(schema("list")["properties"], json!({}));
        assert!(schema("scroll")["properties"]["delta"]["required"].is_array());
    }

    #[test]
    fn schema_validation_accepts_compact_args_and_rejects_bad_shapes() {
        let click = schema("click");
        assert!(validate_arguments(&click, &json!({"target": "banana.demo_fly"})).is_ok());
        assert!(validate_arguments(&click, &json!({"target": 7}))
            .unwrap_err()
            .contains("expected string"));
        let missing = validate_arguments(&click, &json!({})).unwrap_err();
        assert!(missing.contains("arguments.target"));
        assert!(missing.contains("missing required field"));
        assert!(
            validate_arguments(&click, &json!({"target": "banana.x", "extra": 1}))
                .unwrap_err()
                .contains("additional property")
        );
        assert!(validate_arguments(&click, &json!({"target": ""}))
            .unwrap_err()
            .contains("minLength"));

        let scroll = schema("scroll");
        assert!(validate_arguments(
            &scroll,
            &json!({"target": "banana.viewport", "delta": {"x": 0, "y": -120, "width": 0, "height": 0}})
        )
        .is_ok());
        let missing_delta = validate_arguments(
            &scroll,
            &json!({"target": "banana.viewport", "delta": {"x": 0, "y": -120}}),
        )
        .unwrap_err();
        assert!(missing_delta.contains("arguments.delta"));
        assert!(missing_delta.contains("missing required field"));

        let describe = schema("clevis.describe");
        assert!(validate_arguments(&describe, &json!({"service": "/agent/tools"})).is_ok());
        assert!(validate_arguments(
            &describe,
            &json!({"service": "/agent/tools", "extra": true})
        )
        .is_err());
    }

    #[test]
    fn null_normalization_keeps_legacy_action_arguments_compatible() {
        let normalized = normalize_arguments(&json!({
            "target": "banana.demo_fly",
            "text": null,
            "delta": null,
            "to": null
        }))
        .unwrap();
        assert_eq!(normalized, json!({"target": "banana.demo_fly"}));
        assert!(validate_arguments(&schema("click"), &normalized).is_ok());
        assert_eq!(normalize_arguments(&Value::Null).unwrap(), json!({}));
        assert!(normalize_arguments(&json!(["not", "object"])).is_err());
    }
}
