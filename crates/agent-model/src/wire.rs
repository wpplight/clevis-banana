use std::collections::BTreeMap;

use serde_json::Value;

use crate::config::ProviderConfig;
use crate::error::{truncate_text, ProviderError, ProviderErrorCode};
use crate::types::{ChatMessage, ChatRequest, ImagePart, ResponseFormat, Role, ToolCall};

/// Rejects image input when the configured model is explicitly known not to
/// support vision (or uses the deterministic mock provider).
pub(crate) fn ensure_vision_supported(
    config: &ProviderConfig,
    model: &str,
    messages: &[ChatMessage],
) -> Result<(), ProviderError> {
    let has_images = messages.iter().any(|message| !message.images.is_empty());
    if !has_images {
        return Ok(());
    }
    if config.kind == crate::config::ProviderKind::Mock {
        return Err(ProviderError::invalid_request(
            "mock provider does not support image input; configure a vision-capable provider/model",
        ));
    }
    if let Some(false) = config
        .model_capabilities
        .get(model)
        .and_then(|caps| caps.vision)
    {
        return Err(ProviderError::invalid_request(format!(
            "model {model} does not support image input (vision capability is disabled)"
        )));
    }
    Ok(())
}

/// Resolves a provider-bound base64 data URI from an image part whose bytes
/// were hydrated from `/common/storage`.
pub(crate) fn image_data_uri(part: &ImagePart) -> Result<String, ProviderError> {
    part.data_uri().ok_or_else(|| {
        ProviderError::invalid_request(format!(
            "image {} bytes were not resolved from /common/storage",
            part.key
        ))
    })
}

/// Resolves raw base64 image bytes from an image part.
pub(crate) fn image_base64(part: &ImagePart) -> Result<String, ProviderError> {
    part.data
        .as_ref()
        .map(|data| base64_encode(data))
        .ok_or_else(|| {
            ProviderError::invalid_request(format!(
                "image {} bytes were not resolved from /common/storage",
                part.key
            ))
        })
}

pub(crate) fn resolve_model(
    config: &ProviderConfig,
    request: &ChatRequest,
) -> Result<String, ProviderError> {
    config.model_or_error(request.model.as_deref())
}

pub(crate) fn merge_headers(
    defaults: Vec<(String, String)>,
    config: &ProviderConfig,
    request: &ChatRequest,
) -> BTreeMap<String, String> {
    let mut merged = BTreeMap::new();
    for (name, value) in defaults {
        insert_header(&mut merged, &name, &value);
    }
    let merged = merge_header_maps(&merged, &config.headers);
    merge_header_maps(&merged, &request.headers)
}

pub(crate) fn merge_header_maps(
    base: &BTreeMap<String, String>,
    overrides: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut merged = base.clone();
    for (name, value) in overrides {
        insert_header(&mut merged, name, value);
    }
    merged
}

pub(crate) fn percent_encode_component(input: &str) -> String {
    let mut output = String::new();
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                output.push(byte as char)
            }
            _ => output.push_str(&format!("%{byte:02X}")),
        }
    }
    output
}

fn insert_header(headers: &mut BTreeMap<String, String>, name: &str, value: &str) {
    if let Some(existing) = headers
        .keys()
        .find(|key| key.eq_ignore_ascii_case(name))
        .cloned()
    {
        headers.remove(&existing);
    }
    headers.insert(name.to_string(), value.to_string());
}

pub(crate) fn has_header(headers: &BTreeMap<String, String>, names: &[&str]) -> bool {
    headers
        .keys()
        .any(|key| names.iter().any(|name| key.eq_ignore_ascii_case(name)))
}

pub(crate) fn merge_extra_body(
    base: Value,
    config: &ProviderConfig,
    request: &ChatRequest,
) -> Result<Value, ProviderError> {
    let mut merged = base;
    if !merged.is_object() {
        return Err(ProviderError::invalid_config(
            "provider request body must be a JSON object",
        ));
    }
    if let Some(extra) = &config.extra_body {
        merge_json(&mut merged, extra).map_err(ProviderError::invalid_config)?;
    }
    if let Some(extra) = &request.extra_body {
        merge_json(&mut merged, extra).map_err(ProviderError::invalid_request)?;
    }
    Ok(merged)
}

fn merge_json(target: &mut Value, extra: &Value) -> Result<(), String> {
    let extra_object = extra
        .as_object()
        .ok_or_else(|| "extra_body must be a JSON object".to_string())?;
    let target_object = target
        .as_object_mut()
        .ok_or_else(|| "request body must be a JSON object".to_string())?;
    for (key, value) in extra_object {
        match (target_object.get_mut(key), value) {
            (Some(existing), Value::Object(extra_map)) if existing.is_object() => {
                merge_json(existing, &Value::Object(extra_map.clone()))?;
            }
            _ => {
                target_object.insert(key.clone(), value.clone());
            }
        }
    }
    Ok(())
}

pub(crate) fn tool_arguments_string(call: &ToolCall) -> String {
    if let Some(raw) = call.arguments_json.as_deref() {
        if !raw.trim().is_empty() {
            return raw.to_string();
        }
    }
    if call.arguments.is_null() {
        return "{}".to_string();
    }
    serde_json::to_string(&call.arguments).unwrap_or_else(|_| "{}".to_string())
}

pub(crate) fn parse_tool_arguments(
    tool: &str,
    raw: &str,
) -> Result<(Value, String), ProviderError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok((serde_json::json!({}), "{}".to_string()));
    }
    let value: Value = serde_json::from_str(trimmed).map_err(|error| {
        ProviderError::invalid_tool_arguments(
            tool,
            format!(
                "invalid JSON: {error}; received {}",
                truncate_text(trimmed, 200)
            ),
        )
    })?;
    if !value.is_object() {
        return Err(ProviderError::invalid_tool_arguments(
            tool,
            format!(
                "expected a JSON object, received {}",
                truncate_text(trimmed, 200)
            ),
        ));
    }
    Ok((value.clone(), trimmed.to_string()))
}

pub(crate) fn parse_tool_arguments_value(
    tool: &str,
    value: &Value,
) -> Result<(Value, String), ProviderError> {
    if value.is_null() {
        return Ok((serde_json::json!({}), "{}".to_string()));
    }
    if !value.is_object() {
        return Err(ProviderError::invalid_tool_arguments(
            tool,
            format!(
                "expected a JSON object, received {}",
                truncate_text(&value.to_string(), 200)
            ),
        ));
    }
    let raw = serde_json::to_string(value)
        .map_err(|error| ProviderError::invalid_tool_arguments(tool, error.to_string()))?;
    Ok((value.clone(), raw))
}

pub(crate) fn join_system_messages(messages: &[ChatMessage]) -> String {
    let mut parts = Vec::new();
    for message in messages {
        if message.role != Role::System {
            continue;
        }
        let text = message.content.as_deref().unwrap_or("").trim();
        if !text.is_empty() {
            parts.push(text.to_string());
        }
    }
    parts.join("\n\n")
}

pub(crate) fn append_json_instruction(system: String, format: Option<&ResponseFormat>) -> String {
    let instruction = match format {
        Some(ResponseFormat::JsonObject) => {
            "Respond with a single valid JSON object and no surrounding text.".to_string()
        }
        Some(ResponseFormat::JsonSchema { schema, .. }) => format!(
            "Respond with a single valid JSON object matching this JSON Schema:\n{}",
            schema
        ),
        _ => return system,
    };
    if system.trim().is_empty() {
        instruction
    } else {
        format!("{system}\n\n{instruction}")
    }
}

pub(crate) fn error_from_value(provider: &str, value: &Value) -> ProviderError {
    let (message, detail) =
        crate::error::parse_error_body(&serde_json::to_vec(value).unwrap_or_default());
    let code = crate::error::classify_text(&detail);
    let code = if code == ProviderErrorCode::Unknown {
        crate::error::classify_status(500, &detail)
    } else {
        code
    };
    ProviderError::new(code, message).with_provider(provider)
}

/// Standard base64 encoding with padding (used only at provider boundaries).
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 63) as usize] as char);
        out.push(TABLE[((triple >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Decodes standard base64, ignoring ASCII whitespace.
pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let cleaned: Vec<u8> = input
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if cleaned.len() % 4 != 0 {
        return Err("invalid base64 length".into());
    }
    let mut out = Vec::with_capacity(cleaned.len() / 4 * 3);
    for chunk in cleaned.chunks(4) {
        let pad = chunk.iter().filter(|byte| **byte == b'=').count();
        if pad > 2 || (pad > 0 && !chunk[4 - pad..].iter().all(|byte| *byte == b'=')) {
            return Err("invalid base64 padding".into());
        }
        let mut triple = 0u32;
        for (index, byte) in chunk.iter().enumerate() {
            let value = if *byte == b'=' {
                0
            } else {
                value(*byte).ok_or_else(|| "invalid base64 character".to_string())? as u32
            };
            triple = (triple << 6) | value;
            if index == 3 {
                out.push(((triple >> 16) & 0xff) as u8);
                if pad < 2 {
                    out.push(((triple >> 8) & 0xff) as u8);
                }
                if pad < 1 {
                    out.push((triple & 0xff) as u8);
                }
            }
        }
    }
    Ok(out)
}
